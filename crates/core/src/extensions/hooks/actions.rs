//! Hook actions that are not local shell commands. Never follow redirects
//! with an event payload, recursively trigger hooks, or offer the reviewer
//! tools that change the workspace.

use std::sync::LazyLock;

use super::*;
use crate::security::permissions::{Decision, Request};

const MAX_REPLY: usize = 1024 * 1024;

pub(super) fn validate_url(raw: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "invalid HTTP hook URL")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(url.scheme() == "https" || local && url.scheme() == "http")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("HTTP hooks require HTTPS or loopback HTTP and no URL credentials".into());
    }
    Ok(())
}

fn header_value(value: &str, allowed: &[String]) -> Result<String, String> {
    static VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(?:\{(\w+)\}|(\w+))").unwrap());
    let mut text = String::new();
    let mut offset = 0;
    for c in VAR.captures_iter(value) {
        let key = c.get(1).or_else(|| c.get(2)).unwrap().as_str();
        if !allowed.iter().any(|name| name == key) {
            return Err(format!(
                "HTTP hook header variable `{key}` is not in allowedEnvVars"
            ));
        }
        text.push_str(&value[offset..c.get(0).unwrap().start()]);
        text.push_str(
            &std::env::var(key).map_err(|_| format!("HTTP hook variable `{key}` is unset"))?,
        );
        offset = c.get(0).unwrap().end();
    }
    text.push_str(&value[offset..]);
    Ok(text)
}

pub(super) async fn post(
    url: &str,
    headers: &BTreeMap<String, String>,
    allowed: &[String],
    input: &str,
) -> Result<Reply, String> {
    validate_url(url)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "cannot create HTTP client")?;
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(input.to_owned());
    for (name, value) in headers {
        request = request.header(name, header_value(value, allowed)?);
    }
    let mut response = request
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if data.len() + chunk.len() > MAX_REPLY {
            return Err("HTTP hook response exceeds 1 MiB".into());
        }
        data.extend_from_slice(&chunk);
    }
    let stdout = String::from_utf8(data).map_err(|_| "HTTP hook returned invalid UTF-8")?;
    Ok(Reply {
        code: Some(0),
        stdout,
        stderr: String::new(),
    })
}

