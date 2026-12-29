//! Conversation defaults. Permissions still govern every call.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserMode {
    #[default]
    Auto,
    Builtin,
    Chrome,
}

impl BrowserMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Builtin => "builtin",
            Self::Chrome => "chrome",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "auto" => Ok(Self::Auto),
            "builtin" | "browser" => Ok(Self::Builtin),
            "chrome" => Ok(Self::Chrome),
            _ => bail!("unknown browser mode `{text}`"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    Minimal,
    #[default]
    Standard,
    Full,
}

impl ToolMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Full => "full",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "minimal" => Ok(Self::Minimal),
            "standard" => Ok(Self::Standard),
            "full" => Ok(Self::Full),
            _ => bail!("unknown tool mode `{text}`"),
        }
    }

    pub fn allows(self, name: &str) -> bool {
        if matches!(self, Self::Standard) && name.starts_with("chrome_") {
            return true;
        }
        match self {
            Self::Full => true,
            Self::Minimal => matches!(name, "bash" | "bash_output" | "kill_shell" | "wait_tasks"),
            Self::Standard => matches!(
                name,
                "bash"
                    | "bash_output"
                    | "kill_shell"
                    | "wait_tasks"
                    | "read"
                    | "write"
                    | "edit"
                    | "grep"
                    | "glob"
                    | "web_fetch"
                    | "deepseek_search"
                    | "deepseek_fetch"
                    | "ask_user_question"
                    | "skill"
                    | "code"
                    | "browser"
                    | "artifact_publish"
                    | "office"
                    | "memory_read"
                    | "memory_recall"
                    | "memory_forget"
                    | "memory_save"
                    | "memory_delete"
                    | "session_search"
                    | "history_read"
            ),
        }
    }
}
