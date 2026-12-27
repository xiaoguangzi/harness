//! The advisor: a second, usually stronger model the main model consults
//! at decision points, as Claude Code's `/advisor` does.
//!
//! It is the Anthropic API's server-side advisor tool: the request carries
//! `{"type": "advisor_20260301", "name": "advisor", "model": …}`, the model
//! calls it with a `server_tool_use` block when it wants guidance, and the
//! API runs the advisor on the whole transcript and puts its advice in an
//! `advisor_tool_result` block before the model goes on. Nothing runs
//! here: the blocks are kept in the history as they came.
//!
//! The advisor must be at least as capable as the model it advises; a pair
//! the API refuses is not attached (see [`accepts`]).

use serde_json::{Value, json};

/// The tool's type and name in a request.
pub const TOOL_TYPE: &str = "advisor_20260301";
pub const TOOL_NAME: &str = "advisor";
/// The beta the tool needs, also for requests whose history holds its blocks.
pub const BETA: &str = "advisor-tool-2026-03-01";

/// Short names for the advisor, as Claude Code takes them.
const ALIASES: [(&str, &str); 4] = [
    ("fable", "claude-fable-5-2"),
    ("opus", "claude-opus-5-5"),
    ("sonnet", "claude-sonnet-5-5"),
    ("haiku", "claude-haiku-5-5"),
];

/// Words that turn the advisor off.
const OFF: [&str; 4] = ["off", "none", "no", "false"];

/// What a setting, flag or `/advisor` argument names: `Some(model)` with
/// an alias expanded, `None` for `off`.
pub fn parse(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || OFF.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    let alias = ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(name));
    Some(alias.map_or(name, |(_, model)| model).to_string())
}

/// The aliases and what they stand for, for `/advisor` to list.
pub fn aliases() -> &'static [(&'static str, &'static str)] {
    &ALIASES
}

/// Takes `--advisor MODEL` (or `--advisor=MODEL`) out of the command line:
/// the advisor for this run, `off` included, in place of the settings'.
pub fn parse_flag(args: Vec<String>) -> anyhow::Result<(Option<String>, Vec<String>)> {
    let mut flag = None;
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--advisor" {
            let Some(model) = args.next() else {
                anyhow::bail!("--advisor needs a model (or off)")
            };
            flag = Some(model);
        } else if let Some(model) = arg.strip_prefix("--advisor=") {
            flag = Some(model.to_string());
        } else {
            rest.push(arg);
        }
    }
    Ok((flag, rest))
}

/// The models the API knows for the advisor tool, a longer name before one
/// it starts with (`opus-5-5` before `opus-5`).
const MODELS: [&str; 16] = [
    "fable-5-2",
    "mythos-5-2",
    "fable-5-1",
    "mythos-5-1",
    "fable-5",
    "mythos-5",
    "opus-5-5",
    "opus-5",
    "opus-4-8",
    "opus-4-7",
    "opus-4-6",
    "sonnet-5-5",
    "sonnet-5",
    "sonnet-4-6",
    "haiku-5-5",
    "haiku-4-5",
];

/// The Claude model `name` is, without its `claude-` start, also behind a
/// gateway's prefix (`anthropic/claude-…`, `us.anthropic.claude-…`) or with
/// a date or tag after it; `None` for a model the advisor tool does not
/// know.
fn known(name: &str) -> Option<&'static str> {
    let name = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let rest = &name[name.find("claude-")? + "claude-".len()..];
    // What may follow the name: nothing, a tag, a date, or a word; not a
    // version number (`opus-5` in `opus-5-5`).
    let ends = |after: &str| match after.strip_prefix('-') {
        Some(tail) => {
            let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
            digits == 0 || digits >= 8
        }
        None => after.is_empty() || after.starts_with(['@', '[', ':']),
    };
    MODELS
        .into_iter()
        .find(|m| rest.strip_prefix(m).is_some_and(ends))
}

