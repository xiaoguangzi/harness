//! A report renderer on A4: masthead or cover, contents, headings, lists,
//! tables, key figures, panels and native charts.
//!
//! Files are read in Word and also in Quick Look, which the desktop previews
//! with and which supports far less; comments note what it needs.

mod front;
mod markup;
mod panels;
mod parts;
mod tables;

use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::Value;

use self::markup::{Para, Row, Run, inline, para, picture, run, table};
use self::panels::entries;
use super::chart::Chart;
use super::ooxml::*;
use super::pptx::{Item, Side, Stat};

const MAX_BLOCKS: usize = 600;
/// A4 in twentieths of a point, and the room left between the margins.
const PAGE_W: u32 = 11906;
const PAGE_H: u32 = 16838;
const MARGIN: u32 = 1133;
const TOP: u32 = 1191;
const BOTTOM: u32 = 1134;
const TEXT_W: u32 = PAGE_W - 2 * MARGIN;
const PAGE_ROOM: u32 = PAGE_H - TOP - BOTTOM;
/// Space between panels, side by side and one above the other.
const GAP: u32 = 200;
/// Text sizes in points: the opening paragraph, others, tables, and headings by
/// level.
const LEAD: f64 = 12.0;
const BODY: f64 = 10.5;
const SMALL: f64 = 9.5;
const HEADINGS: [f64; 3] = [19.0, 13.0, 11.0];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    title: String,
    subtitle: Option<String>,
    kicker: Option<String>,
    author: Option<String>,
    date: Option<String>,
    /// A front page of its own; the title is otherwise set above the text.
    #[serde(default)]
    cover: bool,
    /// By default only long documents get contents.
    toc: Option<bool>,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Block {
    Heading {
        text: String,
        #[serde(default = "one")]
        level: u8,
    },
    Paragraph {
        text: String,
    },
    Bullets {
        items: Vec<String>,
    },
    Numbered {
        items: Vec<String>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        caption: Option<String>,
    },
    Stats {
        stats: Vec<Stat>,
    },
    Cards {
        items: Vec<Item>,
    },
    Compare {
        left: Side,
        right: Side,
    },
    Timeline {
        items: Vec<Item>,
    },
    Callout {
        text: String,
        title: Option<String>,
        #[serde(default)]
        tone: Tone,
    },
    Quote {
        text: String,
        by: Option<String>,
    },
    Code {
        text: String,
    },
    Chart {
        chart: Chart,
        caption: Option<String>,
    },
    PageBreak {},
}

fn one() -> u8 {
    1
}

#[derive(Default, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Tone {
    #[default]
    Info,
    Success,
    Warning,
    Danger,
}

