//! OS sandbox for the commands the model runs.
//!
//! When enabled (`--sandbox`, `HARNESS_SANDBOX=1` or `"enabled": true` in
//! the settings file's `sandbox` section), `bash` commands and `grep` searches run in
//! Seatbelt (`sandbox-exec`) on macOS or bubblewrap (`bwrap`) on Linux:
//!
//! - everything is readable except the `deny_read` paths;
//! - writes are allowed under the working directory, the temp directories
//!   and the `allow_write` paths, but never to the config in the working
//!   directory that runs code outside the sandbox later ([`PROTECTED`]);
//! - the network is limited to loopback unless `network` is true.
//!
//! The `read` and `write` tools check the same rules themselves. The config
//! comes only from the user's settings file (`settings.rs`), so a repository
//! cannot loosen it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::hash::BuildHasher;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::util::expand_env;

/// Paths in the working directory that stay read-only, and what stands in
/// for each on Linux while it does not exist: the harness's and Claude
/// Code's config, and git's hooks and config (which can name commands for
/// git to run), with `commondir`, which names the repository whose config
/// git reads.
const PROTECTED: [(&str, StandIn); 7] = [
    (".harness", StandIn::Dir),
    (".claude", StandIn::Dir),
    (".mcp.json", StandIn::File),
    (".git/hooks", StandIn::Dir),
    (".git/config", StandIn::File),
    (".git/config.worktree", StandIn::File),
    (".git/commondir", StandIn::Here),
];

/// What a `commondir` stand-in holds: the directory it is in, which is what
/// git takes when there is none. An empty one would stop git.
const HERE: &[u8] = b".\n";

/// The same files in the git directory of each of the repository's linked
/// worktrees, `.git/worktrees/<id>/`, which git reads when it runs there.
/// Their `commondir` always exists (`.` there would name the wrong
/// repository).
const WORKTREE_PROTECTED: [(&str, StandIn); 2] = [
    ("config.worktree", StandIn::File),
    ("commondir", StandIn::Nothing),
];

/// Devices that commands write to as a matter of course.
const SEATBELT_DEVICES: &str = r#"(allow file-write* (literal "/dev/null") (literal "/dev/zero") (literal "/dev/dtracehelper") (regex #"^/dev/fd/"))"#;