/// Whether the API takes `advisor` as the advisor of `executor`: the
/// advisor must be at least as capable. Unknown models are not paired.
pub fn accepts(executor: &str, advisor: &str) -> bool {
    let (Some(executor), Some(advisor)) = (known(executor), known(advisor)) else {
        return false;
    };
    const TOP: [&str; 6] = [
        "mythos-5-2",
        "fable-5-2",
        "mythos-5-1",
        "fable-5-1",
        "mythos-5",
        "fable-5",
    ];
    let allowed: &[&str] = match executor {
        "haiku-4-5" | "sonnet-4-6" => &[
            "opus-5-5",
            "opus-5",
            "opus-4-8",
            "opus-4-7",
            "opus-4-6",
            "sonnet-5-5",
            "sonnet-5",
            "haiku-5-5",
            "sonnet-4-6",
        ],
        "sonnet-5" | "haiku-5-5" => &[
            "opus-5-5",
            "opus-5",
            "opus-4-8",
            "opus-4-7",
            "sonnet-5-5",
            "sonnet-5",
            "haiku-5-5",
        ],
        "opus-4-6" => &[
            "opus-5-5",
            "opus-5",
            "opus-4-8",
            "opus-4-7",
            "opus-4-6",
            "sonnet-5-5",
            "sonnet-5",
            "haiku-5-5",
        ],
        "opus-4-7" | "opus-4-8" => &["opus-5-5", "opus-5", "opus-4-8", "opus-4-7", "sonnet-5-5"],
        "sonnet-5-5" => &["opus-5-5", "opus-5", "sonnet-5-5"],
        "opus-5-5" | "opus-5" | "fable-5" | "mythos-5" => &["opus-5-5", "opus-5"],
        "fable-5-1" | "mythos-5-1" => return TOP[..4].contains(&advisor),
        "fable-5-2" | "mythos-5-2" => return TOP[..2].contains(&advisor),
        _ => return false,
    };
    TOP.contains(&advisor) || allowed.contains(&advisor)
}

/// The tool definition a request carries.
pub fn tool(model: &str) -> Value {
    json!({"type": TOOL_TYPE, "name": TOOL_NAME, "model": model})
}

/// Whether `block` is the model's call to the advisor.
pub fn is_call(block: &Value) -> bool {
    block["type"] == "server_tool_use" && block["name"] == TOOL_NAME
}

/// Whether `block` is the advisor's answer.
pub fn is_result(block: &Value) -> bool {
    block["type"] == "advisor_tool_result"
}

/// What the advisor answered, from an `advisor_tool_result` block.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Advice in plain text (from older advisor models).
    Advice(String),
    /// Advice the executor reads but which comes back encrypted.
    Redacted,
    /// The consultation failed; the model goes on without advice.
    Unavailable(String),
}

impl Outcome {
    pub fn of(block: &Value) -> Self {
        let content = &block["content"];
        match content["type"].as_str().unwrap_or("") {
            "advisor_result" => Outcome::Advice(content["text"].as_str().unwrap_or("").to_string()),
            "advisor_redacted_result" => Outcome::Redacted,
            _ => Outcome::Unavailable(
                content["error_code"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_string(),
            ),
        }
    }

    /// One line on it, for the transcript.
    pub fn summary(&self) -> String {
        match self {
            Outcome::Advice(_) | Outcome::Redacted => "Advisor reviewed the conversation".into(),
            Outcome::Unavailable(code) => format!("Advisor unavailable ({code})"),
        }
    }
}

/// An assistant message's blocks as a request for another model takes
/// them: the advisor's blocks belong with the model that called it, so its
/// plain-text advice becomes text and the rest is left out.
pub fn for_other_model(blocks: Vec<Value>) -> Vec<Value> {
    blocks
        .into_iter()
        .filter_map(|block| match () {
            _ if is_call(&block) => None,
            _ if is_result(&block) => match Outcome::of(&block) {
                Outcome::Advice(text) if !text.is_empty() => Some(
                    json!({"type": "text", "text": format!("(The advisor's guidance: {text})")}),
                ),
                _ => None,
            },
            _ => Some(block),
        })
        .collect()
}
