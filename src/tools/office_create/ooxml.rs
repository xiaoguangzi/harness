//! Helpers shared by the OOXML writers: escaping, packaging, inline markup
//! and the text measurement used to keep content inside its box.

use std::io::{Cursor, Write};

use anyhow::Result;
use zip::{ZipWriter, write::SimpleFileOptions};

pub(super) const LATIN_FONT: &str = "Arial";
// A name the local viewer cannot resolve makes Apple's renderers fall back to
// a serif for the whole run, so use the sans that ships with this system.
pub(super) const EAST_ASIA_FONT: &str = if cfg!(target_os = "macos") {
    "PingFang SC"
} else if cfg!(target_os = "windows") {
    "Microsoft YaHei"
} else {
    "Noto Sans CJK SC"
};
/// Serif faces for headings and large figures, Latin and Chinese. Both have
/// lining digits, which Georgia lacks.
pub(super) const SERIF_FONTS: (&str, &str) = if cfg!(target_os = "macos") {
    ("Charter", "Songti SC")
} else if cfg!(target_os = "windows") {
    ("Cambria", "SimSun")
} else {
    ("Noto Serif", "Noto Serif CJK SC")
};
pub(super) const MONO_FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};
pub(super) const WHITE: &str = "FFFFFF";

pub(super) const XML_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
pub(super) const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
pub(super) const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

#[derive(Clone, Copy, Debug)]
pub(super) struct Theme {
    /// Page background, and the text on dark fills.
    pub(super) paper: &'static str,
    /// Headings, heavy rules and dark fills.
    pub(super) dark: &'static str,
    /// Body text.
    pub(super) ink: &'static str,
    /// Secondary text.
    pub(super) muted: &'static str,
    /// Hairlines, and secondary text on dark fills.
    pub(super) rule: &'static str,
    /// Light panel fill.
    pub(super) tint: &'static str,
    pub(super) accent: &'static str,
    /// Pale accent: readable on dark fills, and under dark text.
    pub(super) soft: &'static str,
    /// Chart series, of which the first is the accent.
    pub(super) series: [&'static str; 6],
    /// Whether headings and large figures are set in a serif.
    pub(super) serif: bool,
}

impl Theme {
    pub(super) const DEFAULT: &str = "clay";
    pub(super) const NAMES: [&str; 6] = ["clay", "ocean", "indigo", "forest", "ember", "slate"];

    pub(super) fn named(name: &str) -> Option<Self> {
        let (dark, accent, second, tint, soft, serif) = match name {
            "clay" => {
                return Some(Self {
                    paper: "FAF9F5",
                    dark: "141413",
                    ink: "3D3D3A",
                    muted: "73726C",
                    rule: "DEDCD1",
                    tint: "F0EEE6",
                    accent: "C6613F",
                    soft: "E9B69F",
                    series: ["C6613F", "6A9BCC", "788C5D", "D4A27F", "8C83B0", "B0AEA5"],
                    serif: true,
                });
            }
            "ocean" => ("0B1F3A", "1F6FEB", "12A594", "F1F5FB", "BBD3FA", false),
            "indigo" => ("1B1642", "5B4BE1", "D9487D", "F3F2FC", "CFC9F7", false),
            "forest" => ("0F2A22", "0F8A6B", "C98F12", "EFF6F2", "B4DFD2", true),
            "ember" => ("231A17", "D9541E", "2B7A9B", "FAF3EE", "F5C9B3", true),
            "slate" => ("1C2430", "3D5A80", "B96B34", "F2F4F7", "C5D1E3", false),
            _ => return None,
        };
        Some(Self {
            paper: WHITE,
            dark,
            ink: "2B3440",
            muted: "6B7280",
            rule: "DFE3E8",
            tint,
            accent,
            soft,
            series: [accent, second, "F2A93B", "8B6BD9", "5B8DB8", "9AA5B1"],
            serif,
        })
    }

    /// The Latin and Chinese faces of headings and large figures.
    pub(super) fn display_fonts(self) -> (&'static str, &'static str) {
        if self.serif {
            SERIF_FONTS
        } else {
            (LATIN_FONT, EAST_ASIA_FONT)
        }
    }
}

pub(super) fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// A run of text with the inline markup `**bold**`, `` `code` `` and
/// `[label](https://…)` resolved.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) text: String,
    pub(super) bold: bool,
    pub(super) code: bool,
    pub(super) link: Option<String>,
}