const SEATBELT_LOOPBACK: &str = r#"(deny network*)
(allow network-bind network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
"#;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub enabled: Option<bool>,
    #[serde(default)]
    network: bool,
    #[serde(default)]
    allow_write: Vec<String>,
    #[serde(default)]
    deny_read: Vec<String>,
    /// Whether `bash` runs without asking in the permission modes that
    /// ask, since the sandbox contains it. Default: true.
    auto_allow_bash: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Backend {
    Seatbelt,
    Bubblewrap,
}

impl Backend {
    fn native() -> Result<Self> {
        match std::env::consts::OS {
            "macos" => Ok(Self::Seatbelt),
            "linux" => Ok(Self::Bubblewrap),
            os => bail!("the sandbox supports macOS and Linux, not {os}"),
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Seatbelt => "sandbox-exec",
            Self::Bubblewrap => "bwrap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Access {
    Write,
    /// Readable only.
    ReadOnly {
        stand_in: StandIn,
    },
    Hidden,
    /// A directory that cannot be renamed or removed, so the read-only
    /// paths under it stay where they are; its contents follow the rules
    /// above it.
    Pinned,
}

/// What bwrap mounts for a read-only path that does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq)]
enum StandIn {
    Dir,
    File,
    /// Nothing, leaving the path unprotected until it exists.
    Nothing,
    /// A file holding [`HERE`], which [`Sandbox::command`] puts in place on
    /// the host before bwrap starts: bwrap's own stand-in would be empty,
    /// and git outside the sandbox reads it meanwhile.
    Here,
}

/// Each rule covers its path and everything under it; the deepest rule
/// that covers a path decides.
#[derive(Debug, Clone, PartialEq)]
struct Rule {
    path: PathBuf,
    access: Access,
}

#[derive(Debug, Clone)]
pub struct Sandbox {
    backend: Backend,
    cwd: PathBuf,
    network: bool,
    /// Sorted from shallow to deep, so later rules take precedence, as in
    /// a Seatbelt profile and the order of bwrap's mounts.
    rules: Vec<Rule>,
    auto_allow_bash: bool,
    /// How long starting `true` in it took at startup: what the sandbox
    /// adds to each command.
    startup: Duration,
}

static ACTIVE: OnceLock<Sandbox> = OnceLock::new();

/// Runtime information for clients. Paths and protected file names remain
/// private to the runtime and do not enter this status object.
#[derive(Debug, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub backend: Option<&'static str>,
    pub network: &'static str,
    pub startup_ms: Option<u128>,
}

pub fn status() -> Status {
    describe_status(active())
}

fn describe_status(sandbox: Option<&Sandbox>) -> Status {
    match sandbox {
        Some(sandbox) => Status {
            enabled: true,
            backend: Some(match sandbox.backend {
                Backend::Seatbelt => "seatbelt",
                Backend::Bubblewrap => "bubblewrap",
            }),
            network: if sandbox.network {
                "allowed"
            } else {
                "loopback"
            },
            startup_ms: Some(sandbox.startup.as_millis()),
        },
        None => Status {
            enabled: false,
            backend: None,
            network: "unrestricted",
            startup_ms: None,
        },
    }
}

tokio::task_local! {
    /// The sandbox a worktree subagent runs under: the process's sandbox,
    /// with writes confined to its worktree and the repository metadata
    /// that git needs.
    static SCOPED: &'static Sandbox;
}

/// The sandbox, if it is on.
pub fn active() -> Option<&'static Sandbox> {
    if let Ok(scoped) = SCOPED.try_with(|sandbox| *sandbox) {
        return Some(scoped);
    }
    ACTIVE.get()
}

/// Runs `future` under `sandbox`, for a worktree subagent.
pub async fn scope<F: std::future::Future>(sandbox: &'static Sandbox, future: F) -> F::Output {
    SCOPED.scope(sandbox, future).await
}

/// The sandbox for one worktree subagent, cached by its worktree: writes
/// may reach that worktree and the repository's git metadata, and not the
/// main checkout or another worktree.
pub fn for_worktree(
    worktree: &Path,
    root: &Path,
    repo: &Path,
    common: &Path,
) -> Option<&'static Sandbox> {
    let base = ACTIVE.get()?;
    let key = resolve(worktree);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, &'static Sandbox>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sandbox) = cache.get(&key) {
        return Some(*sandbox);
    }
    let sandbox: &'static Sandbox =
        Box::leak(Box::new(base.confined(worktree, root, repo, common)));
    cache.insert(key, sandbox);
    Some(sandbox)
}

/// Takes `--sandbox` and `--no-sandbox` out of the command line.
pub fn parse_flag(args: Vec<String>) -> (Option<bool>, Vec<String>) {
    crate::util::take_toggle(args, "--sandbox", "--no-sandbox")
}

/// Turns the sandbox on if the flag, else `HARNESS_SANDBOX`, else the
/// config says so, and checks that it works here.
pub async fn init(flag: Option<bool>, config: &Config) -> Result<Option<&'static Sandbox>> {
    let env = std::env::var("HARNESS_SANDBOX")
        .ok()
        .filter(|v| !v.is_empty());
    let from_env = match env.as_deref() {
        None => None,
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        Some(other) => bail!("HARNESS_SANDBOX must be 1 or 0, not `{other}`"),
    };
    if flag.or(from_env) == Some(false) {
        return Ok(None);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if !flag.or(from_env).or(config.enabled).unwrap_or(false) {
        return Ok(None);
    }
    let cwd = std::env::current_dir().context("finding the working directory")?;
    let mut sandbox = Sandbox::new(Backend::native()?, &cwd, home.as_deref(), config);
    // Worktrees live outside the working directory (under ~/.harness by
    // default) and are the main agent's to manage; the ownership files are
    // not for commands to touch.
    let (worktree_root, worktree_owners) = crate::subagent::worktree::sandbox_paths();
    sandbox.add_rule(&worktree_root, Access::Write);
    if let Some(owners) = worktree_owners {
        sandbox.add_rule(&owners, Access::Hidden);
    }
    sandbox.startup = sandbox.probe().await?;
    Ok(Some(ACTIVE.get_or_init(|| sandbox)))
}

