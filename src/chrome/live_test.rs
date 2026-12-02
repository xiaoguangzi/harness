//! The tools against a real browser: `cargo test chrome::live -- --ignored
//! --nocapture`, with a browser running that has the extension loaded
//! (`harness chrome install`). It opens a page of its own in a new tab of
//! the "harness" tab group, works it, and closes the tab.

use serde_json::{Value, json};

use crate::tools::{ToolOutput, ToolRegistry};

const FIXTURE: &str = include_str!("fixture.html");

async fn serve() -> String {
    let page = || async { ([("content-type", "text/html; charset=utf-8")], FIXTURE) };
    let second = || async { ([("content-type", "text/html; charset=utf-8")], "<title>Second</title><h1>Second page</h1><a href=\"/\">Home</a>") };
    let frame = || async {
        let html = "<body style=\"margin: 10px\"><button onclick=\"parent.postMessage('frame clicked', '*')\">Frame button</button>";
        ([("content-type", "text/html; charset=utf-8")], html)
    };
    let app = axum::Router::new()
        .route("/", axum::routing::get(page))
        .route("/second", axum::routing::get(second))
        .route("/frame", axum::routing::get(frame));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Browser {
    tools: ToolRegistry,
}

impl Browser {
    async fn call(&self, tool: &str, input: Value) -> ToolOutput {
        let out = self.tools.run(tool, input.clone()).await;
        let shown: String = out.content.chars().take(1500).collect();
        println!("--- {tool} {input}{}\n{shown}", if out.is_error { " (error)" } else { "" });
        out
    }

    async fn ok(&self, tool: &str, input: Value) -> String {
        let out = self.call(tool, input).await;
        assert!(!out.is_error, "{tool} failed: {}", out.content);
        out.content
    }
}

/// The ref of the line of `page` containing `what`.
fn ref_of(page: &str, what: &str) -> String {
    let line = page.lines().find(|line| line.contains(what)).unwrap_or_else(|| panic!("no line with {what:?} in:\n{page}"));
    let start = line.find("[ref_").unwrap_or_else(|| panic!("no ref in {line:?}")) + 1;
    line[start..start + line[start..].find(']').unwrap()].to_string()
}

#[tokio::test]
#[ignore = "needs a browser running the harness extension"]
async fn works_a_page_in_the_browser() {
    let mut tools = ToolRegistry::new();
    super::tools::register(&mut tools);
    let browser = Browser { tools };
    let base = serve().await;

    browser.ok("chrome_tabs", json!({})).await;
    let opened = browser.ok("chrome_navigate", json!({"url": base})).await;
    assert!(opened.contains("Harness fixture"), "{opened}");
    let tab: i64 = opened.strip_prefix("Tab ").and_then(|rest| rest.split(':').next()).and_then(|id| id.parse().ok()).expect("a tab id");
    assert!(browser.ok("chrome_tabs", json!({})).await.contains(&format!("tab {tab}")));
    let other = browser.call("chrome_read_page", json!({"tab": tab + 100_000})).await;
    assert!(other.is_error && other.content.contains("no tab"), "{}", other.content);

    // Reading: what can be acted on, everything, the text alone.
    let page = browser.ok("chrome_read_page", json!({"tab": tab})).await;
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
    assert!(!page.contains("private-use"), "{page}");
    assert!(text.contains("Note: 4 characters above are private-use"), "{text}");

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

    // Nothing of this shows to the page's own scripts.
    let seen = browser.ok("chrome_javascript", json!({"tab": tab, "code": "[typeof __harness, typeof __harnessDocument, navigator.webdriver, document.querySelectorAll('[data-harness], [ref]').length]"})).await;
    assert_eq!(serde_json::from_str::<Value>(&seen).unwrap(), json!(["undefined", "undefined", false, 0]));

    // Typing and keys.
    browser.ok("chrome_computer", json!({"tab": tab, "action": "triple_click", "ref": name})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "type", "text": "Grace H. 你好!"})).await;
    let typed = browser.ok("chrome_javascript", json!({"tab": tab, "code": "[document.getElementById('name').value, window.lastInput]"})).await;
    assert_eq!(serde_json::from_str::<Value>(&typed).unwrap(), json!(["Grace H. 你好!", "Grace H. 你好!"]));
    let select_all = if cfg!(target_os = "macos") { "cmd+a" } else { "ctrl+a" };
    browser.ok("chrome_computer", json!({"tab": tab, "action": "key", "text": format!("{select_all} Backspace")})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "key", "text": "shift+Tab"})).await;
    let keys = browser.ok("chrome_javascript", json!({"tab": tab, "code": "({value: document.getElementById('name').value, keys: window.keys.slice(-3)})"})).await;
    let keys: Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(keys["value"], "", "select all, then delete: {keys}");
    assert_eq!(keys["keys"][2], "shift+Tab", "{keys}");

    // A screenshot, of a tab its window does not show, which leaves the
    // window showing what it did; a click by its coordinates with a modifier
    // held; a drag.
    let beside = browser.ok("chrome_navigate", json!({"url": format!("{base}/second")})).await;
    let beside: i64 = beside.strip_prefix("Tab ").and_then(|rest| rest.split(':').next()).and_then(|id| id.parse().ok()).expect("a tab id");
    let showing = || async { browser.ok("chrome_tabs", json!({})).await.lines().filter(|line| line.contains("(showing)")).map(str::to_string).collect::<Vec<_>>() };
    let before = showing().await;
    let shot = browser.call("chrome_screenshot", json!({"tab": tab})).await;
    assert_eq!(showing().await, before, "a screenshot changed the tab in front");
    browser.ok("chrome_close_tab", json!({"tab": beside})).await;
    assert!(!shot.is_error && shot.images.len() == 1, "{}", shot.content);
    save(&shot, "screenshot");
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
    save(&zoomed, "region");
    let option = ref_of(&page, "listitem \"5-10 years\"");
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": option})).await;

    // Scrolling, an element far down, one in a shadow tree. Clicking by ref
    // may have scrolled already, to what lies below a small viewport.
    browser.ok("chrome_javascript", json!({"tab": tab, "code": "scrollTo(0, 0)"})).await;
    let scrolled = browser.ok("chrome_computer", json!({"tab": tab, "action": "scroll", "scroll_direction": "down", "scroll_amount": 5})).await;
    assert!(scrolled.contains("scrolled to (0, 500)"), "{scrolled}");
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": ref_of(&page, "Far button")})).await;
    browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": ref_of(&page, "Shadow button")})).await;
    let clicked = browser.ok("chrome_read_page", json!({"tab": tab, "format": "text"})).await;
    for expected in ["pad clicked trusted=true shift=true", "pad hovered", "frame clicked", "option 5-10 years trusted=true", "far clicked trusted=true", "shadow clicked"] {
        assert!(clicked.contains(expected), "missing {expected}:\n{clicked}");
    }

    // The console, a script that throws, a dialog.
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
    let dialog = browser.ok("chrome_javascript", json!({"tab": tab, "code": "confirm('Really?')"})).await;
    assert!(dialog.starts_with("true") && dialog.contains("a confirm dialog saying \"Really?\""), "{dialog}");

    // Moving on, and back.
    let stale = ref_of(&page, "link \"Second page\"");
    let second = browser.ok("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": stale})).await;
    assert!(second.contains("Clicked link"), "{second}");
    browser.ok("chrome_computer", json!({"tab": tab, "action": "wait", "duration": 0.5})).await;
    assert!(browser.ok("chrome_read_page", json!({"tab": tab, "format": "all"})).await.contains("heading \"Second page\""));
    let gone = browser.call("chrome_computer", json!({"tab": tab, "action": "left_click", "ref": stale})).await;
    assert!(gone.is_error && gone.content.contains("read the page again"), "{}", gone.content);
    assert!(browser.ok("chrome_navigate", json!({"tab": tab, "url": "back"})).await.contains("Harness fixture"));
    let refused = browser.call("chrome_navigate", json!({"tab": tab, "url": "file:///etc/passwd"})).await;
    assert!(refused.is_error && refused.content.contains("Only http"), "{}", refused.content);

    assert_eq!(browser.ok("chrome_close_tab", json!({"tab": tab})).await, format!("Closed tab {tab}"));
    assert!(!browser.ok("chrome_tabs", json!({})).await.contains(&format!("tab {tab}")));
}

/// Keeps a screenshot where it can be looked at.
fn save(out: &ToolOutput, name: &str) {
    use base64::Engine;
    let data = out.images[0]["source"]["data"].as_str().unwrap();
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    let path = std::env::temp_dir().join(format!("harness-chrome-{name}.jpg"));
    std::fs::write(&path, bytes).unwrap();
    println!("saved {} ({} bytes)", path.display(), std::fs::metadata(&path).unwrap().len());
}
