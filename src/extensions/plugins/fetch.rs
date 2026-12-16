//! The marketplaces and plugins fetched into `~/.harness/plugins`: git
//! repositories and npm packages. Each is kept by version, as
//! `<dir>/<version>/` (a commit, or the package's version) with
//! `<dir>/current` naming the one in use, so updating never changes files a
//! running hook or MCP server reads: the new version goes beside the old
//! one and applies from the next start. An old version is deleted once no
//! harness process that used it is running.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use super::archive;
use std::io::{Read, Seek};

use serde_json::{Value, json};

/// A marketplace or a plugin fetched from elsewhere.
#[derive(Debug, Clone, PartialEq)]
pub struct Checkout {
    /// `marketplace <name>` or `plugin <id>`, for messages.
    pub label: String,
    /// Where its versions are kept.
    pub dir: PathBuf,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Archive { url: String, checksum: Option<String> },
    Catalog { url: String },
    Command { command: String, timeout: u64, link: bool },
    Git {
        sparse: Vec<String>,
        url: String,
        /// A branch or tag; the default branch without one.
        git_ref: Option<String>,
        /// A commit to stay on.
        sha: Option<String>,
    },
    Npm {
        package: String,
        /// A version or range; the latest without one.
        version: Option<String>,
        registry: Option<String>,
    },
}

/// What `<dir>/current` holds.
struct Current {
    version: String,
    /// The source it was fetched from, to notice one that changed in the
    /// settings or the marketplace.
    source: String,
}

/// Where the processes using each version leave a mark,
/// `<version>.<pid>`.
const IN_USE: &str = ".in-use";
const TMP_PREFIX: &str = ".tmp-";

impl Checkout {
    fn spec(&self) -> String {
        let field = |v: &Option<String>| v.clone().unwrap_or_default();
        match &self.source {
            Source::Git { url, git_ref, sha, sparse } => {
                let extra = if sparse.is_empty() { String::new() } else { format!("\n{sparse:?}") };
                format!("git\n{url}\n{}\n{}{extra}", field(git_ref), field(sha))
            }
            Source::Archive { url, checksum } => format!("archive\n{url}\n{}", field(checksum)),
            Source::Catalog { url } => format!("catalog\n{url}"),
            Source::Command { command, timeout, link } => format!("command\n{command}\n{timeout}\n{link}"),
            Source::Npm { package, version, registry } => format!("npm\n{package}\n{}\n{}", field(version), field(registry)),
        }
    }

    /// Where it comes from, for messages.
    fn origin(&self) -> String {
        match &self.source {
            Source::Git { url, .. } | Source::Archive { url, .. } | Source::Catalog { url } =>
                url.split('?').next().unwrap_or_default().to_string(),
            Source::Command { .. } => "the approved command".to_string(),
            Source::Npm { package, .. } => format!("npm package {package}"),
        }
    }

    /// The directory of the version in use, fetched if it is not there yet
    /// (or its source changed). This process counts as using it from now on.
    pub fn ensure(&self) -> Result<PathBuf, String> {
        self.obtain(true)
    }

    pub(super) fn obtain(&self, fetch: bool) -> Result<PathBuf, String> {
        let _guard = lock(&self.dir, fetch)?;
        if fetch { self.drop_old_layout(); }
        let version = match self.current() {
            Some(current) if current.source == self.spec() && self.dir.join(&current.version).is_dir() => current.version,
            _ if !fetch => return Err("not cached; run `harness plugin update` to fetch it".into()),
            _ => {
                self.check_approved()?;
                eprintln!("\x1b[2mfetching {} from {}…\x1b[0m", self.label, self.origin());
                let version = self.fetch().map_err(|e| format!("fetching {}: {e}", self.origin()))?;
                self.set_current(&version)?;
                version
            }
        };
        self.mark_in_use(&version)?;
        self.prune();
        Ok(self.dir.join(version))
    }