impl Sandbox {
    fn new(backend: Backend, cwd: &Path, home: Option<&Path>, config: &Config) -> Self {
        let cwd = resolve(cwd);
        let mut rules = Vec::new();
        let mut add = |path: &Path, access| {
            rules.push(Rule {
                path: resolve(path),
                access,
            })
        };

        add(&cwd, Access::Write);
        for dir in temp_dirs() {
            add(&dir, Access::Write);
        }
        for path in &config.allow_write {
            add(&expand_path(path, home, &cwd), Access::Write);
        }
        for (name, stand_in) in PROTECTED {
            let path = cwd.join(name);
            // `.git/...` only in a repository, so `git init` still works
            // elsewhere.
            if !path.parent().is_some_and(Path::is_dir) {
                continue;
            }
            for between in path.ancestors().skip(1).take_while(|a| *a != cwd) {
                add(between, Access::Pinned);
            }
            add(&path, Access::ReadOnly { stand_in });
        }
        for path in &config.deny_read {
            add(&expand_path(path, home, &cwd), Access::Hidden);
        }
        // The sockets and tokens of the Chrome bridge: commands reach the
        // browser only through the `chrome_*` tools and their permissions.
        if let Some(run) = home.map(|home| home.join(".harness/chrome/run")) {
            add(&run, Access::Hidden);
        }
        if let Some(home) = home {
            add(&home.join(".harness/oauth"), Access::Hidden);
            add(&home.join(".harness/runtime-processes"), Access::Hidden);
            add(&home.join(".harness/data.runtime-locks"), Access::Hidden);
            add(&home.join(".harness/plugins/secrets.json"), Access::Hidden);
        }

        let mut unique: Vec<Rule> = Vec::new();
        for rule in rules {
            if !unique.contains(&rule) {
                unique.push(rule);
            }
        }
        unique.sort_by_key(|r| r.path.components().count());
        let auto_allow_bash = config.auto_allow_bash.unwrap_or(true);
        Self {
            backend,
            cwd,
            network: config.network,
            rules: unique,
            auto_allow_bash,
            startup: Duration::ZERO,
        }
    }

    fn add_rule(&mut self, path: &Path, access: Access) {
        let path = resolve(path);
        self.rules.retain(|rule| rule.path != path);
        self.rules.push(Rule { path, access });
        self.rules
            .sort_by_key(|rule| rule.path.components().count());
    }

    /// The same sandbox for a worktree subagent: its worktree, and the
    /// shared git metadata it needs to commit, may be written; the main
    /// checkout and every other worktree may not.
    fn confined(&self, worktree: &Path, root: &Path, repo: &Path, common: &Path) -> Sandbox {
        let mut sandbox = self.clone();
        sandbox.add_rule(
            repo,
            Access::ReadOnly {
                stand_in: StandIn::Nothing,
            },
        );
        sandbox.add_rule(
            root,
            Access::ReadOnly {
                stand_in: StandIn::Nothing,
            },
        );
        sandbox.add_rule(worktree, Access::Write);
        sandbox.add_rule(common, Access::Write);
        sandbox.protect_git(common);
        sandbox
    }

