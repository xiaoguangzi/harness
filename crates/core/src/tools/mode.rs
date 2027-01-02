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
