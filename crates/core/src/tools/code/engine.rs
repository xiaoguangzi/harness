//! The JavaScript side of the `code` tool: one QuickJS context per `code`
//! tool (so per conversation or subagent), kept on a thread of its own, so
//! what one script defines at its top level is there for the next. QuickJS
//! has no file system, network or process access of its own (the `std`/`os`
//! modules are not built in); the only way out is `__send`, which hands a
//! tool call to the async side and gets its result back through [`Reply`].

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::{
    Context, Ctx, FromJs, Function, Object, Promise, Runtime, Value, promise::PromiseState,
};
use serde_json::Value as Json;

use super::rewrite::lexical_to_var;
use super::signature::identifier;

/// What the scripts of one context may allocate, together.
const MEMORY_LIMIT: usize = 256 << 20;
/// Well below the stack of the context's thread ([`THREAD_STACK`]).
const STACK_LIMIT: usize = 1 << 20;
const THREAD_STACK: usize = 4 << 20;
/// What `print` may collect in one script before it is stopped.
const PRINT_LIMIT: usize = 16 << 20;

/// A tool call the script made.
pub(super) struct Call {
    pub id: u64,
    pub name: String,
    pub input: Json,
    pub selection: Option<Vec<usize>>,
}

/// The result of the call `id`: its text, which is its error unless `ok`,
/// and the value that stands for it in a script, if it has one.
pub(super) struct Reply {
    pub id: u64,
    pub ok: bool,
    pub text: String,
    pub value: Option<Json>,
}

/// How a script ended.
#[derive(Debug, PartialEq)]
pub(super) enum End {
    /// It returned (or ran to its end).
    Done,
    /// It threw, or a call it made failed and it did not catch that, with
    /// this message.
    Threw(String),
    /// It was stopped from outside: timed out, cancelled or halted.
    Stopped,
}

/// A tool the script can call.
pub(super) struct Callable {
    pub name: String,
    pub description: String,
    pub signature: String,
    pub schema: Json,
}

/// One script to run. Its tool calls go to `calls`; their results come back
/// through `replies`, in any order. `stop` set, or `replies` closed, ends
/// it; `timeout_ms` bounds the script's own execution, not the time it
/// spends waiting for its tool calls. What it printed (and returned) and how
/// it ended go to `done`; `timed_out` says whether its own time ran out.
pub(super) struct Job {
    pub code: String,
    pub calls: tokio::sync::mpsc::Sender<Call>,
    pub replies: std::sync::mpsc::Receiver<Reply>,
    pub stop: Arc<AtomicBool>,
    pub timeout_ms: u64,
    pub timed_out: Arc<AtomicBool>,
    pub done: tokio::sync::oneshot::Sender<(String, End)>,
}

/// How much time a script has spent executing JavaScript itself: time
/// spent blocked waiting for a tool call's reply does not count.
struct Limit {
    timeout: Duration,
    state: Mutex<LimitState>,
    expired: AtomicBool,
}

struct LimitState {
    started: Instant,
    waited: Duration,
    waiting_since: Option<Instant>,
}

impl Limit {
    fn new(timeout_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            timeout: Duration::from_millis(timeout_ms),
            state: Mutex::new(LimitState {
                started: Instant::now(),
                waited: Duration::ZERO,
                waiting_since: None,
            }),
            expired: AtomicBool::new(false),
        })
    }

    fn waiting(&self) {
        self.state.lock().unwrap().waiting_since = Some(Instant::now());
    }

    fn resumed(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(since) = state.waiting_since.take() {
            state.waited += since.elapsed();
        }
    }

    /// Whether the script's own execution has used its budget; latched once
    /// it has, so the interrupt handler sees the same answer afterwards.
    fn check(&self) -> bool {
        if self.expired.load(Ordering::Relaxed) {
            return true;
        }
        let state = self.state.lock().unwrap();
        let paused = state.waited
            + state
                .waiting_since
                .map(|since| since.elapsed())
                .unwrap_or_default();
        let active = state.started.elapsed().saturating_sub(paused);
        let expired = active >= self.timeout;
        drop(state);
        if expired {
            self.expired.store(true, Ordering::Relaxed);
        }
        expired
    }

    /// What is left of the script's own time.
    fn remaining(&self) -> Duration {
        let state = self.state.lock().unwrap();
        let active = state.started.elapsed().saturating_sub(state.waited);
        self.timeout.saturating_sub(active)
    }

    fn is_expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }
}

