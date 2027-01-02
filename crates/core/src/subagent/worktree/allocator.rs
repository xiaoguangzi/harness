//! Choose a checkout once, before building the prompt or admitting tools.
//! The scheduler supplies contention signals. It still owns all tool locks.
use super::{Worktree, git_safe, owner_file, owner_key, owners, settings};
use crate::tools::{ToolRegistry, scheduling};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// When a task that can write the workspace gets a worktree of its own.
/// Defaults to `Off` for backward compatibility: no task is isolated unless
/// it asks for one. `Conflict` is the recommended setting for several agents
/// writing at once; explicit `worktree: true` / `isolation: worktree`
/// requests are honored regardless of this setting.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AutoIsolation {
    #[default]
    Off,
    Conflict,
    Always,
}

/// Chooses the worktree reason, or `None` to stay in the current checkout.
/// `conflict` is the reason a prospective-writer signal saw (if any).
fn isolation_reason(
    policy: AutoIsolation,
    explicit: Option<bool>,
    writer: bool,
    isolated: bool,
    conflict: Option<&'static str>,
) -> Option<&'static str> {
    match explicit {
        Some(true) => Some("explicit"),
        Some(false) => None,
        None if !writer || isolated => None,
        None => match policy {
            AutoIsolation::Off => None,
            AutoIsolation::Always => Some("always"),
            AutoIsolation::Conflict => conflict,
        },
    }
}

pub struct WorktreeAllocator;

/// The result of deciding where a task works. `tree` is the isolated
/// checkout, if one was made; `notice` tells the model/user why the
/// working directory differs from the main checkout. `intent` keeps the
/// prospective-writer signal alive until the task or subagent finishes so
/// later writers see the contention.
pub struct Allocation {
    pub tree: Option<Worktree>,
    pub notice: Option<String>,
    pub elapsed: Option<Duration>,
    /// Whether worktree creation or setup was attempted.
    pub attempted: bool,
    /// Whether that attempt failed (automatic isolation then falls back).
    pub failed: bool,
    /// Whether the runtime metrics already recorded this attempt.
    pub recorded: bool,
    intent: Option<scheduling::WriteIntent>,
}

impl Allocation {
    /// Takes the prospective-writer signal for the task to hold. It is `None`
    /// when the task works in an isolated checkout of its own.
    pub fn take_intent(&mut self) -> Option<scheduling::WriteIntent> {
        self.intent.take()
    }
}

impl WorktreeAllocator {
    pub fn enabled() -> bool {
        settings().config.auto_isolation != AutoIsolation::Off
    }

    pub fn intent(
        tools: &ToolRegistry,
        requester: scheduling::Requester,
        cwd: PathBuf,
    ) -> Option<scheduling::WriteIntent> {
        (Self::enabled() && tools.writes_workspace())
            .then(|| scheduling::reserve_writer_at(&cwd, requester))
    }

