//! The harness's end of the bridge. Connections belong to authenticated extension
//! instances; selecting which instance to use belongs to each conversation.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::unix::fs::symlink;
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
const MISSING: &str = "No browser is connected: start Chrome (or the browser you added the harness extension to) with the \
                       extension enabled. `harness chrome install` sets it up; `harness chrome status` says what is missing.";
const CHOOSE: &str =
    "Use `/chrome` to see the instances, then `/chrome select <instance>` in this conversation.";
const LOST: &str =
    "The connection to the browser was lost (it quit, or the harness extension was reloaded)";
const UNKNOWN: &str = "the outcome is unknown: the action may have taken effect. It was not replayed. Check the tab before retrying.";

/// Identifiers are opaque, but must be safe to paste into a command (and sessions into a pin filename).
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn printable(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 256 && !label.chars().any(char::is_control)
}

#[derive(Clone, Debug, serde::Deserialize)]
struct Hello {
    browser: String,
    instance: String,
    version: String,
}

impl Hello {
    fn label(&self) -> String {
        format!(
            "{} (extension {}, instance {})",
            self.browser, self.version, self.instance
        )
    }
}

#[derive(Default)]
struct Discovery {
    live: Vec<Arc<Connection>>,
    /// A live host that cannot be identified/authenticated must not make another look like the only one.
    problems: Vec<String>,
}

impl Discovery {
    fn list(&self) -> Vec<String> {
        let mut lines: Vec<_> = self
            .live
            .iter()
            .map(|c| format!("browser: connected to {}", c.hello.label()))
            .collect();
        lines.extend(self.problems.iter().map(|p| format!("browser: {p}")));
        if lines.is_empty() {
            lines.push(format!("browser: {MISSING}"));
        }
        lines
    }

    /// Never break a tie by socket or process age, not even if two profiles report the same id.
    fn choose(&self, instance: Option<&str>) -> Result<Arc<Connection>, String> {
        let matches: Vec<_> = self
            .live
            .iter()
            .filter(|c| instance.is_none_or(|i| c.hello.instance == i))
            .collect();
        match matches.as_slice() {
            [c] if instance.is_some() || self.problems.is_empty() => Ok((*c).clone()),
            [] if instance.is_none() && self.problems.is_empty() => Err(MISSING.into()),
            [] if instance.is_some() => Err(format!(
                "Instance {} is not connected. {} {CHOOSE}",
                instance.unwrap(),
                self.list().join("\n")
            )),
            [_, _, ..] if instance.is_some() => Err(format!(
                "Several live extensions report the same instance {}. Close the duplicate before using this profile. {CHOOSE}",
                instance.unwrap()
            )),
            _ => Err(format!(
                "Cannot automatically select a single browser. {}\n{CHOOSE}",
                self.list().join("\n")
            )),
        }
    }
}

/// The requests waiting for an answer, and whether any more will come.
#[derive(Default)]
struct Calls {
    closed: bool,
    waiting: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
}

type Waiting = Arc<Mutex<Calls>>;

pub struct Bridge {
    /// Where the hosts' sockets, tokens and conversation pins are, hidden from sandboxed commands.
    dir: Option<PathBuf>,
    /// A session may reuse its authenticated connection, even if another browser starts later.
    /// Serialize discovery/selection, never the time spent waiting for a browser action's answer.
    connections: tokio::sync::Mutex<BTreeMap<PathBuf, Arc<Connection>>>,
    /// A selection takes effect before any later request can choose/send to the old instance.
    routes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

struct Connection {
    writing: tokio::sync::Mutex<OwnedWriteHalf>,
    waiting: Waiting,
    next: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
    hello: Hello,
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
        Self {
            dir,
            connections: Default::default(),
            routes: Default::default(),
        }
    }

