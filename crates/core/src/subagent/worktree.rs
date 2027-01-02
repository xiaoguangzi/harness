//! Git worktrees for subagents started with `isolation: "worktree"`: each
//! works on a checkout of its own, on a branch of its own, so subagents
//! changing files at once cannot get in each other's way, nor in the main
//! agent's. The worktrees live under `~/.harness/worktrees` by default (the
//! `worktree.root` setting moves them), or under the temp directory when
//! there is no home directory, and start from the configured base commit.
//! One that holds nothing is removed when it is let go of: after a run that
//! left nothing in it, or with its subagent (`/clear`, the conversation's
//! end, a subagent forgotten to make room), or when the subagent could not
//! start. One a process left behind when it was killed is removed by the
//! next one that makes a worktree, if it holds nothing.
//!
//! Ownership files live apart from the worktrees (`~/.harness/worktree-owners`):
//! sandboxed commands may write worktrees, and what those files say is run
//! unsandboxed.

mod allocator;
use allocator::Creation;
pub use allocator::{AutoIsolation, WorktreeAllocator};
use std::collections::HashSet;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::security::shell;
use crate::tools::workdir;
use crate::util::expand_env;

/// The `worktree` section of the settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Automatic isolation for workspace writers. Default `off`; `conflict`
    /// isolates when another requester contends for the same files or
    /// workspace, `always` isolates every writer. Explicit `worktree: true`
    /// and `--worktree` requests are unaffected.
    #[serde(default)]
    pub auto_isolation: AutoIsolation,
    /// Most automatically created worktrees that may exist at once (default 8).
    pub auto_limit: Option<usize>,
    pub timeout_ms: Option<u64>,
    /// Where worktrees are made. Default: `~/.harness/worktrees`; a relative
    /// path is relative to the directory the harness started in.
    pub root: Option<String>,
    /// `head` (default) branches from the commit checked out now; `default`
    /// from `origin/HEAD` (falling back to `HEAD`).
    #[serde(default)]
    pub base_ref: BaseRef,
    /// Gitignored files to copy from the main checkout into each worktree
    /// (the same patterns are read from `<repo>/.worktreeinclude`).
    #[serde(default)]
    pub copy: Vec<String>,
    /// Directories, relative to the repository root, symlinked from the
    /// main checkout into each worktree (such as `node_modules`).
    #[serde(default)]
    pub symlink_directories: Vec<String>,
    /// Commands run with `sh -c` in the new worktree after creation, from
    /// the worktree's root directory. A failure fails the creation.
    #[serde(default)]
    pub setup: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseRef {
    #[default]
    Head,
    Default,
}

struct Settings {
    config: Config,
    root: PathBuf,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// Takes the settings' `worktree` section. Called once at startup.
pub fn configure(config: Config) {
    let root = configured_root(&config);
    let _ = SETTINGS.set(Settings { config, root });
}

/// Takes `--worktree` (generate a name) or `--worktree=NAME` out of the
/// command line.
pub fn parse_flag(args: Vec<String>) -> Result<(Option<Option<String>>, Vec<String>)> {
    let mut worktree = None;
    let mut rest = Vec::new();
    for arg in args {
        if arg == "--worktree" {
            if worktree.is_some() {
                bail!("--worktree may be given only once");
            }
            worktree = Some(None);
        } else if let Some(name) = arg.strip_prefix("--worktree=") {
            let name = name.trim();
            if name.is_empty() {
                bail!("--worktree= needs a name after `=`");
            }
            if worktree.is_some() {
                bail!("--worktree may be given only once");
            }
            worktree = Some(Some(name.to_string()));
        } else {
            rest.push(arg);
        }
    }
    Ok((worktree, rest))
}

fn settings() -> &'static Settings {
    SETTINGS.get_or_init(|| Settings {
        config: Config::default(),
        root: configured_root(&Config::default()),
    })
}

fn configured_root(config: &Config) -> PathBuf {
    match config
        .root
        .as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
    {
        Some(root) => resolve_root(root),
        None => home_root(),
    }
}

fn home_root() -> PathBuf {
    crate::util::harness_home()
        .map(|home| home.join("worktrees"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("harness-{}-worktrees", unsafe { libc::getuid() }))
        })
}

fn resolve_root(root: &str) -> PathBuf {
    let expanded = expand_env(root);
    if let Some(rest) = expanded.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if expanded == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    let path = PathBuf::from(&expanded);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// Where the worktrees are made.
fn root() -> PathBuf {
    settings().root.clone()
}

/// The settings' worktrees root and ownership directory, for the sandbox:
/// the main agent may write worktrees, and no sandboxed command may write
/// the ownership files.
pub fn sandbox_paths() -> (PathBuf, Option<PathBuf>) {
    (root(), owners())
}

/// Where `~/.harness/worktree-owners/<key>` says which process made the
/// worktree, of which repository, on which branch and from which commit.
fn owners() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_OWNERS.lock().unwrap().clone() {
        return Some(dir);
    }
    crate::util::harness_home().map(|home| home.join("worktree-owners"))
}

#[cfg(test)]
static TEST_OWNERS: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
fn test_owners(dir: Option<PathBuf>) {
    *TEST_OWNERS.lock().unwrap() = dir;
}

/// Where earlier versions made worktrees and kept their ownership files.
fn old_root() -> PathBuf {
    std::env::temp_dir().join(format!("harness-{}/worktrees", unsafe { libc::getuid() }))
}

