//! The parts beside the text: styles, numbering, fonts, settings and footer.

use super::super::ooxml::*;
use super::markup::{border, fonts, para, text_run};
use super::{BODY, GAP, HEADINGS, LEAD, SMALL, TEXT_W};

pub(super) const NS_W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
/// The numbering instance of bulleted lists; numbered ones follow it.
pub(super) const BULLETS: usize = 1;
/// How far the text of bullets stands behind them, per level.
pub(super) const BULLET_INDENT: u32 = 240;

/// A paragraph style. Lengths are twentieths of a point.
struct Style {
    id: &'static str,
    name: &'static str,
    space: (u32, u32),
    /// The least line height, so that lines with and without Chinese come out
    /// equally high.
    line: u32,
    exact: bool,
    size: f64,
    color: &'static str,
    bold: bool,
    face: (&'static str, &'static str),
    /// Properties before and after the spacing, in schema order.
    head: String,
    tail: String,
    /// Whether body text follows when the reader types on.
    leads: bool,
}

fn style(
    id: &'static str,
    name: &'static str,
    (before, line, after): (u32, u32, u32),
    size: f64,
    color: &'static str,
) -> Style {
    Style {
        id,
        name,
        space: (before, after),
        line,
        exact: false,
        size,
        color,
        bold: false,
        face: (LATIN_FONT, EAST_ASIA_FONT),
        head: String::new(),
        tail: String::new(),
        leads: false,
    }
}

