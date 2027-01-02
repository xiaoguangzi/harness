//! One selection policy for initial prompts, subsequent turns and lazy file tools.
use super::{NOTES_LIMIT, OTHER_NOTES_LIMIT, notes_text};
use std::{
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::OnceLock,
};

// Desktop uses bare extension discovery internally, but still loads project guidance.
static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn disable() {
    DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}
pub(super) fn disabled() -> bool {
    DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}

static FALLBACKS: OnceLock<Vec<String>> = OnceLock::new();
pub fn configure(names: Option<Vec<String>>) -> anyhow::Result<()> {
    if let Some(names) = names {
        for name in &names {
            anyhow::ensure!(
                Path::new(name).file_name().and_then(|s| s.to_str()) == Some(name)
                    && !name.contains(['\\', '\0'])
                    && name.ends_with(".md"),
                "Expected a Markdown filename in project_doc_fallback_filenames: {name:?}"
            );
        }
        let _ = FALLBACKS.set(names);
    }
    Ok(())
}

fn names() -> impl Iterator<Item = &'static str> {
    ["AGENTS.override.md", "AGENTS.md"].into_iter().chain(
        FALLBACKS
            .get_or_init(|| vec!["CLAUDE.md".into()])
            .iter()
            .map(String::as_str),
    )
}

struct Note {
    path: PathBuf,
    text: String,
    bytes: u64,
}

fn read(path: &Path, limit: usize) -> std::io::Result<Option<Note>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("非普通文件或符号链接"));
    }
    let mut data = Vec::new();
    fs::File::open(path)?
        .take((limit + 4) as u64)
        .read_to_end(&mut data)?;
    if let Err(e) = std::str::from_utf8(&data) {
        if e.error_len().is_some() || e.valid_up_to() <= limit {
            return Err(std::io::Error::other("无效 UTF-8"));
        }
        data.truncate(e.valid_up_to());
    }
    let text = String::from_utf8(data).expect("validated UTF-8");
    Ok((!text.trim().is_empty()).then(|| Note {
        path: path.into(),
        text,
        bytes: meta.len(),
    }))
}

