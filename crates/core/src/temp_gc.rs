//! Reclaim stale Harness test directories left under the system temp dir.
//!
//! The rules mirror `scripts/temp-gc.mjs`: only direct children with known
//! Harness test prefixes (or entries inside the dedicated `harness-test/`
//! namespace) older than the TTL and not owned by a live process are removed.
//! Never touches `~/.harness`, `harness-runtime.*` backups, `harness-<uid>`
//! runtime files (they have their own 7-day sweep), source checkouts, or
//! arbitrary `.tmp*` directories.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DEFAULT_TTL: Duration = Duration::from_secs(24 * 3600);
const TEST_ROOT: &str = "harness-test";
const PREFIXES: &[&str] = &[
    "harness-steering-",
    "harness-agent-documents-config-",
    "harness-orchestrator-config-",
    "harness-session-tools-config-",
    "harness-office-edit-",
    "harness-projects-",
    "harness-ws-",
    "harness-forkdbg-",
    "harness-code-",
    "harness-live-runtime-",
    "harness-chat-",
    "harness app-",
    "harness-artifact-",
    "harness-office-cli-",
    "harness-office-mcp-",
    "harness-office-render-",
    "harness-office-qa-",
    "harness-office-py-",
    "harness-office-js-",
    "harness-office-converted-",
];

/// A directory or log file removed (or that would be removed in a dry run).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub path: PathBuf,
    pub bytes: u64,
}

fn known_name(name: &str) -> bool {
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn log_name(name: &str) -> bool {
    name.ends_with(".log") && (name.starts_with("harness-mcp-") || name.starts_with("harness-lsp-"))
}

fn newer_than(newest: SystemTime, time: SystemTime) -> bool {
    match newest.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(a) => match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(b) => a > b,
            Err(_) => true,
        },
        Err(_) => false,
    }
}

fn newest_mtime(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mut newest = meta.modified().ok()?;
    if meta.is_dir() {
        let mut budget = 5000usize;
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if budget == 0 {
                    return Some(newest);
                }
                budget -= 1;
                let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if let Ok(modified) = meta.modified()
                    && newer_than(modified, newest)
                {
                    newest = modified;
                }
                if meta.is_dir() {
                    stack.push(entry.path());
                }
            }
        }
    }
    Some(newest)
}

fn expired(path: &Path, ttl: Duration, now: SystemTime) -> bool {
    let Some(newest) = newest_mtime(path) else {
        return false;
    };
    now.duration_since(newest).is_ok_and(|age| age > ttl)
}

fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if !meta.is_dir() {
        return meta.len();
    }
    let mut total = 0;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total += size_of(&entry.path());
    }
    total
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: kill(pid, 0) only probes process existence.
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if result == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// True when `.owners/<name>.json` names a live process.
fn owner_alive(owner_root: &Path, name: &str) -> bool {
    let marker = owner_root.join(".owners").join(format!("{name}.json"));
    let Ok(raw) = fs::read_to_string(marker) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(pid) = value.get("pid").and_then(|pid| pid.as_u64()) else {
        return false;
    };
    u32::try_from(pid).is_ok_and(pid_alive)
}

fn remove_entry(path: &Path, owner_root: &Path, name: &str, dry_run: bool, out: &mut Vec<Removed>) {
    let bytes = size_of(path);
    if !dry_run {
        let result = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(_) => Ok(()),
        };
        if result.is_err() {
            return;
        }
        let _ = fs::remove_file(owner_root.join(".owners").join(format!("{name}.json")));
    }
    out.push(Removed {
        path: path.to_path_buf(),
        bytes,
    });
}

fn sweep_container(
    container: &Path,
    ttl: Duration,
    now: SystemTime,
    dry_run: bool,
    out: &mut Vec<Removed>,
) {
    let Ok(entries) = fs::read_dir(container) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == ".owners" || name == ".gc-lock" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        if owner_alive(container, name) || !expired(&path, ttl, now) {
            continue;
        }
        remove_entry(&path, container, name, dry_run, out);
    }
}

/// Reclaim stale entries directly under `root`. Exposed for tests.
pub fn sweep_root(root: &Path, ttl: Duration, now: SystemTime, dry_run: bool) -> Vec<Removed> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if name == TEST_ROOT && meta.is_dir() {
            sweep_container(&path, ttl, now, dry_run, &mut out);
            continue;
        }
        if meta.is_dir() && known_name(name) {
            if owner_alive(root, name) || !expired(&path, ttl, now) {
                continue;
            }
            remove_entry(&path, root, name, dry_run, &mut out);
        } else if meta.is_file() && log_name(name) && expired(&path, ttl, now) {
            remove_entry(&path, root, name, dry_run, &mut out);
        }
    }
    out
}

