//! The harness's end of the bridge: a connection to the native host a
//! browser's extension started, shared by every conversation of this
//! process and opened when a tool first needs it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::oneshot;

use super::{PROTOCOL, read_frame, write_frame};

const HANDSHAKE: Duration = Duration::from_secs(5);

/// The requests waiting for an answer, and whether any more will come.
#[derive(Default)]
struct Calls {
    closed: bool,
    waiting: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
}

type Waiting = Arc<Mutex<Calls>>;

pub struct Bridge {
    /// Where the hosts' sockets are.
    dir: Option<PathBuf>,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
}

struct Connection {
    writing: tokio::sync::Mutex<OwnedWriteHalf>,
    waiting: Waiting,
    next: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
    /// The browser at the other end, as its extension named it.
    browser: String,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Takes a request off the waiting list when its call ends, answered or not.
struct Forget<'a>(&'a Waiting, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().waiting.remove(&self.1);
    }
}

/// The bridge to the browser of this user.
pub fn shared() -> &'static Bridge {
    static SHARED: OnceLock<Bridge> = OnceLock::new();
    SHARED.get_or_init(|| Bridge::at(super::run_dir()))
}

impl Bridge {
    pub fn at(dir: Option<PathBuf>) -> Self {
        Self { dir, connection: tokio::sync::Mutex::new(None) }
    }

    async fn connection(&self) -> Result<Arc<Connection>, String> {
        let mut held = self.connection.lock().await;
        if let Some(open) = held.as_ref().filter(|c| !c.waiting.lock().unwrap().closed) {
            return Ok(open.clone());
        }
        let opened = Arc::new(connect(self.dir.as_deref()).await?);
        *held = Some(opened.clone());
        Ok(opened)
    }

    /// The browser connected, connecting to it first if need be.
    pub async fn browser(&self) -> Result<String, String> {
        Ok(self.connection().await?.browser.clone())
    }

    /// Asks the extension for `method` and waits for its answer, `wait` at most.
    pub async fn request(&self, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        let connection = self.connection().await?;
        let id = connection.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        let lost = "The connection to the browser was lost (it quit, or the harness extension was reloaded)";
        {
            let mut calls = connection.waiting.lock().unwrap();
            if calls.closed {
                return Err(format!("{lost}; the call did not go out. The next call connects again."));
            }
            calls.waiting.insert(id, answer);
        }
        let _forget = Forget(&connection.waiting, id);
        let body = json!({"id": id, "method": method, "params": params}).to_string();
        if write_frame(&mut *connection.writing.lock().await, body.as_bytes()).await.is_err() {
            return Err(format!("{lost}; the call did not go out. The next call connects again."));
        }
        match tokio::time::timeout(wait, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!("{lost} before it answered; the call may have taken effect. The next call connects again.")),
            Err(_) => Err(format!(
                "The browser did not answer within {} s; the call may still take effect. The page may be busy, or a dialog \
                 or permission prompt may be waiting in the tab for the user.",
                wait.as_secs()
            )),
        }
    }
}

/// Connects to the host started most recently that answers.
async fn connect(dir: Option<&Path>) -> Result<Connection, String> {
    let missing = "No browser is connected: the harness extension is not running in any. Start Chrome (or the \
                   browser it was added to) with the extension enabled; `harness chrome install` sets it up, and \
                   `harness chrome status` says what is missing.";
    let Some(dir) = dir else { return Err(missing.into()) };
    let mut sockets: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "sock"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .collect();
    sockets.sort_by_key(|socket| std::cmp::Reverse(socket.0));
    let mut problems = Vec::new();
    for (_, socket) in sockets {
        match open(&socket).await {
            Ok(connection) => return Ok(connection),
            Err(problem) => problems.extend(problem),
        }
    }
    Err(if problems.is_empty() { missing.into() } else { problems.join(" ") })
}