/// The context scripts run in, on a thread started with the first script
/// and ended when this is dropped. Scripts run one at a time, in the order
/// they come.
pub(super) struct Session {
    tools: Arc<[Callable]>,
    jobs: Mutex<Option<std::sync::mpsc::Sender<Job>>>,
}

impl Session {
    pub fn new(tools: Vec<Callable>) -> Self {
        Self {
            tools: tools.into(),
            jobs: Mutex::new(None),
        }
    }

    /// Queues `job`, starting the thread if there is none (or it died).
    pub fn run(&self, job: Job) {
        let mut jobs = self.jobs.lock().unwrap();
        let job = match jobs.as_ref() {
            Some(tx) => match tx.send(job) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(job)) => job,
            },
            None => job,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let tools = self.tools.clone();
        let thread = std::thread::Builder::new()
            .name("code".into())
            .stack_size(THREAD_STACK);
        let started = thread.spawn(move || serve(&tools, rx));
        if let Err(e) = started {
            let _ = job.done.send((
                String::new(),
                End::Threw(format!("could not start the script's thread: {e}")),
            ));
            return;
        }
        let _ = tx.send(job);
        *jobs = Some(tx);
    }
}

/// Runs the jobs that come on `jobs` in one context, made with the first.
/// A context that fails inside (not a script's own error) is dropped, and
/// the next script gets a new one.
fn serve(tools: &[Callable], jobs: std::sync::mpsc::Receiver<Job>) {
    let mut state: Option<State> = None;
    for job in jobs {
        if job.stop.load(Ordering::Relaxed) {
            let _ = job.done.send((String::new(), End::Stopped));
            continue;
        }
        if state.is_none() {
            match State::new(tools) {
                Ok(new) => state = Some(new),
                Err(e) => {
                    let _ = job
                        .done
                        .send((String::new(), End::Threw(format!("internal error: {e}"))));
                    continue;
                }
            }
        }
        let current = state.as_ref().expect("made above");
        let (text, end) = match current.run(
            &job.code,
            job.calls,
            &job.replies,
            &job.stop,
            job.timeout_ms,
            &job.timed_out,
        ) {
            Ok(done) => done,
            Err((text, e)) => {
                state = None;
                let reset = "The context was reset: what earlier scripts defined is gone";
                (text, End::Threw(format!("internal error: {e}. {reset}")))
            }
        };
        let _ = job.done.send((text, end));
    }
}

/// A context and what its globals write to.
struct State {
    // Dropped before the runtime.
    context: Context,
    _runtime: Runtime,
    /// The running script's stop flag, for the interrupt handler.
    stop: Arc<Mutex<Arc<AtomicBool>>>,
    /// The running script's own-execution budget, for the interrupt handler.
    limit: Arc<Mutex<Option<Arc<Limit>>>>,
    /// Where the running script's tool calls go; none between scripts, so
    /// code a finished script left behind calls nothing.
    calls: Rc<RefCell<Option<tokio::sync::mpsc::Sender<Call>>>>,
    /// Calls sent and not yet answered.
    outstanding: Rc<Cell<usize>>,
    timers: Timers,
    printed: Rc<RefCell<String>>,
}

/// The running script's timers, by when they are due and their id.
type Timers = Rc<RefCell<BTreeSet<(Instant, u64)>>>;

