//! Small helpers shared across the crate.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

static BARE: AtomicBool = AtomicBool::new(false);

/// `--bare`: the harness starts without what the settings and directories
/// add (plugins, hooks, MCP servers, skills and commands, custom agents,
/// `AGENTS.md` notes).
pub fn set_bare() {
    BARE.store(true, Ordering::Relaxed);
}

pub fn bare() -> bool {
    BARE.load(Ordering::Relaxed)
}

/// `~/.harness`, where the harness keeps its settings and what it saves;
/// `None` without a home directory.
pub fn harness_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| Path::new(&home).join(".harness"))
}

/// 32 random hex digits: a secret for something local to check (the web
/// UI's token, the Chrome bridge's).
pub fn random_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_err() {
        // No /dev/urandom: fall back to the randomly keyed std hasher.
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Held by tests that change the process-wide working directory, and by
/// tests whose child processes would inherit it.
#[cfg(test)]
pub static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Takes [`CWD_LOCK`], even if a test panicked while holding it.
#[cfg(test)]
pub fn lock_cwd() -> std::sync::MutexGuard<'static, ()> {
    CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cuts `s` to at most `max_chars` characters, marking a cut with "…".
pub fn ellipsize(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// A short span of time: "850 ms", "3.2s".
pub fn short_duration(d: std::time::Duration) -> String {
    if d.as_millis() < 1000 { format!("{} ms", d.as_millis()) } else { format!("{:.1}s", d.as_secs_f64()) }
}

/// `text` on one line (runs of whitespace, and `\n` written out, as one
/// space), cut to at most `max_chars` characters: a description in a list.
pub fn one_line(text: &str, max_chars: usize) -> String {
    let text = text.replace("\\n", " ");
    ellipsize(&text.split_whitespace().collect::<Vec<_>>().join(" "), max_chars)
}

/// Atomically replace a file on its own filesystem. With no permissions
/// supplied, the new file is private, even when replacing a public file.
pub fn atomic_write(path: &Path, bytes: &[u8], permissions: Option<std::fs::Permissions>) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    if let Some(permissions) = permissions {
        tmp.as_file().set_permissions(permissions)?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Lock a stable sibling across read-modify-rename. Removing the lock file
/// on release would let a third writer race a waiter on the old inode.
pub fn file_lock(path: &Path) -> std::io::Result<std::fs::File> {
    lock_file(path, true)
}

pub fn lock_file(path: &Path, wait: bool) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(name)?;
    if wait {
        fs2::FileExt::lock_exclusive(&file)?;
    } else {
        fs2::FileExt::try_lock_exclusive(&file)?;
    }
    Ok(file)
}

pub fn checked_env(s: &str) -> anyhow::Result<String> {
    for expr in s.split("${").skip(1).filter_map(|s| s.split_once('}').map(|(v, _)| v)) {
        if !expr.contains(":-") && std::env::var(expr).map_or(true, |s| s.is_empty()) {
            anyhow::bail!("environment variable `{expr}` is unset or empty");
        }
    }
    Ok(expand_env(s))
}

/// Expands `${VAR}` and `${VAR:-default}`; unset variables become "".
pub fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after[..end];
        let (var, default) = match expr.split_once(":-") {
            Some((v, d)) => (v, d),
            None => (expr, ""),
        };
        match std::env::var(var) {
            Ok(v) if !v.is_empty() => out.push_str(&v),
            _ => out.push_str(default),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The variables `s` refers to as `${VAR}` or `${VAR:-default}`.
pub fn env_refs(s: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        let expr = &after[..end];
        names.push(expr.split_once(":-").map_or(expr, |(var, _)| var));
        rest = &after[end + 1..];
    }
    names
}

/// Deep-merges `patch` into `base`: objects merge key by key, a `null` in
/// `patch` removes the key, anything else replaces it.
pub fn merge_json(base: &mut Value, patch: &Value) {
    let (Value::Object(base), Value::Object(patch)) = (base, patch) else {
        return;
    };
    for (key, value) in patch {
        match value {
            Value::Null => {
                base.remove(key);
            }
            Value::Object(_) if base.get(key).is_some_and(Value::is_object) => {
                merge_json(base.get_mut(key).unwrap(), value);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn expands_env_vars() {
        unsafe { std::env::set_var("HARNESS_TEST_TOKEN", "abc") };
        assert_eq!(expand_env("Bearer ${HARNESS_TEST_TOKEN}"), "Bearer abc");
        assert_eq!(expand_env("${HARNESS_TEST_UNSET_VAR:-dflt}/x"), "dflt/x");
        assert_eq!(expand_env("${HARNESS_TEST_UNSET_VAR}"), "");
        assert_eq!(expand_env("no vars, ${unclosed"), "no vars, ${unclosed");
    }

    #[test]
    fn finds_env_refs() {
        assert_eq!(env_refs("Bearer ${A_KEY} ${B:-x}${C}"), ["A_KEY", "B", "C"]);
        assert!(env_refs("plain, ${unclosed").is_empty());
    }

    #[test]
    fn merges_json() {
        let mut base = json!({"a": 1, "thinking": {"type": "adaptive"}, "nested": {"x": 1, "y": 2}});
        merge_json(&mut base, &json!({"thinking": null, "nested": {"y": 3, "z": 4}, "b": [1]}));
        assert_eq!(base, json!({"a": 1, "nested": {"x": 1, "y": 3, "z": 4}, "b": [1]}));
    }
}
