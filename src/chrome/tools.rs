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
    query: Option<String>,
}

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
    reference: String,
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

fn form_value(input: Value) -> Result<Value, String> {
    let checked = strict::<FormInput>(input)?;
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
const REF: &str = "An element's ref from chrome_read_page, such as `ref_a12`.";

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
        description: "Open a URL in the user's Chrome and wait for the page to load: in `tab`, or in a new tab of the \
            \"harness\" tab group without one, opened behind the tab the user is looking at (the tools work in a tab \
            its window does not show). `back`, `forward` and `reload` as the URL move within the tab's history. \
            Returns the tab's id, title and final URL. The page is the user's own session: signed in where they are, \
            so what is done there is done as them.",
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
        description: "Close a tab of the \"harness\" tab group, such as one opened with chrome_navigate that is no longer needed.",
        read_only: false,
        schema: || object(json!({"tab": {"type": "integer", "description": TAB}}), &["tab"]),
        check: strict::<CloseTab>,
        normalize: tab_id,
        wait: Duration::from_secs(20),
    },
    Spec {
        name: "chrome_read_page",
        method: "read_page",
        description: "Read a tab's page as it is now. `interactive` (default) lists what can be clicked or filled in, one \
            element per line with its role, name, state and a ref (`link \"Sign in\" [ref_a7] href=\"/login\"`); `all` adds \
            headings, text and structure; `text` is the page's visible text alone, for reading an article. Refs go to \
            chrome_computer and chrome_form_input and hold until the page navigates. An element only a click handler \
            makes active shows as `clickable`, or with `clickable` after its role (`listitem \"5-10\" [ref_a33] \
            clickable`): a custom dropdown's options are such, so click it open, read again and click the option's ref. \
            Prefer this to a screenshot for finding elements; `query` keeps only the lines containing it (`a|b`: \
            either), and `ref` reads one element's subtree.",
        read_only: true,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "format": {"type": "string", "enum": ["interactive", "all", "text"], "description": "What to list (default interactive)."},
                    "ref": {"type": "string", "description": "Read only this element and what is in it."},
                    "query": {"type": "string", "description": "Keep only the elements whose line contains this text, in any case, or one of several separated by `|` (not for `text`)."},
                }),
                &["tab"],
            )
        },
        check: strict::<ReadPage>,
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
        description: "Use the mouse and keyboard in a tab, as real input events. Point at an element by `ref` (from \
            chrome_read_page; it is scrolled into view) or by `coordinate` (pixels in the last chrome_screenshot). \
            Actions: `left_click`, `right_click`, `double_click`, `triple_click`, `hover`; `type` types `text` where the \
            focus is (after clicking `ref` or `coordinate`, if given); `key` presses the keys in `text` (`Enter`, \
            `ctrl+a`, `Down Down Enter`; `cmd` is the Mac's command key); `scroll` turns the wheel `scroll_amount` \
            notches `scroll_direction` over the point (or the middle); `scroll_to` brings `ref` into view; \
            `left_click_drag` drags from `start_coordinate` to `coordinate`; `wait` waits `duration` seconds. Calls made \
            in one response run in order. Look again (chrome_read_page or chrome_screenshot) to see what an action did.",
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
        check: strict::<Computer>,
        normalize: tab_id,
        wait: Duration::from_secs(60),
    },
    Spec {
        name: "chrome_form_input",
        method: "form_input",
        description: "Set a form field's value by its ref: the text of an input, textarea or editable element (replacing \
            what it holds), true or false for a checkbox or radio button, an option's text or value for a select (a list \
            for a multiple one). Faster and surer than clicking and typing; where a page reacts only to real typing, use \
            chrome_computer, which is also what a custom dropdown (no `select`) takes.",
        read_only: false,
        schema: || {
            object(
                json!({
                    "tab": {"type": "integer", "description": TAB},
                    "ref": {"type": "string", "description": REF},
                    "value": {"description": "A string, a number, true or false, or a list of option names."},
                }),
                &["tab", "ref", "value"],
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

    /// One after another, in the order the model called them, reads too:
    /// a screenshot sent with a click is of the page after it. The browser
    /// is no working directory's, so nothing else waits for them.
    fn access(&self, _input: &Value) -> Access {
        Access::Resource("chrome".into())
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
    out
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
        assert!(check("chrome_read_page", json!({"tab": 7, "format": "text"})).is_ok());
        assert!(check("chrome_read_page", json!({"tab": "seven"})).is_err());
        assert!(check("chrome_form_input", json!({"tab": 7, "ref": "ref_1", "value": true})).is_ok());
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
                    "scroll_direction" => json!("up"),
                    "coordinate" | "start_coordinate" => json!([1, 2]),
                    "region" => json!([1, 2, 3, 4]),
                    "scroll_amount" | "duration" => json!(2),
                    "only_errors" | "clear" => json!(true),
                    _ => json!("x"),
                };
                let mut input = Map::new();
                for name in required.iter().copied().chain([property.as_str()]) {
                    input.insert(name.to_string(), sample(name));
                }
                if let Err(e) = (spec.check)(Value::Object(input)) {
                    panic!("{}: `{property}` is in the schema but refused: {e}", spec.name);
                }
            }
        }
        assert!(spec("chrome_read_page").read_only && !spec("chrome_computer").read_only);
    }

    #[test]
    fn answers_carry_text_and_the_screenshot() {
        let out = output(&json!({"text": "Tab 3, 800x600.", "image": {"media_type": "image/jpeg", "data": "AAAA"}}));
        assert_eq!(out.content, "Tab 3, 800x600.");
        assert_eq!(out.images, vec![json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}})]);
        assert!(output(&json!({"text": "Closed tab 3"})).images.is_empty());
    }
}