impl Style {
    fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    fn face(mut self, face: (&'static str, &'static str)) -> Self {
        self.face = face;
        self
    }
    fn exact(mut self) -> Self {
        self.exact = true;
        self
    }
    /// Stays on the page of the next paragraph.
    fn lead(mut self) -> Self {
        self.head.push_str("<w:keepNext/><w:keepLines/>");
        self.leads = true;
        self
    }
    fn rule(mut self, side: &str, color: &str) -> Self {
        let rule = border(side, 4, color).replace(r#"w:space="0""#, r#"w:space="7""#);
        self.head.push_str(&format!("<w:pBdr>{rule}</w:pBdr>"));
        self
    }
    fn outline(mut self, level: usize) -> Self {
        self.tail = format!(r#"<w:outlineLvl w:val="{level}"/>"#);
        self
    }

    fn xml(&self) -> String {
        let (default, based) = match self.id {
            "Normal" => (r#" w:default="1""#, String::new()),
            _ => {
                let next = if self.leads {
                    r#"<w:next w:val="Normal"/>"#
                } else {
                    ""
                };
                ("", format!(r#"<w:basedOn w:val="Normal"/>{next}"#))
            }
        };
        let rule = if self.exact { "exact" } else { "atLeast" };
        let (before, after) = self.space;
        let half = (self.size * 2.0).round() as u32;
        // Apple's importers read fonts from the style, not the document defaults.
        format!(
            r#"<w:style w:type="paragraph"{default} w:styleId="{}"><w:name w:val="{}"/>{based}<w:qFormat/><w:pPr>{}<w:spacing w:before="{before}" w:after="{after}" w:line="{}" w:lineRule="{rule}"/>{}</w:pPr><w:rPr>{}{}<w:color w:val="{}"/><w:sz w:val="{half}"/><w:szCs w:val="{half}"/></w:rPr></w:style>"#,
            self.id,
            self.name,
            self.head,
            self.line,
            self.tail,
            fonts(self.face.0, self.face.1),
            if self.bold { "<w:b/><w:bCs/>" } else { "" },
            self.color,
        )
    }
}

pub(super) fn styles(theme: Theme) -> String {
    let Theme {
        dark,
        ink,
        muted,
        accent,
        ..
    } = theme;
    let display = theme.display_fonts();
    // Not the built-in "footer", which LibreOffice also gives a cover's empty one.
    let mut footer =
        style("PageFooter", "Page Footer", (0, 220, 0), 8.0, muted).rule("top", theme.rule);
    footer.head.push_str(&format!(
        r#"<w:tabs><w:tab w:val="right" w:pos="{TEXT_W}"/></w:tabs>"#
    ));
    let [h1, h2, h3] = HEADINGS;
    let styles: String = [
        style("Normal", "Normal", (0, 330, 120), BODY, ink),
        style("Lead", "Lead Paragraph", (0, 390, 140), LEAD, dark),
        style("Title", "Title", (0, 0, 60), 34.0, dark)
            .face(display)
            .bold()
            .lead(),
        style("Subtitle", "Subtitle", (0, 380, 60), 12.5, muted).lead(),
        style("Meta", "Meta", (0, 280, 0), 9.0, muted),
        style("Heading1", "heading 1", (170, 500, 90), h1, dark)
            .face(display)
            .bold()
            .lead()
            .outline(0),
        style("Heading2", "heading 2", (170, 340, 50), h2, dark)
            .bold()
            .lead()
            .outline(1),
        style("Heading3", "heading 3", (110, 320, 40), h3, accent)
            .bold()
            .lead()
            .outline(2),
        style("ListItem", "List Paragraph", (0, 330, 50), BODY, ink),
        // Word gives Chinese faces lines of up to 1.8 em unless told otherwise.
        style("TableText", "Table Text", (0, 290, 0), SMALL, ink).exact(),
        style("Numeral", "Numeral", (0, 0, 0), 26.0, accent)
            .face(display)
            .bold(),
        style("Caption", "caption", (80, 280, 60), 9.0, muted).lead(),
        style("Figure", "Figure", (0, 240, 160), BODY, ink),
        style("Quote", "Quote", (160, 480, 60), 16.0, dark)
            .face(display)
            .bold(),
        style("Code", "Code", (0, 250, 0), 8.5, ink)
            .face((MONO_FONT, EAST_ASIA_FONT))
            .exact(),
        style("Bar", "Bar", (0, 20, 0), 1.0, ink),
        style("Spacer", "Spacer", (GAP - 20, 20, 0), 1.0, ink).exact(),
        style("Gap", "Space Above", (GAP, 20, 0), 1.0, ink)
            .exact()
            .lead(),
        // Too low to be seen; holds a rule, a page break or a column open.
        style("Hidden", "Hidden Line", (0, 20, 0), 1.0, ink).exact(),
        style("Rule", "Section Rule", (220, 20, 0), 1.0, ink)
            .exact()
            .lead(),
        footer,
    ]
    .iter()
    .map(Style::xml)
    .collect();
    format!(
        r#"{XML_HEAD}<w:styles xmlns:w="{NS_W}"><w:docDefaults><w:rPrDefault><w:rPr>{}<w:color w:val="{ink}"/><w:sz w:val="21"/><w:szCs w:val="21"/><w:lang w:val="en-US" w:eastAsia="zh-CN"/></w:rPr></w:rPrDefault><w:pPrDefault/></w:docDefaults>{styles}<w:style w:type="character" w:styleId="Hyperlink"><w:name w:val="Hyperlink"/><w:rPr><w:color w:val="{accent}"/><w:u w:val="single"/></w:rPr></w:style></w:styles>"#,
        fonts(LATIN_FONT, EAST_ASIA_FONT),
    )
}

/// Bullets, and one instance per numbered list so that each restarts at 1.
pub(super) fn numbering(theme: Theme, lists: usize) -> String {
    let markers = |id: u32, indent: u32, levels: [(&str, &str); 3]| {
        let levels: String = (1..)
            .zip(levels)
            .map(|(n, (format, text))| {
                format!(
                    r#"<w:lvl w:ilvl="{}"><w:start w:val="1"/><w:numFmt w:val="{format}"/><w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="{}" w:hanging="{indent}"/></w:pPr><w:rPr><w:b/><w:color w:val="{}"/></w:rPr></w:lvl>"#,
                    n - 1,
                    indent * n,
                    theme.accent
                )
            })
            .collect();
        format!(r#"<w:abstractNum w:abstractNumId="{id}">{levels}</w:abstractNum>"#)
    };
    let bullets = [("bullet", "•"), ("bullet", "–"), ("bullet", "·")];
    let bullets = markers(0, BULLET_INDENT, bullets);
    let numbers = markers(
        1,
        320,
        [
            ("decimal", "%1."),
            ("lowerLetter", "%2)"),
            ("lowerRoman", "%3."),
        ],
    );
    let restarts: String = (0..lists)
        .map(|i| {
            format!(
                r#"<w:num w:numId="{}"><w:abstractNumId w:val="1"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>"#,
                BULLETS + 1 + i
            )
        })
        .collect();
    format!(
        r#"{XML_HEAD}<w:numbering xmlns:w="{NS_W}">{bullets}{numbers}<w:num w:numId="{BULLETS}"><w:abstractNumId w:val="0"/></w:num>{restarts}</w:numbering>"#
    )
}

/// Names the fonts to take where those of this system are missing.
pub(super) fn font_table() -> String {
    let font = |name: &str, other: &str, charset: &str, family: &str| {
        format!(
            r#"<w:font w:name="{name}"><w:altName w:val="{other}"/><w:charset w:val="{charset}"/><w:family w:val="{family}"/><w:pitch w:val="variable"/></w:font>"#
        )
    };
    let fonts = [
        font(LATIN_FONT, "Helvetica", "00", "swiss"),
        font(EAST_ASIA_FONT, "Microsoft YaHei", "86", "swiss"),
        font(SERIF_FONTS.0, "Cambria", "00", "roman"),
        font(SERIF_FONTS.1, "SimSun", "86", "roman"),
        font(MONO_FONT, "Consolas", "00", "modern"),
    ]
    .concat();
    format!(r#"{XML_HEAD}<w:fonts xmlns:w="{NS_W}">{fonts}</w:fonts>"#)
}

/// Shows the page color, and keeps Word out of its compatibility mode.
pub(super) fn settings() -> String {
    format!(
        r#"{XML_HEAD}<w:settings xmlns:w="{NS_W}"><w:displayBackgroundShape/><w:defaultTabStop w:val="420"/><w:characterSpacingControl w:val="compressPunctuation"/><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#
    )
}

/// The title and the page number under a hairline.
pub(super) fn footer(title: &str) -> String {
    const ROOM: f64 = 48.0;
    let mut name = String::new();
    for c in plain(title).chars() {
        if em_width(&name) > ROOM {
            name.push('…');
            break;
        }
        name.push(c);
    }
    let field = |code: &str| {
        format!(r#"<w:fldSimple w:instr=" {code} "><w:r><w:t>1</w:t></w:r></w:fldSimple>"#)
    };
    let content = format!(
        "{}<w:r><w:tab/></w:r>{}{}{}",
        text_run(&name, ""),
        field("PAGE"),
        text_run(" / ", ""),
        field("NUMPAGES")
    );
    format!(
        r#"{XML_HEAD}<w:ftr xmlns:w="{NS_W}">{}</w:ftr>"#,
        para("PageFooter").xml(&content)
    )
}
