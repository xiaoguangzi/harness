//! The tools as TypeScript signatures: what a script passes and gets back,
//! in the notation models write calls in, at a fraction of the size of a
//! JSON schema.

use serde_json::Value;

/// A type longer than this is left to `ALL_TOOLS`.
const MAX_TYPE_BYTES: usize = 700;
/// How much of a tool's description goes beside its signature.
const MAX_SUMMARY_CHARS: usize = 140;

/// `name(input: {...}): Promise<returns>`.
pub(super) fn signature(name: &str, schema: &Value, returns: &str) -> String {
    let mut input = render(schema, 0);
    if input.len() > MAX_TYPE_BYTES {
        input = "object /* see its ALL_TOOLS entry */".into();
    }
    // Without required parameters the input can be left out.
    let optional = match schema["required"].as_array() {
        Some(required) if !required.is_empty() => "",
        _ => "?",
    };
    format!(
        "{}(input{optional}: {input}): Promise<{returns}>",
        identifier(name)
    )
}

/// The first sentence of a description, on one line.
pub(super) fn summary(description: &str) -> String {
    let text = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = text.find(". ").unwrap_or(text.len());
    let sentence = text[..end].trim_end_matches('.');
    if sentence.chars().count() <= MAX_SUMMARY_CHARS {
        return sentence.into();
    }
    let cut: String = sentence.chars().take(MAX_SUMMARY_CHARS).collect();
    format!("{}…", cut.trim_end())
}

/// `name` as a script can write it after `tools.`; the prelude accepts both.
pub(super) fn identifier(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '_' | '$' => c,
            c if c.is_ascii_alphanumeric() => c,
            _ => '_',
        })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// The TypeScript type of what `schema` describes.
pub(crate) fn type_of(schema: &Value) -> String {
    let text = render(schema, 0);
    match text.len() > MAX_TYPE_BYTES {
        true => "object".into(),
        false => text,
    }
}

fn render(schema: &Value, depth: usize) -> String {
    if let Some(values) = schema["enum"].as_array() {
        return union(values.iter().map(Value::to_string));
    }
    if let Some(value) = schema.get("const") {
        return value.to_string();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(options) = schema[key].as_array() {
            return union(options.iter().map(|o| render(o, depth)));
        }
    }
    match &schema["type"] {
        Value::String(kind) => one(kind, schema, depth),
        Value::Array(kinds) => union(
            kinds
                .iter()
                .filter_map(Value::as_str)
                .map(|kind| one(kind, schema, depth)),
        ),
        _ if schema["properties"].is_object() => one("object", schema, depth),
        _ => "unknown".into(),
    }
}

fn one(kind: &str, schema: &Value, depth: usize) -> String {
    match kind {
        "integer" | "number" => "number".into(),
        "string" | "boolean" | "null" => kind.into(),
        "array" => {
            let item = match schema.get("items") {
                Some(items) => render(items, depth + 1),
                None => "unknown".into(),
            };
            match item.contains(" | ") {
                true => format!("({item})[]"),
                false => format!("{item}[]"),
            }
        }
        "object" => match schema["properties"].as_object() {
            Some(properties) if !properties.is_empty() && depth < 3 => {
                let required = |name: &str| {
                    schema["required"]
                        .as_array()
                        .is_some_and(|r| r.iter().any(|v| v == name))
                };
                // What must be given first; schemas list them in any order.
                let (first, rest): (Vec<_>, Vec<_>) =
                    properties.iter().partition(|(name, _)| required(name));
                let fields = first.into_iter().chain(rest).map(|(name, of)| {
                    let key = match identifier(name) == *name {
                        true => name.clone(),
                        false => Value::from(name.as_str()).to_string(),
                    };
                    let optional = if required(name) { "" } else { "?" };
                    format!("{key}{optional}: {}", render(of, depth + 1))
                });
                format!("{{{}}}", fields.collect::<Vec<_>>().join(", "))
            }
            _ => "object".into(),
        },
        _ => "unknown".into(),
    }
}

fn union(parts: impl Iterator<Item = String>) -> String {
    let mut seen: Vec<String> = Vec::new();
    for part in parts {
        if !seen.contains(&part) {
            seen.push(part);
        }
    }
    match seen.is_empty() {
        true => "unknown".into(),
        false => seen.join(" | "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schemas_become_signatures() {
        let schema = json!({"type": "object", "required": ["pattern"], "properties": {
            "mode": {"type": "string", "enum": ["a", "b"]},
            "pattern": {"type": "string"},
            "tags": {"type": "array", "items": {"type": ["string", "null"]}},
            "x-y": {"anyOf": [{"type": "integer"}, {"type": "number"}]},
        }});
        assert_eq!(
            signature("mcp__a-b__find", &schema, "string"),
            r#"mcp__a_b__find(input: {pattern: string, mode?: "a" | "b", tags?: (string | null)[], "x-y"?: number}): Promise<string>"#
        );
        assert_eq!(
            signature("now", &json!({"type": "object"}), "string"),
            "now(input?: object): Promise<string>"
        );
    }

    #[test]
    fn a_summary_is_the_first_sentence() {
        assert_eq!(
            summary("Find  files\nby name. Then more."),
            "Find files by name"
        );
        assert!(summary(&"字".repeat(500)).chars().count() <= MAX_SUMMARY_CHARS + 1);
    }
}