fn select(dir: &Path, limit: usize, issues: &mut Vec<String>) -> Option<Note> {
    for name in names() {
        let path = dir.join(name);
        match read(&path, limit) {
            Ok(Some(note)) => return Some(note),
            Ok(None) => issues.push(format!("{} · 空文件，跳过", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => issues.push(format!("{} · 读取失败 · {e}", path.display())),
        }
    }
    None
}

pub(crate) fn lazy(dir: &Path) -> Option<(PathBuf, String)> {
    if disabled() {
        return None;
    }
    let mut issues = vec![];
    let note = select(dir, OTHER_NOTES_LIMIT, &mut issues);
    for issue in issues {
        eprintln!("{issue}")
    }
    note.map(|n| (n.path, n.text))
}

pub(super) fn lazy_text(path: &Path, label: &str) -> Option<String> {
    let note = read(path, OTHER_NOTES_LIMIT).ok()??;
    Some(notes_text(&note.text, label, OTHER_NOTES_LIMIT))
}

const START: &str = "\n\n<harness-instructions>\n";
const END: &str = "\n</harness-instructions>";
#[derive(Default)]
pub struct Instructions {
    pub section: String,
    pub issues: Vec<String>,
    local: Option<PathBuf>,
}
impl Instructions {
    pub fn current() -> Self {
        Self::discover(
            &crate::tools::workdir::get(),
            crate::util::harness_home().as_deref(),
        )
    }
    fn discover(cwd: &Path, home: Option<&Path>) -> Self {
        let mut result = Self::default();
        if disabled() {
            return result;
        }
        let root = cwd
            .ancestors()
            .find(|d| d.join(".git").exists())
            .unwrap_or(cwd);
        let mut dirs: Vec<_> = cwd
            .ancestors()
            .take_while(|d| d.starts_with(root))
            .collect();
        dirs.reverse();
        let mut body = String::new();
        let mut budget = NOTES_LIMIT;
        for (global, dir) in home
            .into_iter()
            .map(|d| (true, d))
            .chain(dirs.into_iter().map(|d| (false, d)))
        {
            let limit = if global {
                OTHER_NOTES_LIMIT
            } else {
                NOTES_LIMIT
            };
            let Some(note) = select(dir, limit, &mut result.issues) else {
                continue;
            };

            if !global && dir == cwd {
                result.local = Some(note.path.clone());
            }
            let cap = if global { limit } else { budget };
            if cap == 0 {
                result
                    .issues
                    .push(format!("{} · 超出总预算，未加载", note.path.display()));
                continue;
            }
            let label = format!("`{}`", note.path.display());
            let shown = notes_text(&note.text, &label, cap);
            if !global {
                budget = budget.saturating_sub(note.text.len())
            }
            if note.bytes > cap as u64 {
                result
                    .issues
                    .push(format!("{} · 已截断", note.path.display()));
            }
            body.push_str(&format!("\n\n{label}\n{shown}"));
        }
        if !body.is_empty() {
            body.insert_str(0,"Follow these scoped instructions. User requests take precedence. More specific directories override broader ones.")
        }
        result.section = format!(
            "{START}{}{END}",
            body.replace("</harness-instructions>", "&lt;/harness-instructions>")
        );
        result
    }
    pub fn init_issue(&self) -> Option<&'static str> {
        if disabled() {
            return Some("--bare 已禁用项目指令加载。");
        }
        match self
            .local
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
        {
            Some("AGENTS.md") => None,
            Some("AGENTS.override.md") => Some("当前目录优先使用 AGENTS.override.md。"),
            _ => Some("当前目录没有可加载的 AGENTS.md。"),
        }
    }

    pub fn refresh(&self, system: &str) -> Option<String> {
        if !self.section.is_empty() && system.contains(&self.section) {
            return None;
        }
        let (before, after) = if let Some((before, rest)) = system.split_once(START) {
            (before, rest.split_once(END)?.1)
        } else {
            // Upgrade only historical Harness prompts. Preserve arbitrary API system prompts.
            if !system.contains("You are harness, a general-purpose agent")
                || (self.section.is_empty() && !system.contains("<agents-md>"))
            {
                return None;
            }
            let memory = system.find("\n\n# Memory\n").unwrap_or(system.len());
            let prefix = &system[..memory];
            let start = ["\n\n# User notes\n", "\n\n# Project notes\n"]
                .iter()
                .filter_map(|h| prefix.find(h))
                .min()
                .unwrap_or(memory);
            let end = prefix[start..]
                .rfind("</agents-md>")
                .map_or(start, |i| start + i + "</agents-md>".len());
            (&system[..start], &system[end..])
        };
        Some(format!("{before}{}{after}", self.section))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn instructions_precedence_root_and_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let cwd = root.join("src/app");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(root.join(".git"), "gitdir: elsewhere").unwrap();
        fs::write(tmp.path().join("AGENTS.md"), "outside").unwrap();
        fs::write(root.join("CLAUDE.md"), "base").unwrap();
        fs::write(root.join("src/AGENTS.md"), "middle").unwrap();
        fs::write(cwd.join("CLAUDE.md"), "fallback").unwrap();
        fs::write(cwd.join("AGENTS.md"), "ordinary").unwrap();
        fs::write(cwd.join("AGENTS.override.md"), "override").unwrap();
        let before = Instructions::discover(&cwd, None);
        assert!(before.section.contains("base"));
        assert!(
            before.section.find("middle").unwrap() < before.section.find("\noverride").unwrap()
        );
        for omitted in ["outside", "fallback", "ordinary"] {
            assert!(!before.section.contains(omitted))
        }
        let system = format!("prefix{}suffix", before.section);
        assert!(before.refresh(&system).is_none());
        fs::write(cwd.join("AGENTS.override.md"), " ").unwrap();
        fs::write(cwd.join("AGENTS.md"), [255]).unwrap();
        let after = Instructions::discover(&cwd, None);
        assert_eq!(after.issues.len(), 2);
        assert_eq!(
            after.refresh(&system).unwrap(),
            format!("prefix{}suffix", after.section)
        );
        assert!(after.section.contains("fallback"));
        fs::remove_file(root.join(".git")).unwrap();
        assert!(
            !Instructions::discover(&cwd, None)
                .section
                .contains("middle")
        );
    }

    #[test]
    fn instructions_budget_and_legacy_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "字".repeat(20_000)).unwrap();
        let notes = Instructions::discover(dir.path(), None);
        assert!(notes.issues.join("").contains("已截断"));
        assert!(notes.section.contains("read it"));
        let legacy = "You are harness, a general-purpose agent\n\n# User notes\n\n<agents-md>old</agents-md>\n\n# Project notes\n\n<agents-md>stale</agents-md>\n\n# Memory\nkeep";
        let new = notes.refresh(legacy).unwrap();
        assert!(!new.contains(">stale<") && !new.contains(">old<"));
        assert!(new.ends_with("# Memory\nkeep"));
        assert!(notes.refresh(&new).is_none());
        assert!(notes.refresh("custom prompt").is_none());
    }

    #[test]
    fn instructions_lazy_files_refresh_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("app");
        fs::create_dir(&sub).unwrap();
        let file = sub.join("a");
        fs::write(&file, "").unwrap();
        let note = sub.join("CLAUDE.md");
        fs::write(&note, "one").unwrap();
        let tracker = crate::tools::FileTracker::default();
        assert_eq!(tracker.new_notes(dir.path(), &file), vec![note.clone()]);
        assert!(tracker.new_notes(dir.path(), &file).is_empty());
        fs::write(&note, "two").unwrap();
        assert_eq!(tracker.new_notes(dir.path(), &file), vec![note]);
        assert!(super::super::is_init("/init"));
        assert!(!super::super::is_init("/initial"));
        assert!(super::super::init("--preview").is_err());
        assert!(configure(Some(vec!["../escape.md".into()])).is_err());
    }
}
