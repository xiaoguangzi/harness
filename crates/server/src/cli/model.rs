//! `/model`: preview main/subagent models and reasoning effort together.

use std::cell::Cell;

use super::Output;
use super::dialog::{self, LIST_ROWS};
use super::input::Draft;
use super::keys::Key;
use super::style::{ACCENT, DIM, GREEN, PLAIN, RED};
use super::text;
use crate::llm::{Client, Effort};

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Main,
    Subagents,
}

pub(super) struct Picker {
    original: Client,
    pending: Client,
    models: Vec<String>,
    target: Target,
    query: Draft,
    selected: usize,
    /// The first model shown.
    top: Cell<usize>,
    error: Option<String>,
}

pub async fn pick(out: &Output, client: &Client) -> Option<Client> {
    dialog::run(out, Picker::new(client), Picker::handle_key).await
}

impl Picker {
    fn new(client: &Client) -> Self {
        let mut models = client.providers().listed_models();
        for spec in [Some(client.spec()), client.subagent_model()]
            .into_iter()
            .flatten()
        {
            if !models.iter().any(|m| m == spec) {
                models.push(spec.into());
            }
        }
        let mut picker = Self {
            original: client.clone(),
            pending: client.clone(),
            models,
            target: Target::Main,
            query: Draft::default(),
            selected: 0,
            top: Cell::new(0),
            error: None,
        };
        picker.focus_current();
        picker
    }

    fn choices(&self) -> Vec<Option<String>> {
        let query = self.query.text().trim().to_lowercase();
        let mut choices = Vec::new();
        if self.target == Target::Subagents && "follow the main model inherit".contains(&query) {
            choices.push(None);
        }
        choices.extend(
            self.models
                .iter()
                .filter(|m| m.to_lowercase().contains(&query))
                .cloned()
                .map(Some),
        );
        choices
    }

    fn focus_current(&mut self) {
        let current = match self.target {
            Target::Main => Some(self.pending.spec()),
            Target::Subagents => self.pending.subagent_model(),
        };
        self.selected = self
            .choices()
            .iter()
            .position(|m| m.as_deref() == current)
            .unwrap_or(0);
    }

    fn preview_choice(&mut self) -> bool {
        let choices = self.choices();
        let Some(choice) = choices.get(self.selected) else {
            return false;
        };
        let result = match self.target {
            Target::Main => self
                .pending
                .switch(choice.as_deref().unwrap())
                .map(|client| self.pending = client),
            Target::Subagents => self.pending.set_subagent_model(choice.as_deref()),
        };
        self.error = result.err().map(|e| format!("{e:#}"));
        self.error.is_none()
    }

    fn effort_index(&self) -> usize {
        self.pending
            .effort_override()
            .and_then(|effort| Effort::ALL.iter().position(|e| *e == effort))
            .map_or(0, |i| i + 1)
    }

    /// Changes are staged until Enter; cancellation never touches the live
    /// client. Only ↑/↓ and Enter take the highlighted model: typing to
    /// filter or changing the effort leaves the staged models alone.
    fn handle_key(&mut self, key: Key) -> Option<Option<Client>> {
        match key {
            Key::Esc | Key::Eof => return Some(None),
            Key::Enter => {
                if self.preview_choice() {
                    return Some(Some(self.pending.clone()));
                }
            }
            Key::Tab => {
                self.target = if self.target == Target::Main {
                    Target::Subagents
                } else {
                    Target::Main
                };
                self.query = Draft::default();
                self.error = None;
                self.focus_current();
            }
            Key::Up | Key::Down => {
                let count = self.choices().len();
                if count > 0 {
                    let step = if key == Key::Up { -1 } else { 1 };
                    self.selected =
                        (self.selected as isize + step).rem_euclid(count as isize) as usize;
                    self.preview_choice();
                }
            }
            Key::Left | Key::Right => {
                let index = self.effort_index();
                let next = if key == Key::Left {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(Effort::ALL.len())
                };
                self.pending
                    .set_effort(next.checked_sub(1).map(|i| Effort::ALL[i]));
            }
            Key::Newline | Key::PasteImage | Key::Position(_) => {}
            key if self.filterable() => {
                self.query.edit(key);
                self.focus_current();
            }
            _ => {}
        }
        None
    }

    /// Whether typing filters the models: when there are too many to show
    /// whole.
    fn filterable(&self) -> bool {
        self.models.len() + 1 > LIST_ROWS
    }