    /// Fetches its latest version (one pinned to a commit stays) and makes
    /// it current, from the next start on. Says what changed.
    pub fn update(&self) -> Result<String, String> {
        let _guard = lock(&self.dir, true)?;
        self.check_approved()?;
        if let Source::Git { sha: Some(sha), .. } = &self.source {
            return Ok(format!("{}: pinned to {}", self.label, short(sha)));
        }
        self.drop_old_layout();
        let before = self.current().filter(|c| c.source == self.spec()).map(|c| c.version);
        let after = self.fetch()?;
        let report = match &before {
            Some(before) if *before == after => format!("{}: up to date ({})", self.label, short(&after)),
            Some(before) => format!("{}: {} → {}", self.label, short(before), short(&after)),
            None => format!("{}: fetched {}", self.label, short(&after)),
        };
        self.set_current(&after)?;
        self.prune();
        Ok(report)
    }

    fn check_approved(&self) -> Result<(), String> {
        if let Source::Command { command, .. } = &self.source
            && std::fs::read_to_string(self.dir.join(".approval")).ok() != Some(archive::digest(command.as_bytes()))
        {
            return Err("command source needs approval; install it interactively with `harness plugin install`".into());
        }
        Ok(())
    }

    pub(super) fn approve(&self) -> Result<(), String> {
        if let Source::Command { command, .. } = &self.source {
            let _guard = lock(&self.dir, true)?;
            std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
            crate::settings::write_private(&self.dir.join(".approval"), &archive::digest(command.as_bytes()))
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn current(&self) -> Option<Current> {
        let text = std::fs::read_to_string(self.dir.join("current")).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let version = value["version"].as_str()?;
        if !valid_version(version) { return None; }
        Some(Current { version: version.to_string(), source: value["source"].as_str()?.to_string() })
    }

    /// Makes `version` the one in use, replacing the file at once.
    fn set_current(&self, version: &str) -> Result<(), String> {
        let text = json!({"version": version, "source": self.spec()}).to_string();
        let tmp = self.dir.join(format!("{TMP_PREFIX}{}-current", std::process::id()));
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, self.dir.join("current")))
            .map_err(|e| format!("writing {}: {e}", self.dir.join("current").display()))
    }