    /// Decides where the new task works.
    ///
    /// `explicit`: `Some(true)` asks for a worktree, `Some(false)` keeps the
    /// current checkout even when a sibling requested automatic isolation,
    /// `None` follows `worktree.auto_isolation`.
    ///
    /// `writer` is true when the task can change workspace files. `cwd` is
    /// captured by the caller in the task's own context, before any worktree
    /// context is entered; the blocking creation thread has no task-local
    /// working directory. `requester` names the task for contention tracking.
    pub async fn lease(
        explicit: Option<bool>,
        writer: bool,
        requester: scheduling::Requester,
        cwd: PathBuf,
        name: Option<String>,
    ) -> Result<Allocation> {
        let policy = settings().config.auto_isolation;
        // A task already inside a worktree inherits that checkout; it does
        // not need a second worktree branching from the first.
        let isolated = crate::subagent::worktree::current_isolation().is_some();
        let mut intent =
            (writer && !isolated && explicit != Some(true) && policy != AutoIsolation::Off)
                .then(|| scheduling::reserve_writer_at(&cwd, requester.clone()));
        let reason = isolation_reason(
            policy,
            explicit,
            writer,
            isolated,
            intent.as_ref().and_then(|i| i.conflict),
        );
        let Some(reason) = reason else {
            return Ok(Allocation {
                tree: None,
                notice: None,
                elapsed: None,
                attempted: false,
                failed: false,
                recorded: false,
                intent,
            });
        };
        let automatic = reason != "explicit";
        let start = Instant::now();
        let cancellation = Cancel(Arc::default());
        let cancelled = cancellation.0.clone();
        let result = tokio::task::spawn_blocking(
            move || -> Result<(Option<Worktree>, Option<String>, bool)> {
                if automatic {
                    let repo = match git_safe(&cwd, &["rev-parse", "--show-toplevel"]) {
                        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
                        _ => {
                            return Ok((
                                None,
                                Some(
                                    "No Git checkout. Working in the current directory.".into(),
                                ),
                                false,
                            ));
                        }
                    };
                    if git_safe(&repo, &["rev-parse", "--verify", "HEAD"]).is_err() {
                        return Ok((
                            None,
                            Some("No base commit. Working in the current checkout.".into()),
                            false,
                        ));
                    }
                    match git_safe(&repo, &["status", "--porcelain", "--untracked-files=normal"]) {
                        Ok(status) if status.is_empty() => {}
                        Ok(_) => {
                            return Ok((
                                None,
                                Some(
                                    "Uncommitted files are present. Working in the current checkout \
                                     under the existing resource locks."
                                        .into(),
                                ),
                                false,
                            ));
                        }
                        Err(e) => {
                            return Ok((
                                None,
                                Some(format!(
                                    "Could not inspect the checkout ({e:#}). Working in the current \
                                     checkout under the existing resource locks."
                                )),
                                false,
                            ));
                        }
                    }
                }
                let id = crate::session::new_id();
                let name = match (automatic, name) {
                    (true, _) => format!("auto-{id}"),
                    (false, Some(name)) => name,
                    (false, None) => id,
                };
                let creation = Creation::new(cancelled);
                match Worktree::create_with(&cwd, &name, reason, &creation) {
                    Ok(tree) => {
                        let notice = automatic.then(|| {
                            format!(
                                "Automatic Git worktree ({reason}): {} on {} from {}. Only committed \
                                 files and configured setup inputs are present. Changes stay on this \
                                 checkout for review. Do not merge automatically.",
                                tree.dir.display(),
                                tree.branch,
                                tree.base
                            )
                        });
                        Ok((Some(tree), notice, true))
                    }
                    Err(e) if automatic => Ok((
                        None,
                        Some(format!(
                            "Automatic Git worktree could not be created ({e:#}). Working in the \
                             current checkout under the existing resource locks."
                        )),
                        true,
                    )),
                    Err(e) => Err(e),
                }
            },
        )
        .await?;
        let elapsed = start.elapsed();
        let (tree, notice, attempted) = result?;
        let failed = attempted && tree.is_none();
        let recorded = if attempted && let Some(runtime) = crate::runtime::current() {
            runtime.manager().worktree_setup(elapsed, failed);
            true
        } else {
            false
        };
        if tree.is_some() {
            // The task now writes in its own checkout. Release the writer
            // signal on the original directory instead of holding it until
            // the task ends, or siblings would see a phantom writer there.
            intent = None;
        }
        let elapsed = attempted.then_some(elapsed);
        Ok(Allocation {
            tree,
            notice,
            elapsed,
            attempted,
            failed,
            recorded,
            intent,
        })
    }
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) struct Creation {
    end: Instant,
    cancelled: Arc<AtomicBool>,
}
impl Creation {
    pub(super) fn new(cancelled: Arc<AtomicBool>) -> Self {
        let ms = settings()
            .config
            .timeout_ms
            .unwrap_or(60_000)
            .clamp(100, 600_000);
        Self {
            end: Instant::now() + Duration::from_millis(ms),
            cancelled,
        }
    }
    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            !self.cancelled.load(Ordering::Acquire),
            "worktree creation cancelled"
        );
        ensure!(Instant::now() < self.end, "worktree creation timed out");
        Ok(())
    }
    /// Never inherit the server's stdin. A hung hook or setup command
    /// cannot keep the request waiting on its own pipe or descendants.
    pub(super) fn execute(&self, command: &mut Command) -> Result<Output> {
        self.check()?;
        let mut stderr = tempfile::tempfile()?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr.try_clone()?)
            .process_group(0)
            .spawn()?;
        let mut group = crate::tools::KillGroup(Some(child.id()));
        let status = loop {
            if let Some(status) = child.try_wait()? {
                group.0 = None;
                break status;
            }
            if let Err(e) = self.check() {
                drop(group);
                let _ = child.wait();
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        stderr.rewind()?;
        let mut error = Vec::new();
        stderr.take(8192).read_to_end(&mut error)?;
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr: error,
        })
    }
}

fn lock_for(dir: &Path, name: &str, wait: Duration) -> Result<File> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(dir.join(name))?;
    let end = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                bail!("another Harness process is updating Git worktrees; retry when it finishes")
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn lock(name: &str) -> Result<File> {
    let dir = owners().context("missing worktree ownership directory")?;
    lock_for(&dir, name, Duration::from_secs(3))
}

/// Serialize Harness metadata operations across backend processes. Never
/// remove a Git lock file, even when the other owner appears to have died.
pub(super) fn metadata(common: &Path) -> Result<Option<File>> {
    if owners().is_none() {
        return Ok(None);
    }
    let guard = lock(&format!(".git-{}", owner_key(common)))?;
    for name in ["index.lock", "HEAD.lock", "packed-refs.lock", "config.lock"] {
        let path = common.join(name);
        ensure!(
            !path.exists(),
            "Git metadata is locked at {}. Wait for that Git operation to finish.",
            path.display()
        );
    }
    Ok(Some(guard))
}

