//! How tool calls and their results show in the conversation: one line
//! per call, the start of its result under it.

use serde_json::Value;

use super::style::{BOLD, DIM, GREEN, RED};
use super::{Output, text};

/// Lines of a tool result shown under its call.
const RESULT_LINES: usize = 3;

/// A `todo_write` call as a checklist.
fn todo_lines(out: &Output, input: &Value) -> Vec<String> {
    let items = crate::tools::todo::items(input);
    let done = items
        .iter()
        .filter(|(status, _)| *status == "completed")
        .count();
    let mut lines = vec![format!(
        "{} {}",
        out.paint(GREEN, "●"),
        out.paint(BOLD, &format!("Todos ({done}/{})", items.len()))
    )];
    let width = text::terminal_width().saturating_sub(8);
    for (i, (status, content)) in items.iter().enumerate() {
        let lead = out.paint(DIM, if i == 0 { "  ⎿ " } else { "    " });
        let content = text::fit(&text::printable(content), width);
        let item = match *status {
            "completed" => out.paint(DIM, &format!("✔ {content}")),
            "in_progress" => out.paint(BOLD, &format!("◼ {content}")),
            _ => format!("☐ {content}"),
        };
        lines.push(format!("{lead}{item}"));
    }
    lines
}

/// A one-line view of a tool call: `bash(cargo test)`, `grep(foo · src)`.
pub(super) fn call_label(name: &str, input: &Value, max: usize) -> String {
    // The fields that say the most about a call, most telling first.
    const KEYS: [&str; 14] = [
        "question",
        "agent_type",
        "description",
        "agent_id",
        "message",
        "command",
        "pattern",
        "path",
        "file_path",
        "glob",
        "url",
        "query",
        "name",
        "code",
    ];
    let obj = input.as_object();
    let mut parts: Vec<String> = KEYS
        .iter()
        .filter_map(|k| obj?.get(*k)?.as_str())
        .filter(|v| !v.is_empty())
        .take(2)
        .map(|v| v.trim_start().lines().next().unwrap_or("").to_string())
        .collect();
    if parts.is_empty() && obj.is_some_and(|o| !o.is_empty()) {
        parts.push(input.to_string());
    }
    let label = if parts.is_empty() {
        name.to_string()
    } else {
        format!("{name}({})", parts.join(" · "))
    };
    let fitted = text::fit(&label, max);
    if fitted != label && label.ends_with(')') {
        // Keep the call visibly closed.
        format!(
            "{})",
            text::fit(&label, max.saturating_sub(1)).trim_end_matches(')')
        )
    } else {
        fitted
    }
}

/// How a tool call is shown: `● label`, or the todo list itself.
pub(super) fn call_lines(out: &Output, name: &str, input: &Value, width: usize) -> Vec<String> {
    if name == "todo_write" {
        return todo_lines(out, input);
    }
    vec![format!(
        "{} {}",
        out.paint(GREEN, "●"),
        call_label(name, input, width.saturating_sub(4))
    )]
}

/// A tool result under its call, `⎿ ` then indented, red when it failed.
/// A todo list was already shown with its call, so its result is not.
pub(super) fn result_block(
    out: &Output,
    name: &str,
    content: &str,
    is_error: bool,
    width: usize,
) -> Vec<String> {
    if name == "todo_write" && !is_error {
        return Vec::new();
    }
    let color = if is_error { RED } else { DIM };
    result_lines(name, content, is_error, width.saturating_sub(6))
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { "  ⎿ " } else { "    " };
            out.paint(
                color,
                &text::fit(&format!("{lead}{line}"), width.saturating_sub(2)),
            )
        })
        .collect()
}

/// The first few lines of a tool result, or a summary of it.
fn result_lines(name: &str, content: &str, is_error: bool, width: usize) -> Vec<String> {
    let clean: Vec<String> = content.lines().map(text::printable).collect();
    let lines: Vec<&str> = clean
        .iter()
        .map(|l| l.trim_end())
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return vec!["(no output)".to_string()];
    }
    // Numbered lines; an image or PDF read shows its label instead.
    if name == "read"
        && !is_error
        && lines[0]
            .split_whitespace()
            .next()
            .is_some_and(|n| n.parse::<u64>().is_ok())
    {
        return vec![format!("Read {} lines", lines.len())];
    }
    if name == "ask_user_question"
        && !is_error
        && let Some(answer) = answer_lines(content, width)
    {
        return answer;
    }
    first_lines(&lines, width)
}

fn first_lines(lines: &[&str], width: usize) -> Vec<String> {
    let mut shown: Vec<String> = lines
        .iter()
        .take(RESULT_LINES)
        .map(|l| text::fit(l, width))
        .collect();
    if lines.len() > RESULT_LINES {
        shown.push(format!("… +{} lines", lines.len() - RESULT_LINES));
    }
    shown
}

/// What the user said to a model's question, rather than the JSON the
/// model gets.
fn answer_lines(content: &str, width: usize) -> Option<Vec<String>> {
    let result: Value = serde_json::from_str(content).ok()?;
    Some(match result["status"].as_str()? {
        "answered" => {
            let answer = format!("Answered: {}", result["answer"].as_str()?);
            let clean: Vec<String> = answer.lines().map(text::printable).collect();
            first_lines(
                &clean
                    .iter()
                    .map(|l| l.trim_end())
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>(),
                width,
            )
        }
        "cancelled" => vec!["Dismissed without an answer".to_string()],
        "unavailable" => vec!["Not asked: no interactive input here".to_string()],
        _ => return None,
    })
}