    /// Pins survive a host restart, and a new harness resuming the same conversation. Encode
    /// the session to distinguish even names differing only in case on a case-insensitive volume.
    fn pin_file(&self, session: &str) -> Result<PathBuf, String> {
        if !valid_id(session) {
            return Err("Invalid Chrome conversation id; no request was sent.".into());
        }
        let key: String = session.bytes().map(|b| format!("{b:02x}")).collect();
        Ok(self.dir.as_ref().ok_or(MISSING)?.join(format!("pin-{key}")))
    }

    fn route_lock(&self, session: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.routes
            .lock()
            .unwrap()
            .entry(session.to_owned())
            .or_default()
            .clone()
    }

    async fn route(
        &self,
        session: &str,
        select: Option<&str>,
        refresh: bool,
        reconnect: bool,
    ) -> Result<(Arc<Connection>, Discovery, tokio::sync::OwnedMutexGuard<()>), String> {
        let route = self.route_lock(session).lock_owned().await;
        let pin = self.pin_file(session)?;
        let mut held = self.connections.lock().await;
        let pinned = pinned_at(&pin)?;
        if !refresh
            && select.is_none()
            && let Some(wanted) = &pinned
        {
            let mut matches = held
                .values()
                .filter(|c| c.hello.instance == *wanted && c.is_open());
            if let Some(c) = matches.next()
                && matches.next().is_none()
            {
                return Ok((c.clone(), Discovery::default(), route));
            }
        }
        if reconnect && let Some(wanted) = &pinned {
            // Re-open our socket, not the extension's native port. An in-flight request keeps
            // its original Arc and can still receive an answer; nothing on it is retransmitted.
            held.retain(|_, c| c.hello.instance != *wanted);
        }
        let found = discover(self.dir.as_deref(), &mut held).await;
        let mut connection = found.choose(select.or(pinned.as_deref())).map_err(|e| {
            if select.is_none() && let Some(wanted) = &pinned {
                format!("This conversation is pinned to {wanted}; it will not use another browser. Start that profile and use `/chrome reconnect`.\n{e}")
            } else { e }
        })?;
        if select.is_some() || pinned.is_none() {
            let winner = save_pin(&pin, &connection.hello.instance, select.is_some())?;
            if winner != connection.hello.instance {
                // Another harness using the same session won the first-use race.
                connection = found.choose(Some(&winner))?;
            }
        }
        Ok((connection, found, route))
    }

    /// `harness chrome status`: only authenticated hellos, no conversation registered and no action sent.
    pub async fn status(&self) -> Vec<String> {
        let mut held = self.connections.lock().await;
        discover(self.dir.as_deref(), &mut held).await.list()
    }

    /// `/chrome` (also after select/reconnect). Register with a read-only request, so the popup
    /// can offer this conversation before the model needs a tab. Never send it to every browser.
    pub async fn register(
        &self,
        session: &str,
        select: Option<&str>,
        reconnect: bool,
    ) -> Result<Vec<String>, String> {
        let (connection, found, _route) = self.route(session, select, true, reconnect).await?;
        let mut lines = found.list();
        lines.push(format!(
            "conversation {session}: pinned to {}",
            connection.hello.label()
        ));
        match connection.request(session, "tabs", json!({}), HANDSHAKE, _route).await {
            Ok(_) => lines.push("Open the harness extension popup in that browser to share a tab with this conversation.".into()),
            Err(e) => lines.push(format!("Could not register this conversation with the popup: {e}")),
        }
        Ok(lines)
    }

    /// Asks the conversation's extension once; only the caller (not the model) supplies its scope.
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, String> {
        let session = super::SESSION
            .try_with(Clone::clone)
            .map_err(|_| "Chrome needs a conversation to run in; no request was sent.")?;
        let (connection, _, _route) = self.route(&session, None, false, false).await?;
        connection
            .request(&session, method, params, wait, _route)
            .await
    }
}

