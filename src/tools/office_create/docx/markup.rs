//! WordprocessingML building blocks: runs, paragraphs, layout tables, pictures.

use super::super::ooxml::*;

/// The heavy cut, which Quick Look only finds as the Latin face of a run.
const CHINESE_DISPLAY: &str = if cfg!(target_os = "macos") {
    "Songti SC Black"
} else {
    SERIF_FONTS.1
};

pub(super) fn fonts(latin: &str, east_asia: &str) -> String {
    format!(
        r#"<w:rFonts w:ascii="{latin}" w:eastAsia="{east_asia}" w:hAnsi="{latin}" w:cs="{latin}"/>"#
    )
}

/// Run formatting, emitted in schema order.
#[derive(Clone, Copy, Default)]
pub(super) struct Run {
    size: Option<f64>,
    color: Option<&'static str>,
    pub(super) bold: bool,
    display: bool,
}

/// Runs of `size` points.
pub(super) fn run(size: f64) -> Run {
    Run {
        size: Some(size),
        ..Run::default()
    }
}

impl Run {
    pub(super) fn color(mut self, color: &'static str) -> Self {
        self.color = Some(color);
        self
    }
    pub(super) fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    /// Sets the text in the theme's display faces.
    pub(super) fn display(mut self) -> Self {
        self.display = true;
        self.bold()
    }

