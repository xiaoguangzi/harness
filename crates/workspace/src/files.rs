//! File operations are relative to a pinned root. Never follow a link, including
//! when a directory is swapped between listing it and opening a child.
use anyhow::{Result, bail, ensure};
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const MAX_BYTES: usize = 32 * 1024 * 1024;
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

#[derive(Serialize, Debug)]
pub struct Entry {
    pub path: String,
    pub directory: bool,
    pub size: u64,
    pub modified: i64,
}
#[derive(Debug)]
pub struct RevisionConflict;

impl std::fmt::Display for RevisionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "磁盘文件已更新，请重新加载后再保存")
    }
}

impl std::error::Error for RevisionConflict {}

pub fn is_missing(error: &anyhow::Error) -> bool {
    error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT)
}

pub fn is_exists(error: &anyhow::Error) -> bool {
    error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::EXIST)
}

pub struct Files {
    root: File,
    pub path: PathBuf,
    pub id: String,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn validate(path: &str) -> Result<()> {
    for name in path.split('/') {
        ensure!(
            !matches!(name, "" | "." | "..")
                && !name.contains(['\\', '"'])
                && !name.chars().any(char::is_control)
                && !matches!(name.to_ascii_lowercase().as_str(), ".git" | ".harness")
                && !name.starts_with(".harness-save-"),
            "无效的工作区相对路径"
        );
    }
    Ok(())
}

pub fn mime(path: &str) -> String {
    // `mime_guess` treats `.ts` as an MPEG transport stream. In a workspace,
    // TypeScript files are source text and must not be offered to the browser
    // as playable video.
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(extension.as_deref(), Some("ts" | "tsx" | "mts" | "cts")) {
        return "text/plain".into();
    }
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string()
}

impl Files {
    pub fn open(root: &Path) -> Result<Self> {
        let path = root.canonicalize()?;
        let root = fs::open(&path, READ | OFlags::DIRECTORY, Mode::empty())?.into();
        Ok(Self::from_directory(root, path))
    }

    pub(crate) fn from_directory(root: File, path: PathBuf) -> Self {
        Self {
            id: digest(path.as_os_str().as_encoded_bytes()),
            root,
            path,
        }
    }

    pub fn relative(&self, path: &Path) -> Option<String> {
        let path = if path.is_absolute() {
            path.strip_prefix(&self.path).ok()?
        } else {
            path
        };
        let path = path.to_str()?;
        validate(path).ok()?;
        Some(path.to_owned())
    }

    fn dir(&self, path: &str) -> Result<File> {
        let mut dir = self.root.try_clone()?;
        if !path.is_empty() {
            validate(path)?;
            for name in path.split('/') {
                dir = fs::openat(&dir, name, READ | OFlags::DIRECTORY, Mode::empty())?.into();
            }
        }
        Ok(dir)
    }

    fn parent<'a>(&self, path: &'a str) -> Result<(File, &'a str)> {
        validate(path)?;
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        Ok((self.dir(folder)?, name))
    }

    pub fn list(&self, folder: &str) -> Result<Vec<Entry>> {
        let dir = self.dir(folder)?;
        let mut entries = Vec::new();
        for item in fs::Dir::read_from(&dir)? {
            let item = item?;
            let Ok(name) = item.file_name().to_str() else {
                continue;
            };
            if validate(name).is_err() {
                continue;
            }
            let Ok(stat) = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let kind = fs::FileType::from_raw_mode(stat.st_mode);
            if !matches!(kind, fs::FileType::RegularFile | fs::FileType::Directory) {
                continue;
            }
            let path = if folder.is_empty() {
                name.into()
            } else {
                format!("{folder}/{name}")
            };
            entries.push(Entry {
                path,
                directory: kind == fs::FileType::Directory,
                size: stat.st_size as u64,
                modified: stat.st_mtime,
            });
        }
        entries.sort_by(|a, b| b.directory.cmp(&a.directory).then(a.path.cmp(&b.path)));
        Ok(entries)
    }

    pub fn stat(&self, path: &str) -> Result<Entry> {
        let (dir, name) = self.parent(path)?;
        let meta = File::from(fs::openat(dir, name, READ, Mode::empty())?).metadata()?;
        ensure!(meta.is_dir() || meta.is_file(), "仅支持普通文件和目录");
        Ok(Entry {
            path: path.into(),
            directory: meta.is_dir(),
            size: meta.len(),
            modified: meta.mtime(),
        })
    }