/// Moves ownership files from the old `~/.harness/worktrees` (now the
/// default worktree root) to the new owners directory, so worktrees a
/// user already has are still found and cleaned. Their directories stay
/// where they were.
fn migrate_old_owners() {
    let Some(home) = crate::util::harness_home() else {
        return;
    };
    let old_owners = home.join("worktrees");
    let Some(owners) = owners() else { return };
    let Ok(entries) = std::fs::read_dir(&old_owners) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let [pid, repo, branch, base] = lines[..] else {
            continue;
        };
        if !valid_owner(repo, branch, base) {
            continue;
        }
        let dir = old_root().join(entry.file_name());
        let file = owners.join(owner_key(&dir));
        if std::fs::create_dir_all(&owners).is_ok()
            && std::fs::write(
                &file,
                format!("{pid}\n{repo}\n{branch}\n{base}\n{}\n", dir.display()),
            )
            .is_ok()
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn owner_key(dir: &Path) -> String {
    // A stable hash of the directory, since a configurable root may hold
    // two repositories with the same directory name.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in dir.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn owner_file(dir: &Path) -> Option<PathBuf> {
    owners().map(|owners| owners.join(owner_key(dir)))
}

/// Directories that have a live persisted lease in this process and must not
/// be swept as abandoned even when their ownership file is not yet rewritten.
fn protected() -> &'static Mutex<HashSet<PathBuf>> {
    static PROTECTED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    PROTECTED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn dir_key(dir: &Path) -> PathBuf {
    real(dir)
}

/// Keeps a worktree with an active or recovered lease out of the next sweep.
pub fn protect(dir: &Path) {
    protected().lock().unwrap().insert(dir_key(dir));
}

pub fn unprotect(dir: &Path) {
    protected().lock().unwrap().remove(&dir_key(dir));
}

fn is_protected(dir: &Path) -> bool {
    protected().lock().unwrap().contains(&dir_key(dir))
}

/// The PID recorded in an ownership file (first line), if it is valid.
fn owner_pid(text: &str) -> Option<i32> {
    text.lines().next()?.trim().parse().ok()
}

fn read_owner(dir: &Path) -> Option<String> {
    std::fs::read_to_string(owner_file(dir)?).ok()
}

/// Whether the process `pid` is running (or belongs to another user).
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Whether an ownership file names a worktree the harness made: its own
/// branch, from a commit, in a repository given by absolute path.
/// Sixth ownership line of automatically isolated worktrees. Older files
/// have only five lines; they count as explicit.
const AUTOMATIC: &str = "automatic";

/// Whether `reason` names an automatically isolated worktree. Anything but
/// the explicit CLI/task request is automatic.
fn automatic_reason(reason: &str) -> bool {
    reason != "explicit"
}

/// Whether an ownership file describes an automatically isolated worktree.
/// Compatibility: older five-line files are explicit.
pub(super) fn owner_is_automatic(text: &str) -> bool {
    text.lines().nth(5) == Some(AUTOMATIC)
}

fn valid_owner(repo: &str, branch: &str, base: &str) -> bool {
    branch.strip_prefix("harness/").is_some_and(valid_name)
        && base.len() >= 40
        && base.chars().all(|c| c.is_ascii_hexdigit())
        && Path::new(repo).is_absolute()
}

/// Removes what processes that are gone left: a worktree with nothing in
/// it, with its branch; a worktree's registration and branch when the
/// directory itself went (a temp cleaner). One with changes stays.
pub fn sweep_abandoned() {
    if let Some(owners) = owners() {
        sweep(&owners);
    }
}

fn sweep(owners: &Path) {
    let Ok(entries) = std::fs::read_dir(owners) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let [pid, repo, branch, base, dir, ..] = lines[..] else {
            continue;
        };
        // Only what the harness makes: its own branches, from a commit.
        if !valid_owner(repo, branch, base)
            || !Path::new(dir).is_absolute()
            || entry.file_name() != std::ffi::OsStr::new(&owner_key(Path::new(dir)))
            || pid.parse().is_ok_and(alive)
            || is_protected(Path::new(dir))
        {
            continue;
        }
        let repo = Path::new(repo);
        let dir = Path::new(dir);
        if dir.exists() {
            // Constructed and dropped: its Drop removes it if it holds
            // nothing, and leaves it otherwise.
            let Ok(common) = common_dir(repo) else {
                continue;
            };
            let tree = Worktree {
                repo: repo.to_path_buf(),
                dir: dir.to_path_buf(),
                workdir: dir.to_path_buf(),
                branch: branch.to_string(),
                base: base.to_string(),
                common,
                root: dir.parent().map(Path::to_path_buf).unwrap_or_default(),
                reason: if owner_is_automatic(&text) {
                    "recovered"
                } else {
                    "explicit"
                }
                .into(),
                owned: true,
                report: Default::default(),
            };
            drop(tree);
            continue;
        }
        // The directory is gone: prune its registration, and drop the
        // branch if it never moved (uncommitted work is gone with it).
        let Ok(_removing) = allocator::removing(dir) else {
            continue;
        };
        let _ = git_safe(repo, &["worktree", "prune"]);
        let unmoved = git_safe(repo, &["rev-list", "--count", &format!("{base}..{branch}")])
            .is_ok_and(|n| n == "0");
        if unmoved {
            let _ = git_safe(repo, &["branch", "-D", branch]);
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// Runs git in `dir` without an fsmonitor program: a worktree's commands
/// are the subagent's, while this git runs outside the sandbox.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    run_git(dir, args, true)
}

/// The same, with hooks disabled: for sweeps of ownership files a
/// sandboxed command may have forged.
fn git_safe(dir: &Path, args: &[&str]) -> Result<String> {
    run_git(dir, args, false)
}

fn run_git(dir: &Path, args: &[&str], hooks: bool) -> Result<String> {
    let mut command = Command::new("git");
    command.args(["-c", "core.fsmonitor=false"]);
    if !hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    command
        .args(["-C"])
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = command.output().context("running git")?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string())
}

fn common_dir(repo: &Path) -> Result<PathBuf> {
    let path = PathBuf::from(git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    Ok(path.canonicalize().unwrap_or(path))
}

fn base_commit(repo: &Path, config: &Config) -> Result<String> {
    if matches!(config.base_ref, BaseRef::Default)
        && let Ok(short) = git(
            repo,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
        && let Ok(sha) = git(
            repo,
            &["rev-parse", "--verify", &format!("{short}^{{commit}}")],
        )
    {
        return Ok(sha);
    }
    git(repo, &["rev-parse", "HEAD"])
        .context("the repository has no commit to start a worktree from")
}

/// What a subagent left in its worktree.
#[derive(Debug, PartialEq)]
pub struct Changes {
    /// Files changed and not committed (`git status --porcelain` lines).
    pub files: usize,
    /// Commits on its branch since it started.
    pub commits: usize,
}

#[derive(Debug, Default)]
struct MergeInfo {
    main_branch: Option<String>,
    main_head: Option<String>,
    main_advanced: bool,
    main_commits: usize,
    conflicts: Vec<String>,
}

#[derive(Debug)]
pub struct Worktree {
    /// The repository it belongs to, its top level.
    repo: PathBuf,
    /// The checkout's top level.
    pub dir: PathBuf,
    /// Where in it the subagent works: the same subdirectory the harness
    /// works in, in the repository.
    pub workdir: PathBuf,
    pub branch: String,
    /// The commit it started from.
    base: String,
    /// The repository's shared git metadata, which its commits need.
    common: PathBuf,
    /// The directory the worktree is in, which holds other worktrees too.
    root: PathBuf,
    reason: String,
    owned: bool,
    report: std::sync::Mutex<Option<serde_json::Value>>,
}

impl Worktree {
    /// A new worktree named `name` of the repository the working directory
    /// `cwd` is in, on a new branch `harness/<name>` from the configured
    /// base commit.
    pub fn create(cwd: &Path, name: &str) -> Result<Self> {
        Self::create_with(cwd, name, "explicit", &Creation::new(Default::default()))
    }

    fn create_with(cwd: &Path, name: &str, reason: &str, creation: &Creation) -> Result<Self> {
        creation.check()?;
        if !valid_name(name) {
            bail!(
                "worktree name `{name}` may use letters, digits, `-`, `_` and `.`, and may not start with `-`"
            );
        }
        let repo = PathBuf::from(
            git(cwd, &["rev-parse", "--show-toplevel"])
                .context("isolation: \"worktree\" needs a git repository")?,
        );
        let repo = repo.canonicalize().unwrap_or(repo);
        let config = &settings().config;
        let base = base_commit(&repo, config)?;
        let common = common_dir(&repo)?;
        let inside = cwd
            .canonicalize()
            .ok()
            .and_then(|c| c.strip_prefix(&repo).ok().map(Path::to_path_buf));
        let root = root();
        migrate_old_owners();
        if let Some(owners) = owners() {
            sweep(&owners);
            let _ = std::fs::create_dir_all(owners);
        }
        let repo_name = repo
            .file_name()
            .map_or("repo".into(), |name| name.to_string_lossy().into_owned());
        let dir = root.join(format!("{repo_name}-{name}"));
        let branch = format!("harness/{name}");
        std::fs::create_dir_all(&root).context("creating the worktrees directory")?;
        // Serialize metadata changes with other Harness processes, and count
        // automatic worktrees against the configured limit. Held through
        // `worktree add` and the ownership record, then released before setup
        // commands (which may run Git of their own).
        let tree = {
            let _metadata = allocator::metadata(&common)?;
            let _quota = if automatic_reason(reason) {
                Some(allocator::quota()?)
            } else {
                None
            };
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-b",
                    &branch,
                    &dir.display().to_string(),
                    &base,
                ],
            )?;
            let workdir = inside.map_or(dir.clone(), |inside| dir.join(inside));
            let tree = Self {
                repo,
                dir,
                workdir,
                branch,
                base,
                common,
                root,
                reason: reason.to_owned(),
                owned: true,
                report: std::sync::Mutex::default(),
            };
            tree.mark();
            protect(&tree.dir);
            tree
        };
        if let Err(e) = tree.prepare(creation) {
            let _ = tree.remove();
            return Err(e);
        }
        Ok(tree)
    }

    /// Copies the included files and links the configured directories,
    /// then runs the setup commands.
    fn prepare(&self, creation: &Creation) -> Result<()> {
        creation.check()?;
        std::fs::create_dir_all(&self.workdir)
            .with_context(|| format!("creating {}", self.workdir.display()))?;
        self.copy_included(creation)?;
        self.link_directories()?;
        self.run_setup(creation)
    }

    fn copy_included(&self, creation: &Creation) -> Result<()> {
        let mut patterns = settings().config.copy.clone();
        if let Ok(text) = std::fs::read_to_string(self.repo.join(".worktreeinclude")) {
            patterns.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(String::from),
            );
        }
        if patterns.is_empty() {
            return Ok(());
        }
        let listed = git(
            &self.repo,
            &["ls-files", "--others", "--ignored", "--exclude-standard"],
        )?;
        for rel in listed.lines().filter(|line| !line.is_empty()) {
            if !patterns.iter().any(|pattern| include_matches(pattern, rel)) {
                continue;
            }
            creation.check()?;
            let source = self.repo.join(rel);
            let target = self.dir.join(rel);
            if target.symlink_metadata().is_ok()
                || !source.is_file()
                || !under(&self.repo, &source)
                || !under(&self.dir, &target)
            {
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::copy(&source, &target)
                .with_context(|| format!("copying {rel} into the worktree"))?;
        }
        Ok(())
    }

    fn link_directories(&self) -> Result<()> {
        for name in &settings().config.symlink_directories {
            let relative = Path::new(name);
            if relative.is_absolute()
                || relative.components().any(|part| {
                    matches!(
                        part,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                bail!(
                    "worktree.symlink_directories: `{name}` must be a relative path inside the repository"
                );
            }
            let source = self.repo.join(relative);
            let target = self.dir.join(relative);
            if !source.is_dir()
                || target.symlink_metadata().is_ok()
                || !under(&self.repo, &source)
                || !under(&self.dir, &target)
            {
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&source, &target)
                .with_context(|| format!("linking {name} into the worktree"))?;
        }
        Ok(())
    }

    fn run_setup(&self, creation: &Creation) -> Result<()> {
        for command in &settings().config.setup {
            let output = creation
                .execute(
                    Command::new("sh")
                        .arg("-c")
                        .arg(command)
                        .current_dir(&self.dir)
                        .env("HARNESS_WORKTREE", &self.dir)
                        .env("HARNESS_WORKTREE_BRANCH", &self.branch)
                        .env("HARNESS_MAIN_CHECKOUT", &self.repo),
                )
                .context("running worktree setup")?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let detail = stderr.trim();
                bail!(
                    "worktree setup `{command}` failed ({}){}",
                    output.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                );
            }
        }
        Ok(())
    }

    /// That the worktree's `.git` still names its place in the repository,
    /// and that place's `commondir` the repository: the subagent's commands
    /// could point either at a repository of their making, whose config
    /// would run programs when git looks at it here.
    fn check_link(&self) -> Result<()> {
        let link = std::fs::read_to_string(self.dir.join(".git"))
            .context("reading the worktree's .git")?;
        let gitdir = link
            .trim()
            .strip_prefix("gitdir: ")
            .context("the worktree's .git is not a link")?;
        let gitdir = self.dir.join(gitdir);
        let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let home = gitdir
            .parent()
            .filter(|p| p.file_name().is_some_and(|n| n == "worktrees"))
            .and_then(Path::parent);
        if home.map(canonical) != Some(canonical(&self.common)) {
            bail!("its .git no longer points into {}", self.common.display());
        }
        let named = std::fs::read_to_string(gitdir.join("commondir"))
            .context("reading the worktree's commondir")?;
        if canonical(&gitdir.join(named.trim_end_matches(['\n', '\r']))) != canonical(&self.common)
        {
            bail!("its commondir no longer names {}", self.common.display());
        }
        Ok(())
    }

    /// Whether this is an automatically isolated worktree.
    fn automatic(&self) -> bool {
        automatic_reason(&self.reason)
    }

    /// Records this process as the worktree's owner.
    fn mark(&self) {
        if let Some(file) = owner_file(&self.dir) {
            if let Some(parent) = file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let kind = if self.automatic() {
                AUTOMATIC
            } else {
                "explicit"
            };
            let text = format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n",
                std::process::id(),
                self.repo.display(),
                self.branch,
                self.base,
                self.dir.display(),
                kind,
            );
            let _ = std::fs::write(file, text);
        }
    }

    /// Makes it again after [`Worktree::remove`], on its branch, which
    /// was kept if it had commits.
    pub fn ensure(&self) -> Result<()> {
        if self.dir.exists() {
            self.check_link()?;
            protect(&self.dir);
            self.mark();
            return Ok(());
        }
        let creation = Creation::new(Default::default());
        creation.check()?;
        let dir = self.dir.display().to_string();
        {
            let _metadata = allocator::metadata(&self.common)?;
            match git(&self.repo, &["worktree", "add", &dir, &self.branch]) {
                Ok(_) => {}
                Err(_) => git(
                    &self.repo,
                    &["worktree", "add", "-b", &self.branch, &dir, &self.base],
                )
                .map(drop)?,
            }
            self.mark();
        }
        if let Err(e) = self.prepare(&creation) {
            let _ = self.remove();
            return Err(e);
        }
        Ok(())
    }

    fn head(&self) -> Result<(String, String)> {
        if let Ok(branch) = git(&self.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
            let branch = branch.trim().to_string();
            if !branch.is_empty() {
                return Ok((format!("branch `{branch}`"), branch));
            }
        }
        let sha = git(&self.dir, &["rev-parse", "--short", "HEAD"])?;
        Ok((format!("detached at `{sha}`"), sha))
    }

    fn branch_commits(&self) -> Result<usize> {
        let count = git(
            &self.repo,
            &[
                "rev-list",
                "--count",
                &format!("{}..{}", self.base, self.branch),
            ],
        )?;
        Ok(count.trim().parse().unwrap_or(0))
    }

    fn rev_list_count(&self, range: &str) -> Result<usize> {
        let count = git(&self.dir, &["rev-list", "--count", range])?;
        Ok(count.trim().parse().unwrap_or(0))
    }

    /// The branch (or detached commit) the worktree is on now: the
    /// subagent may have checked out another one.
    pub fn branch_now(&self) -> String {
        self.head()
            .map(|(_, reference)| reference)
            .unwrap_or_else(|_| self.branch.clone())
    }

    /// What a task's or subagent's progress says about this worktree.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "branch": self.branch_now(),
            "dir": self.dir.display().to_string(),
            "exists": self.dir.exists(),
            "base": self.base,
            "reason": self.reason,
            "automatic": self.reason != "explicit",
            "report": self.report.lock().unwrap().clone(),
        })
    }

    /// [`Worktree::summary`], with what [`Worktree::reopen`] needs.
    pub fn checkout(&self) -> serde_json::Value {
        let mut saved = self.summary();
        saved["own_branch"] = serde_json::json!(self.branch);
        saved["repo"] = serde_json::json!(self.repo.display().to_string());
        saved["base"] = serde_json::json!(self.base);
        saved["workdir"] = serde_json::json!(self.workdir.display().to_string());
        saved
    }

    /// A persistable lease record for this worktree. Kept in SQLite (when a
    /// runtime store exists) and in session metadata so a restart can find,
    /// verify and report the checkout without recreating or merging it.
    pub fn lease(
        &self,
        session: &str,
        task: Option<&str>,
        owned_by: &str,
        status: &str,
        created_at: Option<u64>,
    ) -> Value {
        let now = crate::session::now();
        json!({
            "id": owner_key(&self.dir),
            "session_id": session,
            "task_id": task,
            "owned_by": owned_by,
            "owner_pid": std::process::id(),
            "status": status,
            "repo": self.repo.display().to_string(),
            "dir": self.dir.display().to_string(),
            "workdir": self.workdir.display().to_string(),
            "branch": self.branch,
            "base": self.base,
            "reason": self.reason,
            "automatic": self.automatic(),
            "report": self.report.lock().unwrap().clone(),
            "created_at": created_at.unwrap_or(now),
            "updated_at": now,
        })
    }

    /// The checkout description a lease record keeps, for [`Worktree::reopen`].
    fn lease_checkout(lease: &Value) -> Value {
        let dir = lease["dir"].as_str().unwrap_or_default();
        let workdir = lease["workdir"]
            .as_str()
            .filter(|w| !w.is_empty())
            .unwrap_or(dir);
        json!({
            "repo": lease["repo"],
            "own_branch": lease["branch"],
            "base": lease["base"],
            "dir": dir,
            "workdir": workdir,
            "reason": lease["reason"],
            "report": lease.get("report").filter(|v| v.is_object()),
        })
    }

    /// Validates the saved checkout without claiming it or touching its
    /// ownership file. When `claim` is true, this process becomes its owner.
    fn open_saved(saved: &Value, claim: bool) -> Result<Self> {
        let text = |key: &str| saved[key].as_str().unwrap_or_default().to_string();
        let (repo, branch, base) = (text("repo"), text("own_branch"), text("base"));
        let (dir, workdir) = (PathBuf::from(text("dir")), PathBuf::from(text("workdir")));
        if !valid_owner(&repo, &branch, &base) || !dir.is_absolute() || !workdir.starts_with(&dir) {
            bail!("where its git worktree was is not known");
        }
        let repo = PathBuf::from(repo);
        let tree = Self {
            common: common_dir(&repo)?,
            root: dir.parent().map(Path::to_path_buf).unwrap_or_default(),
            repo,
            dir,
            workdir,
            branch,
            base,
            reason: saved["reason"].as_str().unwrap_or("explicit").to_owned(),
            owned: false,
            report: std::sync::Mutex::new(saved.get("report").filter(|v| v.is_object()).cloned()),
        };
        let mut tree = tree;
        if tree.dir.exists() {
            if let Some(owner) = read_owner(&tree.dir) {
                let lines: Vec<&str> = owner.lines().collect();
                let [_, repo, branch, base, dir, ..] = lines[..] else {
                    bail!("its ownership record is malformed");
                };
                if !valid_owner(repo, branch, base)
                    || branch != tree.branch
                    || base != tree.base
                    || real(Path::new(repo)) != real(&tree.repo)
                    || real(Path::new(dir)) != real(&tree.dir)
                {
                    bail!("its ownership record names another worktree or branch");
                }
            }
            tree.check_link()?;
            if claim {
                tree.mark();
            }
        }
        tree.owned = true;
        if tree.dir.exists() && !under(&tree.dir, &tree.workdir) {
            tree.owned = false;
            bail!("saved working directory escapes its checkout");
        }
        Ok(tree)
    }

    /// The worktree a saved subagent worked in, from its
    /// [`Worktree::checkout`]. [`Worktree::ensure`] makes it again if it is
    /// gone.
    pub fn reopen(saved: &serde_json::Value) -> Result<Self> {
        let tree = Self::open_saved(saved, true)?;
        if tree.dir.exists() {
            protect(&tree.dir);
        }
        Ok(tree)
    }

    /// Looks at the main checkout and this worktree's changed paths, without
    /// changing either, to report progress on the main branch and likely
    /// merge conflicts. It never merges or resolves anything.
    fn merge_info(&self, merge_ref: &str, commits: usize) -> MergeInfo {
        let mut info = MergeInfo::default();
        let main_head = git(&self.repo, &["rev-parse", "HEAD"]).ok();
        info.main_branch = git(&self.repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()
            .filter(|s| !s.is_empty());
        info.main_advanced = main_head.as_deref().is_some_and(|head| head != self.base);
        if info.main_advanced
            && let Some(head) = main_head.as_deref()
        {
            info.main_head = Some(head.to_string());
            info.main_commits = git(
                &self.repo,
                &["rev-list", "--count", &format!("{}..{head}", self.base)],
            )
            .ok()
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0);
            let main_changed: HashSet<String> = git(
                &self.repo,
                &["diff", "--name-only", &format!("{}..{head}", self.base)],
            )
            .map(|out| out.lines().map(String::from).collect())
            .unwrap_or_default();
            let mut worktree_changed: HashSet<String> = HashSet::new();
            if let Ok(status) = git(&self.dir, &["status", "--porcelain"]) {
                for line in status.lines() {
                    let path = line.get(3..).unwrap_or("").trim();
                    let path = path.rsplit(" -> ").next().unwrap_or(path);
                    let path = path.trim_matches('"');
                    if !path.is_empty() {
                        worktree_changed.insert(path.to_string());
                    }
                }
            }
            let mut refs: Vec<&str> = vec![merge_ref];
            if self.branch != merge_ref
                && (commits > 0 || self.changes().is_ok_and(|c| c.commits > 0))
            {
                refs.push(&self.branch);
            }
            for reference in refs {
                if reference.is_empty() {
                    continue;
                }
                if let Ok(out) = git(
                    &self.dir,
                    &[
                        "diff",
                        "--name-only",
                        &format!("{}..{reference}", self.base),
                    ],
                ) {
                    for line in out.lines().filter(|l| !l.is_empty()) {
                        worktree_changed.insert(line.to_string());
                    }
                }
                if commits > 0 || self.branch != merge_ref {
                    let mut command = Command::new("git");
                    command
                        .args(["-c", "core.fsmonitor=false", "-C"])
                        .arg(&self.repo)
                        .args([
                            "merge-tree",
                            "--write-tree",
                            "--name-only",
                            "--no-messages",
                            head,
                            reference,
                        ])
                        .env("GIT_OPTIONAL_LOCKS", "0");
                    if let Ok(output) = command.output()
                        && output.status.code() == Some(1)
                    {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        for line in stdout.lines().skip(1) {
                            let line = line.trim();
                            if !line.is_empty() {
                                info.conflicts.push(line.to_string());
                            }
                        }
                    }
                }
            }
            for path in worktree_changed {
                if main_changed.contains(&path) {
                    info.conflicts.push(path);
                }
            }
            info.conflicts.sort();
            info.conflicts.dedup();
        }
        info
    }

    fn report_value(
        &self,
        info: &MergeInfo,
        files: usize,
        commits: usize,
        untracked: usize,
        keep: bool,
        switched: bool,
        own: usize,
        label: &str,
        merge_ref: &str,
        kept: bool,
        removed: bool,
    ) -> Value {
        json!({
            "kept": kept,
            "removed": removed,
            "merged": false,
            "recovered": false,
            "changes": files > 0 || commits > 0,
            "files": files,
            "commits": commits,
            "untracked": untracked,
            "branch": self.branch,
            "head": label,
            "merge_ref": merge_ref,
            "dir": self.dir.display().to_string(),
            "base": self.base,
            "reason": self.reason,
            "automatic": self.automatic(),
            "background": keep,
            "switched": switched,
            "own_commits": own,
            "main_branch": info.main_branch,
            "main_head": info.main_head,
            "main_advanced": info.main_advanced,
            "main_commits": info.main_commits,
            "conflicts": info.conflicts,
            "has_conflicts": !info.conflicts.is_empty(),
        })
    }

    /// The structured settle report last stored, if any.
    pub fn report(&self) -> Option<Value> {
        self.report.lock().unwrap().clone()
    }

    /// Whether the last report found merge conflicts.
    pub fn has_conflicts(&self) -> bool {
        self.report
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|r| r["has_conflicts"].as_bool())
            .unwrap_or(false)
    }

    /// Rebuilds a worktree from a persisted lease; returns the updated lease
    /// record. Never deletes a worktree with changes, never merges, and never
    /// reclaims one owned by another live process.
    pub fn recover_lease(lease: &Value, unfinished_session: bool) -> Option<Value> {
        let status = lease["status"].as_str().unwrap_or("active");
        if matches!(status, "removed" | "released") {
            return None;
        }
        let dir_text = lease["dir"].as_str().unwrap_or_default();
        let repo_text = lease["repo"].as_str().unwrap_or_default();
        let branch = lease["branch"].as_str().unwrap_or_default();
        let base = lease["base"].as_str().unwrap_or_default();
        let now = crate::session::now();
        let mut updated = lease.clone();
        updated["updated_at"] = json!(now);
        let set = |updated: &mut Value, status: &str, report: Value| {
            updated["status"] = json!(status);
            updated["report"] = report;
            updated["updated_at"] = json!(now);
        };
        if !valid_owner(repo_text, branch, base) || !Path::new(dir_text).is_absolute() {
            set(
                &mut updated,
                "unknown",
                json!({
                    "kept": true, "removed": false, "merged": false, "recovered": true,
                    "error": "the lease record does not describe a valid worktree",
                    "branch": branch, "dir": dir_text, "base": base,
                }),
            );
            return Some(updated);
        }
        let dir = PathBuf::from(dir_text);
        if let Some(owner) = read_owner(&dir)
            && let Some(pid) = owner_pid(&owner)
            && pid > 0
            && pid != std::process::id() as i32
            && alive(pid)
        {
            protect(&dir);
            set(
                &mut updated,
                "owned_by_other",
                json!({
                    "kept": true, "removed": false, "merged": false, "recovered": true,
                    "owner_pid": pid,
                    "message": "another live Harness process owns this worktree",
                    "branch": branch, "dir": dir_text, "base": base,
                }),
            );
            return Some(updated);
        }
        if !dir.exists() {
            set(
                &mut updated,
                "missing",
                json!({
                    "kept": false, "removed": false, "merged": false, "recovered": true,
                    "missing": true,
                    "message": "the worktree directory is missing; its branch was not recreated automatically",
                    "branch": branch, "dir": dir_text, "base": base,
                }),
            );
            return Some(updated);
        }
        let tree = match Self::open_saved(&Self::lease_checkout(lease), false) {
            Ok(mut tree) => {
                // Recovery never deletes a checkout; the abandoned sweep owns
                // that decision after protection is released.
                tree.owned = false;
                tree
            }
            Err(e) => {
                protect(&dir);
                set(
                    &mut updated,
                    "unknown",
                    json!({
                        "kept": true, "removed": false, "merged": false, "recovered": true,
                        "error": format!("{e:#}"),
                        "branch": branch, "dir": dir_text, "base": base,
                    }),
                );
                return Some(updated);
            }
        };
        match tree.changes() {
            Err(e) => {
                protect(&dir);
                set(
                    &mut updated,
                    "unknown",
                    json!({
                        "kept": true, "removed": false, "merged": false, "recovered": true,
                        "error": format!("{e:#}"),
                        "branch": branch, "dir": dir_text, "base": base,
                    }),
                );
                Some(updated)
            }
            Ok(Changes {
                files: 0,
                commits: 0,
            }) if !unfinished_session => {
                set(
                    &mut updated,
                    "stale",
                    json!({
                        "kept": false, "removed": false, "merged": false, "recovered": true,
                        "changes": false, "files": 0, "commits": 0,
                        "message": "no changes; the worktree is left to the abandoned-worktree sweep",
                        "branch": branch, "dir": dir_text, "base": base,
                    }),
                );
                Some(updated)
            }
            Ok(changes) => {
                protect(&dir);
                tree.mark();
                let info = tree.merge_info(&tree.branch, changes.commits);
                let mut report = tree.report_value(
                    &info,
                    changes.files,
                    changes.commits,
                    0,
                    false,
                    false,
                    0,
                    &format!("branch `{}`", tree.branch),
                    &tree.branch,
                    true,
                    false,
                );
                report["recovered"] = json!(true);
                set(&mut updated, "recovered", report);
                Some(updated)
            }
        }
    }

    /// Lets go of it without removing it, as another handle has it.
    pub(super) fn leave(mut self) {
        self.owned = false;
    }

    pub fn changes(&self) -> Result<Changes> {
        self.check_link()?;
        let status = git(&self.dir, &["status", "--porcelain"])?;
        let files = status.lines().count();
        let mut commits = self.rev_list_count(&format!("{}..HEAD", self.base))?;
        // Commits on its own branch that its current HEAD cannot reach
        // (the subagent checked out something else).
        if let Ok(extra) = self.rev_list_count(&format!("HEAD..{}", self.branch)) {
            commits += extra;
        }
        Ok(Changes { files, commits })
    }

    /// Removes the worktree and its branch, which have nothing worth
    /// keeping. A branch with commits of its own is kept.
    pub fn remove(&self) -> Result<()> {
        // A process starting in this worktree holds a shared pin; refuse to
        // remove it until that process has been started.
        let _removing = allocator::removing(&self.dir)?;
        let _metadata = allocator::metadata(&self.common)?;
        git(
            &self.repo,
            &[
                "worktree",
                "remove",
                "--force",
                &self.dir.display().to_string(),
            ],
        )?;
        unprotect(&self.dir);
        if let Some(file) = owner_file(&self.dir) {
            let _ = std::fs::remove_file(file);
        }
        if self.branch_commits().is_ok_and(|commits| commits == 0) {
            let _ = git(&self.repo, &["branch", "-D", &self.branch]);
        }
        Ok(())
    }

    /// Removes the worktree and its branch if they hold nothing: no changed
    /// file and no commit. True if it is gone.
    pub fn discard_if_unchanged(&self) -> bool {
        if !self.dir.exists() {
            return true;
        }
        matches!(
            self.changes(),
            Ok(Changes {
                files: 0,
                commits: 0
            })
        ) && self.remove().is_ok()
    }

    /// Where the worktree is, for a parent whose subagent stopped in it.
    pub fn whereabouts(&self) -> String {
        let branch = self
            .head()
            .map(|(label, _)| label)
            .unwrap_or_else(|_| format!("branch `{}`", self.branch));
        format!(
            "Its git worktree, {}, on {branch}, stays as it is; message_agent continues it there.",
            self.dir.display(),
        )
    }

    /// Settles the worktree after a run: removed if the subagent left
    /// nothing in it (unless `keep` says background commands still run
    /// there), else kept, with what the parent is told about it. The
    /// structured report also records progress on the main branch and likely
    /// merge conflicts; nothing is ever merged automatically.
    pub fn settle(&self, keep: bool) -> String {
        let label = format!("branch `{}`", self.branch);
        let removed_report = |info: &MergeInfo| {
            self.report_value(
                info,
                0,
                0,
                0,
                keep,
                false,
                0,
                &label,
                &self.branch,
                false,
                true,
            )
        };
        match self.changes() {
            Ok(Changes {
                files: 0,
                commits: 0,
            }) => {
                let info = self.merge_info(&self.branch, 0);
                if keep {
                    let mut report = self.report_value(
                        &info,
                        0,
                        0,
                        0,
                        true,
                        false,
                        0,
                        &label,
                        &self.branch,
                        true,
                        false,
                    );
                    report["note"] = json!("background processes are still running");
                    self.save_report(report);
                    return format!(
                        "It worked in a git worktree of its own, {}, and changed nothing there; the worktree is \
                         kept while background commands from the subagent are still running there.",
                        self.dir.display()
                    );
                }
                match self.remove() {
                    Ok(()) => {
                        self.save_report(removed_report(&info));
                        "It worked in a git worktree of its own and changed nothing there; the worktree was removed.".into()
                    }
                    Err(e) => {
                        let mut report = self.report_value(
                            &info,
                            0,
                            0,
                            0,
                            false,
                            false,
                            0,
                            &label,
                            &self.branch,
                            true,
                            false,
                        );
                        report["error"] = json!(format!("{e:#}"));
                        self.save_report(report);
                        format!(
                            "It worked in a git worktree of its own, {}, and changed nothing there ({e:#}).",
                            self.dir.display()
                        )
                    }
                }
            }
            Ok(Changes { files, commits }) => {
                let (label, merge_ref) = self
                    .head()
                    .unwrap_or_else(|_| (format!("branch `{}`", self.branch), self.branch.clone()));
                let switched = merge_ref != self.branch;
                let own = if switched {
                    self.rev_list_count(&format!("HEAD..{}", self.branch))
                        .unwrap_or(0)
                } else {
                    0
                };
                let switched_note = if switched {
                    format!(" It switched from `{}` to {label}.", self.branch)
                } else {
                    String::new()
                };
                let own_note = if switched && own > 0 {
                    format!(
                        " The branch `{}` has {own} {} of its own; check it too.",
                        self.branch,
                        plural(own, "commit")
                    )
                } else {
                    String::new()
                };
                let untracked = git(&self.dir, &["ls-files", "--others", "--exclude-standard"])
                    .map(|s| s.lines().filter(|l| !l.is_empty()).count())
                    .unwrap_or(0);
                let untracked_note = if untracked > 0 {
                    format!(
                        " {untracked} of them are untracked; `git diff` does not show those, so copy them or commit them in the worktree."
                    )
                } else {
                    String::new()
                };
                let kept = if keep {
                    " Background commands from the subagent are still running in it."
                } else {
                    ""
                };
                let info = self.merge_info(&merge_ref, commits);
                let conflict_note = if info.conflicts.is_empty() {
                    if info.main_advanced {
                        format!(
                            " The main checkout ({}) moved {} {} since {}; nothing was merged automatically.",
                            info.main_branch.as_deref().unwrap_or("main checkout"),
                            info.main_commits,
                            plural(info.main_commits, "commit"),
                            &self.base[..self.base.len().min(12)],
                        )
                    } else {
                        String::new()
                    }
                } else {
                    format!(
                        " Potential merge conflicts with the main checkout ({}) in {}; nothing was merged automatically. Resolve them manually before merging.",
                        info.main_branch.as_deref().unwrap_or("main checkout"),
                        info.conflicts.join(", ")
                    )
                };
                let report = self.report_value(
                    &info, files, commits, untracked, keep, switched, own, &label, &merge_ref,
                    true, false,
                );
                self.save_report(report);
                format!(
                    "It worked in a git worktree of its own, {dir}, on {label} (from {base}), and left {files} changed {files_word} and {commits} {commits_word} there.{switched_note}{own_note} Its changes are not in your working directory: review them with `git -C {dir} status` and `git -C {dir} diff {base}`, then bring over what you want (commit them in the worktree first: `git -C {dir} add -A && git -C {dir} commit -m <message>`, then `git merge {merge_ref}`, or copy untracked files by hand), and remove the worktree with `git worktree remove {dir}` when done.{untracked_note}{conflict_note}{kept}",
                    dir = self.dir.display(),
                    label = label,
                    base = &self.base[..self.base.len().min(12)],
                    files = files,
                    files_word = plural(files, "file"),
                    commits = commits,
                    commits_word = plural(commits, "commit"),
                    merge_ref = merge_ref,
                )
            }
            Err(e) => {
                let report = json!({
                    "kept": true,
                    "removed": false,
                    "merged": false,
                    "recovered": false,
                    "changes": null,
                    "error": format!("{e:#}"),
                    "branch": self.branch,
                    "dir": self.dir.display().to_string(),
                    "base": self.base,
                    "reason": self.reason,
                    "automatic": self.automatic(),
                    "conflicts": [],
                    "has_conflicts": false,
                });
                self.save_report(report);
                format!(
                    "It worked in a git worktree of its own, {}; what it left there is unknown ({e:#}).",
                    self.dir.display()
                )
            }
        }
    }

    /// Stores the structured settle report; a later settle replaces it.
    fn save_report(&self, report: serde_json::Value) {
        *self.report.lock().unwrap() = Some(report);
    }

    fn isolation(&self) -> Isolation {
        Isolation {
            worktree: self.dir.canonicalize().unwrap_or_else(|_| self.dir.clone()),
            root: self
                .root
                .canonicalize()
                .unwrap_or_else(|_| self.root.clone()),
            repo: self
                .repo
                .canonicalize()
                .unwrap_or_else(|_| self.repo.clone()),
            common: self
                .common
                .canonicalize()
                .unwrap_or_else(|_| self.common.clone()),
            owners: owners().and_then(|dir| dir.canonicalize().ok()),
        }
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        one.to_string()
    } else {
        format!("{one}s")
    }
}

