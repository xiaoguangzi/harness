//! End-to-end through the real extension, native host and Rust tools, on loopback only.
//! Run with `python3 -I scripts/test-chrome.py --app '/path/to/Google Chrome for Testing.app'`.
//! The runner creates a fresh HOME, profile and native host registration; no debugging port.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::tools::{ToolOutput, ToolRegistry};

const FIXTURE: &str = include_str!("fixture.html");

struct Fixture {
    base: String,
    saves: Arc<AtomicUsize>,
    dialogs_answered: Arc<AtomicUsize>,
}

async fn serve() -> Fixture {
    let page = || async { ([("content-type", "text/html; charset=utf-8")], FIXTURE) };
    let second = || async { ([("content-type", "text/html; charset=utf-8")], "<title>Second</title><h1>Second page</h1><a href=\"/\">Home</a>") };
    let frame = || async {
        let html = "<body style=\"margin: 10px\"><button onclick=\"parent.postMessage('frame clicked', '*')\">Frame button</button>";
        ([("content-type", "text/html; charset=utf-8")], html)
    };
    let saves = Arc::new(AtomicUsize::new(0));
    let dialogs_answered = Arc::new(AtomicUsize::new(0));
    let (save_count, dialog_count) = (saves.clone(), dialogs_answered.clone());
    let app = axum::Router::new()
        .route("/", axum::routing::get(page))
        .route("/second", axum::routing::get(second))
        .route("/frame", axum::routing::get(frame))
        .route("/fake-save", axum::routing::post(move || async move {
            save_count.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(250)).await;
            "saved"
        }))
        .route("/dialog-answered", axum::routing::post(move || async move {
            dialog_count.fetch_add(1, Ordering::SeqCst);
            "recorded"
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fixture { base, saves, dialogs_answered }
}

struct Browser {
    tools: ToolRegistry,
    session: String,
}

impl Browser {
    async fn new() -> Self {
        // Fail *before even listing sockets* if somebody runs `cargo test -- --ignored`
        // with their usual HOME. The isolated runner owns and removes this entire tree.
        let home = PathBuf::from(std::env::var_os("HARNESS_CHROME_TEST_HOME").expect("use scripts/test-chrome.py"));
        assert_eq!(Some(home.as_os_str()), std::env::var_os("HOME").as_deref());
        assert_eq!(home.parent().unwrap().canonicalize().unwrap(), std::env::current_dir().unwrap().canonicalize().unwrap());
        assert_eq!(home.file_name().unwrap(), "home");
        assert!(home.join("harness-extension/manifest.json").is_file());
        let mut tools = ToolRegistry::new();
        super::tools::register(&mut tools);
        let browser = Self { tools, session: crate::util::random_token() };
        // The same first contact as /chrome: register a conversation without sharing any tab.
        let initial = browser.value("chrome_tabs", json!({})).await;
        assert_eq!(initial["tabs"], json!([]), "new conversation had access before opening a tab: {initial}");
        browser
    }

    async fn call(&self, tool: &str, input: Value) -> ToolOutput {
        let out = super::scope(&self.session, self.tools.run(tool, input.clone())).await;
        let shown: String = out.content.chars().take(1500).collect();
        println!("--- {tool} {input}{}\n{shown}", if out.is_error { " (error)" } else { "" });
        out
    }

    async fn ok(&self, tool: &str, input: Value) -> String {
        let out = self.call(tool, input).await;
        assert!(!out.is_error, "{tool} failed: {}", out.content);
        out.content
    }

    async fn value(&self, tool: &str, input: Value) -> Value {
        let out = self.call(tool, input).await;
        assert!(!out.is_error, "{tool} failed: {}", out.content);
        *out.value.unwrap_or_else(|| panic!("{tool} did not return a structured value"))
    }

    async fn open(&self, url: &str) -> i64 {
        let nav = self.value("chrome_navigate", json!({"url": url})).await;
        assert_eq!(nav["loaded"], true, "{nav}");
        assert_eq!(nav["tab"]["url"].as_str().unwrap().trim_end_matches('/'), url.trim_end_matches('/'), "{nav}");
        nav["tab"]["id"].as_i64().unwrap()
    }

    async fn js(&self, tab: i64, code: &str) -> String {
        self.ok("chrome_javascript", json!({"tab": tab, "code": code})).await
    }

    async fn wait(&self, tab: i64, mut condition: Value) {
        condition["tab"] = tab.into();
        condition["timeout_ms"] = json!(4000);
        self.ok("chrome_wait_for", condition).await;
    }

    async fn click(&self, tab: i64, mut target: Value) -> ToolOutput {
        target["tab"] = tab.into();
        target["action"] = "left_click".into();
        self.call("chrome_computer", target).await
    }

    async fn measured(&self, tool: &str, input: Value) -> (String, Duration) {
        let start = Instant::now();
        let result = self.ok(tool, input).await;
        (result, start.elapsed())
    }
}

/// The ref of the line of `page` containing `what`.
fn ref_of(page: &str, what: &str) -> String {
    let line = page.lines().find(|line| line.contains(what)).unwrap_or_else(|| panic!("no line with {what:?} in:\n{page}"));
    let start = line.find("[ref_").unwrap_or_else(|| panic!("no ref in {line:?}")) + 1;
    line[start..start + line[start..].find(']').unwrap()].to_string()
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn works_a_page_in_the_browser() {
    let browser = Browser::new().await;
    let base = serve().await.base;

    browser.ok("chrome_tabs", json!({})).await;
    let (opened, nav_time) = browser.measured("chrome_navigate", json!({"url": base})).await;
    println!("LATENCY navigate-local: {nav_time:?}");
    assert!(opened.contains("Harness fixture"), "{opened}");
    let tab: i64 = opened.strip_prefix("Tab ").and_then(|rest| rest.split(':').next()).and_then(|id| id.parse().ok()).expect("a tab id");
    assert!(browser.ok("chrome_tabs", json!({})).await.contains(&format!("tab {tab}")));
    let other = browser.call("chrome_read_page", json!({"tab": tab + 100_000})).await;
    assert!(other.is_error, "unexpected access to missing tab: {}", other.content);

    // Reading: what can be acted on, everything, the text alone.
    let (page, cold_read) = browser.measured("chrome_read_page", json!({"tab": tab})).await;
    let (_, warm_read) = browser.measured("chrome_read_page", json!({"tab": tab})).await;
    println!("LATENCY read-page cold={cold_read:?} warm={warm_read:?}");
    for expected in ["link \"Second page\"", "href=\"/second\"", "textbox \"Name\"", "combobox \"Color\"", "options=[\"Red\",\"Green\"]", "checkbox \"Agree\"", "unchecked", "button \"Send\"", "clickable \"Pad\"", "button \"Shadow button\"", "button \"Frame button\"", "textbox \"Note\"", "value=\"old note\"", "button \"Far button\""] {
        assert!(page.contains(expected), "missing {expected}:\n{page}");
    }
    assert!(!page.contains("Never shown") && !page.contains("hunter2") && page.contains("value=(hidden)"), "{page}");
    let all = browser.ok("chrome_read_page", json!({"tab": tab, "format": "all"})).await;
    assert!(all.contains("heading \"Fixture page\"") && all.contains("level=1") && all.contains("Some text to read"), "{all}");
    assert!(all.contains("\nform [ref_") && !all.contains("label \"Name\""), "{all}");
    let text = browser.ok("chrome_read_page", json!({"tab": tab, "format": "text"})).await;
    assert!(text.contains("Fixture page") && text.contains("nothing yet") && !text.contains("[ref_"), "{text}");
    let found = browser.ok("chrome_read_page", json!({"tab": tab, "query": "far"})).await;
    assert!(found.contains("1 of") && found.contains("Far button"), "{found}");
    let either = browser.ok("chrome_read_page", json!({"tab": tab, "query": "far|pad"})).await;
    assert!(either.contains("2 of") && either.contains("Far button") && either.contains("Pad"), "{either}");
    // A custom dropdown's options: list items only a click handler makes active.
    assert!(page.contains("listitem \"5-10 years\" [ref_") && page.contains("] clickable"), "{page}");
    assert!(text.contains('\u{e031}'), "the text read lost a private-use glyph: {text}");

    // Filling in the form, and sending it with a real click.
    let (name, color, agree, send) = (ref_of(&page, "textbox \"Name\""), ref_of(&page, "combobox"), ref_of(&page, "checkbox"), ref_of(&page, "button \"Send\""));
    browser.ok("chrome_form_input", json!({"tab": tab, "ref": name, "value": "Ada"})).await;
    browser.ok("chrome_form_input", json!({"tab": tab, "ref": color, "value": "Green"})).await;
    let checked = browser.ok("chrome_form_input", json!({"tab": tab, "ref": agree, "value": true})).await;
    assert!(checked.contains(" checked"), "{checked}");
    let none = browser.call("chrome_form_input", json!({"tab": tab, "ref": color, "value": "Blue"})).await;
    assert!(none.is_error && none.content.contains("Red"), "{}", none.content);
    browser.ok("chrome_form_input", json!({"tab": tab, "ref": ref_of(&page, "textbox \"Note\""), "value": "new note"})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": send})).await;
    let sent = browser.ok("chrome_javascript", json!({"tab": tab, "code": "document.getElementById('out').textContent"})).await;
    assert!(sent.contains("send clicked trusted=true") && sent.contains("submitted name=Ada color=g agree=true"), "{sent}");
    assert_eq!(browser.ok("chrome_javascript", json!({"tab": tab, "code": "document.getElementById('note').innerText"})).await, "new note");

    // Typing and keys.
    browser.ok("chrome_computer", json!({"tab": tab, "action": "triple_click", "ref": name})).await;
    let (typed_action, type_time) = browser.measured("chrome_computer", json!({"tab": tab, "action": "type", "text": "Grace H. 你好!"})).await;
    println!("LATENCY type-short: {type_time:?}");
    assert!(typed_action.contains("Typed 12 characters"), "{typed_action}");
    let typed = browser.ok("chrome_javascript", json!({"tab": tab, "code": "[document.getElementById('name').value, window.lastInput]"})).await;
    assert_eq!(serde_json::from_str::<Value>(&typed).unwrap(), json!(["Grace H. 你好!", "Grace H. 你好!"]));
    let select_all = if cfg!(target_os = "macos") { "cmd+a" } else { "ctrl+a" };
    browser.ok("chrome_computer", json!({"tab": tab, "action": "key", "text": format!("{select_all} Backspace")})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "key", "text": "shift+Tab"})).await;
    let keys = browser.ok("chrome_javascript", json!({"tab": tab, "code": "({value: document.getElementById('name').value, keys: window.keys.slice(-3)})"})).await;
    let keys: Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(keys["value"], "", "select all, then delete: {keys}");
    assert_eq!(keys["keys"][2], "shift+Tab", "{keys}");

    // A click by screenshot coordinates with a modifier held; a drag.
    let shot = browser.call("chrome_screenshot", json!({"tab": tab})).await;
    assert_jpeg(&shot);
    let pad: Value = serde_json::from_str(
        &browser.ok("chrome_javascript", json!({"tab": tab, "code": "(() => { const r = document.getElementById('pad').getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2, innerWidth]; })()"})).await,
    )
    .unwrap();
    // The image's pixels, which are CSS pixels scaled by its width over the viewport's.
    let width: f64 = shot.content.split(", ").nth(1).and_then(|size| size.split('x').next()).and_then(|w| w.parse().ok()).expect("the image's width");
    let scale = width / pad[2].as_f64().unwrap();
    let at = json!([pad[0].as_f64().unwrap() * scale, pad[1].as_f64().unwrap() * scale]);
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "coordinate": at, "modifiers": "shift"})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click_drag", "start_coordinate": [300.0 * scale, 400.0 * scale], "coordinate": [420.0 * scale, 460.0 * scale]})).await;
    let drag = browser.ok("chrome_javascript", json!({"tab": tab, "code": "window.drag.slice(-2)"})).await;
    assert_eq!(serde_json::from_str::<Value>(&drag).unwrap(), json!([["mousedown", 300, 400], ["mouseup", 420, 460]]));
    browser.ok("chrome_computer", json!({"tab": tab, "action": "hover", "ref": ref_of(&page, "clickable \"Pad\"")})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": ref_of(&page, "Frame button")})).await;
    let zoomed = browser.call("chrome_screenshot", json!({"tab": tab, "region": [0, 0, 300, 150]})).await;
    assert!(!zoomed.is_error && zoomed.images.len() == 1, "{}", zoomed.content);
    assert!(zoomed.content.starts_with("[0, 0, 300, 150] of the last screenshot") && zoomed.content.contains("is (0 + x / "), "{}", zoomed.content);
    assert_jpeg(&zoomed);
    let option = ref_of(&page, "listitem \"5-10 years\"");
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": option})).await;

    // Scrolling, an element far down, one in a shadow tree. Clicking by ref
    // may have scrolled already, to what lies below a small viewport.
    browser.ok("chrome_javascript", json!({"tab": tab, "code": "scrollTo(0, 0)"})).await;
    let scrolled = browser.ok("chrome_computer", json!({"tab": tab, "action": "scroll", "scroll_direction": "down", "scroll_amount": 5})).await;
    assert!(scrolled.contains("scrolled to (0, 500)"), "{scrolled}");
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": ref_of(&page, "Far button")})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": ref_of(&page, "Shadow button")})).await;
    let observed = browser.ok("chrome_read_page", json!({"tab": tab, "format": "text"})).await;
    for expected in ["pad clicked trusted=true shift=true", "pad hovered", "frame clicked", "option 5-10 years trusted=true", "far clicked trusted=true", "shadow clicked"] {
        assert!(observed.contains(expected), "missing {expected}:\n{observed}");
    }

    // The console, scripts that throw, and promises from the local fixture.
    let console = browser.ok("chrome_console", json!({"tab": tab})).await;
    for expected in ["[log] fixture loaded {\"answer\":42} [1,2]", "[error] an error from the fixture", "[exception] Error: thrown later"] {
        assert!(console.contains(expected), "missing {expected}:\n{console}");
    }
    let errors = browser.ok("chrome_console", json!({"tab": tab, "only_errors": true, "pattern": "FIXTURE", "clear": true})).await;
    assert!(errors.contains("1 console message") && !errors.contains("thrown later"), "{errors}");
    assert!(browser.ok("chrome_console", json!({"tab": tab})).await.contains("No console messages"));
    let threw = browser.call("chrome_javascript", json!({"tab": tab, "code": "nothing.here"})).await;
    assert!(threw.is_error && threw.content.contains("ReferenceError"), "{}", threw.content);
    assert_eq!(browser.ok("chrome_javascript", json!({"tab": tab, "code": "await Promise.resolve(6 * 7)"})).await, "42");
    // A promise the script ends with is awaited too, and its rejection is an error.
    let ended = browser.ok("chrome_javascript", json!({"tab": tab, "code": "(async () => ({a: 1, list: [2]}))()"})).await;
    assert_eq!(serde_json::from_str::<Value>(&ended).unwrap(), json!({"a": 1, "list": [2]}));
    let fetched = browser.ok("chrome_javascript", json!({"tab": tab, "code": "(async () => { const r = await fetch('/second'); return {status: r.status}; })()"})).await;
    assert_eq!(serde_json::from_str::<Value>(&fetched).unwrap(), json!({"status": 200}));
    let rejected = browser.call("chrome_javascript", json!({"tab": tab, "code": "(async () => { throw new Error('boom'); })()"})).await;
    assert!(rejected.is_error && rejected.content.contains("rejected") && rejected.content.contains("boom"), "{}", rejected.content);
    assert_eq!(browser.ok("chrome_javascript", json!({"tab": tab, "code": "document.body"})).await, "body");

    // Moving on, and back.
    let stale = ref_of(&page, "link \"Second page\"");
    clicked(browser.click(tab, json!({"ref": stale})).await);
    browser.wait(tab, json!({"locator": {"role": "heading", "name": "Second page"}})).await;
    assert!(browser.ok("chrome_read_page", json!({"tab": tab, "format": "all"})).await.contains("heading \"Second page\""));
    let gone = browser.call("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": stale})).await;
    assert!(gone.is_error && gone.content.contains("read the page again"), "{}", gone.content);
    assert!(browser.ok("chrome_navigate", json!({"tab": tab, "url": "back"})).await.contains("Harness fixture"));
    // Use a non-existent path inside the disposable profile even for the denied navigation.
    let local_file = format!("file://{}/not-a-page", std::env::var("HARNESS_CHROME_TEST_HOME").unwrap());
    let refused = browser.call("chrome_navigate", json!({"tab": tab, "url": local_file})).await;
    assert!(refused.is_error && refused.content.to_lowercase().contains("http"), "{}", refused.content);

    // The first tab stays as this session's group anchor until the disposable browser exits.
}