    pub(super) fn render(
        &self,
        width: usize,
        height: usize,
        paint: dialog::Paint,
    ) -> dialog::Frame {
        let width = dialog::span(width);
        let room = width - 2;
        let row = |content: String| dialog::row(&content, room);
        let choices = self.choices();
        // As many rows as this list has unfiltered, so typing doesn't resize it.
        let all = self.models.len() + usize::from(self.target == Target::Subagents);
        let count = height
            .saturating_sub(12 + usize::from(self.filterable()))
            .clamp(1, LIST_ROWS)
            .min(all);
        let start = dialog::window(&self.top, self.selected, count, choices.len());
        let position = if choices.len() > count {
            format!(
                "{}–{} of {}",
                start + 1,
                (start + count).min(choices.len()),
                choices.len()
            )
        } else {
            String::new()
        };
        let mut rows = vec![dialog::heading("Model", &position, width, paint)];

        // The two models being set, the one the list is for marked.
        let values = [
            self.pending.spec(),
            self.pending
                .subagent_model()
                .unwrap_or("follow the main model"),
        ];
        let names = ["Main model", "Subagents"];
        let value_room =
            room.saturating_sub(names.iter().map(|n| n.len() + 3).sum::<usize>() + 3) / 2;
        let tabs = names
            .iter()
            .zip(values)
            .enumerate()
            .map(|(i, (name, value))| {
                let active = (self.target == Target::Main) == (i == 0);
                let value = text::fit_tail(&text::printable(value), value_room.max(1));
                let name = if active {
                    paint(ACCENT, &format!("● {name}"))
                } else {
                    paint(DIM, &format!("○ {name}"))
                };
                format!("{name} {}", paint(if active { PLAIN } else { DIM }, &value))
            });
        rows.extend([row(tabs.collect::<Vec<_>>().join("   ")), String::new()]);

        let mut cursor = None;
        if self.filterable() {
            let query = if self.query.is_empty() {
                paint(DIM, "type to filter")
            } else {
                text::printable(self.query.text())
            };
            cursor = Some((
                rows.len(),
                (4 + text::width(&self.query.text()[..self.query.position()])).min(room + 1),
            ));
            rows.push(row(format!("{} {query}", paint(DIM, "⌕"))));
        }
        let list_at = rows.len();
        let original = match self.target {
            Target::Main => Some(self.original.spec()),
            Target::Subagents => self.original.subagent_model(),
        };
        for (i, choice) in choices.iter().enumerate().skip(start).take(count) {
            let chosen = i == self.selected;
            let mark = if choice.as_deref() == original {
                paint(GREEN, "✓")
            } else {
                " ".to_string()
            };
            let name = text::fit_tail(
                &text::printable(choice.as_deref().unwrap_or("Follow the main model")),
                room.saturating_sub(4),
            );
            let lead = if chosen {
                paint(ACCENT, "❯")
            } else {
                " ".to_string()
            };
            rows.push(row(format!(
                "{lead} {mark} {}",
                paint(if chosen { ACCENT } else { PLAIN }, &name)
            )));
        }
        if choices.is_empty() {
            rows.push(row(paint(DIM, "No matching models")));
        }
        while rows.len() < list_at + count {
            rows.push(String::new());
        }
        rows.push(String::new());

        let preview = match self.target {
            Target::Subagents => self
                .pending
                .subagent_model()
                .and_then(|spec| self.pending.switch(spec).ok())
                .unwrap_or_else(|| self.pending.clone()),
            Target::Main => self.pending.clone(),
        };
        let levels: Vec<&str> = std::iter::once("auto")
            .chain(Effort::ALL.iter().map(|e| e.as_str()))
            .collect();
        let mut effort = dialog::radio(&levels, self.effort_index(), paint);
        if text::width(&effort) + 8 > room {
            effort = format!(
                "← {} →",
                paint(ACCENT, &format!("● {}", levels[self.effort_index()]))
            );
        }
        rows.push(row(format!("{}  {effort}", paint(DIM, "Effort"))));
        let help = match self.pending.effort_override() {
            Some(effort) => super::parse::effort_help(effort).to_string(),
            None => format!("{}, as configured for the model", preview.effort().as_str()),
        };
        rows.push(row(format!("        {}", paint(DIM, &help))));

        let protocol = preview
            .spec()
            .split_once('/')
            .and_then(|(p, _)| preview.providers().protocol_of(p))
            .map_or("?", |p| p.as_str());
        let limits = format!(
            "{protocol} · {} context · {} output",
            amount(preview.context_window()),
            amount(preview.max_tokens())
        );
        rows.push(row(match &self.error {
            Some(error) => paint(RED, &text::printable(error)),
            None if self.target == Target::Subagents => paint(
                DIM,
                &format!("{limits} · for new agents without a model of their own"),
            ),
            None => paint(DIM, &limits),
        }));
        rows.push(dialog::rule(width, paint));
        let other = if self.target == Target::Main {
            "subagents"
        } else {
            "main model"
        };
        let moves = if choices.len() > 1 { "↑↓" } else { "" };
        rows.push(dialog::hints(
            &[
                (moves, "model"),
                ("←→", "effort"),
                ("tab", other),
                ("enter", "apply"),
                ("esc", "cancel"),
            ],
            room,
            paint,
        ));
        (rows, cursor)
    }
}

impl dialog::Panel for Picker {
    fn render(&self, width: usize, height: usize, paint: dialog::Paint) -> dialog::Frame {
        Picker::render(self, width, height, paint)
    }
}

/// `200000` -> `200k`, `1000000` -> `1M`.
fn amount(n: u64) -> String {
    if n > 0 && n.is_multiple_of(1_000_000) {
        format!("{}M", n / 1_000_000)
    } else if n.is_multiple_of(1000) {
        format!("{}k", n / 1000)
    } else {
        n.to_string()
    }
}
