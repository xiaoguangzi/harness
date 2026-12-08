//! The `chrome_*` tools: each checks its input and hands it to the
//! extension, which does the work in the browser (`extension/background.js`)
//! and answers with text and, for a screenshot, an image.

use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::client;
use crate::tools::scheduling::Access;
use crate::tools::{Tool, ToolOutput, ToolRegistry, rename, spill};

/// What the model gets of a longer answer (a large page): its start and
/// end, with the whole in a file.
const MAX_OUTPUT_BYTES: usize = 50_000;

/// One tool: what the model sees of it, and what the extension is asked.
struct Spec {
    name: &'static str,
    /// The extension's name for it.
    method: &'static str,
    description: &'static str,
    read_only: bool,
    schema: fn() -> Value,
    /// The input as the extension takes it, or why it is refused.
    check: fn(Value) -> Result<Value, String>,
    normalize: fn(&mut Map<String, Value>),
    /// How long the extension has to answer.
    wait: Duration,
}

/// Adds the tools to `registry`.
pub fn register(registry: &mut ToolRegistry) {
    for spec in SPECS {
        registry.register(ChromeTool(spec));
    }
}

/// Whether `name` is one of the tools.
pub fn is_tool(name: &str) -> bool {
    SPECS.iter().any(|spec| spec.name == name)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tabs {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Navigate {
    url: String,
    tab: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CloseTab {
    tab: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    Interactive,
    All,
    Text,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReadPage {
    tab: i64,
    format: Option<Format>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    locator: Option<Locator>,
    query: Option<String>,
}

/// An exact, accessible role/name pair. Omit either field when the other suffices.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Locator {
    role: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WaitFor {
    tab: i64,
    #[serde(rename = "ref")]
    reference: Option<String>,
    locator: Option<Locator>,
    text: Option<String>,
    state: Option<WaitState>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum WaitState { Visible, Hidden }

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Screenshot {
    tab: i64,
    region: Option<[f64; 4]>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    LeftClick,
    RightClick,
    DoubleClick,
    TripleClick,
    Hover,
    LeftClickDrag,
    Type,
    Key,
    Scroll,
    ScrollTo,
    Wait,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Computer {
    tab: i64,
    action: Action,
    coordinate: Option<[f64; 2]>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    locator: Option<Locator>,
    text: Option<String>,
    modifiers: Option<String>,
    start_coordinate: Option<[f64; 2]>,
    scroll_direction: Option<Direction>,
    scroll_amount: Option<f64>,
    duration: Option<f64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FormInput {
    tab: i64,
    #[serde(rename = "ref")]
    reference: Option<String>,
    locator: Option<Locator>,
    value: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Javascript {
    tab: i64,
    code: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Console {
    tab: i64,
    pattern: Option<String>,
    only_errors: Option<bool>,
    limit: Option<u32>,
    clear: Option<bool>,
}

/// `input` if it is a `T` and nothing more.
fn strict<T: DeserializeOwned + Serialize>(input: Value) -> Result<Value, String> {
    let typed: T = serde_json::from_value(input).map_err(|e| format!("Invalid input: {e}"))?;
    serde_json::to_value(typed).map_err(|e| format!("Invalid input: {e}"))
}

fn validate_locator(locator: &Locator) -> Result<(), String> {
    if locator.role.as_deref().is_some_and(|s| s.trim().is_empty())
        || locator.name.as_deref().is_some_and(|s| s.trim().is_empty())
        || locator.role.is_none() && locator.name.is_none()
    {
        return Err("Invalid input: `locator` needs a non-empty `role`, `name`, or both".into());
    }
    Ok(())
}

fn read_page(input: Value) -> Result<Value, String> {
    let checked = strict::<ReadPage>(input)?;
    let params: ReadPage = serde_json::from_value(checked.clone()).map_err(|e| format!("Invalid input: {e}"))?;
    if params.reference.is_some() && params.locator.is_some() {
        return Err("Invalid input: give `ref` or `locator`, not both".into());
    }
    if let Some(locator) = &params.locator { validate_locator(locator)?; }
    Ok(checked)
}

fn check_wait_for(input: Value) -> Result<Value, String> {
    let checked = strict::<WaitFor>(input)?;
    let params: WaitFor = serde_json::from_value(checked.clone()).map_err(|e| format!("Invalid input: {e}"))?;
    let targets = usize::from(params.reference.is_some()) + usize::from(params.locator.is_some()) + usize::from(params.text.is_some());
    if targets != 1 {
        return Err("Invalid input: give exactly one of `ref`, `locator`, or `text`".into());
    }
    if let Some(locator) = &params.locator { validate_locator(locator)?; }
    if params.text.as_deref().is_some_and(|text| text.is_empty()) {
        return Err("Invalid input: `text` must not be empty".into());
    }
    if params.timeout_ms.is_some_and(|timeout| timeout > 30_000) {
        return Err("Invalid input: `timeout_ms` must be at most 30000".into());
    }
    Ok(checked)
}

fn computer_input(input: Value) -> Result<Value, String> {
    let checked = strict::<Computer>(input)?;
    let params: Computer = serde_json::from_value(checked.clone()).map_err(|e| format!("Invalid input: {e}"))?;
    if let Some(locator) = &params.locator { validate_locator(locator)?; }
    let targets = usize::from(params.reference.is_some()) + usize::from(params.locator.is_some()) + usize::from(params.coordinate.is_some());
    let action = checked["action"].as_str().unwrap_or_default();
    match action {
        "left_click" | "right_click" | "double_click" | "triple_click" | "hover" if targets != 1 => {
            return Err("Invalid input: give exactly one of `ref`, `locator`, or `coordinate` for this action".into());
        }
        "type" if targets > 1 => return Err("Invalid input: give at most one of `ref`, `locator`, or `coordinate`".into()),
        _ => {}
    }
    Ok(checked)
}

fn form_value(input: Value) -> Result<Value, String> {
    let checked = strict::<FormInput>(input)?;
    let params: FormInput = serde_json::from_value(checked.clone()).map_err(|e| format!("Invalid input: {e}"))?;
    if params.reference.is_some() == params.locator.is_some() {
        return Err("Invalid input: give exactly one of `ref` or `locator`".into());
    }
    if let Some(locator) = &params.locator { validate_locator(locator)?; }
    let plain = |v: &Value| v.is_string() || v.is_boolean() || v.is_number();
    match &checked["value"] {
        v if plain(v) => Ok(checked),
        Value::Array(options) if options.iter().all(Value::is_string) => Ok(checked),
        _ => Err("Invalid input: `value` is a string, a number, true or false, or a list of option names".into()),
    }
}

/// Claude in Chrome's `tabId`.
fn tab_id(input: &mut Map<String, Value>) {
    rename(input, "tabId", "tab");
}

const TAB: &str = "The tab's id, from chrome_tabs or chrome_navigate.";
const REF: &str = "An element's ref from chrome_read_page, such as `ref_<document>12`.";

fn locator_schema() -> Value {
    json!({"type": "object", "properties": {
        "role": {"type": "string", "description": "The element's accessible role, such as button, link or textbox."},
        "name": {"type": "string", "description": "Its exact accessible name."}
    }, "additionalProperties": false})
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

const SPECS: &[Spec] = &[
    Spec {
        name: "chrome_tabs",
        method: "tabs",
        description: "List the browser tabs these tools can reach, with their ids, titles and URLs: the tabs of the \"harness\" \
            tab group in the user's own Chrome (their profile, their sign-ins), not their other tabs. Call it first; \
            chrome_navigate without `tab` opens a new tab there.",
        read_only: true,
        schema: || object(json!({}), &[]),
        check: strict::<Tabs>,
        normalize: |_| {},
        wait: Duration::from_secs(20),
    },
    Spec {
        name: "chrome_navigate",
        method: "navigate",
        description: "Open an http(s) URL in a tab this conversation owns, or open a new private tab without `tab`. \
            New tabs open behind the one the user is looking at. `back`, `forward` and `reload` move within an owned tab's history. \
            Returns `loaded` and the tab's id, title and final URL. The page uses the user's own session and is acted on as them.",
        read_only: false,
        schema: || {
            object(
                json!({
                    "url": {"type": "string", "description": "An http(s) URL (https:// is assumed without a scheme), or `back`, `forward` or `reload`."},
                    "tab": {"type": "integer", "description": "The tab to load it in; a new tab without it."},
                }),
                &["url"],
            )
        },
        check: strict::<Navigate>,
        normalize: tab_id,
        wait: Duration::from_secs(50),
    },
    Spec {
        name: "chrome_close_tab",
        method: "close_tab",
        description: "Close a private tab this conversation opened with chrome_navigate. A tab the user shared from the popup is never closed." ,
        read_only: false,
        schema: || object(json!({"tab": {"type": "integer", "description": TAB}}), &["tab"]),
        check: strict::<CloseTab>,
        normalize: tab_id,
        wait: Duration::from_secs(20),
    },
    Spec {
        name: "chrome_wait_for",
        method: "wait_for",
        description: "Wait until exactly one page target becomes visible (default) or hidden. Target an exact accessible \
            `locator` ({role?, name?}), a current `ref`, or visible `text`; an ambiguous locator is refused. \
            `timeout_ms` defaults to 5000 and is capped at 30000.",
        read_only: true,
        schema: || object(json!({
            "tab": {"type": "integer", "description": TAB},
            "ref": {"type": "string", "description": REF},
            "locator": locator_schema(),
            "text": {"type": "string", "description": "Exact visible text to wait for."},
            "state": {"type": "string", "enum": ["visible", "hidden"], "description": "The state to wait for (default visible)."},
            "timeout_ms": {"type": "integer", "minimum": 0, "maximum": 30000, "description": "Timeout in milliseconds (default 5000)."},
        }), &["tab"]),
        check: check_wait_for,
        normalize: tab_id,
        wait: Duration::from_secs(35),
    },
    Spec {
        name: "chrome_read_page",
        method: "read_page",
        description: "Read an owned tab's page. `interactive` (default) lists operable elements with role, name, state and ref; `all` adds \
            headings, text and structure; `text` returns visible text. Find elements by exact accessible `locator` ({role?, name?}) \
            or use current `ref`; ambiguous or stale targets fail closed. Use `chrome_wait_for` for dynamic pages, and \
            `chrome_computer` / `chrome_form_input` accept either a locator or a ref. `query` filters output; `ref` or `locator` \
            scopes it to one subtree. Prefer reading to screenshots; screenshots are for visual layout and canvas content.",
        read_only: true,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "format": {"type": "string", "enum": ["interactive", "all", "text"], "description": "What to list (default interactive)."},
                    "ref": {"type": "string", "description": "Read only this element and what is in it."},
                    "locator": locator_schema(),
                    "query": {"type": "string", "description": "Keep only the elements whose line contains this text, in any case, or one of several separated by `|` (not for `text`)."},
                }),
                &["tab"],
            )
        },
        check: read_page,
        normalize: |input| {
            tab_id(input);
            rename(input, "ref_id", "ref");
            rename(input, "filter", "format");
        },
        wait: Duration::from_secs(30),
    },
    Spec {
        name: "chrome_screenshot",
        method: "screenshot",
        description: "Take a screenshot of what a tab shows (its viewport). A tab behind another is drawn where it is, \
            and brought to the front only for the moment it takes if Chrome cannot do that. Coordinates in the image are \
            what chrome_computer's `coordinate` takes. `region` \
            returns that part of the last screenshot enlarged, to read small text; its coordinates are not \
            chrome_computer's, and the answer says how to convert them. To read text, chrome_read_page is cheaper.",
        read_only: true,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "region": {
                        "type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                        "description": "[x0, y0, x1, y1] in the last screenshot's pixels: the part to enlarge.",
                    },
                }),
                &["tab"],
            )
        },
        check: strict::<Screenshot>,
        normalize: tab_id,
        wait: Duration::from_secs(30),
    },
    Spec {
        name: "chrome_computer",
        method: "computer",
        description: "Use real mouse and keyboard events in an owned tab. Target a click or hover by exact accessible `locator` \
            ({role?, name?}), current `ref`, or screenshot `coordinate`; locator/ref targets are revalidated immediately before dispatch. \
            Actions: `left_click`, `right_click`, `double_click`, `triple_click`, `hover`; `type`, `key`, `scroll`, `scroll_to`, \
            `left_click_drag` and `wait`. `type` inserts text in one batch; use `key` for key-by-key page handlers. The structured result \
            says whether input was dispatched, not whether the page completed the action: read or wait for the outcome. Calls on one tab are ordered.",
        read_only: false,
        schema: || {
            let point = |about: &str| json!({"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2, "description": about});
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "action": {
                        "type": "string",
                        "enum": ["left_click", "right_click", "double_click", "triple_click", "hover", "left_click_drag", "type", "key", "scroll", "scroll_to", "wait"],
                    },
                    "ref": {"type": "string", "description": REF},
                    "locator": locator_schema(),
                    "coordinate": point("[x, y] in the last chrome_screenshot of the tab."),
                    "text": {"type": "string", "description": "What `type` types, or the keys `key` presses."},
                    "modifiers": {"type": "string", "description": "Keys held during a click, such as `shift` or `cmd+shift`."},
                    "start_coordinate": point("Where `left_click_drag` starts."),
                    "scroll_direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                    "scroll_amount": {"type": "number", "description": "Wheel notches, about 100 pixels each (default 3)."},
                    "duration": {"type": "number", "description": "Seconds for `wait` (default 1, at most 30)."},
                }),
                &["tab", "action"],
            )
        },
        check: computer_input,
        normalize: tab_id,
        wait: Duration::from_secs(60),
    },
    Spec {
        name: "chrome_form_input",
        method: "form_input",
        description: "Set an owned tab's form field by current `ref` or exact accessible `locator` ({role?, name?}). `value` is \
            text for a textbox, true/false for a checkbox or radio, or option text/value for a select. Ambiguous locators, \
            stale refs and covered/disabled controls are refused before changing the page. For custom widgets or pages requiring \
            real typing, use `chrome_computer` instead.",
        read_only: false,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "ref": {"type": "string", "description": REF},
                    "locator": locator_schema(),
                    "value": {"description": "A string, a number, true or false, or a list of option names."},
                }),
                &["tab", "value"],
            )
        },
        check: form_value,
        normalize: tab_id,
        wait: Duration::from_secs(30),
    },
    Spec {
        name: "chrome_javascript",
        method: "javascript",
        description: "Run JavaScript in a tab's page and return the value of its last expression, as JSON. Top-level \
            `await` works, and a promise the script ends with (an async function's call) is awaited; a rejected one is \
            an error, as a throw is. It runs with the page's own scripts and the user's session: use it to read state \
            the page does not show (`await (await fetch('/api/...')).json()` gets what the page loads), not to get \
            around what the user would be asked to confirm.",
        read_only: false,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "code": {"type": "string", "description": "The script; its last expression is the result."},
                }),
                &["tab", "code"],
            )
        },
        check: strict::<Javascript>,
        normalize: |input| {
            tab_id(input);
            rename(input, "text", "code");
            // Claude in Chrome's `javascript_tool` has only this action.
            input.remove("action");
        },
        wait: Duration::from_secs(60),
    },
    Spec {
        name: "chrome_console",
        method: "console",
        description: "Read what a tab's page has logged to the console since it loaded: `console.*` calls and uncaught \
            exceptions, the last `limit` of them. `pattern` (a regular expression) and `only_errors` narrow them down; \
            `clear` empties the console afterwards, so the next call shows only what is new.",
        read_only: true,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "pattern": {"type": "string", "description": "Only messages matching this regular expression, in any case."},
                    "only_errors": {"type": "boolean", "description": "Only errors and exceptions."},
                    "limit": {"type": "integer", "description": "How many of the latest to return (default 100)."},
                    "clear": {"type": "boolean", "description": "Empty the console after reading."},
                }),
                &["tab"],
            )
        },
        check: strict::<Console>,
        normalize: |input| {
            tab_id(input);
            rename(input, "onlyErrors", "only_errors");
        },
        wait: Duration::from_secs(30),
    },
];