/// Whether `path` is under `root`, after resolving symlinks and missing
/// parts.
fn real(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => real(parent).join(name),
        _ => path.to_path_buf(),
    }
}

fn under(root: &Path, path: &Path) -> bool {
    real(path).starts_with(real(root))
}

#[derive(Clone)]
pub(crate) struct Isolation {
    /// The worktree's top-level checkout.
    worktree: PathBuf,
    /// The directory holding all worktrees.
    root: PathBuf,
    /// The main checkout.
    repo: PathBuf,
    /// The repository's shared git metadata.
    common: PathBuf,
    /// Where ownership files live.
    owners: Option<PathBuf>,
}

impl Isolation {
    /// The main checkout, the worktrees root and the ownership files: a
    /// worktree subagent may not write to or point commands into them.
    fn forbidden_roots(&self) -> impl Iterator<Item = &Path> {
        [self.repo.as_path(), self.root.as_path()]
            .into_iter()
            .chain(self.owners.as_deref())
    }

    fn blocked_message(&self, action: &str) -> String {
        format!(
            "This subagent works in a git worktree of its own ({}); {action}",
            self.worktree.display()
        )
    }
}

tokio::task_local! {
    static ISOLATION: Isolation;
}

fn isolation() -> Option<Isolation> {
    ISOLATION.try_with(Clone::clone).ok()
}