    /// Fetches the source into a new version directory, unless that version
    /// is there already; returns its name.
    fn fetch(&self) -> Result<String, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("creating {}: {e}", self.dir.display()))?;
        let tmp = self.dir.join(format!("{TMP_PREFIX}{}-{}", std::process::id(), unique()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fetched = match &self.source {
            Source::Git { url, git_ref, sha, sparse } => clone(&tmp, url, git_ref.as_deref(), sha.as_deref(), sparse),
            Source::Archive { url, checksum } => archive::hosted(&tmp, url, checksum.as_deref(), false).map_err(|e| e.to_string()),
            Source::Catalog { url } => archive::hosted(&tmp, url, None, true).map_err(|e| e.to_string()),
            Source::Command { command, timeout, link } => command_source(&tmp, command, *timeout, *link),
            Source::Npm { package, version, registry } => pack(&tmp, package, version.as_deref(), registry.as_deref()),
        };
        let result = fetched.and_then(|(root, version)| {
            if !valid_version(&version) { return Err("invalid version identifier".into()); }
            let target = self.dir.join(&version);
            if target.is_dir() {
                return Ok(version);
            }
            std::fs::rename(&root, &target).map_err(|e| format!("moving it into {}: {e}", target.display()))?;
            Ok(version)
        });
        let _ = std::fs::remove_dir_all(&tmp);
        result
    }

    /// Earlier versions kept one clone in `dir` itself.
    fn drop_old_layout(&self) {
        if self.dir.join(".git").exists() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn mark_in_use(&self, version: &str) -> Result<(), String> {
        let marks = self.dir.join(IN_USE);
        std::fs::create_dir_all(&marks).and_then(|()| {
            std::fs::write(marks.join(format!("{version}.{}", std::process::id())), "")
        }).map_err(|e| format!("marking {version} in use: {e}"))
    }

    /// Deletes the versions no longer current that no running process
    /// uses, and what fetches that never finished left behind.
    fn prune(&self) {
        let Some(current) = self.current() else { return };
        prune(&self.dir, &current.version);
    }
}

fn lock(dir: &Path, wait: bool) -> Result<std::fs::File, String> {
    let parent = dir.parent().ok_or("invalid cache directory")?;
    let path = parent.join(".locks").join(dir.file_name().ok_or("invalid cache name")?);
    crate::util::lock_file(&path, wait).map_err(|e| format!("locking {}: {e}", dir.display()))
}

pub(super) fn retire(dir: &Path) -> anyhow::Result<()> {
    let _guard = lock(dir, true).map_err(anyhow::Error::msg)?;
    if dir.is_dir() {
        for file in ["current", ".approval"] {
            if let Err(e) = std::fs::remove_file(dir.join(file)) && e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.into());
            }
        }
        prune(dir, "");
        let _ = std::fs::remove_dir(dir.join(IN_USE));
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// Move a staged checkout without removing versions another session uses.
pub(super) fn publish(staged: &Path, dir: &Path) -> anyhow::Result<()> {
    let _guard = lock(dir, true).map_err(anyhow::Error::msg)?;
    let current = std::fs::read(staged.join("current"))?;
    let meta: Value = serde_json::from_slice(&current)?;
    let version = meta["version"].as_str().filter(|s| valid_version(s)).ok_or_else(|| anyhow::anyhow!("invalid checkout"))?;
    std::fs::create_dir_all(dir)?;
    if !dir.join(version).is_dir() {
        std::fs::rename(staged.join(version), dir.join(version))?;
    }
    crate::util::atomic_write(&dir.join("current"), &current, None)?;
    prune(dir, version);
    Ok(())
}

fn valid_version(version: &str) -> bool {
    !version.is_empty() && !version.starts_with('.') && version != "current"
        && version.chars().all(|c| c.is_ascii_alphanumeric() || "-_+.".contains(c))
}

fn prune(dir: &Path, current: &str) {
    let marks = dir.join(IN_USE);
    let mut users: Vec<(String, u32)> = Vec::new();
    if !marks.try_exists().is_ok_and(|v| v) && !current.is_empty() {
        return;
    }
    let entries = match std::fs::read_dir(&marks) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return,
    };
    for entry in entries.into_iter().flatten() {
        let Ok(entry) = entry else { return };
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((version, pid)) = name.rsplit_once('.').and_then(|(v, p)| Some((v.to_string(), p.parse().ok()?)))
        else {
            continue;
        };
        if alive(pid) {
            users.push((version, pid));
        } else {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if let Some(rest) = name.strip_prefix(TMP_PREFIX) {
            let pid = rest.split('-').next().and_then(|p| p.parse().ok());
            if pid.is_some_and(|pid| !alive(pid)) {
                let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            }
            continue;
        }
        if name.starts_with('.') || name == "current" || name == current || !path.is_dir() {
            continue;
        }
        if !users.iter().any(|(version, _)| *version == name) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// The first characters of a commit; a version as it is.
fn short(version: &str) -> &str {
    if version.len() == 12 && version.chars().all(|c| c.is_ascii_hexdigit()) { &version[..7] } else { version }
}

/// A number no other call in this process got.
fn unique() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Whether process `pid` is running.
fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

/// Clones `url` into `dir`; returns the files' directory and the commit.
fn clone(dir: &Path, url: &str, git_ref: Option<&str>, sha: Option<&str>, sparse: &[String]) -> Result<(PathBuf, String), String> {
    // The source is what a marketplace's catalog says: none of it may reach
    // git as an option (`--upload-pack=…` runs a command).
    if [Some(url), git_ref].into_iter().flatten().any(|value| value.starts_with('-')) {
        return Err("its source's `url` or `ref` starts with `-`".into());
    }
    if sha.is_some_and(|sha| sha.len() < 7 || !sha.chars().all(|c| c.is_ascii_hexdigit())) {
        return Err("its source's `sha` is not a commit hash".into());
    }
    let remote = ["https://", "http://", "ssh://", "git@", "git://"].iter().any(|s| url.starts_with(s));
    #[cfg(test)]
    let remote = remote || url.strip_prefix("file://").is_some_and(|p| tests::fixture(Path::new(p)));
    if !remote || url.chars().any(char::is_control) {
        return Err("git URL must specify a remote repository; use a directory for local files".into());
    }
    for path in sparse {
        super::inside(dir, path)?;
    }
    let dir_arg = dir.to_string_lossy();
    let mut args = vec!["clone", "--quiet", "--depth", "1"];
    if !sparse.is_empty() { args.extend(["--filter=blob:none", "--sparse"]); }
    if let Some(git_ref) = git_ref {
        args.extend(["--branch", git_ref]);
    }
    args.extend(["--", url, &dir_arg]);
    git(None, &args)?;
    if let Some(sha) = sha {
        git(Some(dir), &["fetch", "--quiet", "--depth", "1", "origin", sha])?;
        git(Some(dir), &["checkout", "--quiet", "--detach", sha])?;
    }
    if !sparse.is_empty() {
        let mut args = vec!["sparse-checkout", "set", "--"];
        args.extend(sparse.iter().map(String::as_str));
        git(Some(dir), &args)?;
    } else if dir.join(".gitmodules").is_file() {
        git(Some(dir), &["submodule", "update", "--init", "--recursive", "--depth", "1"])?;
    }
    let head = git(Some(dir), &["rev-parse", "HEAD"])?;
    // Nothing reads the history; the version's name keeps the commit.
    std::fs::remove_dir_all(dir.join(".git")).map_err(|e| e.to_string())?;
    Ok((dir.to_path_buf(), head.chars().take(12).collect()))
}

/// Fetches npm package `package` with `npm pack` and unpacks it in `dir`;
/// returns the package's directory and its version. Its scripts never run.
fn pack(dir: &Path, package: &str, version: Option<&str>, registry: Option<&str>) -> Result<(PathBuf, String), String> {
    let name = regex::Regex::new(r"^(?:@[a-zA-Z0-9][a-zA-Z0-9_.-]*/)?[a-zA-Z0-9][a-zA-Z0-9_.-]*$").unwrap();
    if !name.is_match(package) || package.len() > 214 {
        return Err(format!("invalid package name `{package}`"));
    }
    if let Some(url) = registry {
        archive::public_url(url).map_err(|e| format!("invalid registry: {e}"))?;
    }
    if version.is_some_and(|s| s.is_empty() || s.starts_with(['-', '.'])
        || !s.chars().all(|c| c.is_ascii_alphanumeric() || ".+~^*<>=| _-".contains(c))) {
        return Err("expected an npm version, tag or range".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let spec = match version {
        Some(version) => format!("{package}@{version}"),
        None => package.to_string(),
    };
    let mut cmd = std::process::Command::new("npm");
    cmd.args(["pack", "--json", "--ignore-scripts", "--pack-destination"]).arg(dir).arg(&spec);
    if let Some(registry) = registry {
        cmd.args(["--registry", registry]);
    }
    let output = run(cmd.current_dir(dir), "npm pack")?;
    let packed: Value = serde_json::from_str(&output).map_err(|e| format!("npm pack printed no JSON: {e}"))?;
    let (Some(file), Some(version)) = (packed[0]["filename"].as_str(), packed[0]["version"].as_str()) else {
        return Err("npm pack named no package".into());
    };
    if !valid_version(version) || !valid_version(file) || !file.ends_with(".tgz") {
        return Err("invalid npm version or tarball filename".into());
    }
    let unpacked = dir.join("unpacked");
    archive::unpack_npm(&dir.join(file), &unpacked).map_err(|e| format!("unpacking npm package: {e}"))?;
    Ok((unpacked, version.to_string()))
}

/// Runs `cmd` without input; returns what it printed, or the last line of
/// its errors.
fn run(cmd: &mut std::process::Command, name: &str) -> Result<String, String> {
    limited(cmd, name, Duration::from_secs(60))
}

fn limited(cmd: &mut std::process::Command, name: &str, timeout: Duration) -> Result<String, String> {
    let result = (|| -> std::io::Result<_> {
        let mut out = tempfile::tempfile()?;
        let mut err = tempfile::tempfile()?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.stdin(Stdio::null()).stdout(out.try_clone()?).stderr(err.try_clone()?).spawn()?;
        let mut group = crate::tools::KillGroup(Some(child.id()));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? { break status; }
            if start.elapsed() >= timeout {
                drop(group);
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        group.0 = None;
        let stream = if status.success() { &mut out } else { &mut err };
        stream.rewind()?;
        let mut data = Vec::new();
        stream.take(1 << 20).read_to_end(&mut data)?;
        Ok((status, String::from_utf8_lossy(&data).trim().to_string()))
    })();
    let (status, text) = result.map_err(|e| format!("cannot run {name}: {e}"))?;
    if !status.success() {
        let detail = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("failed");
        return Err(format!("{name}: {detail}"));
    }
    Ok(text)
}

fn command_source(dir: &Path, command: &str, timeout: u64, link: bool) -> Result<(PathBuf, String), String> {
    let home = std::env::home_dir().ok_or("a command source needs a home directory")?;
    let mut shell = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    shell.current_dir(home).arg(if cfg!(windows) { "/C" } else { "-c" }).arg(command);
    let output = limited(&mut shell, "plugin command", Duration::from_secs(timeout))?;
    let root = Path::new(&output);
    if output.lines().count() != 1 || !root.is_absolute() || !root.is_dir() {
        return Err("command must print one absolute directory path".into());
    }
    let prepare = || -> anyhow::Result<_> {
        let root = root.canonicalize()?;
        anyhow::ensure!(root.parent().is_some() && !std::path::absolute(dir)?.starts_with(&root),
            "plugin command returned a filesystem root or ancestor of the cache");
        if link {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&root, dir)?;
            #[cfg(windows)]
            std::os::windows::fs::symlink_dir(&root, dir)?;
            return Ok(archive::digest(output.as_bytes()));
        }
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        let mut pending = vec![PathBuf::new()];
        let mut size = 0;
        while let Some(relative) = pending.pop() {
            std::fs::create_dir_all(dir.join(&relative))?;
            let mut entries = std::fs::read_dir(root.join(&relative))?.collect::<Result<Vec<_>, _>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if entry.file_name() == ".git" { continue; }
                let path = relative.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    pending.push(path);
                } else {
                    anyhow::ensure!(entry.file_type()?.is_file(), "command source contains a link or special file");
                    size += entry.metadata()?.len();
                    anyhow::ensure!(size <= 512 << 20, "command source exceeds 512 MiB");
                    let target = dir.join(&path);
                    std::fs::copy(entry.path(), &target)?;
                    hasher.update(path.as_os_str().as_encoded_bytes());
                    hasher.update([0]);
                    hasher.update(Sha256::digest(std::fs::read(target)?));
                }
            }
        }
        Ok(format!("{:x}", hasher.finalize()))
    };
    prepare().map(|hash| (dir.to_owned(), hash)).map_err(|e| e.to_string())
}

/// Runs git, in `dir` if given, without asking for credentials; returns
/// its output.
fn git(dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    let protocols = if cfg!(test) { "file:http:https:ssh:git" } else { "http:https:ssh:git" };
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") { cmd.env_remove(k); }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_ALLOW_PROTOCOL", protocols).args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"]);
    if let Some(dir) = dir {
        cmd.arg("-C").arg(dir);
    }
    run(cmd.args(args).env("GIT_TERMINAL_PROMPT", "0"), &format!("git {}", args[0]))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    static FIXTURES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn fixture(path: &Path) -> bool {
        FIXTURES.lock().unwrap().contains(&path.to_owned())
    }

    /// A git repository in `dir` holding `files`, committed.
    pub(in crate::extensions::plugins) fn repo(dir: &Path, files: &[(&str, &str)]) {
        FIXTURES.lock().unwrap().push(dir.to_owned());
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let run = |args: &[&str]| git(Some(dir), args).unwrap();
        if !dir.join(".git").exists() {
            run(&["init", "--quiet", "--initial-branch", "main"]);
        }
        run(&["add", "-A"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "-m", "c"]);
    }

    fn git_checkout(dir: PathBuf, origin: &Path) -> Checkout {
        let url = format!("file://{}", origin.display());
        Checkout { label: "plugin p@m".into(), dir, source: Source::Git { sparse: vec![], url, git_ref: None, sha: None } }
    }

    /// A process id no process has.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn keeps_versions_and_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        repo(&origin, &[("a.txt", "one")]);
        let checkout = git_checkout(tmp.path().join("cache/m/p"), &origin);
        let first = checkout.ensure().unwrap();
        assert_eq!(std::fs::read_to_string(first.join("a.txt")).unwrap(), "one");
        assert_eq!(first.parent(), Some(checkout.dir.as_path()));
        assert!(!first.join(".git").exists());

        repo(&origin, &[("a.txt", "two")]);
        assert_eq!(checkout.ensure().unwrap(), first, "only fetched once");
        let report = checkout.update().unwrap();
        assert!(report.contains(" → "), "{report}");
        let second = checkout.ensure().unwrap();
        assert_ne!(second, first);
        assert_eq!(std::fs::read_to_string(second.join("a.txt")).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(first.join("a.txt")).unwrap(), "one", "a version in use stays");
        assert!(checkout.update().unwrap().contains("up to date"));

        // Once nobody running uses it, the old version goes.
        let marks = checkout.dir.join(IN_USE);
        std::fs::remove_file(marks.join(format!("{}.{}", first.file_name().unwrap().to_string_lossy(), std::process::id())))
            .unwrap();
        std::fs::write(marks.join(format!("{}.{}", first.file_name().unwrap().to_string_lossy(), dead_pid())), "").unwrap();
        std::fs::create_dir(checkout.dir.join(format!("{TMP_PREFIX}{}-0", dead_pid()))).unwrap();
        checkout.ensure().unwrap();
        assert!(!first.exists());
        let mut left: Vec<String> =
            std::fs::read_dir(&checkout.dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        let mut expected = [IN_USE.to_string(), "current".into(), second.file_name().unwrap().to_string_lossy().into_owned()];
        left.sort();
        expected.sort();
        assert_eq!(left, expected);

        // A source that changed is fetched again; one that fails leaves the
        // version in use.
        let moved = Checkout { source: Source::Git { sparse: vec![], url: format!("file://{}", origin.display()), git_ref: Some("nope".into()), sha: None }, ..checkout.clone() };
        assert!(moved.ensure().is_err());
        assert_eq!(checkout.ensure().unwrap(), second);
        assert!(std::fs::read_dir(&checkout.dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(TMP_PREFIX)));
    }

    #[test]
    fn concurrent_fetches_publish_once_and_retire_keeps_active_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        repo(&origin, &[("a.txt", "one")]);
        let checkout = git_checkout(tmp.path().join("cache/m/p"), &origin);
        assert!(checkout.obtain(false).unwrap_err().contains("not cached"));
        let roots = std::thread::scope(|scope| {
            let runs: Vec<_> = (0..4).map(|_| scope.spawn(|| checkout.ensure().unwrap())).collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect::<Vec<_>>()
        });
        assert!(roots.iter().all(|r| r == &roots[0]));
        retire(&checkout.dir).unwrap();
        assert!(roots[0].join("a.txt").is_file());
        assert!(checkout.obtain(false).is_err());
    }

    #[test]
    fn rejects_non_registry_packages_and_limits_processes() {
        let tmp = tempfile::tempdir().unwrap();
        for input in ["../local", "file:x", "https://host/path", "owner/repo", "@a/b/c", "-x"] {
            assert!(pack(tmp.path(), input, None, None).unwrap_err().contains("invalid package"));
        }
        assert!(pack(tmp.path(), "@org/pkg", None, Some("http://example.com")).is_err());
        assert!(pack(tmp.path(), "pkg", Some("git+https://example.com"), None).is_err());
        assert!(clone(tmp.path(), "file:///tmp", None, None, &[]).is_err());
        let cmd = &mut std::process::Command::new("sleep");
        assert!(limited(cmd.arg("10"), "sleep", Duration::from_millis(50)).unwrap_err().contains("timed out"));
    }

    #[test]
    fn replaces_the_old_single_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        repo(&origin, &[("a.txt", "one")]);
        let dir = tmp.path().join("cache/m/p");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let path = git_checkout(dir.clone(), &origin).ensure().unwrap();
        assert!(path.join("a.txt").is_file() && !dir.join(".git").exists());
    }

    #[test]
    fn a_source_never_reaches_git_as_an_option() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        repo(&origin, &[("a.txt", "one")]);
        let marker = tmp.path().join("ran");
        let option = format!("--upload-pack=touch {}", marker.display());
        let url = format!("file://{}", origin.display());
        let with = |url: &str, git_ref: Option<&str>, sha: Option<&str>| {
            let source = Source::Git { sparse: vec![], url: url.into(), git_ref: git_ref.map(String::from), sha: sha.map(String::from) };
            Checkout { label: "plugin p@m".into(), dir: tmp.path().join("cache/m/p"), source }.ensure()
        };
        assert!(with(&option, None, None).unwrap_err().contains("starts with `-`"));
        assert!(with(&url, Some("-x"), None).unwrap_err().contains("starts with `-`"));
        assert!(with(&url, None, Some(&option)).unwrap_err().contains("not a commit hash"));
        assert!(!marker.exists());
        let head = git(Some(&origin), &["rev-parse", "HEAD"]).unwrap();
        assert!(with(&url, None, Some(&head)).unwrap().join("a.txt").is_file(), "a commit is still fetched");
    }

    #[test]
    fn fetches_npm_packages() {
        if std::process::Command::new("npm").arg("--version").output().is_err() {
            eprintln!("npm not found; skipped");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("pkg");
        std::fs::create_dir_all(package.join(".claude-plugin")).unwrap();
        std::fs::write(package.join("package.json"), r#"{"name": "kit", "version": "1.2.0", "scripts": {"prepack": "exit 1"}}"#)
            .unwrap();
        std::fs::write(package.join(".claude-plugin/plugin.json"), r#"{"name": "kit"}"#).unwrap();
        assert!(pack(tmp.path(), package.to_str().unwrap(), None, None).is_err());
        let json = run(std::process::Command::new("npm").current_dir(&package).args(["pack", "--json", "--ignore-scripts"]), "npm").unwrap();
        let packed: Value = serde_json::from_str(&json).unwrap();
        let tarball = package.join(packed[0]["filename"].as_str().unwrap());
        let path = tmp.path().join("out");
        archive::unpack_npm(&tarball, &path).unwrap();
        assert!(path.join(".claude-plugin/plugin.json").is_file());
    }
}