    fn read_at(dir: &File, name: &str, limit: usize) -> Result<(Vec<u8>, Mode)> {
        let file = File::from(fs::openat(dir, name, READ, Mode::empty())?);
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "仅支持普通文件");
        ensure!(meta.len() <= limit as u64, "文件超过大小限制");
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= limit, "文件超过大小限制");
        Ok((bytes, Mode::from_raw_mode((meta.mode() & 0o777) as _)))
    }

    pub fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let (dir, name) = self.parent(path)?;
        Ok(Self::read_at(&dir, name, limit)?.0)
    }

    /// A missing revision means create-only. All replacements use a sibling temp file.
    pub fn write(&self, path: &str, bytes: &[u8], revision: Option<&str>) -> Result<()> {
        ensure!(bytes.len() <= MAX_BYTES, "文件不能超过 32 MiB");
        let (dir, name) = self.parent(path)?;
        let tmp = format!(
            ".harness-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        );
        let mut file = File::from(fs::openat(
            &dir,
            tmp.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?);
        let mut save = || -> Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            if let Some(revision) = revision {
                let (prior, mode) = Self::read_at(&dir, name, MAX_BYTES)?;
                if digest(&prior) != revision {
                    return Err(anyhow::Error::new(RevisionConflict));
                }
                fs::fchmod(&file, mode)?;
                fs::renameat(&dir, tmp.as_str(), &dir, name)?;
            } else {
                fs::renameat_with(&dir, tmp.as_str(), &dir, name, RenameFlags::NOREPLACE)?;
            }
            Ok(())
        };
        let result = save();
        if result.is_err() {
            let _ = fs::unlinkat(&dir, tmp.as_str(), AtFlags::empty());
        }
        result
    }

    pub fn move_file(&self, from: &str, to: &str) -> Result<()> {
        let (src, name) = self.parent(from)?;
        let (dst, new) = self.parent(to)?;
        ensure!(!self.stat(from)?.directory, "仅支持移动文件");
        fs::renameat_with(src, name, dst, new, RenameFlags::NOREPLACE)?;
        Ok(())
    }

    pub fn upload(&self, folder: &str, name: &str, bytes: &[u8]) -> Result<String> {
        ensure!(!name.contains('/'), "请提供文件名");
        validate(name)?;
        let file = Path::new(name);
        let stem = file.file_stem().unwrap().to_string_lossy();
        let ext = file
            .extension()
            .map(|s| format!(".{}", s.to_string_lossy()))
            .unwrap_or_default();
        for n in 0..100 {
            let mut path = if folder.is_empty() {
                String::new()
            } else {
                format!("{folder}/")
            };
            if n == 0 {
                path.push_str(name)
            } else {
                path.push_str(&format!("{stem} ({n}){ext}"))
            }
            match self.write(&path, bytes, None) {
                Ok(()) => return Ok(path),
                Err(err)
                    if err.downcast_ref::<rustix::io::Errno>()
                        == Some(&rustix::io::Errno::EXIST) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        bail!("同名文件过多")
    }

    pub fn search(&self, query: &str) -> Result<Vec<serde_json::Value>> {
        let q = query.trim().to_lowercase();
        ensure!(!q.is_empty() && q.len() <= 256, "请输入搜索内容");
        let mut todo = vec![String::new()];
        let mut hits = Vec::new();
        let mut budget = 64 * 1024 * 1024;
        let mut count = 0;
        while let Some(folder) = todo.pop() {
            let Ok(entries) = self.list(&folder) else {
                continue;
            };
            for item in entries {
                count += 1;
                if count > 10000 || hits.len() >= 100 || budget == 0 {
                    return Ok(hits);
                }
                let name = item.path.rsplit('/').next().unwrap();
                let matched = name.to_lowercase().contains(&q);
                if matched {
                    hits.push(serde_json::json!({"path":item.path,"directory":item.directory}));
                }
                if item.directory {
                    if !matches!(name, "target" | "node_modules" | "dist" | ".venv") {
                        todo.push(item.path)
                    }
                } else if !matched && item.size <= 1024 * 1024 {
                    let Ok(data) = self.read(&item.path, 1024 * 1024) else {
                        continue;
                    };
                    budget = usize::saturating_sub(budget, data.len());
                    if data.contains(&0) {
                        continue;
                    }
                    if let Ok(s) = std::str::from_utf8(&data)
                        && let Some((i, line)) = s
                            .lines()
                            .enumerate()
                            .find(|(_, s)| s.to_lowercase().contains(&q))
                    {
                        hits.push(serde_json::json!({"path":item.path,"line":i+1,"text":line.trim().chars().take(140).collect::<String>()}));
                    }
                }
            }
        }
        Ok(hits)
    }
}