/// The worktree context of the running task, for a subagent of it.
pub(crate) fn current_isolation() -> Option<Isolation> {
    isolation()
}

/// Holds the shared ownership pin for a local process about to start in the
/// current task's worktree. Keep the guard until the child process has been
/// spawned, so a concurrent settle or sweep cannot remove the checkout
/// underneath it. Outside a worktree this is `None`.
pub fn pin_current() -> Result<Option<std::fs::File>, String> {
    let Some(isolation) = isolation() else {
        return Ok(None);
    };
    allocator::pin(&isolation.worktree)
        .map(Some)
        .map_err(|e| format!("This worktree can no longer be used: {e:#}"))
}

/// Runs `future` (a worktree subagent's turn) with its files, commands and
/// tool checks confined to its worktree: `workdir` resolves its relative
/// paths there, and the sandbox, when on, may write there and its git
/// metadata but not the main checkout or another worktree.
pub async fn scope<F: Future>(tree: &Worktree, future: F) -> F::Output {
    scope_isolated(tree.isolation(), tree.workdir.clone(), future).await
}

/// The same for a worktree context a subagent inherited from its parent.
pub(crate) async fn scope_isolated<F: Future>(
    isolation: Isolation,
    workdir: PathBuf,
    future: F,
) -> F::Output {
    let sandbox = crate::security::sandbox::for_worktree(
        &isolation.worktree,
        &isolation.root,
        &isolation.repo,
        &isolation.common,
    );
    let future = ISOLATION.scope(isolation, future);
    let future = workdir::scope(Some(workdir), future);
    match sandbox {
        Some(sandbox) => crate::security::sandbox::scope(sandbox, future).await,
        None => future.await,
    }
}