/// Sweep with TTL/config from the environment:
/// `HARNESS_TEMP_GC=0` disables, `HARNESS_TEMP_TTL_HOURS` sets the TTL,
/// `HARNESS_TEMP_GC_DRY_RUN=1` only reports.
pub fn sweep_from_env() -> Vec<Removed> {
    if std::env::var("HARNESS_TEMP_GC").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false")) {
        return Vec::new();
    }
    let ttl = std::env::var("HARNESS_TEMP_TTL_HOURS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|hours| hours.is_finite() && *hours >= 0.0)
        .map(Duration::from_secs_f64)
        .map(|seconds| seconds * 3600)
        .unwrap_or(DEFAULT_TTL);
    let dry_run = std::env::var("HARNESS_TEMP_GC_DRY_RUN").is_ok_and(|v| v == "1");
    sweep_root(&std::env::temp_dir(), ttl, SystemTime::now(), dry_run)
}

/// Run one best-effort sweep on a background thread, never blocking startup.
pub fn spawn_background_sweep() {
    let _ = std::thread::Builder::new()
        .name("harness-temp-gc".into())
        .spawn(|| {
            let _ = sweep_from_env();
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn set_mtime(path: &Path, time: SystemTime) {
        use std::os::unix::ffi::OsStrExt;
        let seconds = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as libc::time_t;
        let times = [libc::timeval {
            tv_sec: seconds,
            tv_usec: 0,
        }; 2];
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path is NUL-terminated and valid for the call.
        unsafe {
            libc::utimes(c_path.as_ptr(), times.as_ptr());
        }
    }

    #[cfg(unix)]
    fn age_recursively(path: &Path, time: SystemTime) {
        set_mtime(path, time);
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap().flatten() {
                age_recursively(&entry.path(), time);
            }
        }
    }

    #[test]
    fn sweeps_only_stale_allowed_entries() {
        let root = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(48 * 3600);
        let make = |name: &str| {
            let path = root.path().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("data.db"), b"copy").unwrap();
            age_recursively(&path, old);
            path
        };
        let old_test = make("harness-steering-old");
        let new_test = make("harness-steering-new");
        age_recursively(&new_test, now);
        let backup = make("harness-runtime.eJpgES4b");
        let runtime = make(&format!("harness-{}", 501));
        let generic = make(".tmpABCDEF");
        let unknown = make("harness-user-data");
        let home = make("fake-home");
        fs::create_dir_all(home.join(".harness")).unwrap();
        fs::write(home.join(".harness/data.db"), b"real").unwrap();
        age_recursively(&home, old);

        let container = make(TEST_ROOT);
        let old_run = container.join("old-run");
        let active_run = container.join("active-run");
        fs::create_dir_all(&old_run).unwrap();
        fs::create_dir_all(&active_run).unwrap();
        fs::write(old_run.join("data.db"), b"copy").unwrap();
        fs::write(active_run.join("data.db"), b"copy").unwrap();
        age_recursively(&old_run, old);
        age_recursively(&active_run, old);
        set_mtime(&container, old);
        fs::create_dir_all(container.join(".owners")).unwrap();
        fs::write(
            container.join(".owners/active-run.json"),
            format!("{{\"pid\":{}}}", std::process::id()),
        )
        .unwrap();

        let old_log = root.path().join("harness-mcp-old.log");
        fs::write(&old_log, b"log").unwrap();
        set_mtime(&old_log, old);

        let dry = sweep_root(root.path(), Duration::from_secs(24 * 3600), now, true);
        assert!(dry.iter().any(|item| item.path == old_test));
        assert!(old_test.exists(), "dry run must not delete");

        let removed = sweep_root(root.path(), Duration::from_secs(24 * 3600), now, false);
        let paths: Vec<_> = removed.iter().map(|item| item.path.clone()).collect();
        assert!(paths.contains(&old_test));
        assert!(paths.contains(&old_run));
        assert!(paths.contains(&old_log));
        assert!(!old_test.exists());
        assert!(!old_run.exists());
        assert!(!old_log.exists());
        for kept in [
            &new_test,
            &backup,
            &runtime,
            &generic,
            &unknown,
            &home,
            &active_run,
        ] {
            assert!(kept.exists(), "must keep {}", kept.display());
        }
        assert!(home.join(".harness/data.db").exists());
        assert!(active_run.join("data.db").exists());
    }
}