fn button(name: &str) -> Value {
    json!({"locator": {"role": "button", "name": name}})
}

fn clicked(out: ToolOutput) {
    assert!(!out.is_error, "click failed: {}", out.content);
    let value = out.value.expect("structured click result");
    assert_eq!(value["action"], "left_click", "{value}");
    assert_eq!(value["dispatched"], true, "{value}");
}

async fn open_editor(browser: &Browser, fixture: &Fixture) -> i64 {
    let tab = browser.open(&fixture.base).await;
    let open = button("Open draft");
    browser.wait(tab, open.clone()).await;
    clicked(browser.click(tab, open.clone()).await);
    browser.wait(tab, json!({"locator": open["locator"], "state": "hidden"})).await;
    browser.wait(tab, button("Save draft")).await;
    assert_eq!(browser.js(tab, "location.pathname").await, "/draft");
    tab
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn editor_rerender_waits_and_submits_exactly_once() {
    let browser = Browser::new().await;
    let fixture = serve().await;
    let tab = open_editor(&browser, &fixture).await;
    let original = browser.ok("chrome_read_page", json!({"tab": tab})).await;
    let old_save = ref_of(&original, "button \"Save draft\"");
    let old_field = ref_of(&original, "textbox \"Draft title\"");
    clicked(browser.click(tab, button("Refresh draft")).await);
    browser.wait(tab, json!({"text": "Draft refreshed"})).await;
    let stale_click = browser.click(tab, json!({"ref": old_save})).await;
    assert!(stale_click.is_error, "stale ref was rebound: {}", stale_click.content);
    let stale_fill = browser.call("chrome_form_input", json!({"tab": tab, "ref": old_field, "value": "wrong"})).await;
    assert!(stale_fill.is_error, "stale ref was rebound: {}", stale_fill.content);
    assert_eq!(browser.js(tab, "document.querySelector('[name=draft]').value").await, "");

    let ambiguous = browser.click(tab, button("Pick item")).await;
    assert!(ambiguous.is_error, "ambiguous locator picked a match: {}", ambiguous.content);
    let missing = browser.call("chrome_wait_for", json!({"tab": tab, "text": "a missing receipt", "timeout_ms": 250})).await;
    assert!(missing.is_error, "wait for a missing receipt succeeded");

    // The locator finds the replacement. Only ever call the actual save once. The
    // settled receipt, DOM event counters, and the server independently witness it.
    browser.ok("chrome_form_input", json!({"tab": tab, "locator": {"role": "textbox", "name": "Draft title"}, "value": "Local only"})).await;
    let current = browser.ok("chrome_read_page", json!({"tab": tab})).await;
    let new_save = ref_of(&current, "button \"Save draft\"");
    assert_ne!(new_save, old_save);
    browser.wait(tab, json!({"ref": new_save})).await;
    clicked(browser.click(tab, button("Save draft")).await);
    browser.wait(tab, json!({"text": "Saving draft", "state": "hidden"})).await;
    browser.wait(tab, json!({"text": "Saved draft: Local only"})).await;
    let counts = browser.js(tab, "window.draftCounts").await;
    assert_eq!(serde_json::from_str::<Value>(&counts).unwrap(), json!({"clicks": 1, "submits": 1, "cover": 0, "picks": 0}));
    assert_eq!(fixture.saves.load(Ordering::SeqCst), 1, "the fake service must receive exactly one POST");
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn overlay_never_receives_a_targeted_click() {
    let browser = Browser::new().await;
    let fixture = serve().await;
    let tab = open_editor(&browser, &fixture).await;
    let page = browser.ok("chrome_read_page", json!({"tab": tab})).await;
    let save = ref_of(&page, "button \"Save draft\"");
    let framed = ref_of(&page, "button \"Frame button\"");
    browser.js(tab, "document.getElementById('blocker').hidden = false").await;
    browser.wait(tab, button("Loading cover")).await;
    // The parent-document cover also blocks a button whose own iframe has no overlay.
    for target in [json!({"ref": save}), button("Save draft"), json!({"ref": framed})] {
        let out = browser.click(tab, target).await;
        assert!(out.is_error, "covered target reported a click: {}", out.content);
    }
    let counts = browser.js(tab, "window.draftCounts").await;
    assert_eq!(serde_json::from_str::<Value>(&counts).unwrap(), json!({"clicks": 0, "submits": 0, "cover": 0, "picks": 0}));
    assert_eq!(fixture.saves.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn background_screenshot_never_activates_the_target() {
    let browser = Browser::new().await;
    let fixture = serve().await;
    let tab = browser.open(&fixture.base).await;
    let beside = browser.open(&format!("{}/second", fixture.base)).await;
    let before = browser.value("chrome_tabs", json!({})).await;
    let target = before["tabs"].as_array().unwrap().iter().find(|t| t["id"] == tab).unwrap();
    assert_eq!(target["active"], false, "the screenshot target must be in the background: {before}");
    // Headless can report visible even when !tab.active. The runner listens to
    // chrome.tabs.onActivated independently of the extension under test, including transient switches.
    let journal = PathBuf::from(std::env::var_os("HARNESS_CHROME_ACTIVATIONS").expect("use scripts/test-chrome.py"));
    let events = || std::fs::read_to_string(&journal).unwrap_or_default();
    tokio::time::timeout(Duration::from_secs(4), async {
        while !events().lines().any(|event| event == "ready") { tokio::time::sleep(Duration::from_millis(20)).await; }
    }).await.expect("browser event witness did not register");
    let before_events = events();
    let start = Instant::now();
    let shot = browser.call("chrome_screenshot", json!({"tab": tab})).await;
    println!("LATENCY screenshot-background: {:?}", start.elapsed());
    let active_ids = |listing: &Value| listing["tabs"].as_array().unwrap().iter()
        .filter(|t| t["active"] == true).map(|t| t["id"].as_i64().unwrap()).collect::<Vec<_>>();
    let after = browser.value("chrome_tabs", json!({})).await;
    assert_eq!(active_ids(&after), active_ids(&before), "a screenshot changed the active tab");
    // Allow the independent listener's loopback report to reach the journal.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after_events = events();
    let during = after_events.strip_prefix(&before_events).expect("activation journal is append-only");
    assert!(!during.lines().any(|id| id.parse::<i64>().ok() == Some(tab)), "screenshot briefly activated tab {tab}: {during}");
    assert_jpeg(&shot);
    assert_eq!(browser.ok("chrome_close_tab", json!({"tab": beside})).await, format!("Closed tab {beside}"));
    let after_close = browser.value("chrome_tabs", json!({})).await;
    let remaining = after_close["tabs"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], tab, "only the retained anchor should remain");
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn separate_sessions_cannot_list_read_or_close_each_others_tabs() {
    let fixture = serve().await;
    let a = Browser::new().await;
    let a_tab = a.open(&fixture.base).await;
    let b = Browser::new().await; // its initial listing is empty even with A's tab open
    let b_tab = b.open(&format!("{}/second", fixture.base)).await;
    for (owner, own, other) in [(&a, a_tab, b_tab), (&b, b_tab, a_tab)] {
        let listed = owner.value("chrome_tabs", json!({})).await;
        let tabs = listed["tabs"].as_array().expect("tabs array");
        assert_eq!(tabs.len(), 1, "{listed}");
        assert_eq!(tabs[0]["id"], own, "{listed}");
        for tool in ["chrome_read_page", "chrome_close_tab"] {
            let denied = owner.call(tool, json!({"tab": other})).await;
            assert!(denied.is_error, "{tool} reached another session's tab: {}", denied.content);
        }
        let retained = owner.call("chrome_close_tab", json!({"tab": own})).await;
        assert!(retained.is_error, "the first private tab is the session's retained anchor");
        owner.ok("chrome_read_page", json!({"tab": own})).await;
    }
    // A secondary tab would be closable by its owner, but not by the other session.
    let secondary = a.open(&format!("{}/second", fixture.base)).await;
    assert!(b.call("chrome_close_tab", json!({"tab": secondary})).await.is_error);
    a.ok("chrome_read_page", json!({"tab": secondary})).await;
    a.ok("chrome_close_tab", json!({"tab": secondary})).await;
}

#[tokio::test]
#[ignore = "use scripts/test-chrome.py with Chrome for Testing"]
async fn yields_to_the_user_at_an_unanswered_dialog() {
    // Last in the isolated runner. Leave this disposable tab alone once its dialog
    // is open: neither an accept, a cancel nor a debugger detach is a substitute for consent.
    let browser = Browser::new().await;
    let fixture = serve().await;
    let tab = browser.open(&fixture.base).await;
    let code = "confirm('Really save this local draft?'); await fetch('/dialog-answered', {method: 'POST'})";
    let dialog = tokio::time::timeout(Duration::from_secs(8), browser.call("chrome_javascript", json!({"tab": tab, "code": code})))
        .await.expect("expected a prompt for the user, not a bridge timeout");
    let message = dialog.content.to_lowercase();
    assert!(dialog.is_error && message.contains("dialog") && ["user", "manually", "in the browser", "in chrome"].iter().any(|s| message.contains(s)), "{}", dialog.content);
    let blocked = tokio::time::timeout(Duration::from_secs(8), browser.call("chrome_read_page", json!({"tab": tab})))
        .await.expect("an already-open dialog must be reported without hanging");
    assert!(blocked.is_error && blocked.content.to_lowercase().contains("dialog"), "{}", blocked.content);
    assert_eq!(fixture.dialogs_answered.load(Ordering::SeqCst), 0, "the confirm returned without a person");
}

/// Check the actual image in memory; a run never leaves a screenshot in a shared directory.
fn assert_jpeg(out: &ToolOutput) {
    use base64::Engine;
    assert!(!out.is_error && out.images.len() == 1, "{}", out.content);
    let source = &out.images[0]["source"];
    assert_eq!(source["media_type"], "image/jpeg");
    let bytes = base64::engine::general_purpose::STANDARD.decode(source["data"].as_str().unwrap()).unwrap();
    assert!(bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]), "not a complete JPEG");
}