struct Writer {
    theme: Theme,
    body: String,
    rels: Rels,
    package: Package,
    /// Numbered lists so far; each has its own instance to restart at 1.
    lists: usize,
    charts: usize,
    drawings: usize,
    /// Colors of bars with the relationships of their pictures.
    swatches: Vec<(&'static str, String)>,
    /// The next block starts a new page.
    break_page: bool,
    above: Above,
    /// No text has been written yet, apart from headings.
    opening: bool,
}

/// What was written last, as far as it matters to the space below it.
#[derive(Clone, Copy, PartialEq)]
enum Above {
    /// A page break, or something that keeps its own distance.
    Nothing,
    Text,
    Table,
}

impl Writer {
    /// Runs for text with inline markup.
    fn runs(&mut self, text: &str, look: Run) -> String {
        let mut out = String::new();
        for span in spans(text) {
            let mut look = look;
            look.bold |= span.bold;
            let runs = look.span(self.theme, &span);
            match &span.link {
                Some(url) => {
                    let id = self.rels.external("hyperlink", url);
                    out.push_str(&format!(r#"<w:hyperlink r:id="{id}">{runs}</w:hyperlink>"#));
                }
                None => out.push_str(&runs),
            }
        }
        out
    }

    /// A paragraph of text with inline markup.
    fn text(&mut self, place: Para, look: Run, text: &str) -> String {
        let runs = self.runs(text, look);
        place.xml(&runs)
    }

    /// Adds a table at some distance from what is above.
    fn table(&mut self, widths: &[u32], rows: Vec<Row>) {
        match self.above {
            Above::Text => self.body.push_str(&para("Gap").xml("")),
            _ => self.space(),
        }
        self.body.push_str(&table(widths, rows));
        self.above = Above::Table;
    }

    /// Adds the space below a table once something follows on the same page. At
    /// the end of a full page it would otherwise start another one.
    fn space(&mut self) {
        if self.above == Above::Table {
            self.body.push_str(&para("Spacer").xml(""));
            self.above = Above::Nothing;
        }
    }

    /// The runs of a heading, its hand-written number in `mark`, and the width
    /// of that number at `size` points.
    fn numbered(
        &mut self,
        heading: &str,
        size: f64,
        mark: &'static str,
        look: Run,
    ) -> (String, u32) {
        let (number, title) = ordinal(heading).unwrap_or(("", heading));
        let gap = if number.is_empty() || number.ends_with('、') {
            ""
        } else {
            " "
        };
        let number = format!("{number}{gap}");
        let runs = self.runs(&number, look.color(mark).bold()) + &self.runs(title, look);
        (runs, (em_width(&number) * size * 20.0) as u32)
    }

    /// A new number for a drawing.
    fn drawing(&mut self) -> usize {
        self.drawings += 1;
        self.drawings
    }

    fn heading(&mut self, text: &str, level: u8) -> Result<()> {
        ensure!((1..=3).contains(&level), "heading level must be 1, 2 or 3");
        let mut breaking = std::mem::take(&mut self.break_page);
        if !breaking {
            self.space();
        }
        let mut look = Run::default();
        if level == 1 {
            look = look.display();
            let rule = para("Rule")
                .page_break(std::mem::take(&mut breaking))
                .rule("bottom", self.theme.rule);
            self.body.push_str(&rule.xml(""));
        }
        let index = usize::from(level) - 1;
        let (runs, hang) = self.numbered(text, HEADINGS[index], self.theme.accent, look);
        let place = para(["Heading1", "Heading2", "Heading3"][index]).page_break(breaking);
        self.body.push_str(&place.hang(hang, 0, hang).xml(&runs));
        self.above = Above::Text;
        Ok(())
    }

    fn paragraph(&mut self, text: &str, opening: bool) {
        let (style, size) = if opening && natural_width(text) <= 260.0 {
            ("Lead", LEAD)
        } else {
            ("Normal", BODY)
        };
        let paragraph = self.text(para(style), run(size), text);
        self.body.push_str(&paragraph);
        self.above = Above::Text;
    }

    fn list(&mut self, items: &[String], numbered: bool) -> Result<()> {
        ensure!((1..=200).contains(&items.len()), "a list needs 1–200 items");
        let flat = items.iter().all(|item| !item.starts_with("  "));
        if flat && let Some(terms) = definitions(items) {
            let widths = terms.iter().map(|(_, text)| natural_width(text));
            let longest = widths.fold(0.0, f64::max);
            match terms.len() {
                _ if numbered => self.steps(&terms),
                3 if longest <= 48.0 => self.cards(&terms, 3),
                2 | 4 | 6 if longest <= 130.0 => self.cards(&terms, 2),
                _ => self.terms(&terms),
            }
            return Ok(());
        }
        let short = |item: &String| natural_width(item) <= 20.0;
        if flat && !numbered && items.len() >= 4 && items.iter().all(short) {
            self.columns(items);
            return Ok(());
        }
        let id = if numbered {
            self.lists += 1;
            parts::BULLETS + self.lists
        } else {
            parts::BULLETS
        };
        for (i, item) in bold_terms(items).iter().enumerate() {
            // Two leading spaces per nesting level.
            let level = ((item.len() - item.trim_start_matches(' ').len()) / 2).min(2);
            let mut place = para("ListItem").list(level, id);
            if i + 1 == items.len() {
                place = place.space(0, 160);
            }
            let item = self.text(place, Run::default(), item.trim_start());
            self.body.push_str(&item);
        }
        self.above = Above::Text;
        Ok(())
    }

    fn caption(&mut self, caption: &str) {
        let (label, rest) = caption.split_at(label(caption));
        let runs = self.runs(label, run(9.0).color(self.theme.dark).bold())
            + &self.runs(rest, Run::default());
        self.body.push_str(&para("Caption").xml(&runs));
        self.above = Above::Nothing;
    }

    fn chart(&mut self, chart: &Chart, caption: Option<&str>) -> Result<()> {
        const SIZE: f64 = 9.0;
        self.charts += 1;
        let n = self.charts;
        chart.write(&mut self.package, "word", n, self.theme, SIZE)?;
        let height = if chart.is_bar() {
            (500 + 360 * chart.marks() as u32).clamp(1800, 7600)
        } else if chart.is_round() {
            3300
        } else {
            3700
        };
        let rel = self.rels.add("chart", &format!("charts/chart{n}.xml"));
        let graphic = format!(
            r#"<a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="{rel}"/></a:graphicData>"#
        );
        let native = inline(self.drawing(), "Chart", TEXT_W, height, &graphic);
        let name = format!("media/chart{n}.emf");
        let (width, tall) = (f64::from(TEXT_W), f64::from(height));
        let image = chart.picture(self.theme, width, tall, SIZE);
        self.package.add(&format!("word/{name}"), &image)?;
        let rel = self.rels.add("image", &name);
        let image = picture(self.drawing(), &rel, TEXT_W, height);
        if let Some(caption) = caption {
            self.caption(caption);
        }
        // Word knows the namespace and shows the chart; Quick Look, which
        // cannot draw one, does not and takes the picture.
        self.body.push_str(&para("Figure").xml(&format!(
            r#"<w:r><mc:AlternateContent><mc:Choice Requires="wpc">{native}</mc:Choice><mc:Fallback>{image}</mc:Fallback></mc:AlternateContent></w:r>"#
        )));
        self.above = Above::Nothing;
        Ok(())
    }

    /// Starts a new page if one is due, or else keeps the distance from a table.
    /// Quick Look would draw a `w:br` page break as a box.
    fn open_block(&mut self) {
        if std::mem::take(&mut self.break_page) {
            let line = para("Hidden").page_break(true).xml("");
            self.body.push_str(&line);
            self.above = Above::Nothing;
        }
        self.space();
    }

    fn block(&mut self, block: &Block) -> Result<()> {
        let mut opening = false;
        // A heading starts the page itself.
        if !matches!(block, Block::Heading { .. } | Block::PageBreak {}) {
            self.open_block();
            opening = std::mem::take(&mut self.opening);
        }
        match block {
            Block::Heading { text, level } => self.heading(text, *level)?,
            Block::PageBreak {} => self.break_page = true,
            Block::Paragraph { text } => self.paragraph(text, opening),
            Block::Bullets { items } => self.list(items, false)?,
            Block::Numbered { items } => self.list(items, true)?,
            Block::Table {
                headers,
                rows,
                caption,
            } => self.data_table(headers, rows, caption.as_deref())?,
            Block::Stats { stats } => self.stats(stats)?,
            Block::Cards { items } => {
                ensure!((1..=12).contains(&items.len()), "cards needs 1–12 items");
                let short = items.iter().all(|item| natural_width(&item.text) <= 48.0);
                let columns = match items.len() {
                    1 => 1,
                    n if n % 3 == 0 && short => 3,
                    _ => 2,
                };
                self.cards(&entries(items), columns);
            }
            Block::Compare { left, right } => self.compare(left, right),
            Block::Timeline { items } => {
                ensure!((1..=40).contains(&items.len()), "timeline needs 1–40 items");
                self.timeline(&entries(items));
            }
            Block::Callout { text, title, tone } => self.callout(title.as_deref(), text, *tone),
            Block::Quote { text, by } => self.quote(text, by.as_deref()),
            Block::Code { text } => self.code(text),
            Block::Chart { chart, caption } => self.chart(chart, caption.as_deref())?,
        }
        Ok(())
    }
}

/// Where the label of a caption such as "表 1　…" or "Figure 2: …" ends.
fn label(caption: &str) -> usize {
    let words = ["表", "图", "Table", "Figure"];
    let Some(rest) = words.iter().find_map(|word| caption.strip_prefix(word)) else {
        return 0;
    };
    let number = rest.trim_start();
    let digits = |c: char| c.is_ascii_digit() || ".-–".contains(c);
    match number.trim_start_matches(digits) {
        rest if rest.len() < number.len() => caption.len() - rest.len(),
        _ => 0,
    }
}

pub(super) fn render(document: Value, theme: Theme) -> Result<(Vec<u8>, String)> {
    let spec: Spec = serde_json::from_value(document).context("invalid docx document")?;
    ensure!(!spec.title.trim().is_empty(), "title must not be blank");
    ensure!(
        (1..=MAX_BLOCKS).contains(&spec.blocks.len()),
        "blocks must contain 1–{MAX_BLOCKS} entries"
    );
    let headings: Vec<(u8, &str)> = spec
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Heading { text, level } => Some((*level, text.as_str())),
            _ => None,
        })
        .collect();
    let top = headings.iter().map(|h| h.0).min();
    let sections = headings.iter().filter(|h| Some(h.0) == top);
    let mut contents: Vec<&str> = sections.map(|h| h.1).collect();
    let long = contents.len() >= 4 && spec.blocks.len() >= 20;
    if contents.len() < 2 || !spec.toc.unwrap_or(long) {
        contents.clear();
    }

