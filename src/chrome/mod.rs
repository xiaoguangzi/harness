//! The user's own Chrome, driven through an extension: the `chrome_*` tools
//! (`--chrome`, or `"chrome": true` in the settings).
//!
//! A browser started for automation (a debugging port, Puppeteer) has a new
//! profile, automation flags and `navigator.webdriver`, and sites turn it
//! away. This goes the way Claude in Chrome does instead: an extension in
//! the browser the user already runs, with their profile and sign-ins.
//!
//! ```text
//! harness ── unix socket ──▶ native host ── stdio ──▶ extension ──▶ tabs
//! (tools.rs, client.rs)      (host.rs)                (extension/)
//! ```
//!
//! - The extension (`extension/`, written out by `harness chrome install`)
//!   connects to the native messaging host named [`HOST_NAME`], which Chrome
//!   starts for it: this same binary, told apart by its first argument, the
//!   extension's origin ([`host_launch`]).
//! - The host listens on a socket in [`run_dir`] and passes requests from
//!   harness processes on to the extension, each answer back to who asked.
//!   Each conversation pins a stable extension instance from its hello; each request
//!   carries that conversation's session id outside the model-provided parameters.
//!   A harness process must first give the token the host wrote next to
//!   the socket; the sandbox hides that directory from the model's commands,
//!   so only the tools, with their permission checks, reach the browser.
//! - On both hops a message is JSON after its length in four bytes, as
//!   Chrome frames native messages.

mod client;
mod host;
mod install;
#[cfg(test)]
mod live_test;
pub mod tools;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub use host::run as run_host;
pub use install::run as manage;
pub(crate) use install::{conversation, installed};

tokio::task_local! {
    static SESSION: String;
}

/// Gives browser calls in `future` their conversation, including calls made by other tools.
/// The id comes from Hooks (or an explicit test fixture), never from a tool argument.
pub(crate) async fn scope<F: std::future::Future>(session: &str, future: F) -> F::Output {
    SESSION.scope(session.to_owned(), future).await
}

/// The native messaging host's name, as the extension asks for it.
pub const HOST_NAME: &str = "com.harness_agent.chrome";
/// The extension's id, which its manifest's `key` fixes wherever it is
/// loaded from: the first 16 bytes of the SHA-256 of that public key, each
/// hex digit as a letter from `a` to `p`.
pub const EXTENSION_ID: &str = "dhdcglffdniiobfnmbbldblcfljkljpn";
/// What the tools expect of the extension (`PROTOCOL` in `background.js`):
/// raised when a change to one needs the other's.
pub const PROTOCOL: u64 = 2;
/// The largest message Chrome takes from a native host.
const MAX_TO_BROWSER: usize = 1 << 20;
/// The largest message read: Chrome sends a host at most 64 MiB.
const MAX_FRAME: usize = 64 << 20;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Takes `--chrome` and `--no-chrome` out of the command line.
pub fn parse_flag(args: Vec<String>) -> (Option<bool>, Vec<String>) {
    let mut flag = None;
    let rest = args
        .into_iter()
        .filter(|a| match a.as_str() {
            "--chrome" => {
                flag = Some(true);
                false
            }
            "--no-chrome" => {
                flag = Some(false);
                false
            }
            _ => true,
        })
        .collect();
    (flag, rest)
}

/// Whether conversations get the `chrome_*` tools.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Whether Chrome started this process as the extension's native host: it
/// gives the extension's origin as the first argument.
pub fn host_launch(args: &[String]) -> bool {
    args.first().is_some_and(|a| a.starts_with("chrome-extension://"))
}

/// `~/.harness/chrome`: where [`run_dir`] is. The extension's files go to
/// `~/harness-extension` instead, a directory the browser's "Load unpacked"
/// dialog can show.
pub fn dir() -> Option<PathBuf> {
    crate::util::harness_home().map(|home| home.join("chrome"))
}

/// Where running hosts keep their sockets and tokens, `<pid>.sock` and
/// `<pid>.token`. The sandbox hides it from the model's commands.
pub fn run_dir() -> Option<PathBuf> {
    dir().map(|dir| dir.join("run"))
}

/// Reads one message; `None` at the end of the stream.
async fn read_frame<R: AsyncRead + Unpin>(from: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match from.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a message of {len} bytes is too large")));
    }
    let mut body = vec![0u8; len];
    from.read_exact(&mut body).await?;
    Ok(Some(body))
}

async fn write_frame<W: AsyncWrite + Unpin>(to: &mut W, body: &[u8]) -> std::io::Result<()> {
    to.write_all(&(body.len() as u32).to_le_bytes()).await?;
    to.write_all(body).await?;
    to.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flags() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_flag(args(&["--chrome", "hi"])), (Some(true), args(&["hi"])));
        assert_eq!(parse_flag(args(&["-c", "--no-chrome"])), (Some(false), args(&["-c"])));
        assert_eq!(parse_flag(args(&["hi"])), (None, args(&["hi"])));
        assert!(host_launch(&args(&[&format!("chrome-extension://{EXTENSION_ID}/")])));
        assert!(!host_launch(&args(&["chrome", "install"])));
    }

    #[tokio::test]
    async fn frames_are_json_after_their_length() {
        let mut wire = Vec::new();
        write_frame(&mut wire, br#"{"a":1}"#).await.unwrap();
        write_frame(&mut wire, b"").await.unwrap();
        assert_eq!(&wire[..4], &[7, 0, 0, 0]);
        let mut from = wire.as_slice();
        assert_eq!(read_frame(&mut from).await.unwrap().unwrap(), br#"{"a":1}"#);
        assert_eq!(read_frame(&mut from).await.unwrap().unwrap(), b"");
        assert!(read_frame(&mut from).await.unwrap().is_none());
        let mut huge: &[u8] = &[0xff, 0xff, 0xff, 0x7f, 1];
        assert!(read_frame(&mut huge).await.is_err());
    }
}
