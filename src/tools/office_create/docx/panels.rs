//! Blocks set as layout tables: key figures, cards, terms, steps, callouts,
//! comparisons, quotes and code.

use anyhow::{Result, ensure};

use super::super::ooxml::*;
use super::super::pptx::{Item, Side, Stat};
use super::markup::*;
use super::parts::{BULLET_INDENT, BULLETS};
use super::{Above, BODY, GAP, SMALL, TEXT_W, Tone, Writer};

/// Space inside of a panel.
const PAD: u32 = 220;
/// Text in panels and rows, between that of tables and paragraphs, and the
/// height of its lines.
const SIZE: f64 = 10.0;
const LINE: u32 = 310;

/// A term, step or event with its explanation.
pub(super) type Entry<'a> = (&'a str, &'a str);

pub(super) fn entries(items: &[Item]) -> Vec<Entry<'_>> {
    items
        .iter()
        .map(|item| (item.title.as_str(), item.text.as_str()))
        .collect()
}

/// Which rows, with texts in a column of `width`, stay on the page of the next
/// one: all of a few short ones, and otherwise those which would leave a single
/// line behind.
fn held(entries: &[Entry], width: u32) -> Vec<bool> {
    let lines = |text: &str| natural_width(text) * SIZE * 20.0 / f64::from(width);
    let short: Vec<bool> = entries.iter().map(|(_, text)| lines(text) <= 1.0).collect();
    let last = entries.len() - 1;
    let whole = last < 4 && !short.contains(&false);
    (0..=last)
        .map(|i| i < last && (whole || i == 0 && short[0] || i + 1 == last && short[last]))
        .collect()
}

/// Splits "8 次" or "1M tokens" into the figure and its unit.
fn unit(value: &str) -> (&str, &str) {
    match value.trim().split_once(' ') {
        Some((figure, unit))
            if figure.contains(|c: char| c.is_ascii_digit())
                && unit.chars().all(char::is_alphabetic) =>
        {
            (figure, unit)
        }
        _ => (value.trim(), ""),
    }
}

impl Writer {
    /// Large figures side by side.
    pub(super) fn stats(&mut self, stats: &[Stat]) -> Result<()> {
        ensure!((1..=5).contains(&stats.len()), "stats needs 1–5 entries");
        const GUTTER: u32 = 260;
        /// Size of a unit next to its figure.
        const UNIT: f64 = 0.46;
        let Theme {
            dark,
            muted,
            accent,
            ..
        } = self.theme;
        let count = stats.len() as u32;
        let width = (TEXT_W - GUTTER * (count - 1)) / count;
        let size = stats
            .iter()
            .map(|stat| {
                let (figure, unit) = unit(&stat.value);
                f64::from(width) / 20.0 / (natural_width(figure) + UNIT * natural_width(unit) + 0.6)
            })
            .fold(30.0, f64::min)
            .clamp(13.0, 30.0);
        let mut widths = Vec::new();
        let mut cells = Vec::new();
        for (i, stat) in stats.iter().enumerate() {
            if i > 0 {
                widths.push(GUTTER);
                cells.push(blank());
            }
            let (figure, unit) = unit(&stat.value);
            let mut value = self.runs(figure, run(size).color(accent).display());
            if !unit.is_empty() {
                let look = run((size * UNIT).max(9.5)).color(accent).bold();
                value.push_str(&self.runs(&format!(" {unit}"), look));
            }
            let line = (size * 26.0) as u32;
            let mut content = para("Numeral").space(130, 40).line(line).xml(&value);
            let last = if stat.note.is_some() { 20 } else { 130 };
            content.push_str(&self.text(
                para("TableText").space(0, last),
                run(SMALL).color(dark).bold(),
                &stat.label,
            ));
            if let Some(note) = &stat.note {
                content.push_str(&self.text(
                    para("TableText").space(0, 130),
                    run(8.5).color(muted),
                    note,
                ));
            }
            widths.push(width);
            cells.push(cell(content).top(12, dark));
        }
        self.table(&widths, vec![row(cells)]);
        Ok(())
    }