/// Replace a whole placeholder with its JSON value. Embedded placeholders
/// are interpolated once, so event data cannot add another instruction.
fn bind(template: &mut Value, event: &Value) -> Result<(), String> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{([\w.-]+)\}").unwrap());
    match template {
        Value::String(text) => {
            let mut result = String::new();
            let mut offset = 0;
            for c in FIELD.captures_iter(text) {
                let field = c[1]
                    .split('.')
                    .try_fold(event, |obj, key| {
                        if obj.is_array() {
                            obj.get(key.parse::<usize>().ok()?)
                        } else {
                            obj.get(key)
                        }
                    })
                    .ok_or_else(|| format!("missing hook input field `{}`", &c[1]))?;
                let placeholder = c.get(0).unwrap();
                if placeholder.len() == text.len() {
                    *template = field.clone();
                    return Ok(());
                }
                result.push_str(&text[offset..placeholder.start()]);
                result.push_str(
                    &field
                        .as_str()
                        .map_or_else(|| field.to_string(), String::from),
                );
                offset = placeholder.end();
            }
            result.push_str(&text[offset..]);
            *text = result;
        }
        Value::Array(items) => {
            for item in items {
                bind(item, event)?;
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                bind(item, event)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Hooks {
    async fn checked_call(&self, name: &str, mut input: Value) -> Result<ToolOutput, String> {
        let tool = self
            .mcp
            .get(name)
            .ok_or_else(|| format!("tool `{name}` is not available to this hook"))?;
        self.mcp.normalize_input(name, &mut input);
        if let Some(permissions) = &self.permissions {
            match permissions.decide(name, Some(tool.as_ref()), &input, None) {
                Decision::Allow => {}
                Decision::Deny(reason) => return Err(reason),
                Decision::Ask(reason) => {
                    permissions
                        .ask(Request {
                            tool: name.into(),
                            input: input.clone(),
                            reason,
                            suggestions: Vec::new(),
                            agent: self.subagent_label(),
                        })
                        .await?;
                }
            }
        }
        Ok(self.mcp.run(name, input).await)
    }

    pub(super) async fn mcp_action(
        &self,
        server: &str,
        tool: &str,
        mut input: Value,
        event: &str,
    ) -> Result<Reply, String> {
        let name = crate::extensions::mcp::exposed_name(server, tool);
        bind(
            &mut input,
            &serde_json::from_str(event).map_err(|_| "invalid hook event")?,
        )?;
        let output = self.checked_call(&name, input).await?;
        if output.is_error {
            return Err(crate::util::ellipsize(&output.content, 512));
        }
        Ok(Reply {
            code: Some(0),
            stdout: output.content,
            stderr: String::new(),
        })
    }

    pub(super) async fn review(
        &self,
        client: &Client,
        text: String,
        agent: bool,
    ) -> Result<String, String> {
        let mut messages = vec![Message::user(vec![json!({"type": "text", "text": text})])];
        let mut tools = Vec::new();
        if agent {
            tools = self
                .mcp
                .definitions()
                .into_iter()
                .filter(|d| is_reader(&d.name))
                .collect();
        }
        let client = client.for_conversation(&self.session_id());
        for _ in 0..if agent { 50 } else { 1 } {
            let response = client
                .create(PROMPT_SYSTEM, &tools, &messages, &mut |_| {})
                .await
                .map_err(|e| format!("{e:#}"))?;
            let mut results = Vec::new();
            for call in response.content.iter().filter(|b| b["type"] == "tool_use") {
                let name = call["name"].as_str().unwrap_or("");
                if !agent
                    || !is_reader(name)
                    || response
                        .invalid_tool_inputs
                        .contains_key(call["id"].as_str().unwrap_or(""))
                {
                    return Err(
                        "hook reviewer requested an unavailable or invalid tool call".into(),
                    );
                }
                let out = self
                    .checked_call(name, call["input"].clone())
                    .await
                    .unwrap_or_else(ToolOutput::error);
                results.push(json!({"type": "tool_result", "tool_use_id": call["id"], "is_error": out.is_error,
                    "content": crate::tools::truncate(&out.content, MAX_CONTEXT_BYTES)}));
            }
            if results.is_empty() {
                return Ok(response
                    .content
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect());
            }
            messages.push(Message {
                role: "assistant",
                content: response.content,
                source: Some(client.spec().into()),
                at: Some(crate::session::now()),
            });
            messages.push(Message::user(results));
        }
        Err("hook reviewer reached its 50-turn limit".into())
    }
}

pub(super) fn is_reader(name: &str) -> bool {
    matches!(name, "read" | "grep" | "glob")
}

/// Evaluate no shell code here. Environment files accept literal assignments
/// and a single pair of quotes. Importing arbitrary shell syntax would run
/// it again each time a tool starts.
pub(super) fn exports(file: &mut std::fs::File) -> Result<BTreeMap<String, String>, String> {
    use std::io::{Read, Seek};
    file.rewind().map_err(|e| e.to_string())?;
    let mut content = String::new();
    file.take(MAX_REPLY as u64 + 1)
        .read_to_string(&mut content)
        .map_err(|e| e.to_string())?;
    if content.len() > MAX_REPLY {
        return Err("CLAUDE_ENV_FILE exceeds 1 MiB".into());
    }
    let mut env = BTreeMap::new();
    for line in content
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let (key, raw) = line
            .split_once('=')
            .ok_or("CLAUDE_ENV_FILE expects literal assignments")?;
        if key.is_empty()
            || key.starts_with(|c: char| c.is_ascii_digit())
            || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || raw.contains('\0')
        {
            return Err("invalid CLAUDE_ENV_FILE assignment".into());
        }
        let value = ['\'', '"']
            .into_iter()
            .find_map(|q| raw.strip_prefix(q)?.strip_suffix(q))
            .unwrap_or(raw);
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}