impl State {
    fn new(tools: &[Callable]) -> rquickjs::Result<Self> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        runtime.set_max_stack_size(STACK_LIMIT);
        let stop = Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));
        let flag = stop.clone();
        let limit: Arc<Mutex<Option<Arc<Limit>>>> = Arc::new(Mutex::new(None));
        let limit_flag = limit.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            if flag.lock().unwrap().load(Ordering::Relaxed) {
                return true;
            }
            let limit = limit_flag.lock().unwrap().clone();
            limit.is_some_and(|limit| limit.check())
        })));
        let context = Context::full(&runtime)?;
        let state = Self {
            context,
            _runtime: runtime,
            stop,
            limit,
            calls: Rc::default(),
            outstanding: Rc::default(),
            timers: Rc::default(),
            printed: Rc::default(),
        };
        state.context.with(|ctx| install(&ctx, tools, &state))?;
        Ok(state)
    }

    /// Runs `code` to its end. `Err` carries what it printed and how the
    /// context failed.
    fn run(
        &self,
        code: &str,
        calls: tokio::sync::mpsc::Sender<Call>,
        replies: &std::sync::mpsc::Receiver<Reply>,
        stop: &Arc<AtomicBool>,
        timeout_ms: u64,
        timed_out: &AtomicBool,
    ) -> Result<(String, End), (String, rquickjs::Error)> {
        *self.stop.lock().unwrap() = stop.clone();
        let limit = Limit::new(timeout_ms);
        *self.limit.lock().unwrap() = Some(limit.clone());
        // A fresh job: the flag must not carry over from an earlier timeout.
        timed_out.store(false, Ordering::Relaxed);
        self.printed.borrow_mut().clear();
        self.outstanding.set(0);
        self.timers.borrow_mut().clear();
        *self.calls.borrow_mut() = Some(calls);
        let end = self
            .context
            .with(|ctx| self.execute(&ctx, code, replies, stop, &limit));
        *self.limit.lock().unwrap() = None;
        *self.calls.borrow_mut() = None;
        let text = std::mem::take(&mut *self.printed.borrow_mut());
        let expired = limit.is_expired();
        match end {
            Ok(End::Done) => Ok((text, End::Done)),
            Ok(_) if expired => {
                timed_out.store(true, Ordering::Relaxed);
                Ok((text, End::Stopped))
            }
            Ok(other) => Ok((text, other)),
            Err(e) => Err((text, e)),
        }
    }

    fn execute(
        &self,
        ctx: &Ctx<'_>,
        code: &str,
        replies: &std::sync::mpsc::Receiver<Reply>,
        stop: &AtomicBool,
        limit: &Limit,
    ) -> rquickjs::Result<End> {
        let global = |name: &str| ctx.globals().get::<_, Function>(name);
        global("__forget")?.call::<_, ()>(())?;
        let (mut promise, completion) = match self.start(ctx, code, stop)? {
            Ok(started) => started,
            Err(end) => return Ok(end),
        };
        let (settle, fire) = (global("__settle")?, global("__fire")?);
        // First the script runs to its value, then that is made text.
        let mut finishing = false;
        loop {
            while ctx.execute_pending_job() {}
            if stop.load(Ordering::Relaxed) || limit.check() {
                return Ok(End::Stopped);
            }
            match promise.state() {
                PromiseState::Resolved => {
                    let mut value: Value = promise
                        .result()
                        .unwrap_or(Ok(Value::new_undefined(ctx.clone())))?;
                    if finishing {
                        let text = String::from_js(ctx, value)?;
                        append(&mut self.printed.borrow_mut(), &text);
                        return Ok(End::Done);
                    }
                    if completion {
                        value = value
                            .as_object()
                            .map_or(Ok(Value::new_undefined(ctx.clone())), |o| o.get("value"))?;
                    }
                    promise = global("__finish")?.call((value,))?;
                    finishing = true;
                    continue;
                }
                PromiseState::Rejected => {
                    let _ = promise.result::<Value>();
                    return Ok(threw(ctx, stop));
                }
                PromiseState::Pending => {}
            }
            let due = self.timers.borrow().first().copied();
            let calling = self.outstanding.get() > 0;
            if !calling && due.is_none() {
                return Ok(End::Threw(
                    "the script is waiting on a promise that nothing will settle (no tool call or timer is running)"
                        .into(),
                ));
            }
            // Time spent waiting for a call is not the script's own; a
            // timer it waits for alone is, or it could poll forever.
            if calling {
                limit.waiting();
            }
            let reply = match due {
                Some((at, _)) => {
                    let mut wait = at.saturating_duration_since(Instant::now());
                    if !calling {
                        wait = wait.min(limit.remaining());
                    }
                    replies.recv_timeout(wait)
                }
                None => replies.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            limit.resumed();
            let called = match reply {
                Ok(reply) => {
                    self.outstanding.set(self.outstanding.get() - 1);
                    let value = reply.value.map(|v| v.to_string());
                    settle.call::<_, ()>((reply.id as f64, reply.ok, reply.text, value))
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(End::Stopped),
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    match due.filter(|(at, _)| *at <= now) {
                        Some(due) => {
                            self.timers.borrow_mut().remove(&due);
                            fire.call::<_, ()>((due.1 as f64,))
                        }
                        // Its own time ran out first, which the loop sees.
                        None => Ok(()),
                    }
                }
            };
            match called {
                Ok(()) => {}
                // A timer's callback threw: nothing else would tell.
                Err(rquickjs::Error::Exception) => return Ok(threw(ctx, stop)),
                Err(e) => return Err(e),
            }
        }
    }

    /// Starts `code`: its promise, and whether that settles to `{value}`,
    /// its last expression's value. `Err` is how it failed without running.
    #[allow(clippy::type_complexity)]
    fn start<'js>(
        &self,
        ctx: &Ctx<'js>,
        code: &str,
        stop: &AtomicBool,
    ) -> rquickjs::Result<Result<(Promise<'js>, bool), End>> {
        // A top-level script, so its declarations outlive it, with top-level
        // `await`.
        let mut options = EvalOptions::default();
        options.global = true;
        options.promise = true;
        options.strict = false;
        let script = lexical_to_var(code);
        match ctx.eval_with_options::<Promise, _>(script.as_str(), options) {
            // A name declared already rejects the promise at once, before the
            // script's first statement.
            Ok(promise) => {
                let failed = promise.state() == PromiseState::Rejected
                    && promise.result::<Value>().is_some_and(|r| r.is_err());
                if !failed {
                    return Ok(Ok((promise, true)));
                }
                let error = ctx.catch();
                if !describe(&error).starts_with("SyntaxError: redeclaration of") {
                    return Ok(Err(ended_by(error, stop)));
                }
                ctx.throw(error);
            }
            Err(rquickjs::Error::Exception) => {}
            Err(e) => return Err(e),
        }
        let error = describe(&ctx.catch());
        if stop.load(Ordering::Relaxed) {
            return Ok(Err(End::Stopped));
        }
        // Both of these run as an async function's body instead: neither got
        // to run anything yet.
        let redeclared = error.contains("redeclaration of");
        if !redeclared && !error.contains("return not in a function") {
            return Ok(Err(End::Threw(locate(&error, &script))));
        }
        if redeclared {
            let name = error.split('\'').nth(1).unwrap_or("a name");
            append(
                &mut self.printed.borrow_mut(),
                &format!(
                    "(`{name}` was declared by an earlier script, so this one ran in a scope of its own: later scripts do not see its variables, and only what it prints comes back.)"
                ),
            );
        }
        // On the first line, so error line numbers are the script's own.
        match ctx.eval(format!("(async () => {{{code}\n}})()")) {
            Ok(promise) => Ok(Ok((promise, false))),
            Err(rquickjs::Error::Exception) => {
                Ok(Err(End::Threw(locate(&describe(&ctx.catch()), code))))
            }
            Err(e) => Err(e),
        }
    }
}