struct ChromeTool(&'static Spec);

#[async_trait]
impl Tool for ChromeTool {
    fn name(&self) -> &str {
        self.0.name
    }

    fn description(&self) -> &str {
        self.0.description
    }

    fn input_schema(&self) -> Value {
        (self.0.schema)()
    }

    fn read_only(&self) -> bool {
        self.0.read_only
    }

    /// Calls on one tab stay ordered, so a screenshot sent with a click is
    /// of the page after it; independent tabs need not wait for each other.
    fn access(&self, input: &Value) -> Access {
        if self.0.method == "navigate" && input.get("tab").is_none_or(Value::is_null) {
            return Access::Resource("chrome:new-tab".into());
        }
        if let Some(tab) = input.get("tab").and_then(Value::as_i64) {
            Access::Resource(format!("chrome:tab:{tab}"))
        } else if self.0.method == "navigate" {
            // New-tab navigation may create the shared tab group.
            Access::Resource("chrome:new-tab".into())
        } else {
            Access::Concurrent
        }
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        (self.0.normalize)(input);
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let params = match (self.0.check)(input) {
            Ok(params) => params,
            Err(e) => return ToolOutput::error(e),
        };
        // The browser is outside the sandbox, and on the network.
        if crate::security::sandbox::active().is_some_and(|s| !s.allows_network()) {
            return ToolOutput::error("The sandbox allows no network access, so the chrome tools are off.");
        }
        match client::shared().request(self.0.method, params, self.0.wait).await {
            Ok(result) => output(&result),
            Err(e) => ToolOutput::error(e),
        }
    }
}

/// The extension's answer as a tool's: its text, shortened if long, and its image.
fn output(result: &Value) -> ToolOutput {
    let text = result["text"].as_str().unwrap_or_default();
    let mut out = ToolOutput::ok(spill::shorten(text, MAX_OUTPUT_BYTES, "chrome"));
    if let (Some(kind), Some(data)) = (result["image"]["media_type"].as_str(), result["image"]["data"].as_str()) {
        out.images.push(json!({"type": "image", "source": {"type": "base64", "media_type": kind, "data": data}}));
    }
    out.with_value(result.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> &'static Spec {
        SPECS.iter().find(|s| s.name == name).unwrap()
    }

    #[test]
    fn inputs_are_checked_before_the_browser_sees_them() {
        let check = |name: &str, input: Value| (spec(name).check)(input);
        assert_eq!(check("chrome_navigate", json!({"url": "example.com"})).unwrap(), json!({"url": "example.com", "tab": null}));
        assert!(check("chrome_navigate", json!({"url": "example.com", "new": true})).unwrap_err().contains("unknown field"));
        assert!(check("chrome_navigate", json!({})).unwrap_err().contains("url"));
        let click = check("chrome_computer", json!({"tab": 7, "action": "left_click", "ref": "ref_3"})).unwrap();
        assert_eq!((&click["action"], &click["ref"], &click["coordinate"]), (&json!("left_click"), &json!("ref_3"), &Value::Null));
        assert!(check("chrome_computer", json!({"tab": 7, "action": "smash"})).unwrap_err().contains("unknown variant"));
        assert!(check("chrome_computer", json!({"tab": 7, "action": "left_click", "coordinate": [1]})).is_err());
        assert!(check("chrome_computer", json!({"tab": 7, "action": "left_click", "locator": {"role": "button"}})).is_ok());
        assert!(check("chrome_computer", json!({"tab": 7, "action": "left_click", "ref": "ref_1", "locator": {"role": "button"}})).is_err());
        assert!(check("chrome_read_page", json!({"tab": 7, "format": "text"})).is_ok());
        assert!(check("chrome_read_page", json!({"tab": 7, "locator": {"role": "button", "name": "Save"}})).is_ok());
        assert!(check("chrome_read_page", json!({"tab": 7, "ref": "ref_1", "locator": {"role": "button"}})).is_err());
        assert!(check("chrome_read_page", json!({"tab": "seven"})).is_err());
        assert!(check("chrome_wait_for", json!({"tab": 7, "text": "Saved", "timeout_ms": 30000})).is_ok());
        assert!(check("chrome_wait_for", json!({"tab": 7, "text": "Saved", "locator": {"role": "alert"}})).is_err());
        assert!(check("chrome_wait_for", json!({"tab": 7, "text": "Saved", "state": "gone"})).is_err());
        assert!(check("chrome_wait_for", json!({"tab": 7, "text": "Saved", "timeout_ms": 30001})).is_err());
        assert!(check("chrome_form_input", json!({"tab": 7, "ref": "ref_1", "value": true})).is_ok());
        assert!(check("chrome_form_input", json!({"tab": 7, "locator": {"role": "textbox", "name": "Title"}, "value": "draft"})).is_ok());
        assert!(check("chrome_form_input", json!({"tab": 7, "locator": {}, "value": "draft"})).is_err());
        assert!(check("chrome_form_input", json!({"tab": 7, "ref": "ref_1", "locator": {"role": "textbox"}, "value": "draft"})).is_err());
        assert!(check("chrome_form_input", json!({"tab": 7, "ref": "ref_1", "value": ["a", "b"]})).is_ok());
        assert!(check("chrome_form_input", json!({"tab": 7, "ref": "ref_1", "value": {"a": 1}})).is_err());
        assert!(check("chrome_screenshot", json!({"tab": 7, "region": [0, 0, 10, 10]})).is_ok());
    }

    #[test]
    fn takes_claude_in_chromes_parameter_names() {
        let mut registry = ToolRegistry::new();
        register(&mut registry);
        let mut input = json!({"tabId": "12", "action": "javascript_exec", "text": "document.title"});
        registry.normalize_input("chrome_javascript", &mut input);
        assert_eq!(input, json!({"tab": 12, "code": "document.title"}));
        let mut input = json!({"tabId": 12, "filter": "interactive", "ref_id": "ref_4"});
        registry.normalize_input("chrome_read_page", &mut input);
        assert_eq!(input, json!({"tab": 12, "format": "interactive", "ref": "ref_4"}));
    }

    #[test]
    fn schemas_name_what_the_checks_take() {
        let mut registry = ToolRegistry::new();
        register(&mut registry);
        assert_eq!(registry.names().count(), SPECS.len());
        assert!(registry.get("chrome_wait_for").is_some());
        for spec in SPECS {
            assert!(is_tool(spec.name) && spec.name.starts_with("chrome_"));
            let schema = (spec.schema)();
            // Every property alone, beside the required ones, is a field the check knows.
            let required: Vec<&str> = schema["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            for property in schema["properties"].as_object().unwrap().keys() {
                let sample = |name: &str| match name {
                    "tab" | "limit" => json!(1),
                    "action" => json!("wait"),
                    "format" => json!("all"),
                    "locator" => json!({"role": "button", "name": "OK"}),
                    "ref" => json!("ref_1"),
                    "state" => json!("visible"),
                    "text" => json!("OK"),
                    "scroll_direction" => json!("up"),
                    "coordinate" | "start_coordinate" => json!([1, 2]),
                    "region" => json!([1, 2, 3, 4]),
                    "scroll_amount" | "duration" => json!(2),
                    "only_errors" | "clear" => json!(true),
                    "timeout_ms" => json!(5000),
                    _ => json!("x"),
                };
                let mut input = Map::new();
                for name in required.iter().copied().chain([property.as_str()]) {
                    input.insert(name.to_string(), sample(name));
                }
                // chrome_wait_for and chrome_form_input want exactly one target,
                // so a property that is not itself one still needs one beside it.
                if matches!(spec.name, "chrome_wait_for" | "chrome_form_input")
                    && !input.contains_key("ref") && !input.contains_key("locator") && !input.contains_key("text") {
                    let target = if spec.name == "chrome_form_input" { "ref" } else { "text" };
                    input.insert(target.into(), sample(target));
                }
                if let Err(e) = (spec.check)(Value::Object(input)) {
                    panic!("{}: `{property}` is in the schema but refused: {e}", spec.name);
                }
            }
        }
        assert!(spec("chrome_read_page").read_only && !spec("chrome_computer").read_only);
        let access = |name: &str, input| {
            let tool = ChromeTool(spec(name));
            match tool.access(&input) {
                Access::Resource(resource) => resource,
                _ => panic!("{name} should use a tab resource"),
            }
        };
        assert_eq!(access("chrome_read_page", json!({"tab": 7})), "chrome:tab:7");
        assert_eq!(access("chrome_screenshot", json!({"tab": 8})), "chrome:tab:8");
        assert_eq!(access("chrome_navigate", json!({"url": "example.com", "tab": null})), "chrome:new-tab");
        assert!(matches!(ChromeTool(spec("chrome_tabs")).access(&json!({})), Access::Concurrent));
    }

    #[tokio::test]
    async fn tab_resources_serialize_only_the_same_tab() {
        let scheduler = crate::tools::scheduling::Scheduler::default();
        let input = |tab| json!({"tab": tab});
        let tool = ChromeTool(spec("chrome_read_page"));
        let held = scheduler.acquire(tool.access(&input(7))).await;
        let other = scheduler.acquire_within(tool.access(&input(8)), Duration::from_millis(20)).await;
        assert!(other.is_ok(), "a different tab must not wait");
        let same = tokio::time::timeout(Duration::from_millis(20), scheduler.acquire(tool.access(&input(7)))).await;
        assert!(same.is_err(), "the same tab must keep its call order");
        drop(held);
        let released = tokio::time::timeout(Duration::from_millis(20), scheduler.acquire(tool.access(&input(7)))).await;
        assert!(released.is_ok(), "the same tab is available after its call finishes");
    }

    #[test]
    fn answers_carry_text_and_the_screenshot() {
        let out = output(&json!({"text": "Tab 3, 800x600.", "image": {"media_type": "image/jpeg", "data": "AAAA"}}));
        assert_eq!(out.content, "Tab 3, 800x600.");
        assert_eq!(out.images, vec![json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}})]);
        assert_eq!(out.value.as_deref(), Some(&json!({"text": "Tab 3, 800x600.", "image": {"media_type": "image/jpeg", "data": "AAAA"}})));
        let plain = output(&json!({"text": "Closed tab 3"}));
        assert!(plain.images.is_empty());
        assert_eq!(plain.value.as_deref(), Some(&json!({"text": "Closed tab 3"})));
    }
}