/// Connects to the host at `socket`; `None` as the error for one that is
/// gone, which is nothing to tell.
async fn open(socket: &Path) -> Result<Connection, Option<String>> {
    let stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(_) => {
            // A host killed before it removed its files.
            let pid = socket.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<i32>().ok());
            if pid.is_some_and(|pid| !super::host::alive(pid)) {
                let _ = std::fs::remove_file(socket);
                let _ = std::fs::remove_file(socket.with_extension("token"));
            }
            return Err(None);
        }
    };
    let token = std::fs::read_to_string(socket.with_extension("token")).map_err(|_| None)?;
    let (mut reading, mut writing) = stream.into_split();
    let hello = async {
        write_frame(&mut writing, json!({"token": token.trim()}).to_string().as_bytes()).await.ok()?;
        let body = read_frame(&mut reading).await.ok()??;
        serde_json::from_slice::<Value>(&body).ok()
    };
    let reply = tokio::time::timeout(HANDSHAKE, hello).await.ok().flatten().filter(|reply| reply["ok"] == true).ok_or(None)?;
    let hello = &reply["hello"];
    let browser = hello["browser"].as_str().unwrap_or("a browser").to_string();
    if hello["protocol"].as_u64() != Some(PROTOCOL) {
        let theirs = hello["protocol"].as_u64().map_or("an unknown version".to_string(), |v| format!("version {v}"));
        return Err(Some(format!(
            "The harness extension in {browser} is {theirs}; this harness needs version {PROTOCOL}. Run `harness chrome \
             install`, then reload the extension at chrome://extensions."
        )));
    }
    let waiting: Waiting = Arc::default();
    let reader = {
        let waiting = waiting.clone();
        tokio::spawn(async move {
            while let Ok(Some(body)) = read_frame(&mut reading).await {
                let Ok(mut message) = serde_json::from_slice::<Value>(&body) else { continue };
                let Some(answer) = message["id"].as_u64().and_then(|id| waiting.lock().unwrap().waiting.remove(&id)) else { continue };
                let result = match message.get("error") {
                    Some(error) => Err(error.as_str().map_or_else(|| error.to_string(), String::from)),
                    None => Ok(message["result"].take()),
                };
                let _ = answer.send(result);
            }
            // Whoever still waits learns that the connection is gone.
            let mut calls = waiting.lock().unwrap();
            calls.closed = true;
            calls.waiting.clear();
        })
    };
    Ok(Connection { writing: tokio::sync::Mutex::new(writing), waiting, next: AtomicU64::new(1), reader, browser })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, DuplexStream};

    /// A host on `dir` whose browser end is the returned streams: what the
    /// host reads from the extension, and what it writes to it.
    fn host(dir: &Path) -> (DuplexStream, DuplexStream, tokio::task::JoinHandle<()>) {
        let (extension_out, host_in) = tokio::io::duplex(1 << 16);
        let (host_out, extension_in) = tokio::io::duplex(1 << 16);
        let dir = dir.to_path_buf();
        let serving = tokio::spawn(async move {
            super::super::host::serve(&dir, host_in, host_out).await.unwrap();
        });
        (extension_out, extension_in, serving)
    }

    async fn say(to: &mut DuplexStream, message: Value) {
        write_frame(to, message.to_string().as_bytes()).await.unwrap();
    }

    async fn hear(from: &mut DuplexStream) -> Value {
        serde_json::from_slice(&read_frame(from).await.unwrap().unwrap()).unwrap()
    }

    async fn socket_in(dir: &Path) -> PathBuf {
        for _ in 0..200 {
            let found = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "sock"));
            if let Some(socket) = found {
                return socket;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the host did not start listening");
    }

    #[tokio::test]
    async fn requests_reach_the_extension_and_answers_come_back_to_who_asked() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("run");
        let (mut to_host, mut from_host, serving) = host(&dir);
        say(&mut to_host, json!({"type": "hello", "protocol": PROTOCOL, "browser": "Test 1"})).await;
        socket_in(&dir).await;

        let (first, second) = (Bridge::at(Some(dir.clone())), Bridge::at(Some(dir.clone())));
        assert_eq!(first.browser().await.unwrap(), "Test 1");
        let wait = Duration::from_secs(5);
        let asked = tokio::spawn(async move {
            let a = first.request("tabs", json!({}), wait);
            let b = second.request("navigate", json!({"url": "example.com"}), wait);
            tokio::join!(a, b)
        });
        // Each got an id of the host's; the answers go out in the other order.
        let (one, two) = (hear(&mut from_host).await, hear(&mut from_host).await);
        assert_ne!(one["id"], two["id"]);
        for request in [&two, &one] {
            let method = request["method"].as_str().unwrap();
            if method == "tabs" {
                say(&mut to_host, json!({"id": request["id"], "result": {"text": "no tabs"}})).await;
            } else {
                assert_eq!(request["params"]["url"], "example.com");
                say(&mut to_host, json!({"id": request["id"], "error": "cannot open"})).await;
            }
        }
        let (tabs, navigate) = asked.await.unwrap();
        assert_eq!(tabs.unwrap()["text"], "no tabs");
        assert_eq!(navigate.unwrap_err(), "cannot open");

        // The extension goes: the host ends and removes its files.
        to_host.shutdown().await.unwrap();
        drop(to_host);
        serving.await.unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn only_who_has_the_token_gets_in_and_a_lost_browser_is_told() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("run");
        let none = Bridge::at(Some(dir.clone())).browser().await.unwrap_err();
        assert!(none.contains("No browser is connected"), "{none}");

        let (mut to_host, mut from_host, serving) = host(&dir);
        say(&mut to_host, json!({"type": "hello", "protocol": PROTOCOL, "browser": "Test 1"})).await;
        let socket = socket_in(&dir).await;
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(socket.with_extension("token")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);

        let mut stranger = UnixStream::connect(&socket).await.unwrap();
        write_frame(&mut stranger, br#"{"token": "guess"}"#).await.unwrap();
        let refused: Value = serde_json::from_slice(&read_frame(&mut stranger).await.unwrap().unwrap()).unwrap();
        assert_eq!(refused["ok"], false);
        assert!(read_frame(&mut stranger).await.unwrap().is_none(), "and is hung up on");

        let bridge = Arc::new(Bridge::at(Some(dir.clone())));
        let asking = {
            let bridge = bridge.clone();
            tokio::spawn(async move { bridge.request("tabs", json!({}), Duration::from_secs(5)).await })
        };
        assert_eq!(hear(&mut from_host).await["method"], "tabs");
        let slow = bridge.request("tabs", json!({}), Duration::from_millis(50)).await.unwrap_err();
        assert!(slow.contains("did not answer"), "{slow}");
        drop(to_host);
        serving.await.unwrap();
        let lost = asking.await.unwrap().unwrap_err();
        assert!(lost.contains("lost"), "{lost}");
        let gone = bridge.request("tabs", json!({}), Duration::from_secs(1)).await.unwrap_err();
        assert!(gone.contains("No browser is connected"), "{gone}");
    }

    #[tokio::test]
    async fn an_extension_of_another_version_is_named() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("run");
        let (mut to_host, _from_host, _serving) = host(&dir);
        say(&mut to_host, json!({"type": "hello", "protocol": PROTOCOL + 1, "browser": "Test 2"})).await;
        socket_in(&dir).await;
        let old = Bridge::at(Some(dir)).browser().await.unwrap_err();
        assert!(old.contains("Test 2") && old.contains("harness chrome install"), "{old}");
    }
}
