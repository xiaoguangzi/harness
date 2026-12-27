//! The native messaging host: the process Chrome starts for the extension.
//! It listens on a socket in [`run_dir`](super::run_dir) and passes each
//! harness process's requests to the extension over stdout, and the
//! extension's answers, read from stdin, back to the process that asked.
//! It runs until the extension disconnects (the browser quit, or the
//! extension was reloaded).

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{MAX_TO_BROWSER, read_frame, write_frame};

/// How long a harness process has to give the token.
const HANDSHAKE: Duration = Duration::from_secs(5);
/// How long a harness process that connects at once waits for the
/// extension to say what it is.
const HELLO: Duration = Duration::from_secs(2);

/// A request passed to the extension, and who waits for its answer.
struct Pending {
    client: u64,
    /// The id the client gave it.
    id: Value,
    to: UnboundedSender<Vec<u8>>,
}

#[derive(Default)]
struct State {
    /// The last id given to a request on its way to the extension.
    last: u64,
    pending: HashMap<u64, Pending>,
    /// The identity advertised for this native port's lifetime. Never replace it under connected clients.
    hello: Value,
}

/// The socket and token of this host, removed when it ends.
struct Files(Vec<PathBuf>);

impl Drop for Files {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Runs as the native host on stdin and stdout until the extension goes.
pub async fn run() -> ExitCode {
    let Some(dir) = super::run_dir() else {
        eprintln!("harness chrome host: HOME is not set");
        return ExitCode::FAILURE;
    };
    let serving = serve(&dir, tokio::io::stdin(), tokio::io::stdout());
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let stopped = async {
        match terminate.as_mut() {
            Some(signal) => signal.recv().await,
            None => std::future::pending().await,
        }
    };
    let code = tokio::select! {
        served = serving => match served {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("harness chrome host: {e:#}");
                1
            }
        },
        _ = stopped => 0,
    };
    // Not by returning: a read of stdin may still block its thread.
    std::process::exit(code)
}

/// Serves harness processes on a socket in `dir` until `from_browser` ends.
pub(super) async fn serve<R, W>(dir: &Path, from_browser: R, to_browser: W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_at(dir, std::process::id(), from_browser, to_browser).await
}

/// A distinct endpoint per host.
pub(super) async fn serve_at<R, W>(
    dir: &Path,
    pid: u32,
    mut from_browser: R,
    to_browser: W,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    sweep(dir);
    let (socket, token_file) = (
        dir.join(format!("{pid}.sock")),
        dir.join(format!("{pid}.token")),
    );
    let _ = std::fs::remove_file(&socket);
    let token: Arc<str> = crate::util::random_token().into();
    crate::settings::write_private(&token_file, &token)
        .with_context(|| format!("writing {}", token_file.display()))?;
    let _files = Files(vec![socket.clone(), token_file]);
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("listening on {}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;

    let state = Arc::new(Mutex::new(State::default()));
    let (out, mut outgoing) = unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(async move {
        let mut to_browser = to_browser;
        while let Some(frame) = outgoing.recv().await {
            if write_frame(&mut to_browser, &frame).await.is_err() {
                break;
            }
        }
    });
    let accepting = {
        let state = state.clone();
        tokio::spawn(async move {
            // Dropped with this task, which ends them all.
            let mut serving = tokio::task::JoinSet::new();
            let mut clients = 0u64;
            while let Ok((stream, _)) = listener.accept().await {
                clients += 1;
                serving.spawn(client(
                    stream,
                    clients,
                    token.clone(),
                    state.clone(),
                    out.clone(),
                ));
            }
        })
    };
    while let Ok(Some(body)) = read_frame(&mut from_browser).await {
        let Ok(mut message) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if message["type"] == "hello" {
            let mut state = state.lock().unwrap();
            if !state.hello.is_null() && state.hello != message {
                break;
            }
            state.hello = message;
            continue;
        }
        let Some(id) = message["id"].as_u64() else {
            continue;
        };
        let Some(pending) = state.lock().unwrap().pending.remove(&id) else {
            continue;
        };
        message["id"] = pending.id;
        let _ = pending.to.send(message.to_string().into_bytes());
    }
    accepting.abort();
    writer.abort();
    Ok(())
}

/// One harness process: checks its token, then passes its requests on.
async fn client(
    stream: UnixStream,
    number: u64,
    token: Arc<str>,
    state: Arc<Mutex<State>>,
    out: UnboundedSender<Vec<u8>>,
) {
    let (mut reading, mut writing) = stream.into_split();
    let first = tokio::time::timeout(HANDSHAKE, read_frame(&mut reading)).await;
    let given = match first {
        Ok(Ok(Some(body))) => serde_json::from_slice::<Value>(&body).unwrap_or_default(),
        _ => return,
    };
    if given["token"].as_str() != Some(&*token) {
        let _ = write_frame(
            &mut writing,
            json!({"ok": false, "error": "wrong token"})
                .to_string()
                .as_bytes(),
        )
        .await;
        return;
    }
    // A harness process that was waiting for the browser to start may be
    // here before the extension has said what it is.
    let waited = tokio::time::Instant::now();
    while state.lock().unwrap().hello.is_null() && waited.elapsed() < HELLO {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let hello = state.lock().unwrap().hello.clone();
    if write_frame(
        &mut writing,
        json!({"ok": true, "hello": hello}).to_string().as_bytes(),
    )
    .await
    .is_err()
    {
        return;
    }
    let (to, mut answers) = unbounded_channel::<Vec<u8>>();
    // Ends with this task.
    let mut writer = tokio::task::JoinSet::new();
    writer.spawn(async move {
        while let Some(frame) = answers.recv().await {
            if write_frame(&mut writing, &frame).await.is_err() {
                break;
            }
        }
    });
    while let Ok(Some(body)) = read_frame(&mut reading).await {
        let Ok(mut message) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let id = message["id"].take();
        if body.len() + 32 > MAX_TO_BROWSER {
            let error = format!(
                "The request is {} bytes; Chrome takes at most {MAX_TO_BROWSER} from a native host.",
                body.len()
            );
            let _ = to.send(json!({"id": id, "error": error}).to_string().into_bytes());
            continue;
        }
        let global = {
            let mut state = state.lock().unwrap();
            state.last += 1;
            let global = state.last;
            state.pending.insert(
                global,
                Pending {
                    client: number,
                    id,
                    to: to.clone(),
                },
            );
            global
        };
        message["id"] = global.into();
        if out.send(message.to_string().into_bytes()).is_err() {
            break;
        }
    }
    state
        .lock()
        .unwrap()
        .pending
        .retain(|_, pending| pending.client != number);
}

/// Removes the sockets and tokens of hosts that no longer run (killed
/// before they could).
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let pid = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<i32>().ok());
        if pid.is_some_and(|pid| !alive(pid)) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether a process `pid` exists.
pub(super) fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process can be signalled.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}