    /// The repository's own git metadata that runs programs or names what
    /// git reads, including the metadata of its linked worktrees.
    fn protect_git(&mut self, common: &Path) {
        let git = resolve(common);
        self.add_rule(
            &git.join("hooks"),
            Access::ReadOnly {
                stand_in: StandIn::Dir,
            },
        );
        self.add_rule(
            &git.join("config"),
            Access::ReadOnly {
                stand_in: StandIn::File,
            },
        );
        self.add_rule(
            &git.join("config.worktree"),
            Access::ReadOnly {
                stand_in: StandIn::File,
            },
        );
        self.add_rule(
            &git.join("commondir"),
            Access::ReadOnly {
                stand_in: StandIn::Here,
            },
        );
        self.add_rule(
            &git.join("index"),
            Access::ReadOnly {
                stand_in: StandIn::Nothing,
            },
        );
        self.add_rule(
            &git.join("HEAD"),
            Access::ReadOnly {
                stand_in: StandIn::Nothing,
            },
        );
        let worktrees = git.join("worktrees");
        let Ok(entries) = std::fs::read_dir(&worktrees) else {
            return;
        };
        self.add_rule(&worktrees, Access::Pinned);
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let dir = entry.path();
            for (name, stand_in) in WORKTREE_PROTECTED {
                self.add_rule(&dir.join(name), Access::ReadOnly { stand_in });
            }
            self.add_rule(&dir, Access::Pinned);
        }
    }

    /// Runs `true` in the sandbox, to fail at startup rather than on every
    /// command; returns how long it took.
    async fn probe(&self) -> Result<Duration> {
        let program = self.backend.program();
        let started = Instant::now();
        let output = match self.command("true", [""; 0]) {
            Ok((mut command, _guard)) => command.output().await,
            Err(e) => Err(e),
        };
        let output = match output {
            Ok(o) => o,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && self.backend == Backend::Bubblewrap =>
            {
                bail!(
                    "the sandbox needs bubblewrap: install it (`apt install bubblewrap`, `dnf install bubblewrap`)"
                )
            }
            Err(e) => return Err(e).with_context(|| format!("running {program}")),
        };
        if output.status.success() {
            return Ok(started.elapsed());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let hint = match self.backend {
            Backend::Seatbelt => "",
            Backend::Bubblewrap => {
                " (bwrap needs unprivileged user namespaces; containers often lack them, and on \
                 Ubuntu 24.04+ AppArmor must allow bwrap)"
            }
        };
        bail!(
            "{program} cannot start a sandbox here{hint}: {}",
            stderr.trim()
        )
    }

    /// Builds `program args` to run in the sandbox. It starts a new session,
    /// so it has no terminal to read from or type into, and leads its own
    /// process group. Keep the [`Guard`] until the process has exited.
    pub fn command<S: AsRef<OsStr>>(
        &self,
        program: &str,
        args: impl IntoIterator<Item = S>,
    ) -> std::io::Result<(Command, Guard)> {
        // The sandbox program would report a missing command as the
        // command's own failure.
        let program = find_program(program).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{program} not found on PATH"),
            )
        })?;
        let (sandbox_args, guard) = match self.backend {
            Backend::Seatbelt => (self.seatbelt_args(), Guard(false)),
            Backend::Bubblewrap => {
                let mut placeholders = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
                placeholders.running += 1;
                for path in self.put_here_stand_ins() {
                    if !placeholders.paths.contains(&path) {
                        placeholders.paths.push(path);
                    }
                }
                (self.bwrap_args(&mut placeholders.paths), Guard(true))
            }
        };
        let mut command = Command::new(self.backend.program());
        command.args(sandbox_args).arg("--").arg(program).args(args);
        // SAFETY: setsid is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok((command, guard))
    }

    fn seatbelt_args(&self) -> Vec<OsString> {
        let mut profile =
            format!("(version 1)\n(allow default)\n(deny file-write*)\n{SEATBELT_DEVICES}\n");
        // Paths go in as parameters, so they need no quoting.
        let mut params: Vec<OsString> = Vec::new();
        let mut param = |path: &Path| {
            let key = format!("P{}", params.len());
            let mut define = OsString::from(format!("{key}="));
            define.push(path);
            params.push(define);
            format!("(param \"{key}\")")
        };
        for rule in self.rules().iter() {
            let p = param(&rule.path);
            profile.push_str(&match rule.access {
                Access::Write => format!("(allow file-read* file-write* (subpath {p}))\n"),
                Access::ReadOnly { .. } => {
                    format!("(allow file-read* (subpath {p}))\n(deny file-write* (subpath {p}))\n")
                }
                Access::Hidden => format!("(deny file-read* file-write* (subpath {p}))\n"),
                Access::Pinned => format!("(deny file-write* (literal {p}))\n"),
            });
        }
        if !self.network {
            profile.push_str(SEATBELT_LOOPBACK);
        }
        let mut args = vec![OsString::from("-p"), profile.into()];
        for define in params {
            args.push("-D".into());
            args.push(define);
        }
        args
    }

    /// Puts a file holding [`HERE`] at each missing read-only path that
    /// stands in so, for bwrap to mount read-only like any file that exists;
    /// returns them, and those a run killed before it removed them left,
    /// to remove after. Made under a name sandboxed commands cannot guess
    /// (they can write where it is made) and linked into place, so git
    /// never finds it empty and a file made meanwhile is never replaced.
    /// Where it cannot be made (no hard links), the path stays open.
    fn put_here_stand_ins(&self) -> Vec<PathBuf> {
        // Only a file of its own holding `HERE`, not a link to one.
        let is_stand_in = |path: &Path| {
            path.symlink_metadata().is_ok_and(|m| m.is_file())
                && std::fs::read(path).is_ok_and(|c| c == HERE)
        };
        let mut made = Vec::new();
        for rule in self.rules.iter().filter(|r| {
            r.access
                == Access::ReadOnly {
                    stand_in: StandIn::Here,
                }
        }) {
            let path = &rule.path;
            if path.symlink_metadata().is_err() && path.parent().is_some_and(Path::is_dir) {
                let random = std::hash::RandomState::new()
                    .hash_one((std::process::id(), std::time::SystemTime::now()));
                let temp = path.with_extension(format!("harness-{random:016x}"));
                let written = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, HERE));
                if written.is_ok() {
                    let _ = std::fs::hard_link(&temp, path);
                }
                let _ = std::fs::remove_file(&temp);
            }
            if is_stand_in(path) {
                made.push(path.clone());
            }
        }
        made
    }

    /// bwrap's options. A read-only path that does not exist yet gets an
    /// empty stand-in, which bwrap creates on the host as a mount point;
    /// it is added to `placeholders` to be removed afterwards.
    fn bwrap_args(&self, placeholders: &mut Vec<PathBuf>) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "--die-with-parent",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]
        .map(OsString::from)
        .to_vec();
        if !self.network {
            args.push("--unshare-net".into());
        }
        let mut mount = |op: &str, from: &Path, to: &Path| {
            args.push(op.into());
            if !from.as_os_str().is_empty() {
                args.push(from.into());
            }
            args.push(to.into());
        };
        let none = Path::new("");
        for Rule { path, access } in self.rules().iter() {
            let exists = path.symlink_metadata().ok();
            match (access, exists) {
                // A mount point cannot be renamed or removed.
                (Access::Write | Access::Pinned, Some(_)) => mount("--bind", path, path),
                (Access::ReadOnly { .. }, Some(_)) => mount("--ro-bind", path, path),
                (Access::ReadOnly { stand_in }, None)
                    if matches!(stand_in, StandIn::Dir | StandIn::File)
                        && path.parent().is_some_and(Path::is_dir) =>
                {
                    if *stand_in == StandIn::Dir {
                        mount("--tmpfs", none, path);
                        mount("--remount-ro", none, path);
                    } else {
                        mount("--ro-bind", Path::new("/dev/null"), path);
                    }
                    if !placeholders.contains(path) {
                        placeholders.push(path.clone());
                    }
                }
                (Access::Hidden, Some(meta)) if meta.is_dir() => {
                    mount("--tmpfs", none, path);
                    mount("--remount-ro", none, path);
                }
                (Access::Hidden, Some(_)) => mount("--ro-bind", Path::new("/dev/null"), path),
                _ => {}
            }
        }
        args.push("--chdir".into());
        args.push(self.cwd.clone().into());
        args
    }

    /// The rules, with those for the repository's linked worktrees as they
    /// are now (`WORKTREE_PROTECTED`). Their directories are pinned, so a
    /// command cannot put one of its making in their place; removing a
    /// worktree (`git worktree remove`) is left to commands outside it.
    fn rules(&self) -> Cow<'_, [Rule]> {
        let worktrees = self.cwd.join(".git/worktrees");
        let Ok(entries) = std::fs::read_dir(&worktrees) else {
            return Cow::Borrowed(&self.rules);
        };
        let mut rules = self.rules.clone();
        rules.push(Rule {
            path: worktrees,
            access: Access::Pinned,
        });
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let dir = entry.path();
            for (name, stand_in) in WORKTREE_PROTECTED {
                rules.push(Rule {
                    path: dir.join(name),
                    access: Access::ReadOnly { stand_in },
                });
            }
            rules.push(Rule {
                path: dir,
                access: Access::Pinned,
            });
        }
        rules.sort_by_key(|r| r.path.components().count());
        Cow::Owned(rules)
    }

    /// The deepest rule covering `path`, with symlinks resolved.
    fn access(&self, path: &Path) -> Option<Access> {
        let path = fold_case(&resolve(path));
        self.rules()
            .iter()
            .rev()
            .filter(|r| r.access != Access::Pinned)
            .find(|r| path.starts_with(fold_case(&r.path)))
            .map(|r| r.access)
    }

    pub fn check_read(&self, path: &Path) -> Result<(), String> {
        match self.access(path) {
            Some(Access::Hidden) => Err(format!(
                "{} is hidden by the sandbox (deny_read)",
                path.display()
            )),
            _ => Ok(()),
        }
    }

    pub fn check_write(&self, path: &Path) -> Result<(), String> {
        match self.access(path) {
            Some(Access::Write) => Ok(()),
            Some(Access::ReadOnly { .. }) => {
                Err(format!("{} is read-only in the sandbox", path.display()))
            }
            _ => Err(format!(
                "{} is outside the directories the sandbox allows writing to: {}",
                path.display(),
                self.paths(Access::Write).join(", ")
            )),
        }
    }

    fn paths(&self, access: Access) -> Vec<String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.rules
            .iter()
            .filter(|r| std::mem::discriminant(&r.access) == std::mem::discriminant(&access))
            .map(
                |r| match home.as_deref().and_then(|h| r.path.strip_prefix(h).ok()) {
                    Some(rest) => format!("~/{}", rest.display()),
                    None => r.path.display().to_string(),
                },
            )
            .collect()
    }

    /// What the sandbox allows, as label and value pairs.
    pub fn describe(&self) -> Vec<(&'static str, String)> {
        let backend = match self.backend {
            Backend::Seatbelt => "Seatbelt (sandbox-exec)",
            Backend::Bubblewrap => "bubblewrap (bwrap)",
        };
        let mut items = vec![
            ("backend", backend.to_string()),
            ("writable", self.paths(Access::Write).join(", ")),
            (
                "read-only",
                self.paths(Access::ReadOnly {
                    stand_in: StandIn::File,
                })
                .join(", "),
            ),
        ];
        let hidden = self.paths(Access::Hidden);
        if !hidden.is_empty() {
            items.push(("hidden", hidden.join(", ")));
        }
        items.push((
            "network",
            if self.network {
                "allowed"
            } else {
                "loopback only"
            }
            .into(),
        ));
        items
    }

    /// Whether `bash` runs without asking, contained by the sandbox.
    /// Whether commands may reach the network beyond loopback, which the
    /// harness's own `web_fetch` keeps to as well.
    pub fn allows_network(&self) -> bool {
        self.network
    }

    pub fn auto_allows_bash(&self) -> bool {
        self.auto_allow_bash
    }

    /// What the sandbox adds to each command, as measured at startup. Not
    /// in [`Sandbox::describe`], which the system prompt repeats.
    pub fn startup(&self) -> Duration {
        self.startup
    }

    /// A note for the system prompt.
    pub fn prompt_note(&self) -> String {
        let items: Vec<String> = self
            .describe()
            .into_iter()
            .skip(1)
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        format!(
            "`bash` and `grep` run in an OS sandbox, and `read` and `write` follow the same rules ({}). \
             When something fails because of it (\"Operation not permitted\", \"Read-only file system\", \
             a network error), tell the user instead of working around it; they can loosen it in \
             the `sandbox` section of ~/.harness/settings.json.",
            items.join("; ")
        )
    }
}

