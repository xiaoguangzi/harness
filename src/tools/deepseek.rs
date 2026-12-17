//! Native DeepSeek web search and page fetch tools.
//!
//! Their key is not part of the model's providers: it comes from the
//! settings file's own `deepseek` section —
//! `"deepseek": { "api_key": "${DEEPSEEK_API_KEY}" }`, edited in the
//! desktop app under 设置 → DeepSeek — or from `DEEPSEEK_API_KEY` in the
//! environment, the settings winning. Neither reaches the model's commands.

use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, parse_input, scheduling, spill};

const MAX_OUTPUT_BYTES: usize = 40_000;

const SEARCH: &str = "deepseek_search";
const FETCH: &str = "deepseek_fetch";
const TIMEOUT: Duration = Duration::from_secs(45);

/// The settings file's `deepseek` section, kept apart from `providers`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The API key, in plaintext or as a `${VAR}` reference.
    pub api_key: Option<String>,
}

static CONFIGURED: RwLock<Option<String>> = RwLock::new(None);

/// Takes the key out of the settings, resolving its `${VAR}` references;
/// call it once at startup, and again whenever the settings change.
pub fn configure(config: Option<&Config>) {
    let key = config
        .and_then(|c| c.api_key.as_deref())
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(crate::util::expand_env)
        .filter(|key| !key.trim().is_empty());
    *CONFIGURED.write().unwrap() = key;
}

/// The key in use, and where it came from: the settings file, or the
/// environment.
pub fn active() -> Option<(&'static str, String)> {
    if let Some(key) = CONFIGURED.read().unwrap().clone() {
        return Some(("settings", key));
    }
    std::env::var("DEEPSEEK_API_KEY").ok().filter(|key| !key.trim().is_empty()).map(|key| ("environment", key))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| format!("Could not set up the DeepSeek HTTP client: {e}"))
}

fn api_key() -> Result<String, ToolOutput> {
    active().map(|(_, key)| key).ok_or_else(|| {
        ToolOutput::error("DeepSeek web tools need an API key: put it in the settings file as `deepseek.api_key` (~/.harness/settings.json, or 设置 → DeepSeek in the desktop app), or set DEEPSEEK_API_KEY in the environment before starting harness. The key is never passed in a shell command.")
    })
}