    fn xml(&self, style: &str, fonts: &str, shading: &str) -> String {
        let mut p = format!("{style}{fonts}");
        if self.bold {
            p.push_str("<w:b/><w:bCs/>");
        }
        if let Some(color) = self.color {
            p.push_str(&format!(r#"<w:color w:val="{color}"/>"#));
        }
        if let Some(size) = self.size {
            let half = (size * 2.0).round() as u32;
            p.push_str(&format!(
                r#"<w:sz w:val="{half}"/><w:szCs w:val="{half}"/>"#
            ));
        }
        p.push_str(shading);
        if p.is_empty() {
            p
        } else {
            format!("<w:rPr>{p}</w:rPr>")
        }
    }

    /// The runs of one span of text.
    pub(super) fn span(mut self, theme: Theme, span: &Span) -> String {
        let style = if span.link.is_some() {
            r#"<w:rStyle w:val="Hyperlink"/>"#
        } else {
            ""
        };
        if span.code {
            // Monospaced faces look larger than the text around them.
            self.size = Some(self.size.unwrap_or(10.5) - 1.0);
            let on_dark = self
                .color
                .is_some_and(|c| c == theme.paper || c == theme.rule);
            let shading = if on_dark {
                String::new()
            } else {
                shading(theme.tint)
            };
            let fonts = fonts(MONO_FONT, EAST_ASIA_FONT);
            return text_run(&span.text, &self.xml(style, &fonts, &shading));
        }
        if self.display && theme.serif {
            return scripts(&span.text)
                .into_iter()
                .map(|(chinese, text)| {
                    let (latin, east_asia) = SERIF_FONTS;
                    let fonts = if chinese {
                        fonts(CHINESE_DISPLAY, east_asia).replacen(
                            "<w:rFonts",
                            r#"<w:rFonts w:hint="eastAsia""#,
                            1,
                        )
                    } else {
                        fonts(latin, east_asia)
                    };
                    text_run(&text, &self.xml(style, &fonts, ""))
                })
                .collect();
        }
        // Quotation marks and dashes are as wide as the Chinese around them.
        let hint = if span.text.chars().any(is_chinese) {
            r#"<w:rFonts w:hint="eastAsia"/>"#
        } else {
            ""
        };
        text_run(&span.text, &self.xml(style, hint, ""))
    }
}

pub(super) fn text_run(text: &str, props: &str) -> String {
    let body = text
        .split('\n')
        .map(|line| format!(r#"<w:t xml:space="preserve">{}</w:t>"#, esc(line)))
        .collect::<Vec<_>>()
        .join("<w:br/>");
    format!("<w:r>{props}{body}</w:r>")
}

/// A paragraph's style with direct formatting on top. Lengths are twentieths
/// of a point.
#[derive(Clone, Copy, Default)]
pub(super) struct Para {
    style: &'static str,
    keep: bool,
    page_break: bool,
    /// Level and numbering instance.
    list: Option<(usize, usize)>,
    /// Side and color of a hairline.
    rule: Option<(&'static str, &'static str)>,
    space: Option<(u32, u32)>,
    /// Exact height of the lines.
    line: Option<u32>,
    indent: Option<(u32, u32, u32)>,
    align: Option<&'static str>,
}

pub(super) fn para(style: &'static str) -> Para {
    Para {
        style,
        ..Para::default()
    }
}

impl Para {
    /// Keeps the paragraph on the page of the next one.
    pub(super) fn keep(mut self, keep: bool) -> Self {
        self.keep = keep;
        self
    }
    pub(super) fn page_break(mut self, page_break: bool) -> Self {
        self.page_break = page_break;
        self
    }
    pub(super) fn list(mut self, level: usize, id: usize) -> Self {
        self.list = Some((level, id));
        self
    }
    /// A hairline, which Quick Look only draws if it is not left to the style.
    pub(super) fn rule(mut self, side: &'static str, color: &'static str) -> Self {
        self.rule = Some((side, color));
        self
    }
    /// Space above and below.
    pub(super) fn space(mut self, before: u32, after: u32) -> Self {
        self.space = Some((before, after));
        self
    }
    /// Fixes the height of the lines, so that text of different faces and sizes
    /// side by side shares a baseline.
    pub(super) fn line(mut self, height: u32) -> Self {
        self.line = Some(height);
        self
    }
    /// Indents on the left and right.
    pub(super) fn indent(self, left: u32, right: u32) -> Self {
        self.hang(left, right, 0)
    }
    /// Indents of which the first line leaves out `hanging`.
    pub(super) fn hang(mut self, left: u32, right: u32, hanging: u32) -> Self {
        self.indent = Some((left, right, hanging));
        self
    }
    pub(super) fn align(mut self, align: &'static str) -> Self {
        self.align = Some(align);
        self
    }

    pub(super) fn xml(self, content: &str) -> String {
        let mut p = format!(r#"<w:pStyle w:val="{}"/>"#, self.style);
        if self.keep {
            p.push_str("<w:keepNext/>");
        }
        if self.page_break {
            p.push_str("<w:pageBreakBefore/>");
        }
        if let Some((level, id)) = self.list {
            p.push_str(&format!(
                r#"<w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="{id}"/></w:numPr>"#
            ));
        }
        if let Some((side, color)) = self.rule {
            p.push_str(&format!("<w:pBdr>{}</w:pBdr>", border(side, 4, color)));
        }
        if self.space.is_some() || self.line.is_some() {
            p.push_str("<w:spacing");
            if let Some((before, after)) = self.space {
                p.push_str(&format!(r#" w:before="{before}" w:after="{after}""#));
            }
            if let Some(line) = self.line {
                p.push_str(&format!(r#" w:line="{line}" w:lineRule="exact""#));
            }
            p.push_str("/>");
        }
        if let Some((left, right, hanging)) = self.indent {
            p.push_str(&format!(
                r#"<w:ind w:left="{left}" w:right="{right}" w:hanging="{hanging}"/>"#
            ));
        }
        if let Some(align) = self.align {
            p.push_str(&format!(r#"<w:jc w:val="{align}"/>"#));
        }
        // Quick Look gives a paragraph without text a line of 12 points and no
        // border.
        let blank = text_run("\u{a0}", "");
        let content = if content.is_empty() { &blank } else { content };
        format!("<w:p><w:pPr>{p}</w:pPr>{content}</w:p>")
    }
}

pub(super) fn border(side: &str, size: u32, color: &str) -> String {
    format!(r#"<w:{side} w:val="single" w:sz="{size}" w:space="0" w:color="{color}"/>"#)
}

pub(super) fn shading(fill: &str) -> String {
    format!(r#"<w:shd w:val="clear" w:color="auto" w:fill="{fill}"/>"#)
}

/// A table cell. Padding is left to the paragraphs inside it, because Quick
/// Look ignores cell margins.
pub(super) struct Cell {
    content: String,
    span: usize,
    /// In schema order: top, left, bottom, right.
    borders: [String; 4],
    fill: Option<String>,
    align: &'static str,
}

pub(super) fn cell(content: String) -> Cell {
    Cell {
        content,
        span: 1,
        borders: Default::default(),
        fill: None,
        align: "",
    }
}

/// A cell that only keeps its column or row open.
pub(super) fn blank() -> Cell {
    cell(para("Hidden").xml(""))
}

impl Cell {
    pub(super) fn span(mut self, columns: usize) -> Self {
        self.span = columns;
        self
    }
    pub(super) fn fill(mut self, color: &str) -> Self {
        self.fill = Some(color.into());
        self
    }
    /// Rules of `size` eighths of a point.
    pub(super) fn top(mut self, size: u32, color: &str) -> Self {
        self.borders[0] = border("top", size, color);
        self
    }
    pub(super) fn bottom(mut self, size: u32, color: &str) -> Self {
        self.borders[2] = border("bottom", size, color);
        self
    }
    pub(super) fn right(mut self, size: u32, color: &str) -> Self {
        self.borders[3] = border("right", size, color);
        self
    }
    pub(super) fn framed(mut self, size: u32, color: &str) -> Self {
        self.borders = ["top", "left", "bottom", "right"].map(|side| border(side, size, color));
        self
    }
    /// Places the content at the "center" or "bottom" of a taller row.
    pub(super) fn align(mut self, align: &'static str) -> Self {
        self.align = align;
        self
    }
}

pub(super) struct Row {
    cells: Vec<Cell>,
    height: Option<u32>,
    header: bool,
}

pub(super) fn row(cells: Vec<Cell>) -> Row {
    Row {
        cells,
        height: None,
        header: false,
    }
}

impl Row {
    /// Fixes the height; content beyond it is cut off.
    pub(super) fn height(mut self, height: u32) -> Self {
        self.height = Some(height);
        self
    }
    /// Repeats the row on every page the table runs over.
    pub(super) fn header(mut self) -> Self {
        self.header = true;
        self
    }
}

/// A fixed-layout table with columns of the given widths.
///
/// It declares no table borders: in Quick Look even "none" there would override
/// those of the cells. Quick Look also shrinks columns to their content, so the
/// first cell of each column carries an invisible line as wide as the column.
pub(super) fn table(widths: &[u32], rows: Vec<Row>) -> String {
    let grid: String = widths
        .iter()
        .map(|w| format!(r#"<w:gridCol w:w="{w}"/>"#))
        .collect();
    let margins: String = ["top", "left", "bottom", "right"]
        .map(|side| format!(r#"<w:{side} w:w="0" w:type="dxa"/>"#))
        .concat();
    let mut held = vec![false; widths.len()];
    let mut body = String::new();
    for row in rows {
        body.push_str("<w:tr><w:trPr><w:cantSplit/>");
        if let Some(height) = row.height {
            body.push_str(&format!(
                r#"<w:trHeight w:val="{height}" w:hRule="exact"/>"#
            ));
        }
        if row.header {
            body.push_str("<w:tblHeader/>");
        }
        body.push_str("</w:trPr>");
        let mut column = 0;
        for cell in row.cells {
            let width: u32 = widths[column..column + cell.span].iter().sum();
            body.push_str(&format!(
                r#"<w:tc><w:tcPr><w:tcW w:w="{width}" w:type="dxa"/>"#
            ));
            if cell.span > 1 {
                body.push_str(&format!(r#"<w:gridSpan w:val="{}"/>"#, cell.span));
            }
            let borders = cell.borders.concat();
            if !borders.is_empty() {
                body.push_str(&format!("<w:tcBorders>{borders}</w:tcBorders>"));
            }
            if let Some(fill) = &cell.fill {
                body.push_str(&shading(fill));
            }
            if !cell.align.is_empty() {
                body.push_str(&format!(r#"<w:vAlign w:val="{}"/>"#, cell.align));
            }
            body.push_str("</w:tcPr>");
            body.push_str(&cell.content);
            if cell.span == 1 && !held[column] {
                held[column] = true;
                let line = para("Hidden").indent(width.saturating_sub(40), 0);
                body.push_str(&line.xml(""));
            }
            body.push_str("</w:tc>");
            column += cell.span;
        }
        body.push_str("</w:tr>");
    }
    format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="{}" w:type="dxa"/><w:tblLayout w:type="fixed"/><w:tblCellMar>{margins}</w:tblCellMar></w:tblPr><w:tblGrid>{grid}</w:tblGrid>{body}</w:tbl>"#,
        widths.iter().sum::<u32>()
    )
}

/// A drawing in the line of text, sized in twentieths of a point.
pub(super) fn inline(id: usize, name: &str, width: u32, height: u32, graphic: &str) -> String {
    let (cx, cy) = (width * 635, height * 635);
    format!(
        r#"<w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{id}" name="{name} {id}"/><a:graphic>{graphic}</a:graphic></wp:inline></w:drawing>"#
    )
}

/// The picture behind a relationship, stretched to the given size.
pub(super) fn picture(id: usize, rel: &str, width: u32, height: u32) -> String {
    let (cx, cy) = (width * 635, height * 635);
    let graphic = format!(
        r#"<a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="Picture {id}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rel}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData>"#
    );
    inline(id, "Picture", width, height, &graphic)
}