/// A pin is a symlink used *only* with read_link, never followed. symlink gives first use an
/// atomic create-if-absent across processes; only an explicit selection can replace it.
fn pinned_at(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_link(path) {
        Ok(target) => target
            .to_str()
            .filter(|id| valid_id(id))
            .map(|id| Some(id.to_owned()))
            .ok_or_else(|| "Invalid saved Chrome instance; no request was sent.".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "Cannot read the saved Chrome instance: {e}. No request was sent."
        )),
    }
}

fn save_pin(path: &Path, instance: &str, replace: bool) -> Result<String, String> {
    let result = if replace {
        let tmp = path.with_file_name(format!("select-{}", crate::util::random_token()));
        symlink(instance, &tmp).and_then(|()| {
            std::fs::rename(&tmp, path).inspect_err(|_| {
                let _ = std::fs::remove_file(tmp);
            })
        })
    } else {
        symlink(instance, path)
    };
    match result {
        Ok(()) => Ok(instance.to_owned()),
        Err(e) if !replace && e.kind() == io::ErrorKind::AlreadyExists => {
            pinned_at(path)?.ok_or_else(|| "The Chrome selection changed; run `/chrome`.".into())
        }
        Err(e) => Err(format!(
            "Cannot save this conversation's Chrome instance: {e}. No request was sent."
        )),
    }
}

/// Discover every live host for an unpinned conversation. The directory order and socket
/// mtimes are never used to select a profile. Handshake timeouts run in parallel.
async fn discover(dir: Option<&Path>, held: &mut BTreeMap<PathBuf, Arc<Connection>>) -> Discovery {
    let mut found = Discovery::default();
    let Some(dir) = dir else { return found };
    let sockets: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| match entry {
                Ok(entry) if entry.path().extension().is_some_and(|e| e == "sock") => {
                    Some(entry.path())
                }
                Ok(_) => None,
                Err(e) => {
                    found
                        .problems
                        .push(format!("Cannot inspect a Chrome host: {e}"));
                    None
                }
            })
            .collect(),
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                found.problems.push(format!(
                    "Cannot inspect the Chrome connection directory: {e}"
                ));
            }
            return found;
        }
    };
    held.retain(|path, c| sockets.contains(path) && c.is_open());
    let new = sockets
        .into_iter()
        .filter(|p| !held.contains_key(p))
        .map(|p| async move {
            let result = open(&p).await;
            (p, result)
        });
    for (path, result) in futures::future::join_all(new).await {
        match result {
            Ok(c) => {
                held.insert(path, Arc::new(c));
            }
            Err(problem) => found.problems.extend(problem),
        }
    }
    found.live = held.values().filter(|c| c.is_open()).cloned().collect();
    found
        .live
        .sort_by(|a, b| a.hello.instance.cmp(&b.hello.instance));
    found.problems.sort();
    found
}

impl Connection {
    fn is_open(&self) -> bool {
        !self.waiting.lock().unwrap().closed
    }

    async fn request(
        &self,
        session: &str,
        method: &str,
        params: Value,
        wait: Duration,
        _route: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        let body =
            json!({"id": id, "session": session, "method": method, "params": params}).to_string();
        {
            let mut writing = self.writing.lock().await;
            {
                let mut calls = self.waiting.lock().unwrap();
                if calls.closed {
                    return Err(format!(
                        "{LOST}; no request was sent. Use `/chrome reconnect` to reconnect to the same instance."
                    ));
                }
                calls.waiting.insert(id, answer);
            }
            // Cancellation during a partial frame also poisons this stream. Never append the
            // next caller's frame to an interrupted one, or retransmit an action after a write.
            let mut frame = Writing {
                waiting: &self.waiting,
                complete: false,
            };
            write_frame(&mut *writing, body.as_bytes())
                .await
                .map_err(|_| format!("{LOST} while writing; {UNKNOWN}"))?;
            frame.complete = true;
        }
        // Selection/reconnect need only wait until the frame has been written, not for its answer.
        drop(_route);
        let _forget = Forget(&self.waiting, id);
        match tokio::time::timeout(wait, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!("{LOST} before it answered; {UNKNOWN}")),
            Err(_) => Err(format!(
                "The browser did not answer within {} s; {UNKNOWN} The page may be busy, or waiting for the user at a dialog or permission prompt.",
                wait.as_secs()
            )),
        }
    }
}

