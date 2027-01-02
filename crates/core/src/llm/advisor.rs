//! Advisor configuration: any model, on any provider, consulted through the
//! ordinary `advisor` tool.

pub const TOOL_NAME: &str = "advisor";

/// Words that turn the advisor off.
const OFF: [&str; 4] = ["off", "none", "no", "false"];

/// Preserve model IDs verbatim, including any provider prefix.
pub fn parse(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && !OFF.contains(&name.to_ascii_lowercase().as_str()))
        .then(|| name.to_owned())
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

/// What the advisor answered, or why it could not.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Advice in plain text.
    Advice(String),
    /// The consultation failed; the model goes on without advice.
    Unavailable(String),
}

impl Outcome {
    /// One line on it, for the transcript.
    pub fn summary(&self) -> String {
        match self {
            Outcome::Advice(_) => "Advisor returned advice".into(),
            Outcome::Unavailable(code) => format!("Advisor unavailable ({code})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::llm::{Client, Providers};
    use serde_json::json;

    #[test]
    fn arbitrary_models_and_disabled_providers() {
        let settings = serde_json::from_value(json!({
            "model": "a/custom",
            "advisor_model": "b/org/critic",
            "providers": {
                "a": {"protocol": "openai-responses", "base_url": "https://a.example"},
                "b": {"protocol": "anthropic", "base_url": "https://b.example"},
                "disabled": {"protocol": "openai-chat", "base_url": "https://c.example", "enabled": false}
            }
        })).unwrap();
        let mut client = Client::new(Providers::from_parts(&settings, &|_| None).unwrap()).unwrap();
        let advisor = client.advisor_client().unwrap();
        assert_eq!(advisor.spec(), "b/org/critic");
        assert!(advisor.advisor_client().is_err());
        for invalid in ["disabled/critic", "missing/critic"] {
            client.set_advisor(Some(invalid));
            assert!(client.advisor_client().is_err());
        }
        client.set_advisor(Some("a/custom"));
        assert_eq!(client.advisor_client().unwrap().spec(), client.spec());
        client.set_advisor(Some("opus"));
        assert_eq!(client.advisor_client().unwrap().spec(), "a/opus");
        client.set_advisor(Some("off"));
        assert!(client.advisor_model().is_none());
    }
}