/// Stand-ins bwrap created for missing read-only paths, and how many
/// sandboxed commands are running: a stand-in is only removed once none is,
/// since it protects every running command.
struct Placeholders {
    running: usize,
    paths: Vec<PathBuf>,
}

static PLACEHOLDERS: Mutex<Placeholders> = Mutex::new(Placeholders {
    running: 0,
    paths: Vec::new(),
});

/// Held while a sandboxed command runs.
pub struct Guard(bool);

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let mut placeholders = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
        placeholders.running -= 1;
        if placeholders.running == 0 {
            for path in std::mem::take(&mut placeholders.paths) {
                remove_if_empty(&path);
            }
        }
    }
}

/// Removes an empty file or directory, or a file holding [`HERE`]: a
/// stand-in nothing replaced.
fn remove_if_empty(path: &Path) {
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    if meta.is_dir() {
        let _ = std::fs::remove_dir(path);
    } else if meta.is_file() && (meta.len() == 0 || std::fs::read(path).is_ok_and(|c| c == HERE)) {
        let _ = std::fs::remove_file(path);
    }
}

/// Where temp files go: `/tmp`, `/var/tmp`, `$TMPDIR` and, on macOS, the
/// per-user temp and cache directories.
fn temp_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/tmp"), PathBuf::from("/var/tmp")];
    dirs.extend(std::env::var_os("TMPDIR").map(PathBuf::from));
    #[cfg(target_os = "macos")]
    dirs.extend(
        [
            libc::_CS_DARWIN_USER_TEMP_DIR,
            libc::_CS_DARWIN_USER_CACHE_DIR,
        ]
        .into_iter()
        .filter_map(confstr),
    );
    dirs.retain(|d| d.is_dir());
    dirs
}

