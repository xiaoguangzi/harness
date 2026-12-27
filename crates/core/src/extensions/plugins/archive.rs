//! Hosted catalogs, plugin ZIPs, MCP bundles and npm tarballs. All
//! extraction is into a new directory. Never follow or create links.
use anyhow::{Context, Result, bail, ensure};
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_DOWNLOAD: u64 = 100 << 20;
const MAX_FILES: usize = 50_000;
const MAX_CONTENT: u64 = 512 << 20;

pub(super) fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(super) fn public_url(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "expected HTTPS without embedded credentials"
    );
    if let Some(reason) = crate::tools::web_fetch::refused(&url) {
        bail!("{reason}");
    }
    Ok(url)
}

async fn download(value: &str, limit: u64) -> Result<Vec<u8>> {
    let mut url = public_url(value)?;
    for _ in 0..=5 {
        let host = url.host_str().context("missing host")?;
        let addrs: Vec<_> =
            tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
                .await?
                .collect();
        ensure!(
            !addrs.is_empty()
                && !addrs
                    .iter()
                    .any(|a| crate::tools::web_fetch::is_local(a.ip())),
            "expected a public download address"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(host, &addrs)
            .build()?;
        let mut response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| e.without_url())?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .context("missing redirect destination")?
                .to_str()?;
            url = public_url(url.join(location)?.as_str())?;
            continue;
        }
        ensure!(
            response.status().is_success(),
            "download failed with HTTP {}",
            response.status()
        );
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            ensure!(
                data.len() + chunk.len() <= limit as usize,
                "download exceeds {limit} bytes"
            );
            data.extend_from_slice(&chunk);
        }
        return Ok(data);
    }
    bail!("too many redirects")
}

/// The same sync installer is used by CLI, web worker and startup.
fn fetch(value: &str, limit: u64) -> Result<Vec<u8>> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async {
                        tokio::time::timeout(Duration::from_secs(45), download(value, limit))
                            .await
                            .context("download timed out")?
                    })
            })
            .join()
            .map_err(|_| anyhow::anyhow!("download thread failed"))?
    })
}

fn destination(root: &Path, path: &Path) -> Result<PathBuf> {
    let name = path.to_str().context("invalid archive filename")?;
    ensure!(
        !name.is_empty()
            && !name.contains(['\\', ':', '\0'])
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            && !path
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git")),
        "unsafe archive member: {name}"
    );
    Ok(root.join(path))
}

struct Budget {
    files: usize,
    bytes: u64,
}

impl Budget {
    fn new() -> Self {
        Self {
            files: MAX_FILES,
            bytes: MAX_CONTENT,
        }
    }

    fn write(&mut self, target: &Path, dir: bool, mode: u32, input: impl Read) -> Result<()> {
        self.files = self
            .files
            .checked_sub(1)
            .context("too many archive members")?;
        if dir {
            fs::create_dir_all(target)?;
            return Ok(());
        }
        fs::create_dir_all(target.parent().context("invalid archive path")?)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(target)?;
        let bytes = std::io::copy(&mut input.take(self.bytes + 1), &mut file)?;
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .context("archive exceeds unpacked size limit")?;
        #[cfg(unix)]
        if mode & 0o111 != 0 {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }
}

fn unpack_zip(data: &[u8], root: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
    let mut budget = Budget::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let target = destination(root, Path::new(entry.name()))?;
        let mode = entry.unix_mode().unwrap_or(0);
        ensure!(
            matches!(mode & 0o170000, 0 | 0o100000 | 0o040000),
            "unsupported ZIP entry type"
        );
        budget.write(&target, entry.is_dir(), mode, entry)?;
    }
    Ok(())
}

pub(super) fn unpack_npm(file: &Path, root: &Path) -> Result<()> {
    let source = File::open(file)?;
    ensure!(
        source.metadata()?.len() <= MAX_DOWNLOAD,
        "npm download exceeds size limit"
    );
    let mut archive =
        tar::Archive::new(flate2::read::GzDecoder::new(source).take(MAX_CONTENT + (64 << 20)));
    let mut budget = Budget::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        let relative = path
            .strip_prefix("package")
            .context("npm entry outside package/")?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_dir() || kind.is_file(),
            "unsupported tar entry type"
        );
        if kind.is_dir() && relative.as_os_str().is_empty() {
            continue;
        }
        let target = destination(root, relative)?;
        budget.write(&target, kind.is_dir(), entry.header().mode()?, entry)?;
    }
    ensure!(root.join("package.json").is_file(), "missing package.json");
    Ok(())
}

pub(super) fn hosted(
    dir: &Path,
    url: &str,
    checksum: Option<&str>,
    catalog: bool,
) -> Result<(PathBuf, String)> {
    let data = fetch(url, if catalog { 8 << 20 } else { MAX_DOWNLOAD })?;
    let hash = digest(&data);
    ensure!(
        checksum.is_none_or(|s| s.eq_ignore_ascii_case(&hash)),
        "archive SHA-256 mismatch"
    );
    let root = if catalog {
        let value: serde_json::Value = serde_json::from_slice(&data)?;
        ensure!(
            value["plugins"].is_array(),
            "expected a marketplace with plugins"
        );
        fs::create_dir_all(dir)?;
        fs::write(dir.join("marketplace.json"), data)?;
        dir.to_path_buf()
    } else {
        unpack_zip(&data, dir)?;
        plugin_root(dir)?
    };
    Ok((root, hash))
}

/// Downloads a public archive using the same SSRF and byte-limit checks as
/// plugin installation.
pub(crate) fn hosted_bytes(url: &str, limit: u64) -> Result<Vec<u8>> {
    fetch(url, limit)
}

/// Extracts a GitHub ZIP using the same traversal, link, and unpacked-size
/// protections as plugin installation.
pub(crate) fn unpack_github(data: &[u8], root: &Path) -> Result<()> {
    unpack_zip(data, root)
}

fn plugin_root(root: &Path) -> Result<PathBuf> {
    let entries = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    ensure!(!entries.is_empty(), "empty ZIP");
    if entries.len() == 1
        && entries[0].file_type()?.is_dir()
        && !matches!(
            entries[0].file_name().to_str(),
            Some(
                "skills"
                    | "commands"
                    | "agents"
                    | "hooks"
                    | "bin"
                    | ".claude-plugin"
                    | ".cursor-plugin"
                    | ".codex-plugin"
            )
        )
    {
        return Ok(entries[0].path());
    }
    Ok(root.to_path_buf())
}

/// Content-addressed: editing the ZIP cannot change a running plugin.
pub(super) fn local(file: &Path, home: &Path) -> Result<PathBuf> {
    let mut data = Vec::new();
    File::open(file)?
        .take(MAX_DOWNLOAD + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= MAX_DOWNLOAD, "ZIP exceeds size limit");
    let cache = home.join("archives");
    let target = cache.join(digest(&data));
    let _guard = crate::util::file_lock(&target)?;
    if !target.exists() {
        let temp = tempfile::tempdir_in(&cache)?;
        unpack_zip(&data, temp.path())?;
        fs::rename(temp.path(), &target)?;
    }
    plugin_root(&target)
}
