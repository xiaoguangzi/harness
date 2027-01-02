//! Tool output too large to return whole: the model gets its start and its
//! end, and the whole of it goes to a file it can `read` or `grep` instead.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use tokio::io::AsyncWriteExt;

/// Past this, a saved output is cut off rather than fill the disk.
const MAX_SAVED_BYTES: usize = 64 << 20;

/// Saved outputs not changed for this long are removed, once per process,
/// the first time it saves one.
const KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// `$TMPDIR/harness-<uid>/tool-output`, readable by its owner only.
fn dir() -> std::io::Result<PathBuf> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir()
        .join(format!("harness-{uid}"))
        .join("tool-output");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            dir.parent().unwrap_or(&dir),
            std::fs::Permissions::from_mode(0o700),
        );
    }
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| remove_older(&dir, KEPT_FOR));
    Ok(dir)
}

/// Removes the files in `dir` not changed for `age`.
fn remove_older(dir: &std::path::Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok());
        if old.is_some_and(|elapsed| elapsed > age) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A new file for `tool`'s output, created readable by its owner only.
fn create(tool: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let name = format!(
        "{}-{}-{tool}.txt",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir()?.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok((options.open(&path)?, path))
}

/// The note between the start and the end of a shortened output.
fn note(omitted: usize, total: usize, path: Option<&PathBuf>) -> String {
    match path {
        Some(path) => format!(
            "\n... [{omitted} of {total} bytes left out here; the whole output is in {}: read or grep it there] ...\n",
            path.display()
        ),
        None => format!("\n... [{omitted} of {total} bytes left out here] ...\n"),
    }
}

/// What a tool keeps of its output inside [`whole`].
const WHOLE_MAX: usize = 8 << 20;

tokio::task_local! {
    static WHOLE: ();
}

/// Runs a tool call whose output a `code` script gets rather than the
/// model: the script filters it, so it gets the whole of it, up to
/// [`WHOLE_MAX`].
pub async fn whole<F: std::future::Future>(future: F) -> F::Output {
    WHOLE.scope((), future).await
}

/// Whether this call is a `code` script's: its output is for the script.
pub fn for_script() -> bool {
    WHOLE.try_with(|_| ()).is_ok()
}

/// `max`, or more inside [`whole`].
fn limit(max: usize) -> usize {
    if WHOLE.try_with(|_| ()).is_ok() {
        max.max(WHOLE_MAX)
    } else {
        max
    }
}

/// `text` if it is at most `max` bytes; otherwise its first two thirds and
/// last third of `max`, the whole of it saved to a file the note between
/// them names.
pub fn shorten(text: &str, max: usize, tool: &str) -> String {
    shorten_inner(text, limit(max), tool, false)
}

/// A final model-facing budget, including the file reference and independent
/// of the larger allowance for intermediate script results.
pub fn shorten_bounded(text: &str, max: usize, tool: &str) -> String {
    shorten_inner(text, max, tool, true)
}

fn shorten_inner(text: &str, max: usize, tool: &str, strict: bool) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let path = create(tool).and_then(|(mut file, path)| {
        file.write_all(&text.as_bytes()[..text.len().min(MAX_SAVED_BYTES)])?;
        Ok(path)
    });
    let max = if strict {
        let reserve = note(text.len(), text.len(), path.as_ref().ok()).len();
        if reserve >= max {
            return text[..text.floor_char_boundary(max)].to_owned();
        }
        max - reserve
    } else {
        max
    };
    let mut head = max / 3 * 2;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - (max - head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}{}{}",
        &text[..head],
        note(tail - head, text.len(), path.as_ref().ok()),
        &text[tail..]
    )
}

/// Collects a stream of output as it comes: the first `head` bytes and the
/// last `tail`, and, once there is more than both hold, all of it in a file.
pub struct Capture {
    tool: &'static str,
    head_max: usize,
    tail_max: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
    /// The file holding the whole output, once it needed one; `None` inside
    /// after it could not be written.
    file: Option<Option<(tokio::fs::File, PathBuf)>>,
}

impl Capture {
    /// Keeps up to `max` bytes in memory: two thirds from the start, the
    /// rest from the end.
    pub fn new(tool: &'static str, max: usize) -> Self {
        let max = limit(max);
        let head_max = max / 3 * 2;
        Self {
            tool,
            head_max,
            tail_max: max - head_max,
            head: Vec::new(),
            tail: Vec::new(),
            total: 0,
            file: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub async fn push(&mut self, mut bytes: &[u8]) {
        let saved = self.total;
        self.total += bytes.len();
        let room = self.head_max - self.head.len();
        if room > 0 {
            let n = room.min(bytes.len());
            self.head.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if bytes.is_empty() {
                return;
            }
        }
        if self.file.is_none() && self.tail.len() + bytes.len() > self.tail_max {
            // The tail is about to lose bytes: from now on all of it is kept
            // in the file, starting with what came before.
            let file = create(self.tool)
                .ok()
                .map(|(file, path)| (tokio::fs::File::from_std(file), path));
            self.file = Some(file);
            let earlier = [self.head.clone(), self.tail.clone()].concat();
            self.save(&earlier, 0).await;
        }
        if self.file.is_some() {
            self.save(bytes, saved.max(self.head_max)).await;
        }
        self.tail.extend_from_slice(bytes);
        let excess = self.tail.len().saturating_sub(self.tail_max);
        self.tail.drain(..excess);
    }

    /// Appends `bytes`, which start at `offset` in the output, to the file.
    async fn save(&mut self, bytes: &[u8], offset: usize) {
        let Some(Some((file, _))) = &mut self.file else {
            return;
        };
        let room = MAX_SAVED_BYTES.saturating_sub(offset);
        if file
            .write_all(&bytes[..bytes.len().min(room)])
            .await
            .is_err()
        {
            self.file = Some(None);
        }
    }

    /// What was collected: all of it, or its start and end around a note
    /// naming the file with the whole of it.
    pub async fn text(&mut self) -> String {
        if let Some(Some((file, _))) = &mut self.file {
            let _ = file.flush().await;
        }
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        let omitted = self.total - self.head.len() - self.tail.len();
        if omitted > 0 {
            let path = self
                .file
                .as_ref()
                .and_then(|f| f.as_ref())
                .map(|(_, path)| path);
            text.push_str(&note(omitted, self.total, path));
        }
        text.push_str(&String::from_utf8_lossy(&self.tail));
        text
    }
}