    /// Cards in a grid; those left over share the whole width.
    pub(super) fn cards(&mut self, entries: &[Entry], columns: usize) {
        let Theme {
            dark, rule, paper, ..
        } = self.theme;
        let fill = if paper == WHITE {
            self.theme.tint
        } else {
            WHITE
        };
        // With a table per row, pages break cleanly between them.
        for line in entries.chunks(columns) {
            let count = line.len() as u32;
            let width = (TEXT_W - GAP * (count - 1)) / count;
            let mut widths = Vec::new();
            let mut cells = Vec::new();
            for (title, text) in line {
                if !cells.is_empty() {
                    widths.push(GAP);
                    cells.push(blank());
                }
                let head = if text.is_empty() { 180 } else { 40 };
                let mut content = self.text(
                    para("TableText")
                        .space(180, head)
                        .indent(PAD, PAD)
                        .keep(true),
                    run(BODY).color(dark).bold(),
                    title,
                );
                if !text.is_empty() {
                    let place = para("TableText").space(0, 180).indent(PAD, PAD);
                    content.push_str(&self.text(place, run(SMALL), text));
                }
                widths.push(width);
                cells.push(cell(content).fill(fill).framed(4, rule));
            }
            self.table(&widths, vec![row(cells)]);
        }
    }

    /// Rows of a short left column and the text beside it, under hairlines.
    fn ruled(&mut self, left: u32, rows: Vec<(String, String)>) {
        let rule = self.theme.rule;
        let place = |content| cell(content).top(4, rule);
        let rows = rows
            .into_iter()
            .map(|(head, text)| row(vec![place(head), place(text)]))
            .collect();
        self.table(&[left, TEXT_W - left], rows);
    }

    /// Terms in bold next to their explanations.
    pub(super) fn terms(&mut self, entries: &[Entry]) {
        let look = run(SIZE).color(self.theme.dark).bold();
        let longest = entries.iter().map(|(term, _)| natural_width(term));
        let need = longest.fold(0.0, f64::max) * SIZE * 20.0;
        let left = (need as u32 + 360).clamp(1500, TEXT_W * 3 / 10);
        let held = held(entries, TEXT_W - left);
        let mut rows = Vec::new();
        for ((term, text), keep) in entries.iter().zip(held) {
            let place = para("TableText").space(100, 100).line(LINE).keep(keep);
            rows.push((
                self.text(place.indent(0, 280), look, term),
                self.text(place, run(SIZE), text),
            ));
        }
        self.ruled(left, rows);
    }

    /// Steps behind large numerals.
    pub(super) fn steps(&mut self, entries: &[Entry]) {
        const LEFT: u32 = 620;
        let Theme { dark, accent, .. } = self.theme;
        let held = held(entries, TEXT_W - LEFT);
        let mut rows = Vec::new();
        for (i, ((title, text), keep)) in entries.iter().zip(held).enumerate() {
            let line = para("TableText").line(LINE);
            let mut content = self.text(
                line.space(120, 30).keep(true),
                run(BODY).color(dark).bold(),
                title,
            );
            content.push_str(&self.text(line.space(0, 120).keep(keep), run(SIZE), text));
            let number = self.text(
                para("Numeral").space(90, 0).keep(keep),
                run(20.0).color(accent).display(),
                &(i + 1).to_string(),
            );
            rows.push((number, content));
        }
        self.ruled(LEFT, rows);
    }

    /// Dates or phases next to what happened in them.
    pub(super) fn timeline(&mut self, entries: &[Entry]) {
        let look = run(12.0).color(self.theme.accent).display();
        let longest = entries.iter().map(|(title, _)| natural_width(title));
        let need = longest.fold(0.0, f64::max) * 12.0 * 20.0;
        let left = (need as u32 + 420).clamp(1500, TEXT_W * 34 / 100);
        let held = held(entries, TEXT_W - left);
        let mut rows = Vec::new();
        for ((title, text), keep) in entries.iter().zip(held) {
            let place = para("TableText").space(110, 110).line(LINE).keep(keep);
            rows.push((
                self.text(place.indent(0, 300), look, title),
                self.text(place, run(SIZE), text),
            ));
        }
        self.ruled(left, rows);
    }

    /// Short items reading down two columns.
    pub(super) fn columns(&mut self, items: &[String]) {
        let half = items.len().div_ceil(2);
        let width = (TEXT_W - GAP) / 2;
        let mut list = |items: &[String]| {
            let lines: String = items
                .iter()
                .map(|item| {
                    let place = para("ListItem").list(0, BULLETS);
                    self.text(place, Run::default(), item)
                })
                .collect();
            cell(lines)
        };
        let cells = vec![list(&items[..half]), blank(), list(&items[half..])];
        self.above = Above::Nothing;
        self.table(&[width, GAP, width], vec![row(cells)]);
    }

