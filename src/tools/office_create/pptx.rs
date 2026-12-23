//! A 16:9 deck renderer: the model picks a layout per slide, the renderer
//! places it and sizes text so nothing spills out of its box. Layouts reach down
//! to the foot of the slide, however little there is to say.
//!
//! Quick Look, which the desktop previews with, drops lines thinner than a pixel
//! and misplaces ellipses.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::chart::Chart;
use super::ooxml::*;

const MAX_SLIDES: usize = 60;
const EMU: f64 = 914_400.0;
const WIDTH: f64 = 13.333;
const HEIGHT: f64 = 7.5;
const LEFT: f64 = 0.7;
const CONTENT: f64 = WIDTH - 2.0 * LEFT;
const BOTTOM: f64 = 6.75;
/// Weights of the rule that opens a block and of the one between its rows.
const HEAVY: f64 = 0.028;
const THIN: f64 = 0.014;
/// Space between panels, and inside of them.
const GAP: f64 = 0.3;
const PAD: f64 = 0.36;

/// Line height in points. It is written out exactly, so a Chinese font with
/// tall metrics cannot outgrow the measured box.
fn leading(size: f64) -> f64 {
    size * if size >= 26.0 { 1.2 } else { 1.4 }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deck {
    title: String,
    subtitle: Option<String>,
    kicker: Option<String>,
    author: Option<String>,
    date: Option<String>,
    slides: Vec<Value>,
}

/// Fields every content layout shares.
#[derive(Default, Deserialize)]
struct Head {
    #[serde(default)]
    title: String,
    kicker: Option<String>,
    lead: Option<String>,
    source: Option<String>,
}

const HEAD_FIELDS: [&str; 4] = ["title", "kicker", "lead", "source"];

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Body {
    Bullets {
        bullets: Vec<String>,
        callout: Option<String>,
    },
    Cards {
        items: Vec<Item>,
    },
    Stats {
        stats: Vec<Stat>,
        #[serde(default)]
        bullets: Vec<String>,
    },
    Compare {
        left: Side,
        right: Side,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Chart {
        chart: Chart,
        #[serde(default)]
        bullets: Vec<String>,
    },
    Timeline {
        items: Vec<Item>,
    },
    Agenda {
        items: Vec<String>,
    },
    Section {},
    Quote {
        quote: String,
        by: Option<String>,
    },
    Closing {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    pub(super) title: String,
    #[serde(default)]
    pub(super) text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stat {
    pub(super) value: String,
    pub(super) label: String,
    pub(super) note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Side {
    pub(super) title: String,
    pub(super) bullets: Vec<String>,
}

/// One paragraph's look.
#[derive(Clone, Copy)]
struct Text {
    size: f64,
    color: &'static str,
    bold: bool,
    display: bool,
    align: &'static str,
    after: f64,
}

fn text(size: f64, color: &'static str) -> Text {
    Text {
        size,
        color,
        bold: false,
        display: false,
        align: "l",
        after: 0.0,
    }
}

impl Text {
    fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    /// Sets the text in the theme's heading faces.
    fn display(mut self) -> Self {
        self.display = true;
        self.bold()
    }
    fn right(mut self) -> Self {
        self.align = "r";
        self
    }
    fn after(mut self, points: f64) -> Self {
        self.after = points;
        self
    }

    fn run_props(&self, tag: &str, bold: bool, mono: bool, link: Option<&str>) -> String {
        let face = if self.display { "mj" } else { "mn" };
        let latin = if mono {
            MONO_FONT.to_string()
        } else {
            format!("+{face}-lt")
        };
        let link = link.map_or(String::new(), |id| {
            format!(r#"<a:hlinkClick r:id="{id}"/>"#)
        });
        format!(
            r#"<a:{tag} lang="zh-CN" altLang="en-US" sz="{}" b="{}" dirty="0"><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:latin typeface="{latin}"/><a:ea typeface="+{face}-ea"/>{link}</a:{tag}>"#,
            (self.size * 100.0).round() as u32,
            u8::from(bold),
            self.color
        )
    }

    /// One `<a:p>`; hyperlinks are added to the slide's relationships.
    fn paragraph(&self, content: &str, rels: &mut Rels) -> String {
        let mut runs = String::new();
        for (i, line) in content.split('\n').enumerate() {
            if i > 0 {
                runs.push_str("<a:br/>");
            }
            for span in spans(line) {
                let link = span.link.map(|url| rels.external("hyperlink", &url));
                let bold = self.bold || span.bold;
                runs.push_str(&format!(
                    "<a:r>{}<a:t>{}</a:t></a:r>",
                    self.run_props("rPr", bold, span.code, link.as_deref()),
                    esc(&span.text)
                ));
            }
        }
        format!(
            r#"<a:p><a:pPr algn="{}"><a:lnSpc><a:spcPts val="{}"/></a:lnSpc><a:spcAft><a:spcPts val="{}"/></a:spcAft><a:buNone/></a:pPr>{runs}{}</a:p>"#,
            self.align,
            (leading(self.size) * 100.0).round() as u32,
            (self.after * 100.0) as u32,
            self.run_props("endParaRPr", self.bold, false, None)
        )
    }
}

fn emu(inches: f64) -> i64 {
    (inches * EMU).round() as i64
}

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    fn inset(self, by: f64) -> Rect {
        rect(
            self.x + by,
            self.y + by,
            self.w - 2.0 * by,
            self.h - 2.0 * by,
        )
    }

    fn xfrm(&self, tag: &str) -> String {
        format!(
            r#"<{tag}:xfrm><a:off x="{}" y="{}"/><a:ext cx="{}" cy="{}"/></{tag}:xfrm>"#,
            emu(self.x),
            emu(self.y),
            emu(self.w),
            emu(self.h)
        )
    }
}

/// Height in inches that paragraphs of `items` need in a box `width` wide.
fn needed(items: &[String], size: f64, width: f64, after: f64) -> f64 {
    items
        .iter()
        .map(|item| (line_count(&plain(item), size, width) as f64 * leading(size) + after) / 72.0)
        .sum()
}

/// The largest size in `min..=max` at which `height(size)` fits.
fn fit(max: f64, min: f64, available: f64, height: impl Fn(f64) -> f64) -> Result<f64> {
    let mut size = max;
    while size >= min {
        if height(size) <= available {
            return Ok(size);
        }
        size -= 1.0;
    }
    bail!("too much text for this layout; shorten it or split the slide")
}

/// The largest size at which the lists fit side by side, and heights for their
/// rows that spread them over the `room`, with at most `pad` around the text.
fn row_heights(
    lists: &[&[String]],
    max: f64,
    width: f64,
    room: f64,
    pad: f64,
) -> Result<(f64, Vec<f64>)> {
    let count = lists.iter().map(|list| list.len()).max().unwrap_or(0);
    let texts = |size: f64| -> Vec<f64> {
        let one = |row: usize| {
            let items = lists.iter().filter_map(|list| list.get(row));
            items
                .map(|item| needed(std::slice::from_ref(item), size, width, 0.0))
                .fold(0.0, f64::max)
        };
        (0..count).map(one).collect()
    };
    let least = 0.08;
    let total = |size: f64| texts(size).iter().sum::<f64>();
    let size = fit(max, 11.0, room - count as f64 * 2.0 * least, total)?;
    let pad = ((room - total(size)) / count.max(1) as f64 / 2.0).min(pad);
    let heights = texts(size).iter().map(|text| text + 2.0 * pad).collect();
    Ok((size, heights))
}

/// Weight and color.
type Rule = (f64, &'static str);

struct Slide {
    theme: Theme,
    shapes: String,
    next_id: u32,
    background: &'static str,
    charts: Vec<(Chart, Rect)>,
    rels: Rels,
    /// Uses the title-slide layout rather than title-only.
    title_layout: bool,
}

impl Slide {
    fn new(theme: Theme, background: &'static str) -> Self {
        Self {
            theme,
            shapes: String::new(),
            next_id: 2,
            background,
            charts: Vec::new(),
            rels: Rels::default(),
            title_layout: false,
        }
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    /// A rectangle, framed by a hairline if `frame` names its color.
    fn shape(&mut self, at: Rect, fill: &str, frame: Option<&str>) {
        let id = self.id();
        let line = frame.map_or("<a:ln><a:noFill/></a:ln>".to_string(), |color| {
            format!(
                r#"<a:ln w="9525"><a:solidFill><a:srgbClr val="{color}"/></a:solidFill></a:ln>"#
            )
        });
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Shape {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr>{}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="{fill}"/></a:solidFill>{line}</p:spPr></p:sp>"#,
            at.xfrm("a")
        ));
    }

    fn fill(&mut self, at: Rect, color: &str) {
        self.shape(at, color, None);
    }

    fn rule(&mut self, x: f64, y: f64, width: f64, weight: f64, color: &str) {
        self.fill(rect(x, y, width, weight), color);
    }

    /// A light panel; returns the room inside of it.
    fn panel(&mut self, at: Rect, pad: f64) -> Rect {
        let Theme {
            paper, tint, rule, ..
        } = self.theme;
        let fill = if paper == WHITE { tint } else { WHITE };
        self.shape(at, fill, Some(rule));
        at.inset(pad)
    }

    fn placeholder_or_box(&mut self, at: Rect, anchor: &str, body: String, placeholder: &str) {
        let id = self.id();
        let (name, locks, ph) = if placeholder.is_empty() {
            ("TextBox", r#" txBox="1""#, String::new())
        } else {
            ("Title", "", format!(r#"<p:ph type="{placeholder}"/>"#))
        };
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{name} {id}"/><p:cNvSpPr{locks}/><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr>{}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr wrap="square" lIns="0" tIns="0" rIns="0" bIns="0" anchor="{anchor}"><a:normAutofit/></a:bodyPr><a:lstStyle/>{body}</p:txBody></p:sp>"#,
            at.xfrm("a")
        ));
    }

    fn text(&mut self, at: Rect, anchor: &str, look: Text, content: &str) {
        let body = look.paragraph(content, &mut self.rels);
        self.placeholder_or_box(at, anchor, body, "");
    }

    /// Title, kicker and lead; returns where the content area starts.
    fn head(&mut self, head: &Head) -> Result<f64> {
        let theme = self.theme;
        let mut y = 0.55;
        if let Some(kicker) = &head.kicker {
            self.text(
                rect(LEFT, 0.45, CONTENT, 0.28),
                "t",
                text(13.0, theme.accent).bold(),
                kicker,
            );
            y = 0.8;
        }
        let twips = (CONTENT * 1440.0) as u32;
        let (size, title) = fit_title(&head.title, twips, [32.0, 29.0, 26.0]);
        let size = fit(size, 20.0, 1.1, |s| {
            line_count(&title, s, CONTENT) as f64 * leading(s) / 72.0
        })
        .context("title is too long")?;
        let height = line_count(&title, size, CONTENT) as f64 * leading(size) / 72.0;
        let look = text(size, theme.dark).display();
        let body = look.paragraph(&title, &mut self.rels);
        self.placeholder_or_box(rect(LEFT, y, CONTENT, height), "t", body, "title");
        y += height;
        if let Some(lead) = &head.lead {
            let size = fit(16.0, 12.0, 0.65, |s| {
                needed(std::slice::from_ref(lead), s, CONTENT, 0.0)
            })
            .context("lead is too long")?;
            let height = needed(std::slice::from_ref(lead), size, CONTENT, 0.0);
            self.text(
                rect(LEFT, y + 0.08, CONTENT, height),
                "t",
                text(size, theme.muted),
                lead,
            );
            y += 0.08 + height;
        }
        Ok(y + 0.42)
    }

    fn footer(&mut self, source: Option<&str>, number: usize) {
        if let Some(source) = source {
            self.text(
                rect(LEFT, 6.93, CONTENT - 1.0, 0.36),
                "ctr",
                text(10.0, self.theme.muted),
                source,
            );
        }
        self.text(
            rect(WIDTH - LEFT - 0.6, 6.93, 0.6, 0.36),
            "ctr",
            text(10.0, self.theme.muted).right(),
            &number.to_string(),
        );
    }

    /// The opening, section and closing slides: a small line on top, the title
    /// above the lower third and a hairline with the details under it.
    fn cover(
        &mut self,
        title: &str,
        look: Text,
        kicker: &str,
        subtitle: Option<&str>,
        meta: [Option<&str>; 2],
    ) -> Result<()> {
        let theme = self.theme;
        let detail = if self.background == theme.dark {
            theme.rule
        } else {
            theme.paper
        };
        let width = 10.8;
        let lines = |title: &str, s: f64| line_count(title, s, width);
        let twips = (width * 1440.0) as u32;
        let (mut size, mut broken) = fit_title(title, twips, [60.0, 54.0, 48.0, 42.0]);
        if lines(&broken, size) > broken.lines().count() {
            (size, broken) = fit_title(title, twips, [38.0, 34.0, 30.0]);
        }
        let height = |s: f64| lines(&broken, s) as f64 * leading(s) / 72.0;
        let size = fit(size, 28.0, 2.9, height).context("title is too long")?;
        let height = height(size);
        let bottom = 4.85;
        if !kicker.is_empty() {
            self.text(rect(LEFT, 0.7, width, 0.7), "t", look, kicker);
        }
        let body = text(size, theme.paper)
            .display()
            .paragraph(&broken, &mut self.rels);
        let placeholder = if self.title_layout {
            "ctrTitle"
        } else {
            "title"
        };
        self.placeholder_or_box(
            rect(LEFT, bottom - height, width, height),
            "b",
            body,
            placeholder,
        );
        if let Some(subtitle) = subtitle {
            let items = [subtitle.to_string()];
            let size = fit(22.0, 14.0, 1.1, |s| needed(&items, s, width, 0.0))
                .context("subtitle is too long")?;
            let at = rect(LEFT, bottom + 0.2, width, 1.1);
            self.text(at, "t", text(size, detail), subtitle);
        }
        if meta.iter().any(Option::is_some) {
            self.rule(LEFT, 6.4, CONTENT, THIN, theme.muted);
            let at = rect(LEFT, 6.56, CONTENT, 0.35);
            let look = text(13.0, detail);
            for (part, look) in meta.into_iter().zip([look, look.right()]) {
                if let Some(part) = part {
                    self.text(at, "t", look, part);
                }
            }
        }
        Ok(())
    }

    /// Items one below the other, each in a row of the given height under a rule.
    fn rows(&mut self, items: &[String], heights: &[f64], at: Rect, look: Text, rules: [Rule; 2]) {
        let mut y = at.y;
        for (i, (item, height)) in items.iter().zip(heights).enumerate() {
            let (weight, color) = rules[i.min(1)];
            self.rule(at.x, y, at.w, weight, color);
            self.text(rect(at.x, y, at.w, *height), "ctr", look, item);
            y += height;
        }
    }

    /// Items between rules, a long list in two columns; returns their height.
    fn bullets(&mut self, items: &[String], at: Rect) -> Result<f64> {
        let theme = self.theme;
        let items = &bold_terms(items);
        let (max, columns) = match at.w {
            w if w < 5.0 => (18.0, 1),
            w if w > 8.0 && items.len() > 5 => (20.0, 2),
            _ => (24.0, 1),
        };
        let gap = 0.6;
        let width = (at.w - gap * (columns - 1) as f64) / columns as f64;
        let lists: Vec<&[String]> = items.chunks(items.len().div_ceil(columns)).collect();
        let (size, heights) = row_heights(&lists, max, width, at.h, 0.42)?;
        let look = text(size, theme.ink);
        let rules = [(HEAVY, theme.dark), (THIN, theme.rule)];
        for (i, list) in lists.iter().enumerate() {
            let x = at.x + i as f64 * (width + gap);
            self.rows(list, &heights, rect(x, at.y, width, at.h), look, rules);
        }
        Ok(heights.iter().sum())
    }

    /// Numbered panels: high ones with the text at the foot, and in two rows,
    /// where room is short, with the number in the corner.
    fn cards(&mut self, items: &[Item], area: Rect) -> Result<()> {
        ensure!((2..=6).contains(&items.len()), "cards needs 2–6 items");
        /// Room for a number, above the title or beside it.
        const NUMBER: f64 = 0.5;
        let theme = self.theme;
        let columns = match items.len() {
            4 => 2,
            5 | 6 => 3,
            n => n,
        };
        let split = |count: usize| (area.w - GAP * (count - 1) as f64) / count as f64;
        let rows = items.len().div_ceil(columns);
        let height = (area.h - GAP * (rows - 1) as f64) / rows as f64;
        let high = rows == 1;
        let (pad, over, beside) = if high {
            (PAD, NUMBER, 0.0)
        } else {
            (0.28, 0.0, NUMBER)
        };
        let inner = split(columns) - 2.0 * pad;
        let tallest = |s: f64, width: f64, pick: fn(&Item) -> &String| {
            items
                .iter()
                .map(|i| needed(std::slice::from_ref(pick(i)), s, width, 0.0))
                .fold(0.0, f64::max)
        };
        // Rather a smaller title than one on two lines.
        let titles = |s: f64| tallest(s, inner - beside, |i| &i.title);
        let title = fit(24.0, 15.0, 0.48, titles)
            .or_else(|_| fit(20.0, 13.0, 0.85, titles))
            .context("a card title is too long")?;
        let above = tallest(title, inner - beside, |i| &i.title) + 0.08;
        let room = height - 2.0 * pad - over - above;
        let size = fit(18.0, 11.0, room, |s| tallest(s, inner, |i| &i.text))?;
        let below = tallest(size, inner, |i| &i.text);
        for (r, line) in items.chunks(columns).enumerate() {
            // Those left over share the whole width.
            let width = split(line.len());
            for (c, item) in line.iter().enumerate() {
                let x = area.x + c as f64 * (width + GAP);
                let y = area.y + r as f64 * (height + GAP);
                let inner = self.panel(rect(x, y, width, height), pad);
                let mut look = text(22.0, theme.accent).display();
                let mut top = inner.y;
                if high {
                    top += inner.h - above - below;
                } else {
                    look = look.right();
                }
                let number = (r * columns + c + 1).to_string();
                self.text(rect(inner.x, inner.y, inner.w, 0.4), "t", look, &number);
                let at = rect(inner.x, top, inner.w - beside, above);
                self.text(at, "t", text(title, theme.dark).bold(), &item.title);
                if !item.text.is_empty() {
                    let at = rect(inner.x, top + above, inner.w, below);
                    self.text(at, "t", text(size, theme.ink), &item.text);
                }
            }
        }
        Ok(())
    }

    /// Large figures: in panels as high as the slide, or under rules with a list
    /// below them.
    fn stats(&mut self, stats: &[Stat], bullets: &[String], area: Rect) -> Result<()> {
        ensure!((1..=5).contains(&stats.len()), "stats needs 1–5 entries");
        let theme = self.theme;
        let alone = bullets.is_empty();
        let (gap, pad, max, label, note) = if alone {
            (GAP, PAD, 80.0, 20.0, 15.0)
        } else {
            (0.45, 0.0, 60.0, 17.0, 13.0)
        };
        let width = (area.w - gap * (stats.len() - 1) as f64) / stats.len() as f64;
        let inner = width - 2.0 * pad;
        let widest = stats
            .iter()
            .map(|s| natural_width(&s.value) + 0.3)
            .fold(0.0, f64::max);
        let value_size =
            fit(max, 22.0, inner, |s| widest * s / 72.0).context("a stat value is too long")?;
        let value_height = leading(value_size) / 72.0;
        let detail = |s: &Stat| {
            needed(std::slice::from_ref(&s.label), label, inner, 4.0)
                + s.note
                    .as_ref()
                    .map_or(0.0, |n| needed(std::slice::from_ref(n), note, inner, 0.0))
        };
        let details = stats.iter().map(detail).fold(0.0, f64::max);
        let needs = 0.2 + value_height + 0.1 + details;
        ensure!(
            needs + 2.0 * pad <= area.h,
            "stat labels and notes are too long"
        );
        for (i, stat) in stats.iter().enumerate() {
            let x = area.x + i as f64 * (width + gap);
            let (value, foot) = if alone {
                let inner = self.panel(rect(x, area.y, width, area.h), pad);
                (inner, inner)
            } else {
                self.rule(x, area.y, width, HEAVY, theme.dark);
                let top = area.y + 0.2;
                let foot = rect(x, top + value_height + 0.1, width, details);
                (rect(x, top, width, value_height), foot)
            };
            let look = text(value_size, theme.accent).display();
            let value = rect(value.x, value.y, value.w, value_height);
            self.text(value, "t", look, &stat.value);
            let mut body = text(label, theme.dark)
                .bold()
                .after(4.0)
                .paragraph(&stat.label, &mut self.rels);
            if let Some(content) = &stat.note {
                body.push_str(&text(note, theme.muted).paragraph(content, &mut self.rels));
            }
            let foot = rect(foot.x, foot.y + foot.h - details, foot.w, details);
            self.placeholder_or_box(foot, "t", body, "");
        }
        if !alone {
            let y = area.y + needs + 0.4;
            self.bullets(bullets, rect(area.x, y, area.w, area.y + area.h - y))?;
        }
        Ok(())
    }

    /// Two panels, of which the second is the darker one.
    fn compare(&mut self, sides: [&Side; 2], area: Rect) -> Result<()> {
        let Theme {
            paper,
            dark,
            ink,
            muted,
            rule,
            tint,
            ..
        } = self.theme;
        let width = (area.w - GAP) / 2.0;
        let inner = width - 2.0 * PAD;
        let titles = sides.map(|side| side.title.clone());
        let height = |s: f64| {
            let one = |title| needed(std::slice::from_ref(title), s, inner, 0.0);
            titles.iter().map(one).fold(0.0, f64::max)
        };
        let title = fit(28.0, 14.0, 0.95, height).context("a side title is too long")?;
        let drop = height(title) + 0.25;
        let lists = sides.map(|side| side.bullets.as_slice());
        let room = area.h - 2.0 * PAD - drop;
        let (size, heights) = row_heights(&lists, 20.0, inner, room, 0.4)?;
        let looks = [(tint, dark, ink, rule), (dark, paper, paper, muted)];
        for (i, (side, (fill, head, color, line))) in sides.iter().zip(looks).enumerate() {
            let x = area.x + i as f64 * (width + GAP);
            let panel = rect(x, area.y, width, area.h);
            self.fill(panel, fill);
            let at = panel.inset(PAD);
            self.text(
                rect(at.x, at.y, at.w, drop),
                "t",
                text(title, head).display(),
                &side.title,
            );
            let list = rect(at.x, at.y + drop, at.w, room);
            self.rows(
                &side.bullets,
                &heights,
                list,
                text(size, color),
                [(THIN, line); 2],
            );
        }
        Ok(())
    }

    fn table(&mut self, headers: &[String], rows: &[Vec<String>], area: Rect) -> Result<()> {
        ensure!((1..=8).contains(&headers.len()), "table needs 1–8 columns");
        ensure!(
            rows.len() <= 14,
            "a slide table holds at most 14 rows; split it"
        );
        ensure!(
            rows.iter().all(|r| r.len() == headers.len()),
            "every table row needs one cell per header"
        );
        let theme = self.theme;
        let needs: Vec<f64> = (0..headers.len())
            .map(|c| {
                let longest = rows
                    .iter()
                    .map(|r| natural_width(&r[c]))
                    .fold(natural_width(&headers[c]), f64::max);
                (longest.max(3.0) + 0.6) * 18.0 / 72.0 + 0.3
            })
            .collect();
        let widths = column_widths(&needs, area.w);
        let numeric: Vec<bool> = (0..headers.len())
            .map(|c| c > 0 && !rows.is_empty() && rows.iter().all(|r| is_figure(&r[c])))
            .collect();
        let row_height = |cells: &[String], size: f64| {
            let lines = cells
                .iter()
                .zip(&widths)
                .map(|(cell, w)| line_count(&plain(cell), size, w - 0.3))
                .max()
                .unwrap_or(1);
            lines as f64 * leading(size) / 72.0 + 0.16
        };
        let needs =
            |s: f64| row_height(headers, s) + rows.iter().map(|r| row_height(r, s)).sum::<f64>();
        let size = fit(20.0, 10.0, area.h, needs)?;
        // The rows share the room that is left, up to a point.
        let slack = ((area.h - needs(size)) / (rows.len() + 1) as f64).min(0.4);
        let line = |tag: &str, (weight, color): (f64, &str)| {
            format!(
                r#"<a:{tag} w="{}"><a:solidFill><a:srgbClr val="{color}"/></a:solidFill></a:{tag}>"#,
                emu(weight)
            )
        };
        let none = |tag: &str| format!(r#"<a:{tag} w="0"><a:noFill/></a:{tag}>"#);
        // The rule above row n, counting the header as row 0. Neighbours name
        // the same one, so no application has to pick between them.
        let above = |n: usize| match n {
            1 => (HEAVY, theme.dark),
            n if n > rows.len() => (THIN, theme.dark),
            _ => (THIN, theme.rule),
        };
        let last = headers.len() - 1;
        let mut total = 0.0;
        let mut row = |cells: &[String], n: usize| {
            let height = row_height(cells, size) + slack;
            total += height;
            let cells: String = cells
                .iter()
                .enumerate()
                .map(|(c, cell)| {
                    let mut look = match (n, c) {
                        (0, _) => text((size - 2.0).max(10.0), theme.muted).bold(),
                        (_, 0) => text(size, theme.dark).bold(),
                        _ => text(size, theme.ink),
                    };
                    if numeric[c] {
                        look = look.right();
                    }
                    format!(
                        r#"<a:tc><a:txBody><a:bodyPr/><a:lstStyle/>{}</a:txBody><a:tcPr marL="0" marR="{}" marT="64008" marB="64008" anchor="ctr">{}{}{}{}<a:noFill/></a:tcPr></a:tc>"#,
                        look.paragraph(cell, &mut self.rels),
                        if c == last { 0 } else { emu(0.3) },
                        none("lnL"),
                        none("lnR"),
                        if n == 0 {
                            none("lnT")
                        } else {
                            line("lnT", above(n))
                        },
                        line("lnB", above(n + 1)),
                    )
                })
                .collect();
            format!(r#"<a:tr h="{}">{cells}</a:tr>"#, emu(height))
        };
        let grid: String = widths
            .iter()
            .map(|w| format!(r#"<a:gridCol w="{}"/>"#, emu(*w)))
            .collect();
        let mut body = row(headers, 0);
        for (i, cells) in rows.iter().enumerate() {
            body.push_str(&row(cells, i + 1));
        }
        let id = self.id();
        self.shapes.push_str(&format!(
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Table {id}"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr>{}<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"/><a:tblGrid>{grid}</a:tblGrid>{body}</a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
            rect(area.x, area.y, area.w, total).xfrm("p")
        ));
        Ok(())
    }

    fn chart(&mut self, mut chart: Chart, bullets: &[String], area: Rect) -> Result<()> {
        let mut plot = area;
        if !bullets.is_empty() {
            plot.w = area.w * 0.64;
            let x = plot.x + plot.w + 0.5;
            let side = rect(x, area.y, area.x + area.w - x, area.h);
            self.bullets(bullets, side)?;
        } else if chart.is_round() && chart.marks() <= 7 {
            chart.explained = true;
            plot.w = area.h;
            let x = plot.x + plot.w + 0.8;
            self.slices(&chart, rect(x, area.y, area.x + area.w - x, area.h));
        }
        self.charts.push((chart, plot));
        Ok(())
    }

    /// The slices of a chart by name, each with its color and share.
    fn slices(&mut self, chart: &Chart, area: Rect) {
        let Theme {
            dark, rule, series, ..
        } = self.theme;
        let shares = chart.shares();
        let height = (area.h / shares.len() as f64).min(1.05);
        let mut y = area.y + (area.h - height * shares.len() as f64) / 2.0;
        for (i, (name, share)) in shares.iter().enumerate() {
            const KEY: f64 = 0.2;
            const SHARE: f64 = 1.4;
            if i > 0 {
                self.rule(area.x, y, area.w, THIN, rule);
            }
            let key = rect(area.x, y + (height - KEY) / 2.0, KEY, KEY);
            self.fill(key, series[i % series.len()]);
            let width = area.w - 0.45 - SHARE;
            let size = if natural_width(name) * 20.0 / 72.0 <= width {
                20.0
            } else {
                14.0
            };
            let at = rect(area.x + 0.45, y, width, height);
            self.text(at, "ctr", text(size, dark), name);
            let at = rect(area.x + area.w - SHARE, y, SHARE, height);
            let look = text(30.0, dark).display().right();
            self.text(at, "ctr", look, &format!("{:.0}%", share * 100.0));
            y += height;
        }
    }

    /// Columns under a common line, each starting a step below the one before.
    fn timeline(&mut self, items: &[Item], area: Rect) -> Result<()> {
        ensure!((2..=6).contains(&items.len()), "timeline needs 2–6 items");
        const MARK: f64 = 0.16;
        const INDENT: f64 = 0.28;
        let theme = self.theme;
        let step = area.w / items.len() as f64;
        let width = step - INDENT - 0.15;
        let tallest = |s: f64, pick: fn(&Item) -> &String| {
            items
                .iter()
                .map(|i| needed(std::slice::from_ref(pick(i)), s, width, 0.0))
                .fold(0.0, f64::max)
        };
        // Rather a smaller title than a date on two lines.
        let titles = |s: f64| tallest(s, |i| &i.title);
        let title_size = fit(28.0, 15.0, 0.5, titles)
            .or_else(|_| fit(22.0, 12.0, 1.0, titles))
            .context("a timeline title is too long")?;
        let title_height = tallest(title_size, |i| &i.title);
        let title_y = area.y + 0.4;
        let body_y = title_y + title_height + 0.15;
        let body = area.y + area.h - body_y;
        let size = fit(20.0, 10.0, body, |s| tallest(s, |i| &i.text))?;
        let free = body - tallest(size, |i| &i.text);
        let drop = (free / (items.len() - 1) as f64).min(0.95);
        self.rule(area.x, area.y, area.w, HEAVY, theme.dark);
        for (i, item) in items.iter().enumerate() {
            let x = area.x + i as f64 * step;
            let down = i as f64 * drop;
            self.fill(rect(x, area.y, THIN, area.h), theme.rule);
            // On the line of the title.
            let mark = title_y + down + (leading(title_size) / 72.0 - MARK) / 2.0;
            self.fill(rect(x, mark, MARK, MARK), theme.accent);
            self.text(
                rect(x + INDENT, title_y + down, width, title_height),
                "t",
                text(title_size, theme.accent).display(),
                &item.title,
            );
            self.text(
                rect(x + INDENT, body_y + down, width, body - down),
                "t",
                text(size, theme.ink),
                &item.text,
            );
        }
        Ok(())
    }

    fn agenda(&mut self, items: &[String], area: Rect) -> Result<()> {
        ensure!((1..=10).contains(&items.len()), "agenda needs 1–10 items");
        let theme = self.theme;
        let columns = if items.len() > 6 { 2 } else { 1 };
        let rows = items.len().div_ceil(columns);
        let width = (area.w - 0.5 * (columns - 1) as f64) / columns as f64;
        let height = (area.h / rows as f64).min(1.1);
        let size = fit(24.0, 13.0, height - 0.1, |s| {
            items
                .iter()
                .map(|i| needed(std::slice::from_ref(i), s, width - 1.0, 0.0))
                .fold(0.0, f64::max)
        })?;
        for (i, item) in items.iter().enumerate() {
            let x = area.x + (i / rows) as f64 * (width + 0.5);
            let y = area.y + (i % rows) as f64 * height;
            self.text(
                rect(x, y, 0.8, height),
                "ctr",
                text(size + 4.0, theme.accent).display(),
                &(i + 1).to_string(),
            );
            self.text(
                rect(x + 1.0, y, width - 1.0, height),
                "ctr",
                text(size, theme.dark),
                item,
            );
            let (weight, color) = if i % rows == 0 {
                (HEAVY, theme.dark)
            } else {
                (THIN, theme.rule)
            };
            self.rule(x, y, width, weight, color);
        }
        Ok(())
    }

    fn xml(&self, charts: &str) -> String {
        format!(
            r#"{XML_HEAD}<p:sld xmlns:a="{NS_A}" xmlns:r="{NS_R}" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{}{charts}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
            self.background, self.shapes
        )
    }
}

/// Splits a slide object into its shared and layout-specific fields.
fn parse_slide(mut value: Value) -> Result<(Head, Body)> {
    let object = value
        .as_object_mut()
        .context("each slide must be an object")?;
    let mut head = serde_json::Map::new();
    for field in HEAD_FIELDS {
        if let Some(v) = object.remove(field) {
            head.insert(field.into(), v);
        }
    }
    let head: Head = serde_json::from_value(Value::Object(head))?;
    let body: Body = serde_json::from_value(value)?;
    ensure!(
        !head.title.trim().is_empty() || matches!(body, Body::Quote { .. }),
        "title is required"
    );
    Ok((head, body))
}

fn content_slide(
    theme: Theme,
    head: &Head,
    body: Body,
    number: usize,
    section: &mut usize,
) -> Result<Slide> {
    let mut slide;
    match body {
        Body::Section {} => {
            *section += 1;
            slide = Slide::new(theme, theme.accent);
            let look = text(30.0, theme.paper).display();
            let number = format!("{:02}", *section);
            let lead = head.lead.as_deref();
            slide.cover(&head.title, look, &number, lead, [None; 2])?;
        }
        Body::Closing {} => {
            slide = Slide::new(theme, theme.dark);
            let kicker = head.kicker.as_deref().unwrap_or_default();
            let look = text(16.0, theme.soft).bold();
            let lead = head.lead.as_deref();
            slide.cover(&head.title, look, kicker, lead, [None; 2])?;
        }
        Body::Quote { quote, by } => {
            slide = Slide::new(theme, theme.paper);
            let items = [quote.clone()];
            let width = 11.0;
            let size = fit(48.0, 18.0, 4.4, |s| needed(&items, s, width, 0.0))?;
            let height = needed(&items, size, width, 0.0);
            let by_height = if by.is_some() { 0.8 } else { 0.0 };
            let top = (HEIGHT - height - by_height) / 2.0;
            slide.fill(rect(LEFT, top - 0.4, 0.7, 0.06), theme.accent);
            slide.text(
                rect(LEFT, top, width, height),
                "t",
                text(size, theme.dark).display(),
                &quote,
            );
            if let Some(by) = by {
                let at = rect(LEFT, top + height + 0.35, width, 0.45);
                slide.text(at, "t", text(18.0, theme.muted), &format!("— {by}"));
            }
            slide.footer(head.source.as_deref(), number);
        }
        body => {
            slide = Slide::new(theme, theme.paper);
            let top = slide.head(head)?;
            let area = rect(LEFT, top, CONTENT, BOTTOM - top);
            match body {
                Body::Bullets { bullets, callout } => {
                    ensure!(
                        (1..=10).contains(&bullets.len()),
                        "bullets needs 1–10 entries"
                    );
                    let mut list = area;
                    if callout.is_some() {
                        list.w = 7.2;
                    }
                    let height = slide.bullets(&bullets, list)?;
                    if let Some(callout) = callout {
                        let x = area.x + list.w + 0.6;
                        let height = height.max(3.4).min(area.h);
                        let panel = rect(x, area.y, area.x + area.w - x, height);
                        slide.fill(panel, theme.tint);
                        let inner = panel.inset(0.42);
                        let items = [callout.clone()];
                        let size = fit(28.0, 12.0, inner.h, |s| needed(&items, s, inner.w, 0.0))?;
                        slide.text(inner, "b", text(size, theme.dark).display(), &callout);
                        slide.fill(rect(inner.x, inner.y, 0.5, 0.05), theme.accent);
                    }
                }
                Body::Cards { items } => slide.cards(&items, area)?,
                Body::Stats { stats, bullets } => slide.stats(&stats, &bullets, area)?,
                Body::Compare { left, right } => slide.compare([&left, &right], area)?,
                Body::Table { headers, rows } => slide.table(&headers, &rows, area)?,
                Body::Chart { chart, bullets } => slide.chart(chart, &bullets, area)?,
                Body::Timeline { items } => slide.timeline(&items, area)?,
                Body::Agenda { items } => slide.agenda(&items, area)?,
                Body::Section {} | Body::Closing {} | Body::Quote { .. } => unreachable!(),
            }
            slide.footer(head.source.as_deref(), number);
        }
    }
    Ok(slide)
}

pub(super) fn render(document: Value, theme: Theme) -> Result<(Vec<u8>, String)> {
    let deck: Deck = serde_json::from_value(document).context("invalid pptx document")?;
    ensure!(!deck.title.trim().is_empty(), "title must not be blank");
    ensure!(
        (1..=MAX_SLIDES).contains(&deck.slides.len()),
        "slides must contain 1–{MAX_SLIDES} slides"
    );
    let mut cover = Slide::new(theme, theme.dark);
    cover.title_layout = true;
    cover.cover(
        &deck.title,
        text(16.0, theme.soft).bold(),
        deck.kicker.as_deref().unwrap_or_default(),
        deck.subtitle.as_deref(),
        [deck.author.as_deref(), deck.date.as_deref()],
    )?;
    let mut slides = vec![cover];
    let mut section = 0;
    for (i, value) in deck.slides.into_iter().enumerate() {
        let slide = parse_slide(value)
            .and_then(|(head, body)| content_slide(theme, &head, body, i + 2, &mut section))
            .map_err(|e| anyhow::anyhow!("slides[{i}]: {e:#}"))?;
        slides.push(slide);
    }
    let count = slides.len();
    let bytes = package(
        slides,
        theme,
        &deck.title,
        deck.author.as_deref().unwrap_or(""),
    )?;
    Ok((bytes, format!("{count} slides")))
}

fn package(slides: Vec<Slide>, theme: Theme, title: &str, author: &str) -> Result<Vec<u8>> {
    const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
    let ns = format!(r#"xmlns:a="{NS_A}" xmlns:r="{NS_R}" xmlns:p="{P}""#);
    let tree = |shapes: &str| {
        format!(
            r#"<p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree>"#
        )
    };
    let placeholder = |kind: &str| {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="{kind}"/></p:nvPr></p:nvSpPr><p:spPr>{}</p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:endParaRPr lang="en-US"/></a:p></p:txBody></p:sp>"#,
            rect(LEFT, 0.66, CONTENT, 0.6).xfrm("a")
        )
    };
    let style = |tag: &str, size: u32, font: &str| {
        format!(
            r#"<p:{tag}><a:lvl1pPr><a:defRPr sz="{size}"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+{font}-lt"/><a:ea typeface="+{font}-ea"/></a:defRPr></a:lvl1pPr></p:{tag}>"#
        )
    };

    let mut package = Package::new();
    let main = "presentationml";
    package.part("ppt/theme/theme1.xml", "theme", &theme_xml(theme))?;

    let mut master_rels = Rels::default();
    let mut layout_ids = String::new();
    for (i, (kind, name, ph)) in [
        ("title", "Title Slide", "ctrTitle"),
        ("titleOnly", "Title Only", "title"),
    ]
    .into_iter()
    .enumerate()
    {
        let n = i + 1;
        let rel = master_rels.add(
            "slideLayout",
            &format!("../slideLayouts/slideLayout{n}.xml"),
        );
        layout_ids.push_str(&format!(
            r#"<p:sldLayoutId id="{}" r:id="{rel}"/>"#,
            2147483649u64 + i as u64
        ));
        package.part(
            &format!("ppt/slideLayouts/slideLayout{n}.xml"),
            &format!("{main}.slideLayout"),
            &format!(
                r#"{XML_HEAD}<p:sldLayout {ns} type="{kind}" preserve="1"><p:cSld name="{name}">{}</p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#,
                tree(&placeholder(ph))
            ),
        )?;
        let mut rels = Rels::default();
        rels.add("slideMaster", "../slideMasters/slideMaster1.xml");
        package.add(
            &format!("ppt/slideLayouts/_rels/slideLayout{n}.xml.rels"),
            rels.xml().as_bytes(),
        )?;
    }
    master_rels.add("theme", "../theme/theme1.xml");
    package.part(
        "ppt/slideMasters/slideMaster1.xml",
        &format!("{main}.slideMaster"),
        &format!(
            r#"{XML_HEAD}<p:sldMaster {ns}><p:cSld><p:bg><p:bgPr><a:solidFill><a:schemeClr val="bg1"/></a:solidFill><a:effectLst/></p:bgPr></p:bg>{}</p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst>{layout_ids}</p:sldLayoutIdLst><p:txStyles>{}{}{}</p:txStyles></p:sldMaster>"#,
            tree(&placeholder("title")),
            style("titleStyle", 2800, "mj"),
            style("bodyStyle", 1800, "mn"),
            style("otherStyle", 1800, "mn"),
        ),
    )?;
    package.add(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        master_rels.xml().as_bytes(),
    )?;

    let mut presentation_rels = Rels::default();
    let master = presentation_rels.add("slideMaster", "slideMasters/slideMaster1.xml");
    presentation_rels.add("theme", "theme/theme1.xml");
    let mut slide_ids = String::new();
    let mut charts = 0;
    for (i, mut slide) in slides.into_iter().enumerate() {
        let n = i + 1;
        // Hyperlinks already hold their ids; later parts are appended.
        let mut rels = std::mem::take(&mut slide.rels);
        rels.add(
            "slideLayout",
            if slide.title_layout {
                "../slideLayouts/slideLayout1.xml"
            } else {
                "../slideLayouts/slideLayout2.xml"
            },
        );
        let mut frames = String::new();
        for (chart, at) in std::mem::take(&mut slide.charts) {
            charts += 1;
            const SIZE: f64 = 14.0;
            chart
                .write(&mut package, "ppt", charts, theme, SIZE)
                .with_context(|| format!("slides[{}]", i.saturating_sub(1)))?;
            let rel = rels.add("chart", &format!("../charts/chart{charts}.xml"));
            let name = format!("media/chart{charts}.emf");
            let image = chart.picture(theme, at.w * 1440.0, at.h * 1440.0, SIZE);
            package.add(&format!("ppt/{name}"), &image)?;
            let picture = rels.add("image", &format!("../{name}"));
            let id = slide.id();
            let native = format!(
                r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Chart {id}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>{}<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" r:id="{rel}"/></a:graphicData></a:graphic></p:graphicFrame>"#,
                at.xfrm("p")
            );
            // PowerPoint knows the first namespace and LibreOffice the second, so
            // they show the chart; Quick Look, which draws a doughnut in one
            // piece, knows neither and takes the picture.
            frames.push_str(&format!(
                r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main" Requires="a14">{native}</mc:Choice><mc:Choice xmlns:v="urn:schemas-microsoft-com:vml" Requires="v">{native}</mc:Choice><mc:Fallback><p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Chart {id}"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{picture}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr>{}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic></mc:Fallback></mc:AlternateContent>"#,
                at.xfrm("a")
            ));
        }
        package.part(
            &format!("ppt/slides/slide{n}.xml"),
            &format!("{main}.slide"),
            &slide.xml(&frames),
        )?;
        package.add(
            &format!("ppt/slides/_rels/slide{n}.xml.rels"),
            rels.xml().as_bytes(),
        )?;
        let rel = presentation_rels.add("slide", &format!("slides/slide{n}.xml"));
        slide_ids.push_str(&format!(r#"<p:sldId id="{}" r:id="{rel}"/>"#, 255 + n));
    }
    package.part(
        "ppt/presentation.xml",
        &format!("{main}.presentation.main"),
        &format!(
            r#"{XML_HEAD}<p:presentation {ns}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="{master}"/></p:sldMasterIdLst><p:sldIdLst>{slide_ids}</p:sldIdLst><p:sldSz cx="{}" cy="{}"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#,
            emu(WIDTH),
            emu(HEIGHT)
        ),
    )?;
    package.add(
        "ppt/_rels/presentation.xml.rels",
        presentation_rels.xml().as_bytes(),
    )?;
    package.finish(title, author)
}