async fn post_to(
    endpoint: &str,
    path: &str,
    body: Value,
    key: Result<String, ToolOutput>,
) -> ToolOutput {
    if crate::security::sandbox::active().is_some_and(|s| !s.allows_network()) {
        return ToolOutput::error(
            "The sandbox allows no network access, so DeepSeek web tools cannot make requests.",
        );
    }
    let key = match key {
        Ok(key) => key,
        Err(error) => return error,
    };
    let client = match client() {
        Ok(client) => client,
        Err(error) => return ToolOutput::error(error),
    };
    let response = match client
        .post(endpoint)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return ToolOutput::error(format!("DeepSeek {path} request failed: {error}")),
    };
    let status = response.status();
    let text = match response.text().await {
        Ok(text) => text,
        Err(error) => {
            return ToolOutput::error(format!("Could not read DeepSeek {path} response: {error}"));
        }
    };
    if !status.is_success() {
        return ToolOutput::error(format!(
            "DeepSeek {path} returned {status}: {}",
            text.chars().take(1000).collect::<String>()
        ));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => ToolOutput::ok(spill::shorten(&value.to_string(), MAX_OUTPUT_BYTES, path)),
        Err(error) => ToolOutput::error(format!("DeepSeek {path} returned invalid JSON: {error}")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchInput {
    query: String,
    #[serde(default)]
    count: Option<u8>,
    #[serde(default)]
    ori_question: Option<String>,
    #[serde(default)]
    localization: Option<String>,
    #[serde(default)]
    need_content: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchInput {
    url: String,
}

pub struct DeepSeekSearch;
#[async_trait]
impl Tool for DeepSeekSearch {
    fn name(&self) -> &str {
        SEARCH
    }
    fn description(&self) -> &str {
        "Search the web using DeepSeek's search API when you need current information or do not know the URL. Returns results with titles, URLs, snippets, summaries and, when requested, page content. Use it instead of searching through `bash`. Needs a DeepSeek API key (`deepseek.api_key` in the settings or `DEEPSEEK_API_KEY`)."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{
            "query":{"type":"string","description":"Search query."},
            "count":{"type":"integer","minimum":1,"maximum":50,"description":"Number of results (1–50)."},
            "ori_question":{"type":"string","description":"The original user question for context."},
            "localization":{"type":"string","description":"Optional IP address to localize search results."},
            "need_content":{"type":"boolean","description":"Whether to include page content in results."}
        },"required":["query"],"additionalProperties":false})
    }
    fn read_only(&self) -> bool {
        true
    }
    fn access(&self, _input: &Value) -> scheduling::Access {
        scheduling::Access::Concurrent
    }
    async fn run(&self, input: Value) -> ToolOutput {
        let input: SearchInput = match parse_input(input) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if input.query.trim().is_empty() {
            return ToolOutput::error("query must not be empty.");
        }
        if input.query.chars().count() > 128 {
            return ToolOutput::error("query must be at most 128 characters.");
        }
        if input
            .ori_question
            .as_ref()
            .is_some_and(|q| q.is_empty() || q.chars().count() > 128)
        {
            return ToolOutput::error("ori_question must be between 1 and 128 characters.");
        }
        if input.count.is_some_and(|n| !(1..=50).contains(&n)) {
            return ToolOutput::error("count must be between 1 and 50.");
        }
        let mut body = serde_json::Map::new();
        body.insert("query".into(), json!(input.query));
        if let Some(v) = input.count {
            body.insert("count".into(), json!(v));
        }
        if let Some(v) = input.ori_question {
            body.insert("ori_question".into(), json!(v));
        }
        if let Some(v) = input.localization {
            body.insert("localization".into(), json!(v));
        }
        if let Some(v) = input.need_content {
            body.insert("need_content".into(), json!(v));
        }
        post_to(
            "https://api.deepseek.com/v1/tools/search",
            "search",
            Value::Object(body),
            api_key(),
        )
        .await
    }
}

pub struct DeepSeekFetch;
#[async_trait]
impl Tool for DeepSeekFetch {
    fn name(&self) -> &str {
        FETCH
    }
    fn description(&self) -> &str {
        "Fetch a page through DeepSeek's web fetch API and return its extracted content. Use it for a known URL when `web_fetch` fails or its extraction is more useful. Needs a DeepSeek API key (`deepseek.api_key` in the settings or `DEEPSEEK_API_KEY`)."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{"url":{"type":"string","description":"The page's full public URL."}},"required":["url"],"additionalProperties":false})
    }
    fn read_only(&self) -> bool {
        true
    }
    fn access(&self, _input: &Value) -> scheduling::Access {
        scheduling::Access::Concurrent
    }
    async fn run(&self, input: Value) -> ToolOutput {
        let input: FetchInput = match parse_input(input) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let url = match reqwest::Url::parse(input.url.trim()) {
            Ok(url)
                if input.url.len() <= 8192
                    && matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none() =>
            {
                url
            }
            Ok(_) => {
                return ToolOutput::error(
                    "url must be an HTTP or HTTPS URL under 8192 characters, without user info.",
                );
            }
            Err(error) => return ToolOutput::error(format!("Not a URL: {error}")),
        };
        post_to(
            "https://api.deepseek.com/v1/tools/fetch",
            "fetch",
            json!({"url":url.as_str()}),
            api_key(),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sends_authenticated_json_and_reports_response() {
        let app = axum::Router::new().route("/search", axum::routing::post(|headers: axum::http::HeaderMap, body: axum::Json<Value>| async move {
            assert_eq!(headers.get(axum::http::header::AUTHORIZATION).unwrap(), "Bearer test-secret");
            assert_eq!(body.0["query"], "rust search");
            axum::Json(json!({"results":[{"title":"Rust","url":"https://rust-lang.org","snippet":"language"}]}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/search", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = post_to(
            &endpoint,
            "search",
            json!({"query":"rust search"}),
            Ok("test-secret".into()),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("rust-lang.org"));
    }

    #[test]
    fn the_key_comes_from_the_settings_or_the_environment() {
        let env = std::env::var("DEEPSEEK_API_KEY").ok();
        unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };
        configure(None);
        assert_eq!(active(), None, "no key configured");
        unsafe { std::env::set_var("DEEPSEEK_API_KEY", "from-env") };
        assert_eq!(active(), Some(("environment", "from-env".into())));
        // The settings' own key wins, and its ${VAR} is resolved.
        unsafe { std::env::set_var("HARNESS_TEST_DS_KEY", "from-settings") };
        configure(Some(&Config { api_key: Some("${HARNESS_TEST_DS_KEY}".into()) }));
        assert_eq!(active(), Some(("settings", "from-settings".into())));
        // A blank one counts as none, so the environment still applies.
        configure(Some(&Config { api_key: Some("  ".into()) }));
        assert_eq!(active(), Some(("environment", "from-env".into())));
        match env {
            Some(value) => unsafe { std::env::set_var("DEEPSEEK_API_KEY", value) },
            None => unsafe { std::env::remove_var("DEEPSEEK_API_KEY") },
        }
        configure(None);
    }

    #[tokio::test]
    async fn rejects_invalid_inputs_without_network() {
        let search = DeepSeekSearch.run(json!({"query":"  "})).await;
        assert!(search.is_error && search.content.contains("query must not be empty"));
        let count = DeepSeekSearch
            .run(json!({"query":"hello", "count": 51}))
            .await;
        assert!(count.is_error && count.content.contains("count must be between"));
        let url = DeepSeekFetch.run(json!({"url":"file:///etc/passwd"})).await;
        assert!(url.is_error);
        let extra = DeepSeekFetch
            .run(json!({"url":"https://example.com", "extra":true}))
            .await;
        assert!(extra.is_error);
    }
}