    let mut writer = Writer {
        theme,
        body: String::new(),
        rels: Rels::default(),
        package: Package::new(),
        lists: 0,
        charts: 0,
        drawings: 0,
        swatches: Vec::new(),
        break_page: false,
        above: Above::Nothing,
        opening: true,
    };
    if spec.cover {
        let few = contents.len() <= 12;
        writer.cover(&spec, if few { &contents } else { &[] });
        if few {
            contents.clear();
        }
    } else {
        writer.masthead(&spec);
    }
    if !contents.is_empty() {
        writer.open_block();
        writer.contents(&contents);
    }
    for (i, block) in spec.blocks.iter().enumerate() {
        writer
            .block(block)
            .map_err(|e| anyhow!("blocks[{i}]: {e:#}"))?;
    }
    if writer.above == Above::Table {
        // Word wants a paragraph after a table.
        writer.body.push_str(&para("Hidden").xml(""));
    }

    let Writer {
        body,
        mut rels,
        mut package,
        lists,
        ..
    } = writer;
    let mut part = |name: &str, xml: &str| -> Result<String> {
        let kind = format!("wordprocessingml.{name}");
        package.part(&format!("word/{name}.xml"), &kind, xml)?;
        Ok(rels.add(name, &format!("{name}.xml")))
    };
    part("styles", &parts::styles(theme))?;
    part("numbering", &parts::numbering(theme, lists))?;
    part("fontTable", &parts::font_table())?;
    part("settings", &parts::settings())?;
    let footer = part("footer", &parts::footer(&spec.title))?;
    rels.add("theme", "theme/theme1.xml");
    package.part("word/theme/theme1.xml", "theme", &theme_xml(theme))?;

