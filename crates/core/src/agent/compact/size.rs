//! Rough token counts, for what no response has measured yet.

use serde_json::Value;

use crate::llm::Message;

/// Twelfths of a token a byte takes: four bytes of ASCII a token, three of
/// anything else, which makes a Chinese character about one token.
fn weight(byte: u8) -> usize {
    if byte.is_ascii() { 3 } else { 4 }
}

pub(super) fn text(text: &str) -> u64 {
    text.bytes().map(weight).sum::<usize>().div_ceil(12) as u64
}

/// Images and documents count a flat amount each.
pub(super) fn value(value: &Value) -> u64 {
    match value {
        Value::String(s) => text(s),
        Value::Array(items) => items.iter().map(self::value).sum(),
        Value::Object(o) if o.get("type").is_some_and(|t| t == "image") => 1_600,
        Value::Object(o) if o.get("type").is_some_and(|t| t == "document") => 10_000,
        Value::Object(o) => o.iter().map(|(k, v)| text(k) + self::value(v)).sum(),
        _ => 1,
    }
}

pub(super) fn messages(messages: &[Message]) -> u64 {
    messages.iter().flat_map(|m| &m.content).map(value).sum()
}

/// `text` with its middle left out so that it takes at most about `tokens`.
/// A prompt states its request at the start or the end, rarely between.
pub(super) fn shorten(text: &str, tokens: u64) -> String {
    if self::text(text) <= tokens {
        return text.to_string();
    }
    let half = tokens as usize * 12 / 2;
    let fits = |chars: &mut dyn Iterator<Item = char>| {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += if c.is_ascii() { 3 } else { 4 * c.len_utf8() };
                used <= half
            })
            .map(char::len_utf8)
            .sum::<usize>()
    };
    let head = fits(&mut text.chars());
    let tail = text.len() - fits(&mut text.chars().rev());
    format!("{}\n... [middle cut] ...\n{}", &text[..head], &text[tail..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_text_is_not_undercounted() {
        assert_eq!(text(&"a".repeat(400)), 100);
        assert_eq!(text(&"压".repeat(100)), 100);
    }

    #[test]
    fn shortening_keeps_both_ends_on_character_boundaries() {
        let long = format!("开始{}结束", "压缩x".repeat(5000));
        let short = shorten(&long, 200);
        assert!(short.starts_with("开始") && short.ends_with("结束"));
        assert!(text(&short) < 220, "{}", text(&short));
        assert_eq!(shorten("short", 200), "short");
    }
}