/// Whether `path` is one a worktree subagent may write: not the main
/// checkout or another worktree. Used when the OS sandbox is off, and
/// before the sandbox's own check when it is on.
pub fn check_write(path: &Path) -> Result<(), String> {
    let Some(isolation) = isolation() else {
        return Ok(());
    };
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workdir::get().join(path)
    };
    if under(&isolation.worktree, &path)
        || !isolation.forbidden_roots().any(|root| under(root, &path))
    {
        return Ok(());
    }
    Err(isolation.blocked_message("writing to the main checkout or another worktree is blocked. Use the worktree's path instead."))
}

/// Checks a bash command for directories it moves into or points git at
/// outside the worktree. Best effort: the shell's own commands are also
/// guarded when they run.
pub fn check_command(command: &str) -> Result<(), String> {
    let Some(isolation) = isolation() else {
        return Ok(());
    };
    check_shell_command(command, &isolation, 0)
}

fn check_shell_command(command: &str, isolation: &Isolation, depth: usize) -> Result<(), String> {
    if depth > 4 {
        return Ok(());
    }
    let Some(parts) = shell::commands(command) else {
        return Ok(());
    };
    for part in parts {
        let stripped = shell::strip_wrappers(part, false);
        let Some(words) = shell::plain_words(stripped) else {
            continue;
        };
        let mut at = 0;
        while at < words.len() {
            let word = &words[at].text;
            if let Some((name, value)) = word.split_once('=') {
                check_env(name, value, isolation)?;
                at += 1;
                continue;
            }
            if word == "env" {
                at += 1;
                while at < words.len()
                    && (words[at].text.starts_with('-') || words[at].text.contains('='))
                {
                    if let Some((name, value)) = words[at].text.split_once('=') {
                        check_env(name, value, isolation)?;
                    }
                    at += 1;
                }
                continue;
            }
            break;
        }
        let Some((first, rest)) = words.get(at).map(|word| (&word.text, &words[at + 1..])) else {
            continue;
        };
        match first.as_str() {
            "cd" | "pushd" => check_cd(rest, isolation)?,
            "bash" | "sh" | "zsh" | "dash" => check_inner_shell(rest, isolation, depth)?,
            _ => {}
        }
        if first == "git" || first.ends_with("/git") {
            check_git(rest, isolation)?;
        }
    }
    Ok(())
}

