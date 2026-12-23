//! What precedes the text: masthead or cover, and contents.

use super::super::ooxml::*;
use super::markup::*;
use super::{PAGE_ROOM, Spec, TEXT_W, Writer};

const GUTTER: u32 = 320;

/// The text at the left and right of the strip on top, and the line below the
/// title.
fn strip(spec: &Spec) -> (&str, &str, Option<&str>) {
    let author = spec.author.as_deref();
    let date = spec.date.as_deref().unwrap_or_default();
    match &spec.kicker {
        Some(kicker) => (kicker, date, author),
        None => (author.unwrap_or_default(), date, None),
    }
}

impl Writer {
    /// The title under a heavy rule, on the page where the text starts.
    pub(super) fn masthead(&mut self, spec: &Spec) {
        let Theme { dark, accent, .. } = self.theme;
        let (left, right, byline) = strip(spec);
        let place = para("Meta").space(0, 110).line(260);
        let left = self.text(place, run(9.5).color(accent).bold(), left);
        let right = self.text(place.align("right"), Run::default(), right);
        let cells = [left, right].map(|text| cell(text).bottom(18, dark).align("bottom"));
        self.table(&[TEXT_W * 2 / 3, TEXT_W / 3], vec![row(cells.into())]);
        self.space();
        let (size, title) = fit_title(&spec.title, TEXT_W, [34.0, 31.0, 28.0, 25.0]);
        let title = self.text(para("Title"), run(size).display(), &title);
        self.body.push_str(&title);
        if let Some(subtitle) = &spec.subtitle {
            let subtitle = self.text(para("Subtitle"), Run::default(), subtitle);
            self.body.push_str(&subtitle);
        }
        if let Some(byline) = byline {
            let byline = self.text(para("Meta"), Run::default(), byline);
            self.body.push_str(&byline);
        }
        self.body.push_str(&para("Spacer").xml(""));
    }

    /// A line of the contents; further lines start behind its number.
    fn entry(
        &mut self,
        place: Para,
        heading: &str,
        size: f64,
        colors: [&'static str; 2],
    ) -> String {
        let [mark, color] = colors;
        let (runs, hang) = self.numbered(&plain(heading), size, mark, run(size).color(color));
        place.hang(hang, 0, hang).xml(&runs)
    }

    /// The main headings in two columns. They are no links, because Quick Look
    /// would underline them.
    pub(super) fn contents(&mut self, headings: &[&str]) {
        let Theme {
            dark, rule, accent, ..
        } = self.theme;
        let chinese = headings.iter().any(|h| h.chars().any(is_chinese));
        let label = if chinese { "目录" } else { "Contents" };
        let place = para("Meta").space(60, 90).keep(true);
        let label = self.text(place, run(9.5).color(dark).bold(), label);
        self.body.push_str(&label);
        let half = (TEXT_W - GUTTER) / 2;
        let mut rows = Vec::new();
        for line in headings.chunks(2) {
            let mut entry = |heading: Option<&&str>| {
                let place = para("TableText").space(70, 70);
                let heading = heading.copied().unwrap_or_default();
                cell(self.entry(place, heading, 10.0, [accent, dark])).top(4, rule)
            };
            let cells = vec![entry(line.first()), blank(), entry(line.get(1))];
            rows.push(row(cells));
        }
        self.table(&[half, GUTTER, half], rows);
    }

    /// A dark page of its own for the title, with the main headings at its foot.
    pub(super) fn cover(&mut self, spec: &Spec, headings: &[&str]) {
        /// Padding at the sides and the bottom.
        const PAD: u32 = 620;
        const STRIP: u32 = 1050;
        const SIZE: f64 = 10.5;
        const LINE: u32 = 310;
        let Theme {
            dark,
            muted,
            rule,
            soft,
            paper,
            ..
        } = self.theme;
        let inner = TEXT_W - 2 * PAD;
        let half = (inner - GUTTER) / 2;
        let widths = [PAD, half, GUTTER, half, PAD];
        // Borders in the color of the fill hide the seams between cells.
        let filled = |cell: Cell| cell.fill(dark).framed(4, dark);
        let ruled = |cell: Cell| cell.fill(dark).top(4, dark).bottom(6, muted);
        let (left, right, byline) = strip(spec);

        let place = para("Meta").space(0, 130);
        let left = self.text(place, run(SIZE).color(soft).bold(), left);
        let right = self.text(place.align("right"), run(10.0).color(rule), right);
        let [left, right] =
            [cell(left).span(2), cell(right)].map(|cell| ruled(cell.align("bottom")));
        // The border closes the seam between the cells.
        let left = left.right(4, dark);
        let strip = row(vec![filled(blank()), left, right, filled(blank())]);

        let (size, title) = fit_title(&spec.title, inner, [46.0, 42.0, 38.0, 34.0, 30.0]);
        let place = para("Title").space(0, 180).line((size * 26.5) as u32);
        let mut title = self.text(place, run(size).color(paper).display(), &title);
        let mut details = |text: Option<&str>, size: f64| {
            if let Some(text) = text {
                title.push_str(&self.text(para("Subtitle"), run(size).color(rule), text));
            }
        };
        details(spec.subtitle.as_deref(), 14.0);
        details(byline, 10.5);
        // Lifts the title above the middle.
        title.push_str(&para("Hidden").space(700, 0).xml(""));

        let mut entries = Vec::new();
        let mut height = 0;
        for line in headings.chunks(2) {
            let longest = line.iter().map(|h| natural_width(h)).fold(0.0, f64::max);
            let lines = (longest * SIZE * 20.0 * 1.06 / f64::from(half)).ceil();
            let tall = 260 + LINE * lines.max(1.0) as u32;
            height += tall;
            let mut entry = |heading: Option<&&str>| match heading {
                Some(heading) => {
                    let place = para("TableText").space(120, 120).line(LINE);
                    ruled(cell(self.entry(place, heading, SIZE, [soft, paper])))
                }
                None => filled(blank()),
            };
            let cells = vec![
                filled(blank()),
                entry(line.first()),
                filled(blank()),
                entry(line.get(1)),
                filled(blank()),
            ];
            entries.push(row(cells).height(tall));
        }
        // Every height is fixed, so that the page cannot run over.
        let free = PAGE_ROOM - 300 - STRIP - PAD - height;
        let title = vec![
            filled(blank()),
            filled(cell(title).span(3)).align("center"),
            filled(blank()),
        ];
        let mut rows = vec![strip.height(STRIP), row(title).height(free)];
        rows.extend(entries);
        rows.push(row(widths.map(|_| filled(blank())).into()).height(PAD));
        // What follows starts a new page, so there is no space to add.
        self.body.push_str(&table(&widths, rows));
        self.break_page = true;
    }
}