/// A syntax `error` with the line of `code` it is on, and what to do about
/// the usual cause: text of another language in a template literal.
fn locate(error: &str, code: &str) -> String {
    if !error.starts_with("SyntaxError") {
        return error.into();
    }
    let place = error.rsplit_once("eval_script:").and_then(|(_, at)| {
        let mut numbers = at.split(|c: char| !c.is_ascii_digit());
        let line: usize = numbers.next()?.parse().ok()?;
        let column: usize = numbers.next()?.parse().ok()?;
        Some((line, column, code.lines().nth(line.checked_sub(1)?)?))
    });
    let mut out = error.lines().next().unwrap_or(error).to_string();
    if let Some((line, column, text)) = place {
        let skip = column.saturating_sub(60);
        let near: String = text.chars().skip(skip).take(100).collect();
        out.push_str(&format!("\n  line {line}, column {column}: {near}"));
    }
    out.push_str("\nNothing in the script ran.");
    if code.contains('`') {
        out.push_str(
            " Inside a template literal, a backtick and `${` must be escaped. For a long shell script or a file's \
             text, call `bash`, `edit` or `write` directly instead: their input needs no escaping.",
        );
    }
    out
}

/// The globals the prelude is built on, and with it those the scripts see.
fn install<'js>(ctx: &Ctx<'js>, tools: &[Callable], state: &State) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let (calls, outstanding) = (state.calls.clone(), state.outstanding.clone());
    let (timers, printed) = (state.timers.clone(), state.printed.clone());
    let active_limit = state.limit.clone();
    let next = Cell::new(0u64);
    let send = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, name: String, input: String, media: String| -> rquickjs::Result<f64> {
            let input = serde_json::from_str(&input).map_err(|e| {
                let message = format!(
                    "the input of {name} is not valid JSON text (half of a character, say): {e}"
                );
                rquickjs::Exception::throw_message(&ctx, &message)
            })?;
            let selection = serde_json::from_str(&media)
                .map_err(|_| rquickjs::Exception::throw_message(&ctx, "invalid media selection"))?;
            let id = next.get() + 1;
            next.set(id);
            let calls = calls.borrow();
            let Some(calls) = calls.as_ref() else {
                let message = "this call was not made: the script that started this code has ended, and code it left \
                           running cannot call tools. Await each call inside the script.";
                return Err(rquickjs::Exception::throw_message(&ctx, message));
            };
            // Only the dedicated QuickJS thread can block. Stop closes
            // this bounded channel, including when its consumer is dropped.
            let limit = active_limit.lock().unwrap().clone();
            if let Some(limit) = &limit {
                limit.waiting();
            }
            let sent = calls.blocking_send(Call {
                id,
                name,
                input,
                selection,
            });
            if let Some(limit) = &limit {
                limit.resumed();
            }
            if sent.is_err() {
                return Err(rquickjs::Exception::throw_message(
                    &ctx,
                    "the script is being stopped",
                ));
            }
            outstanding.set(outstanding.get() + 1);
            Ok(id as f64)
        },
    )?;
    globals.set("__send", send)?;
    let print = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, text: String| -> rquickjs::Result<()> {
            let mut printed = printed.borrow_mut();
            if printed.len() + text.len() > PRINT_LIMIT {
                return Err(rquickjs::Exception::throw_message(
                    &ctx,
                    "the script printed more than 16 MB",
                ));
            }
            printed.push_str(&text);
            printed.push('\n');
            Ok(())
        },
    )?;
    globals.set("__print", print)?;
    let timer = Function::new(ctx.clone(), move |id: f64, ms: f64| {
        // At most a day, which no script lives to see.
        let due = Instant::now() + Duration::from_millis(ms.min(86_400_000.0) as u64);
        timers.borrow_mut().insert((due, id as u64));
    })?;
    globals.set("__timer", timer)?;
    let listed: Vec<Json> = tools
        .iter()
        .map(|t| {
            serde_json::json!({"name": t.name, "identifier": identifier(&t.name), "signature": t.signature,
                "description": t.description, "input_schema": t.schema})
        })
        .collect();
    globals.set("__tools", ctx.json_parse(Json::Array(listed).to_string())?)?;
    let mut options = EvalOptions::default();
    options.filename = Some(PRELUDE_NAME.into());
    ctx.eval_with_options::<(), _>(PRELUDE, options)?;
    let _: Object = globals.get("tools")?;
    Ok(())
}