pub(super) fn spans(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut bold = false;
    let mut rest = text;
    fn push(out: &mut Vec<Span>, text: &mut String, bold: bool) {
        if !text.is_empty() {
            out.push(Span {
                text: std::mem::take(text),
                bold,
                code: false,
                link: None,
            });
        }
    }
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("**")
            && (bold || after.contains("**"))
        {
            push(&mut out, &mut plain, bold);
            bold = !bold;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
        {
            push(&mut out, &mut plain, bold);
            out.push(Span {
                text: after[..end].into(),
                bold,
                code: true,
                link: None,
            });
            rest = &after[end + 1..];
        } else if let Some(after) = rest.strip_prefix('[')
            && let Some((label, tail)) = after.split_once("](")
            && !label.contains('[')
            && (tail.starts_with("https://") || tail.starts_with("http://"))
            && let Some(end) = tail.find(')')
        {
            push(&mut out, &mut plain, bold);
            out.push(Span {
                text: label.into(),
                bold,
                code: false,
                link: Some(tail[..end].into()),
            });
            rest = &tail[end + 1..];
        } else {
            plain.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    push(&mut out, &mut plain, bold);
    out
}

pub(super) fn plain(text: &str) -> String {
    spans(text).into_iter().map(|s| s.text).collect()
}

/// Advance widths of Arial from the space to the tilde, in 1/1000 em.
#[rustfmt::skip]
const ASCII_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Advance width of `c` in em.
pub(super) fn advance(c: char) -> f64 {
    match c {
        ' '..='~' => f64::from(ASCII_WIDTHS[c as usize - 0x20]) / 1000.0,
        c if (c as u32) < 0x2000 => 0.6,
        _ => 1.0,
    }
}

/// Width of `text` in em, slightly on the wide side to allow for bold.
pub(super) fn em_width(text: &str) -> f64 {
    text.chars()
        .map(|c| advance(c) * if c.is_ascii() { 1.05 } else { 1.0 })
        .sum()
}

pub(super) fn is_chinese(c: char) -> bool {
    c as u32 >= 0x2E80
}

/// Splits `text` into stretches for the Chinese face (true) and the Latin one.
pub(super) fn scripts(text: &str) -> Vec<(bool, String)> {
    let mixed = text.chars().any(is_chinese);
    let class = |c: char| match c {
        c if is_chinese(c) => Some(true),
        // Full-width in Chinese text.
        '“' | '”' | '‘' | '’' | '—' | '…' if mixed => Some(true),
        c if c.is_alphanumeric() => Some(false),
        _ => None,
    };
    let mut out: Vec<(bool, String)> = Vec::new();
    for c in text.chars() {
        match out.last_mut() {
            Some((wide, stretch)) if class(c).is_none_or(|k| k == *wide) => stretch.push(c),
            Some(_) => out.push((class(c) == Some(true), c.into())),
            None => out.push((text.chars().find_map(class) == Some(true), c.into())),
        }
    }
    out
}

/// Lines `text` wraps to at `size` points in a box `width` inches wide.
pub(super) fn line_count(text: &str, size: f64, width: f64) -> usize {
    let capacity = (width * 72.0 / size).max(1.0);
    text.split('\n')
        .map(|line| ((natural_width(line) / capacity).ceil() as usize).max(1))
        .sum()
}

/// The largest of `sizes` at which the title takes one line, or else two.
pub(super) fn fit_title<const N: usize>(title: &str, width: u32, sizes: [f64; N]) -> (f64, String) {
    let title = plain(title);
    let room = f64::from(width) / 20.0;
    let fits = |text: &str, size: f64| natural_width(text) * 1.03 * size <= room;
    if let Some(size) = sizes.into_iter().find(|size| fits(&title, *size)) {
        return (size, title);
    }
    for size in sizes {
        let best = breaks(&title)
            .map(|at| title.split_at(at))
            .filter(|(first, second)| fits(first, size) && fits(second, size))
            .min_by_key(|(first, second)| first.len().abs_diff(second.len()));
        if let Some((first, second)) = best {
            return (size, format!("{}\n{second}", first.trim_end()));
        }
    }
    (sizes[N - 1], title)
}

/// Where a title can be broken without tearing words or dates apart.
fn breaks(title: &str) -> impl Iterator<Item = usize> {
    title.char_indices().filter_map(|(i, c)| {
        let at = i + c.len_utf8();
        let next = title[at..].chars().next()?;
        let good = match c {
            ' ' => !"年月日号个次项".contains(next),
            '：' | '，' | '、' | '；' | '？' | '！' | '—' => !"—”》）".contains(next),
            _ => "（《".contains(next),
        };
        good.then_some(at)
    })
}

/// Width in em of the longest line, with the space Word adds between Chinese
/// and Latin text.
pub(super) fn natural_width(text: &str) -> f64 {
    plain(text)
        .split('\n')
        .map(|line| {
            let wide: Vec<bool> = line.chars().map(|c| c as u32 >= 0x2E80).collect();
            let seams = wide.windows(2).filter(|pair| pair[0] != pair[1]).count();
            em_width(line) + seams as f64 * 0.25
        })
        .fold(0.0, f64::max)
}

/// Shares `total` out so that short columns stay on one line and only
/// the long ones wrap.
pub(super) fn column_widths(needs: &[f64], total: f64) -> Vec<f64> {
    let sum: f64 = needs.iter().sum();
    if sum <= total {
        needs.iter().map(|n| n * total / sum).collect()
    } else {
        let mut widths = vec![0.0; needs.len()];
        let mut open: Vec<usize> = (0..needs.len()).collect();
        let mut left = total;
        loop {
            let share = left / open.len() as f64;
            let (fits, rest): (Vec<usize>, Vec<usize>) =
                open.iter().partition(|&&c| needs[c] <= share);
            for &c in &fits {
                widths[c] = needs[c];
                left -= needs[c];
            }
            open = rest;
            if fits.is_empty() || open.is_empty() {
                break;
            }
        }
        let weight: f64 = open.iter().map(|&c| needs[c].sqrt()).sum();
        for &c in &open {
            widths[c] = left * needs[c].sqrt() / weight;
        }
        widths
    }
}

/// The items as terms with their explanations, if every one opens with a term.
pub(super) fn definitions(items: &[String]) -> Option<Vec<(&str, &str)>> {
    let terms: Option<Vec<_>> = items.iter().map(|item| definition(item)).collect();
    terms.filter(|terms| terms.len() > 1)
}

/// The items with such terms marked bold.
pub(super) fn bold_terms(items: &[String]) -> Vec<String> {
    let Some(terms) = definitions(items) else {
        return items.to_vec();
    };
    items
        .iter()
        .zip(terms)
        .map(|(item, (term, rest))| {
            let indent = " ".repeat(item.len() - item.trim_start_matches(' ').len());
            let chinese = item.chars().any(is_chinese);
            let colon = if chinese { "：" } else { ": " };
            format!("{indent}**{term}{colon}**{rest}")
        })
        .collect()
}

/// Splits `term：rest`, where the term may be marked bold.
fn definition(item: &str) -> Option<(&str, &str)> {
    let item = item.trim();
    let (term, rest) = if let Some(bold) = item.strip_prefix("**") {
        let (term, rest) = bold.split_once("**")?;
        match term.strip_suffix(['：', ':']) {
            Some(term) => (term, rest),
            None => {
                let mut marks = ["：", ":", "——", "—", "–"].into_iter();
                (term, marks.find_map(|m| rest.trim_start().strip_prefix(m))?)
            }
        }
    } else {
        let (at, colon) = item
            .char_indices()
            .find(|(i, c)| *c == '：' || (*c == ':' && item[i + 1..].starts_with(' ')))?;
        (&item[..at], &item[at + colon.len_utf8()..])
    };
    let (term, rest) = (term.trim(), rest.trim());
    let short = !term.is_empty() && em_width(term) <= 22.0;
    (short && !rest.is_empty() && !term.contains(['*', '`', '['])).then_some((term, rest))
}

/// Whether a cell reads as a figure, so its column is right-aligned.
pub(super) fn is_figure(value: &str) -> bool {
    let value = value.trim();
    value.chars().any(|c| c.is_ascii_digit())
        && value.chars().count() <= 16
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || "+-−.,%$¥€£×xKMBT~≈* /亿万元倍".contains(c))
}

/// Splits a hand-written ordinal such as "三、", "3.1 " or "第二章 " off a
/// heading.
pub(super) fn ordinal(heading: &str) -> Option<(&str, &str)> {
    const CHINESE: &str = "一二三四五六七八九十百";
    let from = |at: usize| {
        let rest = heading[at..].trim_start();
        (!rest.is_empty()).then(|| (heading[..at].trim_end(), rest))
    };
    if let Some(rest) = heading.strip_prefix('第') {
        let at = rest.find(['章', '节', '篇', '部'])?;
        let counted = !rest[..at].is_empty()
            && rest[..at]
                .chars()
                .all(|c| CHINESE.contains(c) || c.is_ascii_digit());
        let end = at + '第'.len_utf8() + '章'.len_utf8();
        return counted.then(|| from(end + usize::from(rest[at..].starts_with("部分")) * 3))?;
    }
    let count = |set: fn(char) -> bool| heading.len() - heading.trim_start_matches(set).len();
    let at = count(|c| CHINESE.contains(c));
    if at > 0 {
        return heading[at..]
            .starts_with('、')
            .then(|| from(at + '、'.len_utf8()))?;
    }
    let at = count(|c| c.is_ascii_digit() || c == '.');
    let number = &heading[..at];
    // "8 月" and "2026 年" are dates, so a bare number needs a mark.
    let marked = number.ends_with('.') || heading[at..].starts_with(['、', '\u{3000}']);
    let nested = number.contains('.') && heading[at..].starts_with([' ', '\u{3000}']);
    let short = number.split('.').all(|part| part.len() <= 2);
    if at == 0 || !short || !(marked || nested) {
        return None;
    }
    from(at + usize::from(heading[at..].starts_with('、')) * '、'.len_utf8())
}

#[derive(Default)]
pub(super) struct Rels(Vec<String>);

impl Rels {
    pub(super) fn add(&mut self, kind: &str, target: &str) -> String {
        self.push(kind, target, "")
    }
    pub(super) fn external(&mut self, kind: &str, target: &str) -> String {
        self.push(kind, target, r#" TargetMode="External""#)
    }
    fn push(&mut self, kind: &str, target: &str, mode: &str) -> String {
        let id = format!("rId{}", self.0.len() + 1);
        self.0.push(format!(
            r#"<Relationship Id="{id}" Type="{NS_R}/{kind}" Target="{}"{mode}/>"#,
            esc(target)
        ));
        id
    }
    pub(super) fn xml(&self) -> String {
        format!(
            r#"{XML_HEAD}<Relationships xmlns="{NS_RELS}">{}</Relationships>"#,
            self.0.concat()
        )
    }
}

/// An OPC package being written.
pub(super) struct Package {
    zip: ZipWriter<Cursor<Vec<u8>>>,
    overrides: String,
}

impl Package {
    pub(super) fn new() -> Self {
        Self {
            zip: ZipWriter::new(Cursor::new(Vec::new())),
            overrides: String::new(),
        }
    }

    pub(super) fn add(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        self.zip.start_file(name, options)?;
        self.zip.write_all(bytes)?;
        Ok(())
    }

    /// Adds a part whose content type is
    /// `application/vnd.openxmlformats-officedocument.{kind}+xml`.
    pub(super) fn part(&mut self, name: &str, kind: &str, xml: &str) -> Result<()> {
        self.overrides.push_str(&format!(
            r#"<Override PartName="/{name}" ContentType="application/vnd.openxmlformats-officedocument.{kind}+xml"/>"#
        ));
        self.add(name, xml.as_bytes())
    }

    pub(super) fn finish(mut self, title: &str, author: &str) -> Result<Vec<u8>> {
        let mut root = Rels::default();
        let main = if self.overrides.contains("/ppt/presentation.xml") {
            "ppt/presentation.xml"
        } else {
            "word/document.xml"
        };
        root.add("officeDocument", main);
        let core = format!(
            r#"{XML_HEAD}<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{}</dc:title><dc:creator>{}</dc:creator></cp:coreProperties>"#,
            esc(title),
            esc(author)
        );
        let root = root.xml().replace(
            "</Relationships>",
            r#"<Relationship Id="rIdCore" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
        );
        self.add("_rels/.rels", root.as_bytes())?;
        self.add("docProps/core.xml", core.as_bytes())?;
        let types = format!(
            r#"{XML_HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/><Default Extension="png" ContentType="image/png"/><Default Extension="emf" ContentType="image/x-emf"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>{}</Types>"#,
            self.overrides
        );
        self.add("[Content_Types].xml", types.as_bytes())?;
        Ok(self.zip.finish()?.into_inner())
    }
}

/// The document theme, so Office's own color and font pickers match.
pub(super) fn theme_xml(theme: Theme) -> String {
    let color =
        |name: &str, value: &str| format!(r#"<a:{name}><a:srgbClr val="{value}"/></a:{name}>"#);
    let series = theme.series;
    let colors = [
        color("dk1", theme.ink),
        color("lt1", theme.paper),
        color("dk2", theme.dark),
        color("lt2", theme.tint),
        color("accent1", series[0]),
        color("accent2", series[1]),
        color("accent3", series[2]),
        color("accent4", series[3]),
        color("accent5", series[4]),
        color("accent6", series[5]),
        color("hlink", theme.accent),
        color("folHlink", theme.accent),
    ]
    .concat();
    let font = |(latin, east_asia): (&str, &str)| {
        format!(r#"<a:latin typeface="{latin}"/><a:ea typeface="{east_asia}"/><a:cs typeface=""/>"#)
    };
    let (major, minor) = (
        font(theme.display_fonts()),
        font((LATIN_FONT, EAST_ASIA_FONT)),
    );
    let fill = r#"<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>"#.repeat(3);
    let line =
        r#"<a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln>"#.repeat(3);
    let effect = "<a:effectStyle><a:effectLst/></a:effectStyle>".repeat(3);
    format!(
        r#"{XML_HEAD}<a:theme xmlns:a="{NS_A}" name="Harness"><a:themeElements><a:clrScheme name="Harness">{colors}</a:clrScheme><a:fontScheme name="Harness"><a:majorFont>{major}</a:majorFont><a:minorFont>{minor}</a:minorFont></a:fontScheme><a:fmtScheme name="Harness"><a:fillStyleLst>{fill}</a:fillStyleLst><a:lnStyleLst>{line}</a:lnStyleLst><a:effectStyleLst>{effect}</a:effectStyleLst><a:bgFillStyleLst>{fill}</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_titles_break_between_words() {
        let fit = |title: &str| fit_title(title, 8400, [46.0, 38.0, 30.0]);
        assert_eq!(fit("年度报告"), (46.0, "年度报告".into()));
        assert_eq!(
            fit("DeepSeek 2026 年架构变更梳理"),
            (38.0, "DeepSeek\n2026 年架构变更梳理".into())
        );
        assert_eq!(fit(&"长".repeat(40)).0, 30.0);
    }

    #[test]
    fn lists_of_terms_are_recognized() {
        let items = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let marked = items(&["**样式**：真实样式", "**配色：**保持一致", "图表：可以编辑"]);
        assert_eq!(
            definitions(&marked).unwrap(),
            [
                ("样式", "真实样式"),
                ("配色", "保持一致"),
                ("图表", "可以编辑")
            ]
        );
        assert_eq!(bold_terms(&marked)[2], "**图表：**可以编辑");
        for other in [
            &["样式：真实样式", "没有术语的一条"][..],
            &["见 https://a.b", "见 https://c.d"],
            &["只有一条：说明"],
            &["空的：", "也空："],
        ] {
            assert_eq!(definitions(&items(other)), None, "{other:?}");
        }
    }

    #[test]
    fn ordinals_are_told_from_dates() {
        assert_eq!(ordinal("三、注意力"), Some(("三、", "注意力")));
        assert_eq!(ordinal("3.1 背景"), Some(("3.1", "背景")));
        assert_eq!(ordinal("第二章 方法"), Some(("第二章", "方法")));
        for heading in [
            "8 月 13 日：上线",
            "2026 年总结",
            "一句话结论",
            "第一次改动",
            "3.1",
        ] {
            assert_eq!(ordinal(heading), None, "{heading}");
        }
    }

    #[test]
    fn scripts_are_separated() {
        let split = |text: &str| -> Vec<(bool, String)> { scripts(text) };
        assert_eq!(
            split("V4 预览版——1M"),
            [
                (false, "V4 ".to_string()),
                (true, "预览版——".to_string()),
                (false, "1M".to_string())
            ]
        );
        assert_eq!(split("It’s — fine"), [(false, "It’s — fine".to_string())]);
    }

    #[test]
    fn inline_markup_is_resolved() {
        let parts = spans("a **b** `c*` [d](https://e.f) **open [x](file:///y)");
        let shown: String = parts.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(shown, "a b c* d **open [x](file:///y)");
        assert!(parts.iter().any(|s| s.bold && s.text == "b"));
        assert!(parts.iter().any(|s| s.code && s.text == "c*"));
        assert!(
            parts
                .iter()
                .any(|s| s.link.as_deref() == Some("https://e.f"))
        );
    }
}