fn check_env(name: &str, value: &str, isolation: &Isolation) -> Result<(), String> {
    match name {
        "GIT_DIR"
        | "GIT_WORK_TREE"
        | "GIT_COMMON_DIR"
        | "GIT_INDEX_FILE"
        | "GIT_OBJECT_DIRECTORY" => check_path(value, isolation),
        _ => Ok(()),
    }
}

fn check_cd(args: &[shell::Word], isolation: &Isolation) -> Result<(), String> {
    let mut rest = args;
    while let Some(first) = rest.first() {
        if first.text == "--" {
            rest = &rest[1..];
            break;
        }
        if first.text.starts_with('-') {
            if matches!(first.text.as_str(), "-L" | "-P" | "-e" | "-@" | "-n") {
                rest = &rest[1..];
                continue;
            }
            // `cd -` or an unknown option: leave it to the runtime guard.
            return Ok(());
        }
        break;
    }
    match rest.first() {
        Some(dir) => check_path(&dir.text, isolation),
        None => Ok(()),
    }
}

fn check_inner_shell(
    args: &[shell::Word],
    isolation: &Isolation,
    depth: usize,
) -> Result<(), String> {
    let mut rest = args.iter();
    while let Some(word) = rest.next() {
        if word.text == "--" {
            break;
        }
        if word.text == "--command"
            || word.text == "-c"
            || (word.text.starts_with('-')
                && !word.text.starts_with("--")
                && word.text.contains('c'))
        {
            if let Some(command) = rest.next() {
                return check_shell_command(&command.text, isolation, depth + 1);
            }
            break;
        }
    }
    Ok(())
}