    /// A tinted note, its title beside the text if that is short.
    pub(super) fn callout(&mut self, title: Option<&str>, text: &str, tone: Tone) {
        const EDGE: u32 = 190;
        let (color, fill) = match tone {
            Tone::Info => (self.theme.accent, self.theme.tint),
            Tone::Success => ("4F6B3A", "EDF1E6"),
            Tone::Warning => ("8A5A12", "F8EEDC"),
            Tone::Danger => ("A63A2A", "F8E8E3"),
        };
        let place = para("TableText").line(LINE);
        let title = title.unwrap_or_default();
        let look = run(SIZE).color(color).bold();
        let beside = !title.is_empty() && natural_width(title) <= 9.0;
        let left = (natural_width(title) * SIZE * 20.0) as u32 + PAD + 280;
        let lines: Vec<&str> = text.split("\n\n").collect();
        let mut body = String::new();
        if !title.is_empty() && !beside {
            let place = place.space(EDGE, 50).indent(PAD, PAD).keep(true);
            body.push_str(&self.text(place, look, title));
        }
        for (i, line) in lines.iter().enumerate() {
            let first = if body.is_empty() { EDGE } else { 0 };
            let last = if i + 1 == lines.len() { EDGE } else { 80 };
            let indent = if beside { 0 } else { PAD };
            let place = place.space(first, last).indent(indent, PAD);
            body.push_str(&self.text(place, run(SIZE), line));
        }
        let body = cell(body).fill(fill);
        if beside {
            let place = place.space(EDGE, EDGE).indent(PAD, 0);
            let head = cell(self.text(place, look, title));
            // The border closes the seam between the cells.
            let cells = vec![head.fill(fill).right(4, fill), body];
            self.table(&[left, TEXT_W - left], vec![row(cells)]);
        } else {
            self.table(&[TEXT_W], vec![row(vec![body])]);
        }
    }

    /// Two panels, of which the second is the darker one.
    pub(super) fn compare(&mut self, left: &Side, right: &Side) {
        let Theme {
            dark,
            ink,
            paper,
            tint,
            ..
        } = self.theme;
        let width = (TEXT_W - GAP) / 2;
        let mut panel = |side: &Side, fill: &'static str, head, color| {
            let mut content = self.text(
                para("TableText").space(220, 90).indent(PAD, PAD).keep(true),
                run(14.0).color(head).display(),
                &side.title,
            );
            for (i, item) in side.bullets.iter().enumerate() {
                let after = if i + 1 == side.bullets.len() { 220 } else { 60 };
                let place = para("TableText")
                    .list(0, BULLETS)
                    .space(0, after)
                    .line(LINE)
                    .hang(PAD + BULLET_INDENT, PAD, BULLET_INDENT);
                content.push_str(&self.text(place, run(SIZE).color(color), item));
            }
            cell(content).fill(fill)
        };
        let cells = vec![
            panel(left, tint, dark, ink),
            blank(),
            panel(right, dark, paper, paper),
        ];
        self.table(&[width, GAP, width], vec![row(cells)]);
    }

    /// A large serif line between colored quotation marks.
    pub(super) fn quote(&mut self, text: &str, by: Option<&str>) {
        let look = Run::default().display();
        let mark = look.color(self.theme.accent);
        let text = text.trim().trim_matches(['“', '”', '"']);
        let runs = self.runs("“", mark) + &self.runs(text, look) + &self.runs("”", mark);
        let quote = para("Quote").keep(by.is_some()).xml(&runs);
        self.body.push_str(&quote);
        if let Some(by) = by {
            let place = para("Meta").space(0, GAP);
            let by = self.text(place, Run::default(), &format!("— {by}"));
            self.body.push_str(&by);
        }
        self.above = Above::Text;
    }

    pub(super) fn code(&mut self, text: &str) {
        let tint = self.theme.tint;
        let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        let mut content = String::new();
        for (i, line) in lines.iter().enumerate() {
            let first = if i == 0 { 180 } else { 0 };
            let last = if i + 1 == lines.len() { 180 } else { 0 };
            let place = para("Code").space(first, last).indent(PAD, PAD);
            content.push_str(&place.xml(&text_run(line, "")));
        }
        let panel = cell(content).fill(tint);
        self.table(&[TEXT_W], vec![row(vec![panel])]);
    }
}
