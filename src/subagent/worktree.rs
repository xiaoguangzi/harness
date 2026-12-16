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

use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::security::shell;
use crate::tools::workdir;
use crate::util::expand_env;

/// The `worktree` section of the settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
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
    SETTINGS.get_or_init(|| Settings { config: Config::default(), root: configured_root(&Config::default()) })
}

fn configured_root(config: &Config) -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("harness-test-{}", std::process::id())).join("worktrees");
    }
    match config.root.as_deref().map(str::trim).filter(|root| !root.is_empty()) {
        Some(root) => resolve_root(root),
        None => home_root(),
    }
}

fn home_root() -> PathBuf {
    crate::util::harness_home().map(|home| home.join("worktrees")).unwrap_or_else(|| {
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
    if path.is_absolute() { path } else { std::env::current_dir().unwrap_or_default().join(path) }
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
    if cfg!(test) {
        return Some(std::env::temp_dir().join(format!("harness-test-owners-{}", std::process::id())));
    }
    crate::util::harness_home().map(|home| home.join("worktree-owners"))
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
    if cfg!(test) {
        return;
    }
    let Some(home) = crate::util::harness_home() else { return };
    let old_owners = home.join("worktrees");
    let Some(owners) = owners() else { return };
    let Ok(entries) = std::fs::read_dir(&old_owners) else { return };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        let [pid, repo, branch, base] = lines[..] else { continue };
        if !valid_owner(repo, branch, base) {
            continue;
        }
        let dir = old_root().join(entry.file_name());
        let file = owners.join(owner_key(&dir));
        if std::fs::create_dir_all(&owners).is_ok()
            && std::fs::write(&file, format!("{pid}\n{repo}\n{branch}\n{base}\n{}\n", dir.display())).is_ok()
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

/// Whether the process `pid` is running (or belongs to another user).
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && (unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Whether an ownership file names a worktree the harness made: its own
/// branch, from a commit, in a repository given by absolute path.
fn valid_owner(repo: &str, branch: &str, base: &str) -> bool {
    branch.strip_prefix("harness/").is_some_and(valid_name)
        && base.len() >= 40
        && base.chars().all(|c| c.is_ascii_hexdigit())
        && Path::new(repo).is_absolute()
}

/// Removes what processes that are gone left: a worktree with nothing in
/// it, with its branch; a worktree's registration and branch when the
/// directory itself went (a temp cleaner). One with changes stays.
fn sweep(owners: &Path) {
    let Ok(entries) = std::fs::read_dir(owners) else { return };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        let [pid, repo, branch, base, dir] = lines[..] else { continue };
        // Only what the harness makes: its own branches, from a commit.
        if !valid_owner(repo, branch, base) || !Path::new(dir).is_absolute() || pid.parse().is_ok_and(alive) {
            continue;
        }
        let repo = Path::new(repo);
        let dir = Path::new(dir);
        if dir.exists() {
            // Constructed and dropped: its Drop removes it if it holds
            // nothing, and leaves it otherwise.
            let Ok(common) = common_dir(repo) else { continue };
            let tree = Worktree {
                repo: repo.to_path_buf(),
                dir: dir.to_path_buf(),
                workdir: dir.to_path_buf(),
                branch: branch.to_string(),
                base: base.to_string(),
                common,
                root: dir.parent().map(Path::to_path_buf).unwrap_or_default(),
            };
            drop(tree);
            continue;
        }
        // The directory is gone: prune its registration, and drop the
        // branch if it never moved (uncommitted work is gone with it).
        let _ = git_safe(repo, &["worktree", "prune"]);
        let unmoved = git_safe(repo, &["rev-list", "--count", &format!("{base}..{branch}")]).is_ok_and(|n| n == "0");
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
    command.args(["-C"]).arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0");
    let output = command.output().context("running git")?;
    if !output.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_string())
}

fn common_dir(repo: &Path) -> Result<PathBuf> {
    let path = PathBuf::from(git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    Ok(path.canonicalize().unwrap_or(path))
}

fn base_commit(repo: &Path, config: &Config) -> Result<String> {
    if matches!(config.base_ref, BaseRef::Default)
        && let Ok(short) = git(repo, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        && let Ok(sha) = git(repo, &["rev-parse", "--verify", &format!("{short}^{{commit}}")])
    {
        return Ok(sha);
    }
    git(repo, &["rev-parse", "HEAD"]).context("the repository has no commit to start a worktree from")
}

/// What a subagent left in its worktree.
#[derive(Debug, PartialEq)]
pub struct Changes {
    /// Files changed and not committed (`git status --porcelain` lines).
    pub files: usize,
    /// Commits on its branch since it started.
    pub commits: usize,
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
}

impl Worktree {
    /// A new worktree named `name` of the repository the working directory
    /// `cwd` is in, on a new branch `harness/<name>` from the configured
    /// base commit.
    pub fn create(cwd: &Path, name: &str) -> Result<Self> {
        if !valid_name(name) {
            bail!("worktree name `{name}` may use letters, digits, `-`, `_` and `.`, and may not start with `-`");
        }
        let repo = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).context("isolation: \"worktree\" needs a git repository")?);
        let repo = repo.canonicalize().unwrap_or(repo);
        let config = &settings().config;
        let base = base_commit(&repo, config)?;
        let common = common_dir(&repo)?;
        let inside = cwd.canonicalize().ok().and_then(|c| c.strip_prefix(&repo).ok().map(Path::to_path_buf));
        let root = root();
        migrate_old_owners();
        if let Some(owners) = owners() {
            sweep(&owners);
            let _ = std::fs::create_dir_all(owners);
        }
        let repo_name = repo.file_name().map_or("repo".into(), |name| name.to_string_lossy().into_owned());
        let dir = root.join(format!("{repo_name}-{name}"));
        let branch = format!("harness/{name}");
        std::fs::create_dir_all(&root).context("creating the worktrees directory")?;
        git(&repo, &["worktree", "add", "-b", &branch, &dir.display().to_string(), &base])?;
        let workdir = inside.map_or(dir.clone(), |inside| dir.join(inside));
        let tree = Self { repo, dir, workdir, branch, base, common, root };
        tree.mark();
        if let Err(e) = tree.prepare() {
            let _ = tree.remove();
            return Err(e);
        }
        Ok(tree)
    }

    /// Copies the included files and links the configured directories,
    /// then runs the setup commands.
    fn prepare(&self) -> Result<()> {
        std::fs::create_dir_all(&self.workdir)
            .with_context(|| format!("creating {}", self.workdir.display()))?;
        self.copy_included()?;
        self.link_directories()?;
        self.run_setup()
    }

    fn copy_included(&self) -> Result<()> {
        let mut patterns = settings().config.copy.clone();
        if let Ok(text) = std::fs::read_to_string(self.repo.join(".worktreeinclude")) {
            patterns.extend(text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).map(String::from));
        }
        if patterns.is_empty() {
            return Ok(());
        }
        let listed = git(&self.repo, &["ls-files", "--others", "--ignored", "--exclude-standard"])?;
        for rel in listed.lines().filter(|line| !line.is_empty()) {
            if !patterns.iter().any(|pattern| include_matches(pattern, rel)) {
                continue;
            }
            let source = self.repo.join(rel);
            let target = self.dir.join(rel);
            if target.symlink_metadata().is_ok() || !source.is_file() {
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::copy(&source, &target).with_context(|| format!("copying {rel} into the worktree"))?;
        }
        Ok(())
    }

    fn link_directories(&self) -> Result<()> {
        for name in &settings().config.symlink_directories {
            let relative = Path::new(name);
            if relative.is_absolute() || relative.components().any(|part| matches!(part, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
                bail!("worktree.symlink_directories: `{name}` must be a relative path inside the repository");
            }
            let source = self.repo.join(relative);
            let target = self.dir.join(relative);
            if !source.is_dir() || target.symlink_metadata().is_ok() {
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&source, &target).with_context(|| format!("linking {name} into the worktree"))?;
        }
        Ok(())
    }

    fn run_setup(&self) -> Result<()> {
        for command in &settings().config.setup {
            let status = Command::new("sh")
                .arg("-c")
                .arg(command)
                .current_dir(&self.dir)
                .env("HARNESS_WORKTREE", &self.dir)
                .env("HARNESS_WORKTREE_BRANCH", &self.branch)
                .env("HARNESS_MAIN_CHECKOUT", &self.repo)
                .status()
                .with_context(|| format!("running the worktree setup `{command}`"))?;
            if !status.success() {
                bail!("the worktree setup `{command}` failed ({status})");
            }
        }
        Ok(())
    }

    /// That the worktree's `.git` still names its place in the repository,
    /// and that place's `commondir` the repository: the subagent's commands
    /// could point either at a repository of their making, whose config
    /// would run programs when git looks at it here.
    fn check_link(&self) -> Result<()> {
        let link = std::fs::read_to_string(self.dir.join(".git")).context("reading the worktree's .git")?;
        let gitdir = link.trim().strip_prefix("gitdir: ").context("the worktree's .git is not a link")?;
        let gitdir = self.dir.join(gitdir);
        let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let home = gitdir.parent().filter(|p| p.file_name().is_some_and(|n| n == "worktrees")).and_then(Path::parent);
        if home.map(canonical) != Some(canonical(&self.common)) {
            bail!("its .git no longer points into {}", self.common.display());
        }
        let named = std::fs::read_to_string(gitdir.join("commondir")).context("reading the worktree's commondir")?;
        if canonical(&gitdir.join(named.trim_end_matches(['\n', '\r']))) != canonical(&self.common) {
            bail!("its commondir no longer names {}", self.common.display());
        }
        Ok(())
    }

    /// Records this process as the worktree's owner.
    fn mark(&self) {
        if let Some(file) = owner_file(&self.dir) {
            if let Some(parent) = file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let text = format!(
                "{}\n{}\n{}\n{}\n{}\n",
                std::process::id(),
                self.repo.display(),
                self.branch,
                self.base,
                self.dir.display()
            );
            let _ = std::fs::write(file, text);
        }
    }

    /// Makes it again after [`Worktree::remove`], on its branch, which
    /// was kept if it had commits.
    pub fn ensure(&self) -> Result<()> {
        if self.dir.exists() {
            self.check_link()?;
            return Ok(());
        }
        let dir = self.dir.display().to_string();
        match git(&self.repo, &["worktree", "add", &dir, &self.branch]) {
            Ok(_) => {}
            Err(_) => git(&self.repo, &["worktree", "add", "-b", &self.branch, &dir, &self.base]).map(drop)?,
        }
        self.mark();
        if let Err(e) = self.prepare() {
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
        let count = git(&self.repo, &["rev-list", "--count", &format!("{}..{}", self.base, self.branch)])?;
        Ok(count.trim().parse().unwrap_or(0))
    }

    fn rev_list_count(&self, range: &str) -> Result<usize> {
        let count = git(&self.dir, &["rev-list", "--count", range])?;
        Ok(count.trim().parse().unwrap_or(0))
    }

    /// The branch (or detached commit) the worktree is on now: the
    /// subagent may have checked out another one.
    pub fn branch_now(&self) -> String {
        self.head().map(|(_, reference)| reference).unwrap_or_else(|_| self.branch.clone())
    }

    /// What a task's or subagent's progress says about this worktree.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "branch": self.branch_now(),
            "dir": self.dir.display().to_string(),
            "exists": self.dir.exists(),
        })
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
        git(&self.repo, &["worktree", "remove", "--force", &self.dir.display().to_string()])?;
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
        matches!(self.changes(), Ok(Changes { files: 0, commits: 0 })) && self.remove().is_ok()
    }

    /// Where the worktree is, for a parent whose subagent stopped in it.
    pub fn whereabouts(&self) -> String {
        let branch = self.head().map(|(label, _)| label).unwrap_or_else(|_| format!("branch `{}`", self.branch));
        format!(
            "Its git worktree, {}, on {branch}, stays as it is; message_agent continues it there.",
            self.dir.display(),
        )
    }

    /// Settles the worktree after a run: removed if the subagent left
    /// nothing in it (unless `keep` says background commands still run
    /// there), else kept, with what the parent is told about it.
    pub fn settle(&self, keep: bool) -> String {
        match self.changes() {
            Ok(Changes { files: 0, commits: 0 }) => {
                if keep {
                    return format!(
                        "It worked in a git worktree of its own, {}, and changed nothing there; the worktree is \
                         kept while background commands from the subagent are still running there.",
                        self.dir.display()
                    );
                }
                match self.remove() {
                    Ok(()) => "It worked in a git worktree of its own and changed nothing there; the worktree was removed.".into(),
                    Err(e) => format!("It worked in a git worktree of its own, {}, and changed nothing there ({e:#}).", self.dir.display()),
                }
            }
            Ok(Changes { files, commits }) => {
                let (label, merge_ref) = self.head().unwrap_or_else(|_| (format!("branch `{}`", self.branch), self.branch.clone()));
                let switched = merge_ref != self.branch;
                let own = if switched { self.rev_list_count(&format!("HEAD..{}", self.branch)).unwrap_or(0) } else { 0 };
                let switched_note = if switched { format!(" It switched from `{}` to {label}.", self.branch) } else { String::new() };
                let own_note = if switched && own > 0 {
                    format!(" The branch `{}` has {own} {} of its own; check it too.", self.branch, plural(own, "commit"))
                } else {
                    String::new()
                };
                let untracked = git(&self.dir, &["ls-files", "--others", "--exclude-standard"]).map(|s| s.lines().filter(|l| !l.is_empty()).count()).unwrap_or(0);
                let untracked_note = if untracked > 0 {
                    format!(
                        " {untracked} of them are untracked; `git diff` does not show those, so copy them or commit them in the worktree."
                    )
                } else {
                    String::new()
                };
                let kept = if keep { " Background commands from the subagent are still running in it." } else { "" };
                format!(
                    "It worked in a git worktree of its own, {dir}, on {label} (from {base}), and left {files} changed {files_word} and {commits} {commits_word} there.{switched_note}{own_note} Its changes are not in your working directory: review them with `git -C {dir} status` and `git -C {dir} diff {base}`, then bring over what you want (commit them in the worktree first: `git -C {dir} add -A && git -C {dir} commit -m <message>`, then `git merge {merge_ref}`, or copy untracked files by hand), and remove the worktree with `git worktree remove {dir}` when done.{untracked_note}{kept}",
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
            Err(e) => format!("It worked in a git worktree of its own, {}; what it left there is unknown ({e:#}).", self.dir.display()),
        }
    }

    fn isolation(&self) -> Isolation {
        Isolation {
            worktree: self.dir.canonicalize().unwrap_or_else(|_| self.dir.clone()),
            root: self.root.canonicalize().unwrap_or_else(|_| self.root.clone()),
            repo: self.repo.canonicalize().unwrap_or_else(|_| self.repo.clone()),
            common: self.common.canonicalize().unwrap_or_else(|_| self.common.clone()),
            owners: owners().and_then(|dir| dir.canonicalize().ok()),
        }
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { one.to_string() } else { format!("{one}s") }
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
        [self.repo.as_path(), self.root.as_path()].into_iter().chain(self.owners.as_deref())
    }

    fn blocked_message(&self, action: &str) -> String {
        format!("This subagent works in a git worktree of its own ({}); {action}", self.worktree.display())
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

/// Runs `future` (a worktree subagent's turn) with its files, commands and
/// tool checks confined to its worktree: `workdir` resolves its relative
/// paths there, and the sandbox, when on, may write there and its git
/// metadata but not the main checkout or another worktree.
pub async fn scope<F: Future>(tree: &Worktree, future: F) -> F::Output {
    scope_isolated(tree.isolation(), tree.workdir.clone(), future).await
}

/// The same for a worktree context a subagent inherited from its parent.
pub async fn scope_isolated<F: Future>(isolation: Isolation, workdir: PathBuf, future: F) -> F::Output {
    let sandbox = crate::security::sandbox::for_worktree(&isolation.worktree, &isolation.root, &isolation.repo, &isolation.common);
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
    let Some(isolation) = isolation() else { return Ok(()) };
    let path = if path.is_absolute() { path.to_path_buf() } else { workdir::get().join(path) };
    if under(&isolation.worktree, &path) || !isolation.forbidden_roots().any(|root| under(root, &path)) {
        return Ok(());
    }
    Err(isolation.blocked_message("writing to the main checkout or another worktree is blocked. Use the worktree's path instead."))
}

/// Checks a bash command for directories it moves into or points git at
/// outside the worktree. Best effort: the shell's own commands are also
/// guarded when they run.
pub fn check_command(command: &str) -> Result<(), String> {
    let Some(isolation) = isolation() else { return Ok(()) };
    check_shell_command(command, &isolation, 0)
}

fn check_shell_command(command: &str, isolation: &Isolation, depth: usize) -> Result<(), String> {
    if depth > 4 {
        return Ok(());
    }
    let Some(parts) = shell::commands(command) else { return Ok(()) };
    for part in parts {
        let stripped = shell::strip_wrappers(part, false);
        let Some(words) = shell::plain_words(stripped) else { continue };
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
                while at < words.len() && (words[at].text.starts_with('-') || words[at].text.contains('=')) {
                    if let Some((name, value)) = words[at].text.split_once('=') {
                        check_env(name, value, isolation)?;
                    }
                    at += 1;
                }
                continue;
            }
            break;
        }
        let Some((first, rest)) = words.get(at).map(|word| (&word.text, &words[at + 1..])) else { continue };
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
        "GIT_DIR" | "GIT_WORK_TREE" | "GIT_COMMON_DIR" | "GIT_INDEX_FILE" | "GIT_OBJECT_DIRECTORY" => check_path(value, isolation),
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

fn check_inner_shell(args: &[shell::Word], isolation: &Isolation, depth: usize) -> Result<(), String> {
    let mut rest = args.iter();
    while let Some(word) = rest.next() {
        if word.text == "--" {
            break;
        }
        if word.text == "--command" || word.text == "-c" || (word.text.starts_with('-') && !word.text.starts_with("--") && word.text.contains('c')) {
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
        if let Some(value) = text.strip_prefix("--git-dir=").or_else(|| text.strip_prefix("--work-tree=")) {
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
        if path.is_absolute() { path } else { isolation.worktree.join(path) }
    };
    if under(&isolation.worktree, &path) || !isolation.forbidden_roots().any(|root| under(root, &path)) {
        return Ok(());
    }
    Err(isolation.blocked_message("changing to or pointing git at the main checkout or another worktree is blocked."))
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

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            (p, t) = (p + 1, t + 1);
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((s, from)) = star {
            star = Some((s, from + 1));
            (p, t) = (s + 1, from + 1);
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

impl Drop for Worktree {
    fn drop(&mut self) {
        self.discard_if_unchanged();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(dir.path()).args(args).output().unwrap().status.success(), "{args:?}");
        run(&["init", "-q"]);
        run(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "start"]);
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        dir
    }

    #[test]
    fn creates_settles_and_removes_worktrees() {
        let repo = repo();
        let name = format!("test-{}", std::process::id());
        let tree = Worktree::create(&repo.path().join("sub"), &name).unwrap();
        assert!(tree.dir.join(".git").exists());
        assert!(tree.workdir.ends_with("sub"), "the same subdirectory: {}", tree.workdir.display());
        assert_eq!(tree.changes().unwrap(), Changes { files: 0, commits: 0 });
        assert!(tree.settle(false).contains("changed nothing"));
        assert!(!tree.dir.exists());
        tree.ensure().unwrap();
        std::fs::write(tree.dir.join("new.txt"), "x").unwrap();
        let note = tree.settle(false);
        assert!(note.contains("left 1 changed file and 0 commits") && note.contains(&tree.branch), "{note}");
        assert!(tree.dir.exists(), "kept with its changes");
        let dir = tree.dir.clone();
        drop(tree);
        assert!(dir.exists(), "kept when let go of, with its changes");
        git(repo.path(), &["worktree", "remove", "--force", &dir.display().to_string()]).unwrap();
        assert!(Worktree::create(&std::env::temp_dir(), "x").unwrap_err().to_string().contains("git repository"));
    }

    #[test]
    fn worktrees_left_by_a_process_that_is_gone_are_swept() {
        let repo = repo();
        let dead = {
            let mut child = Command::new("true").spawn().unwrap();
            let pid = child.id();
            child.wait().unwrap();
            pid
        };
        let orphan = |name: &str| {
            let tree = Worktree::create(repo.path(), &format!("{name}-{}", std::process::id())).unwrap();
            let file = owner_file(&tree.dir).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, text.replacen(&std::process::id().to_string(), &dead.to_string(), 1)).unwrap();
            let kept = (tree.dir.clone(), tree.branch.clone(), file);
            std::mem::forget(tree);
            kept
        };
        let (empty, empty_branch, empty_owner) = orphan("test-sweep-empty");
        let (changed, _, _) = orphan("test-sweep-changed");
        std::fs::write(changed.join("work.txt"), "x").unwrap();
        let (gone, gone_branch, gone_owner) = orphan("test-sweep-gone");
        std::fs::remove_dir_all(&gone).unwrap();
        let live = Worktree::create(repo.path(), &format!("test-sweep-live-{}", std::process::id())).unwrap();

        sweep(&owners().unwrap());
        assert!(!empty.exists() && !empty_owner.exists(), "nothing in it");
        assert!(changed.exists(), "its changes are kept");
        assert!(live.dir.exists(), "its process is running");
        assert!(!gone_owner.exists());
        let branches = git(repo.path(), &["branch", "--list", "harness/*"]).unwrap();
        assert!(!branches.contains(&empty_branch) && !branches.contains(&gone_branch), "{branches}");
        assert!(!git(repo.path(), &["worktree", "list"]).unwrap().contains(&gone.display().to_string()), "pruned");
        git(repo.path(), &["worktree", "remove", "--force", &changed.display().to_string()]).unwrap();
        let _ = std::fs::remove_file(owner_file(&changed).unwrap());
        drop(live);
    }

    #[test]
    fn a_worktree_pointed_elsewhere_is_left_alone() {
        let (repo, other) = (repo(), repo());
        let tree = Worktree::create(repo.path(), &format!("test-link-{}", std::process::id())).unwrap();
        std::fs::write(tree.dir.join(".git"), format!("gitdir: {}\n", other.path().join(".git").display())).unwrap();
        assert!(format!("{:#}", tree.changes().unwrap_err()).contains("no longer points"));
        assert!(!tree.discard_if_unchanged(), "kept, and git not run in it");
        let dir = tree.dir.clone();
        drop(tree);
        std::fs::remove_dir_all(&dir).unwrap();
        git(repo.path(), &["worktree", "prune"]).unwrap();
    }

    #[test]
    fn a_worktree_whose_commondir_names_another_repository_is_left_alone() {
        let (repo, other) = (repo(), repo());
        let tree = Worktree::create(repo.path(), &format!("test-common-{}", std::process::id())).unwrap();
        assert_eq!(tree.changes().unwrap().files, 0);
        let link = std::fs::read_to_string(tree.dir.join(".git")).unwrap();
        let commondir = PathBuf::from(link.trim().strip_prefix("gitdir: ").unwrap()).join("commondir");
        let kept = std::fs::read_to_string(&commondir).unwrap();
        std::fs::write(&commondir, format!("{}\n", other.path().join(".git").display())).unwrap();
        assert!(format!("{:#}", tree.changes().unwrap_err()).contains("commondir no longer names"));
        assert!(!tree.discard_if_unchanged(), "kept, and git not run in it");
        std::fs::write(&commondir, kept).unwrap();
    }

    #[test]
    fn one_let_go_of_with_nothing_in_it_is_removed() {
        let repo = repo();
        let tree = Worktree::create(repo.path(), &format!("test-drop-{}", std::process::id())).unwrap();
        let (dir, branch) = (tree.dir.clone(), tree.branch.clone());
        drop(tree);
        assert!(!dir.exists());
        assert!(git(repo.path(), &["branch", "--list", &branch]).unwrap().is_empty(), "its branch went too");
    }

    #[test]
    fn a_branch_switch_does_not_lose_the_worktree_branch() {
        let repo = repo();
        let tree = Worktree::create(repo.path(), &format!("test-switch-{}", std::process::id())).unwrap();
        git(&tree.dir, &["checkout", "-q", "-b", "side"]).unwrap();
        std::fs::write(tree.dir.join("new.txt"), "x").unwrap();
        git(&tree.dir, &["add", "new.txt"]).unwrap();
        git(&tree.dir, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "side"]).unwrap();
        let note = tree.settle(false);
        assert!(note.contains("It switched from") && note.contains("branch `side`"), "{note}");
        assert!(tree.dir.exists());
        assert!(!git(repo.path(), &["branch", "--list", &tree.branch]).unwrap().is_empty(), "the started branch is kept");
    }

    #[test]
    fn a_worktree_with_background_commands_still_running_is_kept() {
        let repo = repo();
        let tree = Worktree::create(repo.path(), &format!("test-busy-{}", std::process::id())).unwrap();
        let note = tree.settle(true);
        assert!(tree.dir.exists());
        assert!(note.contains("kept while background commands"), "{note}");
    }

    #[test]
    fn includes_match_names_and_paths() {
        assert!(include_matches(".env", ".env"));
        assert!(include_matches(".env.*", "config/.env.local"));
        assert!(include_matches("config/*.json", "config/a.json"));
        assert!(!include_matches("config/*.json", "src/a.json"));
        assert!(include_matches("cache/", "cache/x/y"));
    }

    #[test]
    fn parses_the_cli_worktree_flag() {
        let args = |values: &[&str]| values.iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_flag(args(&["--worktree=pay", "hi"])).unwrap(), (Some(Some("pay".into())), args(&["hi"])));
        assert_eq!(parse_flag(args(&["--worktree", "hi"])).unwrap(), (Some(None), args(&["hi"])));
        assert_eq!(parse_flag(args(&["hi"])).unwrap(), (None, args(&["hi"])));
        assert!(parse_flag(args(&["--worktree=a", "--worktree=b"])).is_err());
        assert!(parse_flag(args(&["--worktree="])).is_err());
    }

    #[tokio::test]
    async fn a_worktree_subagent_cannot_write_the_main_checkout_or_another_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worktrees");
        let main = dir.path().join("main");
        let worktree = root.join("main-tree");
        let isolation = Isolation {
            worktree: worktree.clone(),
            root: root.clone(),
            repo: main.clone(),
            common: main.join(".git"),
            owners: None,
        };
        ISOLATION
            .scope(isolation, async {
                assert!(check_write(&worktree.join("src/a.rs")).is_ok());
                assert!(check_write(&main.join("src/a.rs")).is_err());
                assert!(check_write(&root.join("other-tree/a.rs")).is_err());
                assert!(check_command(&format!("cd {} && ls", main.display())).is_err());
                assert!(check_command(&format!("git -C {} status", main.display())).is_err());
                assert!(check_command(&format!("git -C {} status", worktree.display())).is_ok());
                assert!(check_command("cd /tmp && ls").is_ok());
                assert!(bash_command("true").unwrap().contains("__harness_worktree_bad"));
            })
            .await;
    }

    #[tokio::test]
    async fn the_bash_guard_refuses_to_move_into_the_main_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worktrees");
        let main = dir.path().join("main");
        let worktree = root.join("main-tree");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let isolation = Isolation {
            worktree: worktree.clone(),
            root: root.clone(),
            repo: main.clone(),
            common: main.join(".git"),
            owners: None,
        };
        let run = |command: String| {
            let output = Command::new("bash")
                .arg("-c")
                .arg(command)
                .current_dir(&worktree)
                .output()
                .unwrap();
            (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned())
        };
        ISOLATION
            .scope(isolation, async {
                let blocked = run(bash_command(&format!("cd {} && pwd", main.display())).unwrap());
                assert!(!blocked.0, "cd into the main checkout must fail");
                let inside = run(bash_command(&format!("cd {} && pwd -P", worktree.display())).unwrap());
                assert!(inside.0 && inside.1.trim() == real(&worktree).display().to_string(), "{inside:?}");
                let child = run(bash_command(&format!("bash -c 'cd {} && pwd'", main.display())).unwrap());
                assert!(!child.0, "a child bash gets the same guard");
            })
            .await;
    }
}