fn check_git(args: &[shell::Word], isolation: &Isolation) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() {
        let text = args[i].text.as_str();
        if text == "-C" || text == "--git-dir" || text == "--work-tree" {
            if let Some(value) = args.get(i + 1) {
                check_path(&value.text, isolation)?;
            }
            i += 2;
            continue;
        }
        if let Some(value) = text
            .strip_prefix("--git-dir=")
            .or_else(|| text.strip_prefix("--work-tree="))
        {
            check_path(value, isolation)?;
            i += 1;
            continue;
        }
        if let Some(value) = text.strip_prefix("-C").filter(|value| !value.is_empty()) {
            check_path(value, isolation)?;
            i += 1;
            continue;
        }
        if text == "-c" {
            if let Some(value) = args.get(i + 1)
                && let Some((name, path)) = value.text.split_once('=')
                && name.eq_ignore_ascii_case("core.worktree")
            {
                check_path(path, isolation)?;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    Ok(())
}

fn check_path(value: &str, isolation: &Isolation) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() || value == "-" {
        return Ok(());
    }
    let expanded = expand_env(value);
    let path = if let Some(rest) = expanded.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        PathBuf::from(home).join(rest)
    } else if expanded.starts_with('~') {
        return Ok(());
    } else {
        let path = PathBuf::from(&expanded);
        if path.is_absolute() {
            path
        } else {
            isolation.worktree.join(path)
        }
    };
    if under(&isolation.worktree, &path)
        || !isolation.forbidden_roots().any(|root| under(root, &path))
    {
        return Ok(());
    }
    Err(isolation.blocked_message(
        "changing to or pointing git at the main checkout or another worktree is blocked.",
    ))
}

/// The bash command with a `cd`/`pushd` guard prepended, for a worktree
/// subagent: the shell refuses to move into the main checkout or another
/// worktree, in this shell and in the bash processes it starts.
pub fn bash_command(command: &str) -> Option<String> {
    let isolation = isolation()?;
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let allowed = real(&isolation.worktree);
    let denied: Vec<PathBuf> = isolation.forbidden_roots().map(real).collect();
    let allowed_case = format!("{}|{}/*", quote(&allowed), quote(&allowed));
    let denied_case = denied
        .iter()
        .flat_map(|path| [quote(path), format!("{}/*", quote(path))])
        .collect::<Vec<_>>()
        .join("|");
    let body = format!(
        "__harness_worktree_bad() {{\n\
         \x20 case \"$1\" in\n\
         \x20   {allowed_case}) return 1 ;;\n\
         \x20   {denied_case}) return 0 ;;\n\
         \x20   *) return 1 ;;\n\
         \x20 esac\n\
         }}\n\
         cd() {{\n\
         \x20 local __harness_old\n\
         \x20 __harness_old=\"$(pwd -P)\" || return 1\n\
         \x20 builtin cd \"$@\" || return $?\n\
         \x20 if __harness_worktree_bad \"$(pwd -P)\"; then\n\
         \x20   echo \"harness: this subagent works in its git worktree (${{__harness_worktree_allowed}}); changing to the main checkout or another worktree is blocked.\" >&2\n\
         \x20   builtin cd \"$__harness_old\" >/dev/null 2>&1 || exit 1\n\
         \x20   return 1\n\
         \x20 fi\n\
         }}\n\
         pushd() {{\n\
         \x20 local __harness_old\n\
         \x20 __harness_old=\"$(pwd -P)\" || return 1\n\
         \x20 builtin pushd \"$@\" || return $?\n\
         \x20 if __harness_worktree_bad \"$(pwd -P)\"; then\n\
         \x20   echo \"harness: this subagent works in its git worktree (${{__harness_worktree_allowed}}); changing to the main checkout or another worktree is blocked.\" >&2\n\
         \x20   builtin popd >/dev/null 2>&1\n\
         \x20   builtin cd \"$__harness_old\" >/dev/null 2>&1 || exit 1\n\
         \x20   return 1\n\
         \x20 fi\n\
         }}\n",
        allowed_case = allowed_case,
        denied_case = denied_case,
    );
    let guard = format!(
        "__harness_worktree_allowed={}\n\
         export __harness_worktree_allowed\n\
         {body}\
         export -f __harness_worktree_bad cd pushd 2>/dev/null || true\n",
        quote(&allowed),
    );
    Some(format!("{guard}{command}"))
}