/// What scripts see, built on the globals [`install`] sets.
const PRELUDE: &str = include_str!("prelude.js");
/// Names its frames in stack traces, which are left out: their line numbers
/// would read as the script's.
const PRELUDE_NAME: &str = "harness-prelude";

fn append(printed: &mut String, text: &str) {
    if !text.is_empty() {
        printed.push_str(text);
        printed.push('\n');
    }
}

/// How the script ended after an exception is pending: stopped, if that is
/// what interrupted it, else its message and stack.
fn threw(ctx: &Ctx<'_>, stop: &AtomicBool) -> End {
    ended_by(ctx.catch(), stop)
}

fn ended_by(error: Value<'_>, stop: &AtomicBool) -> End {
    if stop.load(Ordering::Relaxed) {
        return End::Stopped;
    }
    End::Threw(describe(&error))
}

fn describe(error: &Value<'_>) -> String {
    if let Some(exception) = error.as_exception() {
        let message = exception.message().unwrap_or_default();
        let stack = exception.stack().unwrap_or_default();
        let name: String = exception.get("name").unwrap_or_else(|_| "Error".into());
        let head = if message.is_empty() {
            name
        } else {
            format!("{name}: {message}")
        };
        let stack: Vec<&str> = stack
            .lines()
            .filter(|l| !l.contains(PRELUDE_NAME))
            .collect();
        let stack = stack.join("\n");
        let stack = stack.trim_end();
        return if stack.is_empty() {
            head
        } else {
            format!("{head}\n{stack}")
        };
    }
    if let Some(text) = error.as_string().and_then(|s| s.to_string().ok()) {
        return text;
    }
    format!("{error:?}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::thread::sleep;

    /// Runs `scripts` in one context with a `bash` that answers from its
    /// command, and gives the last one's output and end, and the commands.
    fn run(scripts: &[&str]) -> (String, End, Vec<String>) {
        run_for(scripts, 5_000)
    }

    fn run_for(scripts: &[&str], timeout_ms: u64) -> (String, End, Vec<String>) {
        let tool = |name: &str| Callable {
            name: name.into(),
            description: String::new(),
            signature: String::new(),
            schema: json!({}),
        };
        let session = Session::new(vec![tool("bash"), tool("read"), tool("mcp__a-b__c")]);
        let mut commands = Vec::new();
        let mut last = None;
        for code in scripts {
            let (calls, mut made) =
                tokio::sync::mpsc::channel::<Call>(crate::runtime::script::SCRIPT_BACKLOG);
            let (reply, replies) = std::sync::mpsc::channel();
            let (done, mut ended) = tokio::sync::oneshot::channel();
            session.run(Job {
                code: code.to_string(),
                calls,
                replies,
                stop: Arc::default(),
                timeout_ms,
                timed_out: Arc::default(),
                done,
            });
            let end = loop {
                if let Ok(call) = made.try_recv() {
                    if call.input["path"] == "explicit.png" {
                        assert_eq!(call.selection, Some(vec![1, 3]));
                    }
                    if call.input["path"] == "hidden.png" {
                        assert_eq!(call.selection, Some(vec![]));
                    }
                    let command = call.input["command"]
                        .as_str()
                        .unwrap_or(&call.name)
                        .to_string();
                    let (stdout, code) = match command.as_str() {
                        "fail" => ("half", 3),
                        "silent" => ("", 0),
                        _ => ("one\ntwo\n", 0),
                    };
                    let shell = call.name == "bash" && command != "denied";
                    let _ = reply.send(Reply {
                        id: call.id,
                        ok: code == 0 && command != "denied",
                        text: if stdout.is_empty() {
                            "(no output)".into()
                        } else {
                            stdout.into()
                        },
                        value: shell
                            .then(|| json!({"stdout": stdout, "stderr": "", "exitCode": code})),
                    });
                    commands.push(command);
                    continue;
                }
                match ended.try_recv() {
                    Ok(end) => break end,
                    Err(_) => sleep(Duration::from_millis(1)),
                }
            };
            last = Some(end);
        }
        let (text, end) = last.unwrap();
        (text.trim_end().into(), end, commands)
    }

    fn output(scripts: &[&str]) -> String {
        let (text, end, _) = run(scripts);
        assert_eq!(end, End::Done, "{text}");
        text
    }

    #[test]
    fn media_selection_is_explicit_and_per_invocation() {
        let (_, end, commands) = run(&[
            r#"await tools.read("hidden.png"); await showMedia("read",{path:"explicit.png"},[1,3]);"#,
        ]);
        assert_eq!(end, End::Done);
        assert_eq!(commands, ["read", "read"]);
        assert!(matches!(
            run(&[r#"await showMedia("read",{path:"a"},[0])"#]).1,
            End::Threw(_)
        ));
    }

    #[test]
    fn shell_values_become_arguments() {
        let command = |code: &str| run(&[code]).2.remove(0);
        assert_eq!(
            command("await $`cat ${'a b'} ${['x', \"it's\"]} ${3} ${'src/a.rs'}`"),
            r"cat 'a b' x 'it'\''s' 3 src/a.rs"
        );
        // Also inside quotes the command has already.
        assert_eq!(
            command(r#"await $`echo "${'a"$(b)'}" '${"it's"}'`"#),
            r#"echo "a\"\$(b)" 'it'\''s'"#
        );
        // The shell's own escapes reach it; the template's are undone.
        assert_eq!(
            command(r"await $`printf 'a\nb' \${HOME} \`date\``"),
            r"printf 'a\nb' ${HOME} `date`"
        );
        assert!(
            matches!(run(&["await $`rm ${undefined}`"]), (_, End::Threw(e), made) if e.contains("undefined") && made.is_empty())
        );
    }

    #[test]
    fn a_command_gives_its_parts() {
        assert_eq!(output(&["await $`x`.lines()"]), r#"["one","two"]"#);
        assert_eq!(output(&["(await $`fail`.nothrow()).exitCode"]), "3");
        assert_eq!(output(&["await $`fail`.nothrow()"]), "half\n[exit code 3]");
        assert_eq!(
            output(&["try { await $`fail` } catch (e) { e.exitCode + e.stdout }"]),
            "3half"
        );
        // Silence is empty to a script.
        assert_eq!(output(&["await tools.bash('silent') === ''"]), "true");
        // `nothrow` is about exit codes: a refused call is still an error.
        assert!(matches!(
            run(&["await $`denied`.nothrow()"]).1,
            End::Threw(_)
        ));
    }

    #[test]
    fn values_are_shown_as_text() {
        assert_eq!(
            output(&["({a: 1, tests: $`x`.nothrow()})"]),
            "a: 1\ntests:\none\ntwo"
        );
        assert_eq!(output(&["['a\\nb', 'c']"]), "a\nb\n\nc");
        assert_eq!(
            output(&["print(new Error('no'), new Map([['a', 1]]), new Set([1]))"]),
            r#"Error: no {"a":1} [1]"#
        );
        assert!(output(&["print(tools.read('a'))"]).contains("await"));
        // Half of a character once lost the context.
        assert_eq!(output(&["let kept = 1", "'😀'.slice(0, 1)", "kept"]), "1");
    }

    #[test]
    fn names_can_be_declared_again() {
        assert_eq!(
            output(&["// Done.\nconst out = 1", "const out = 2; out"]),
            "2"
        );
        // Also a helper's name, which the next script has back.
        assert_eq!(output(&["const view = 'mine'; view"]), "mine");
        assert_eq!(output(&["const view = 'mine'", "typeof view"]), "function");
        // What cannot be made `var` runs in a scope of its own, and says so.
        let text = output(&["class A {}", "class A {}; print('ran')"]);
        assert!(
            text.contains("`A` was declared") && text.ends_with("ran"),
            "{text}"
        );
    }

    #[test]
    fn a_syntax_error_shows_its_line_and_the_way_out() {
        let (_, End::Threw(error), made) = run(&["await $`x`\nawait bash(`echo `date` now`)"])
        else {
            panic!("it ran");
        };
        assert!(
            error.contains("line 2") && error.contains("date"),
            "{error}"
        );
        assert!(
            error.contains("Nothing in the script ran") && error.contains("directly"),
            "{error}"
        );
        assert!(made.is_empty());
    }

    #[test]
    fn timers_run_and_cannot_poll_forever() {
        assert_eq!(output(&["await sleep(5); 'up'"]), "up");
        let cleared = "let n = 0; clearTimeout(setTimeout(() => n++, 1)); setTimeout(() => n += 10, 2); await sleep(20); n";
        assert_eq!(output(&[cleared]), "10");
        let (_, end, _) = run_for(&["while (true) await sleep(10)"], 80);
        assert_eq!(end, End::Stopped);
        assert!(
            matches!(run(&["await new Promise(() => {})"]).1, End::Threw(e) if e.contains("nothing will settle"))
        );
    }

    #[test]
    fn tools_are_found_by_other_spellings() {
        assert_eq!(
            output(&["await tools.Read('a') + await tools.mcp__a_b__c({})"]),
            "one\ntwo\none\ntwo"
        );
        assert!(matches!(run(&["tools.nope({})"]).1, End::Threw(e) if e.contains("bash, read")));
    }

    #[test]
    fn waiting_for_a_reply_does_not_spend_the_scripts_time() {
        let limit = Limit::new(80);
        limit.waiting();
        sleep(Duration::from_millis(160));
        limit.resumed();
        assert!(
            !limit.check(),
            "time blocked waiting for a tool reply counts"
        );
        assert!(!limit.is_expired());
    }

    #[test]
    fn running_js_past_the_limit_expires_once() {
        let limit = Limit::new(40);
        sleep(Duration::from_millis(80));
        assert!(limit.check());
        assert!(limit.is_expired());
        // Latching keeps the interrupt handler's answer stable.
        assert!(limit.check());
    }
}