struct Writing<'a> {
    waiting: &'a Waiting,
    complete: bool,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        if !self.complete {
            let mut calls = self.waiting.lock().unwrap();
            calls.closed = true;
            calls.waiting.clear();
        }
    }
}

/// Connects to the host at `socket`; `None` as the error for one that is
/// gone, which is nothing to tell.
async fn open(socket: &Path) -> Result<Connection, Option<String>> {
    let stream = match tokio::time::timeout(HANDSHAKE, UnixStream::connect(socket)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(e))
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            // A host killed before it removed its files.
            let pid = socket
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<i32>().ok());
            if pid.is_some_and(|pid| !super::host::alive(pid)) {
                let _ = std::fs::remove_file(socket);
                let _ = std::fs::remove_file(socket.with_extension("token"));
            }
            return Err(None);
        }
        Ok(Err(e)) => {
            return Err(Some(format!(
                "Cannot connect to a Chrome host: {e}. Run `harness chrome status`."
            )));
        }
        Err(_) => {
            return Err(Some(
                "A Chrome host did not accept a connection; reload the harness extension.".into(),
            ));
        }
    };
    let token = std::fs::read_to_string(socket.with_extension("token")).map_err(|e| {
        Some(format!(
            "Cannot read a Chrome host's token: {e}. Reload the harness extension."
        ))
    })?;
    let (mut reading, mut writing) = stream.into_split();
    let hello = async {
        write_frame(
            &mut writing,
            json!({"token": token.trim()}).to_string().as_bytes(),
        )
        .await
        .ok()?;
        let body = read_frame(&mut reading).await.ok()??;
        serde_json::from_slice::<Value>(&body).ok()
    };
    let reply = tokio::time::timeout(HANDSHAKE, hello).await.ok().flatten().filter(|reply| reply["ok"] == true)
        .ok_or_else(|| Some("A Chrome host did not authenticate or answer its handshake. Reload the harness extension and run `/chrome` again.".into()))?;
    let hello = &reply["hello"];
    let browser = hello["browser"]
        .as_str()
        .filter(|s| printable(s))
        .unwrap_or("a browser");
    if hello["protocol"].as_u64() != Some(PROTOCOL) {
        let theirs = hello["protocol"]
            .as_u64()
            .map_or("an unknown version".to_string(), |v| format!("version {v}"));
        return Err(Some(format!(
            "The harness extension in {browser} speaks protocol {theirs}; this harness needs version {PROTOCOL}. Run `harness chrome \
             install`, then reload the extension at chrome://extensions."
        )));
    }
    let hello: Hello = serde_json::from_value::<Hello>(hello.clone()).ok()
        .filter(|h| valid_id(&h.instance) && printable(&h.browser) && printable(&h.version))
        .ok_or_else(|| Some(format!("The harness extension in {browser} did not identify its instance, browser and version. \
                                    Run `harness chrome install`, then reload it at chrome://extensions.")))?;
    let waiting: Waiting = Arc::default();
    let reader = {
        let waiting = waiting.clone();
        tokio::spawn(async move {
            while let Ok(Some(body)) = read_frame(&mut reading).await {
                let Ok(mut message) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                let Some(answer) = message["id"]
                    .as_u64()
                    .and_then(|id| waiting.lock().unwrap().waiting.remove(&id))
                else {
                    continue;
                };
                let result = match message.get("error") {
                    Some(error) => Err(error
                        .as_str()
                        .map_or_else(|| error.to_string(), String::from)),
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
    Ok(Connection {
        writing: tokio::sync::Mutex::new(writing),
        waiting,
        next: AtomicU64::new(1),
        reader,
        hello,
    })
}