/// Patterns for `<repo>/.worktreeinclude` and `worktree.copy`: a pattern
/// without `/` matches that name at any depth; `*` and `?` match any
/// characters. Only gitignored files are copied.
fn include_matches(pattern: &str, path: &str) -> bool {
    use crate::util::glob_match;
    let pattern = pattern.trim().trim_start_matches("./");
    if pattern.is_empty() {
        return false;
    }
    if let Some(dir) = pattern.strip_suffix('/') {
        return path == dir || path.starts_with(&format!("{dir}/"));
    }
    if pattern.contains('/') {
        glob_match(pattern, path)
    } else {
        glob_match(pattern, path) || glob_match(pattern, path.rsplit('/').next().unwrap_or(path))
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        if self.owned {
            self.discard_if_unchanged();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn git_at(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .expect("running git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_repo(dir: &Path, file: &str) -> String {
        std::fs::create_dir_all(dir).unwrap();
        git_at(dir, &["init", "-q", "-b", "main"]);
        git_at(dir, &["config", "user.email", "t@example.test"]);
        git_at(dir, &["config", "user.name", "Test"]);
        std::fs::write(dir.join(file), "base\n").unwrap();
        git_at(dir, &["add", "."]);
        git_at(dir, &["commit", "-qm", "base"]);
        git_at(dir, &["rev-parse", "HEAD"])
    }

    fn add_worktree(repo: &Path, dir: &Path, branch: &str, base: &str) {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        git_at(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                &dir.display().to_string(),
                base,
            ],
        );
    }

    fn tree_at(repo: &Path, dir: &Path, branch: &str, base: &str, reason: &str) -> Worktree {
        let repo = repo.canonicalize().unwrap();
        Worktree {
            common: common_dir(&repo).unwrap(),
            root: dir.parent().map(Path::to_path_buf).unwrap_or_default(),
            repo,
            dir: dir.to_path_buf(),
            workdir: dir.to_path_buf(),
            branch: branch.to_string(),
            base: base.to_string(),
            reason: reason.to_string(),
            owned: false,
            report: Mutex::default(),
        }
    }

    fn write_owner(owners: &Path, tree: &Worktree, pid: i32, automatic: bool) {
        std::fs::create_dir_all(owners).unwrap();
        let text = format!(
            "{pid}\n{}\n{}\n{}\n{}\n{}\n",
            tree.repo.display(),
            tree.branch,
            tree.base,
            tree.dir.display(),
            if automatic { "automatic" } else { "explicit" },
        );
        std::fs::write(owners.join(owner_key(&tree.dir)), text).unwrap();
    }

    #[test]
    fn settle_reports_main_progress_and_conflicts_without_merging() {
        let _serial = SERIAL.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let base = init_repo(&repo, "f.txt");
        let dir = temp.path().join("trees").join("conflict");
        add_worktree(&repo, &dir, "harness/conflict", &base);
        std::fs::write(dir.join("f.txt"), "side\n").unwrap();
        git_at(&dir, &["commit", "-qam", "side"]);
        std::fs::write(repo.join("f.txt"), "main\n").unwrap();
        git_at(&repo, &["commit", "-qam", "main"]);
        let tree = tree_at(&repo, &dir, "harness/conflict", &base, "automatic");
        let message = tree.settle(false);
        let report = tree.report().expect("report");
        assert_eq!(report["has_conflicts"], true);
        assert_eq!(report["main_advanced"], true);
        assert_eq!(report["merged"], false);
        assert_eq!(report["kept"], true);
        assert_eq!(report["commits"], 1);
        let conflicts = report["conflicts"].as_array().unwrap();
        assert!(conflicts.iter().any(|c| c == "f.txt"), "{conflicts:?}");
        assert!(message.contains("Potential merge conflicts"), "{message}");
        assert!(tree.dir.exists(), "a changed worktree is kept");
        assert!(
            std::fs::read_to_string(repo.join("f.txt")).unwrap().trim() == "main",
            "settle never merges into the main checkout"
        );
    }

    #[test]
    fn recovery_keeps_changed_worktrees_and_marks_unchanged_stale() {
        let _serial = SERIAL.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let owners = temp.path().join("owners");
        test_owners(Some(owners.clone()));
        let repo = temp.path().join("repo");
        let base = init_repo(&repo, "f.txt");

        let changed_dir = temp.path().join("trees").join("changed");
        add_worktree(&repo, &changed_dir, "harness/changed", &base);
        std::fs::write(changed_dir.join("f.txt"), "changed\n").unwrap();
        let changed = tree_at(&repo, &changed_dir, "harness/changed", &base, "automatic");
        let changed_lease = changed.lease("session-1", Some("7"), "web task 7", "active", None);
        let updated = Worktree::recover_lease(&changed_lease, false).expect("changed lease");
        assert_eq!(updated["status"], "recovered", "{updated}");
        assert_eq!(updated["report"]["kept"], true);
        assert_eq!(updated["report"]["files"], 1);
        assert!(changed_dir.exists());
        assert!(is_protected(&changed_dir));
        // Even with a dead recorded owner and the protection in place, an
        // abandoned sweep must not remove a changed worktree.
        write_owner(&owners, &changed, 9_999_999, true);
        protect(&changed_dir);
        sweep(&owners);
        assert!(changed_dir.exists(), "sweep kept the changed worktree");
        unprotect(&changed_dir);

        let unchanged_dir = temp.path().join("trees").join("unchanged");
        add_worktree(&repo, &unchanged_dir, "harness/unchanged", &base);
        let unchanged = tree_at(
            &repo,
            &unchanged_dir,
            "harness/unchanged",
            &base,
            "automatic",
        );
        let unchanged_lease = unchanged.lease("session-2", None, "web task 8", "active", None);
        let stale = Worktree::recover_lease(&unchanged_lease, false).expect("stale lease");
        assert_eq!(stale["status"], "stale", "{stale}");
        assert!(!is_protected(&unchanged_dir));
        write_owner(&owners, &unchanged, 9_999_999, true);
        sweep(&owners);
        assert!(!unchanged_dir.exists(), "unchanged dead worktree is swept");
        test_owners(None);
    }

    #[test]
    fn recovery_reports_missing_and_unknown_conservatively() {
        let _serial = SERIAL.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        test_owners(Some(temp.path().join("owners")));
        let missing = json!({
            "id": "x",
            "session_id": "s",
            "repo": "/tmp/repo",
            "dir": temp.path().join("gone").display().to_string(),
            "workdir": temp.path().join("gone").display().to_string(),
            "branch": "harness/gone",
            "base": "a".repeat(40),
            "reason": "automatic",
            "status": "active",
        });
        let updated = Worktree::recover_lease(&missing, true).unwrap();
        assert_eq!(updated["status"], "missing");
        assert_eq!(updated["report"]["missing"], true);
        let invalid = json!({"id":"bad","session_id":"s","repo":"relative","dir":"relative","branch":"x","base":"y","status":"active"});
        let updated = Worktree::recover_lease(&invalid, true).unwrap();
        assert_eq!(updated["status"], "unknown");
        assert!(!Path::new(&missing["dir"].as_str().unwrap()).exists());
        test_owners(None);
    }
}