fn automatic_count(owners: &Path) -> Result<usize> {
    let mut count = 0;
    for item in fs::read_dir(owners)? {
        let item = item?;
        if !item.file_name().to_string_lossy().starts_with('.')
            && let Ok(value) = fs::read_to_string(item.path())
            && super::owner_is_automatic(&value)
        {
            count += 1;
        }
    }
    Ok(count)
}

fn check_quota(owners: &Path, max: usize) -> Result<()> {
    let count = automatic_count(owners)?;
    ensure!(
        count < max,
        "automatic worktree limit ({max}) reached. Review retained branches and remove clean \
         worktrees, or explicitly choose the current checkout."
    );
    Ok(())
}

pub(super) fn quota() -> Result<File> {
    let dir = owners().context("missing worktree owners")?;
    let guard = lock(".automatic")?;
    let max = settings().config.auto_limit.unwrap_or(8);
    check_quota(&dir, max)?;
    Ok(guard)
}

/// Independent supervisors keep this shared lock across a backend crash.
/// A sweep must hold the matching exclusive lock through Git removal.
pub(crate) fn pin(dir: &Path) -> Result<File> {
    let path = owner_file(dir).context("missing worktree ownership directory")?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock_shared()
        .context("the worktree is being removed")?;
    ensure!(dir.is_dir(), "worktree disappeared before command launch");
    Ok(file)
}

pub(super) fn removing(dir: &Path) -> Result<Option<File>> {
    let Some(path) = owner_file(dir) else {
        return Ok(None);
    };
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock()
        .context("worktree still has a running process")?;
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_files_treat_legacy_five_lines_as_explicit() {
        let base = format!("1\n/repo\nharness/x\n{}\n/tmp/x\n", "a".repeat(40));
        assert!(!super::super::owner_is_automatic(&base));
        let automatic = format!("{base}automatic\n");
        assert!(super::super::owner_is_automatic(&automatic));
        let explicit = format!("{base}explicit\n");
        assert!(!super::super::owner_is_automatic(&explicit));
    }

    #[test]
    fn quota_counts_only_automatic_worktrees_and_rejects_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let owners = dir.path();
        let base = format!("1\n/repo\nharness/x\n{}\n/tmp/x\n", "a".repeat(40));
        fs::write(owners.join("legacy"), &base).unwrap();
        fs::write(owners.join("explicit"), format!("{base}explicit\n")).unwrap();
        fs::write(owners.join("auto-1"), format!("{base}automatic\n")).unwrap();
        fs::write(owners.join("auto-2"), format!("{base}automatic\n")).unwrap();
        fs::write(owners.join(".git-key"), format!("{base}automatic\n")).unwrap();
        assert_eq!(automatic_count(owners).unwrap(), 2);
        check_quota(owners, 3).unwrap();
        let err = check_quota(owners, 2).unwrap_err();
        assert!(err.to_string().contains("automatic worktree limit (2)"));
    }

    #[test]
    fn automatic_isolation_triggers_by_policy_and_explicit_choices_are_kept() {
        use AutoIsolation::{Always, Conflict, Off};
        // Off never isolates on its own, whatever contention was seen.
        assert_eq!(
            isolation_reason(Off, None, true, false, Some("repeated_conflict")),
            None
        );
        // Always isolates every writer, unless it says to keep the current checkout.
        assert_eq!(
            isolation_reason(Always, None, true, false, None),
            Some("always")
        );
        assert_eq!(
            isolation_reason(Always, Some(false), true, false, None),
            None
        );
        assert_eq!(
            isolation_reason(Always, Some(true), true, false, None),
            Some("explicit")
        );
        // Conflict isolates only when a prospective-writer signal saw contention.
        assert_eq!(isolation_reason(Conflict, None, true, false, None), None);
        assert_eq!(
            isolation_reason(Conflict, None, true, false, Some("repeated_conflict")),
            Some("repeated_conflict")
        );
        // Read-only tasks and tasks already inside a worktree never get another.
        assert_eq!(isolation_reason(Always, None, false, false, None), None);
        assert_eq!(isolation_reason(Always, None, true, true, None), None);
        assert_eq!(
            isolation_reason(Conflict, None, false, false, Some("active_write")),
            None
        );
    }

    #[test]
    fn metadata_lock_rejects_a_concurrent_holder() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock_for(dir.path(), ".git-test", Duration::from_millis(20)).unwrap();
        let err = lock_for(dir.path(), ".git-test", Duration::from_millis(60)).unwrap_err();
        assert!(err.to_string().contains("another Harness process"));
        drop(first);
        lock_for(dir.path(), ".git-test", Duration::from_millis(60)).unwrap();
    }
}