    // A cover shows the title itself, so it takes no footer.
    let first = if spec.cover { "<w:titlePg/>" } else { "" };
    let document = format!(
        r#"{XML_HEAD}<w:document {}><w:background w:color="{}"/><w:body>{body}<w:sectPr><w:footerReference w:type="default" r:id="{footer}"/><w:pgSz w:w="{PAGE_W}" w:h="{PAGE_H}"/><w:pgMar w:top="{TOP}" w:right="{MARGIN}" w:bottom="{BOTTOM}" w:left="{MARGIN}" w:header="600" w:footer="500" w:gutter="0"/>{first}</w:sectPr></w:body></w:document>"#,
        namespaces(),
        theme.paper,
    );
    package.part(
        "word/document.xml",
        "wordprocessingml.document.main",
        &document,
    )?;
    package.add("word/_rels/document.xml.rels", rels.xml().as_bytes())?;
    let summary = format!("{} blocks, {} headings", spec.blocks.len(), headings.len());
    let bytes = package.finish(&spec.title, spec.author.as_deref().unwrap_or(""))?;
    Ok((bytes, summary))
}

fn namespaces() -> String {
    const DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006";
    [
        ("w", parts::NS_W),
        ("r", NS_R),
        ("a", NS_A),
        ("wp", &format!("{DRAWING}/wordprocessingDrawing")),
        ("c", &format!("{DRAWING}/chart")),
        ("pic", &format!("{DRAWING}/picture")),
        (
            "mc",
            "http://schemas.openxmlformats.org/markup-compatibility/2006",
        ),
        (
            "wpc",
            "http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas",
        ),
    ]
    .map(|(prefix, uri)| format!(r#"xmlns:{prefix}="{uri}""#))
    .join(" ")
}