#[cfg(target_os = "macos")]
fn confstr(name: libc::c_int) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: confstr writes at most `buf.len()` bytes, NUL included.
    let len = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), buf.len()) };
    (len > 1 && len <= buf.len()).then(|| PathBuf::from(OsStr::from_bytes(&buf[..len - 1])))
}

/// A config path: `${VAR}` and a leading `~/` expanded, relative to `cwd`.
fn expand_path(path: &str, home: Option<&Path>, cwd: &Path) -> PathBuf {
    let path = expand_env(path);
    let path = match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    };
    cwd.join(path)
}

/// `path` made absolute with symlinks resolved as far as it exists: where
/// a write to it would land. `..` after a missing directory is resolved by
/// name, which is what the kernel will do once it exists.
pub fn resolve(path: &Path) -> PathBuf {
    resolve_within(path, 0)
}

fn resolve_within(path: &Path, depth: usize) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                if let Ok(real) = out.canonicalize() {
                    out = real;
                } else if depth < 40
                    && let Ok(target) = std::fs::read_link(&out)
                {
                    // A dangling symlink: a write would create its target.
                    out.pop();
                    out = resolve_within(&out.join(target), depth + 1);
                }
            }
        }
    }
    out
}

/// macOS file systems ignore case by default, so a path that does not
/// exist yet is compared without it there.
fn fold_case(path: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

/// `name` looked up on `PATH`, unless it is a path already.
fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        return Some(PathBuf::from(name));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}
