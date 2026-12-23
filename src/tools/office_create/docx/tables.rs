//! Data tables: ruled rows, with bars beside columns that compare measurements.

use std::io::Write;

use anyhow::{Result, ensure};
use flate2::{Compression, Crc, write::ZlibEncoder};

use super::super::ooxml::*;
use super::markup::*;
use super::{Above, SMALL, TEXT_W, Writer};

const MAX_ROWS: usize = 500;
/// Space between columns.
const GUTTER: u32 = 260;
/// Height of the bars, about that of the figures beside them.
const BAR: u32 = 116;

/// The lengths of a column's bars as shares of the room they have; a value
/// without one is missing or off the scale.
type Bars = Vec<Option<f64>>;

impl Writer {
    pub(super) fn data_table(
        &mut self,
        headers: &[String],
        rows: &[Vec<String>],
        caption: Option<&str>,
    ) -> Result<()> {
        ensure!(
            (1..=8).contains(&headers.len()),
            "a table needs 1–8 columns"
        );
        ensure!(
            rows.len() <= MAX_ROWS,
            "a table holds at most {MAX_ROWS} rows"
        );
        ensure!(
            rows.iter().all(|r| r.len() == headers.len()),
            "every table row needs one cell per header"
        );
        if let Some(caption) = caption {
            self.caption(caption);
        }
        self.above = Above::Nothing;
        let Theme {
            dark, muted, rule, ..
        } = self.theme;
        let bars = bars(headers, rows);
        let (widths, spans) = columns(headers, rows, bars.is_some());
        let last = headers.len() - 1;
        let numeric: Vec<bool> = (0..headers.len())
            .map(|c| {
                let figures = rows.iter().filter(|r| is_figure(&r[c])).count();
                let rest = rows.iter().all(|r| is_figure(&r[c]) || is_blank(&r[c]));
                bars.is_none() && c > 0 && figures > 0 && rest
            })
            .collect();
        let place = |c: usize, keep: bool| {
            let right = if c == last { 0 } else { GUTTER };
            let place = para("TableText").space(80, 80).indent(0, right).keep(keep);
            if numeric[c] {
                place.align("right")
            } else {
                place
            }
        };

        let head = headers.iter().enumerate().map(|(c, header)| {
            let look = run(9.0).color(muted).bold();
            let text = self.text(place(c, true), look, header);
            cell(text).span(spans[c]).bottom(8, dark).align("bottom")
        });
        let mut lines = vec![row(head.collect()).header()];
        // Names stand out unless they are whole sentences.
        let names = rows.iter().map(|r| natural_width(&r[0]));
        let named = headers.len() > 1 && names.fold(0.0, f64::max) <= 22.0;
        for (i, values) in rows.iter().enumerate() {
            let end = i + 1 == rows.len();
            // Only a short table moves to the next page whole; a longer one
            // leaves no single row behind.
            let keep = !end && (rows.len() <= 4 || i == 0 || i + 2 == rows.len());
            let ruled = |cell: Cell| {
                if end {
                    cell.bottom(6, dark)
                } else {
                    cell.bottom(4, rule)
                }
            };
            let mut cells = Vec::new();
            for (c, value) in values.iter().enumerate() {
                let look = match () {
                    () if is_blank(value) => run(SMALL).color(muted),
                    () if c == 0 && named => run(SMALL).color(dark).bold(),
                    () => run(SMALL),
                };
                match &bars {
                    Some(bars) if c > 0 => {
                        let figure = para("TableText").space(80, 80).align("right").keep(keep);
                        let text = self.text(figure, look.color(dark), value);
                        cells.push(ruled(cell(text)));
                        let width = widths[2 * c];
                        let bar = self.bar(c - 1, bars[c - 1][i], width - GUTTER - 160)?;
                        let place = para("Bar").indent(160, 0).keep(keep);
                        cells.push(ruled(cell(place.xml(&bar)).align("center")));
                    }
                    _ => {
                        let text = self.text(place(c, keep), look, value);
                        cells.push(ruled(cell(text)));
                    }
                }
            }
            lines.push(row(cells));
        }
        self.table(&widths, lines);
        Ok(())
    }

    /// A bar on a light track.
    fn bar(&mut self, column: usize, share: Option<f64>, room: u32) -> Result<String> {
        let Some(share) = share else {
            return Ok(String::new());
        };
        let Theme {
            accent,
            series,
            soft,
            tint,
            ..
        } = self.theme;
        let color = [accent, series[5], soft][column];
        let filled = ((share * f64::from(room)) as u32).clamp(20, room);
        let mut out = String::new();
        for (color, width) in [(color, filled), (tint, room - filled)] {
            if width > 0 {
                let rel = self.swatch(color)?;
                let bar = picture(self.drawing(), &rel, width, BAR);
                out.push_str(&format!("<w:r>{bar}</w:r>"));
            }
        }
        Ok(out)
    }

    /// The relationship of a one-pixel picture, stretched to draw a bar.
    fn swatch(&mut self, color: &'static str) -> Result<String> {
        if let Some((_, rel)) = self.swatches.iter().find(|(c, _)| *c == color) {
            return Ok(rel.clone());
        }
        let name = format!("media/{color}.png");
        self.package.add(&format!("word/{name}"), &pixel(color)?)?;
        let rel = self.rels.add("image", &name);
        self.swatches.push((color, rel.clone()));
        Ok(rel)
    }
}

/// A PNG of one pixel.
fn pixel(color: &str) -> Result<Vec<u8>> {
    let rgb = u32::from_str_radix(color, 16)?.to_be_bytes();
    let mut data = ZlibEncoder::new(Vec::new(), Compression::default());
    data.write_all(&[0, rgb[1], rgb[2], rgb[3]])?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let header = [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0];
    for (kind, body) in [
        (b"IHDR", header.to_vec()),
        (b"IDAT", data.finish()?),
        (b"IEND", Vec::new()),
    ] {
        let mut crc = Crc::new();
        crc.update(kind);
        crc.update(&body);
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(&body);
        out.extend(crc.sum().to_be_bytes());
    }
    Ok(out)
}

fn is_blank(value: &str) -> bool {
    matches!(value.trim(), "" | "—" | "–" | "-" | "/" | "N/A" | "n/a")
}

/// Grid columns, and how many of them each column of the table takes: one
/// with bars has its figures and the bars side by side.
fn columns(headers: &[String], rows: &[Vec<String>], bars: bool) -> (Vec<u32>, Vec<usize>) {
    const EM: f64 = SMALL * 20.0;
    let count = headers.len();
    let longest = |c: usize| {
        let widths = rows.iter().map(|r| natural_width(&r[c]));
        widths.fold(0.0, f64::max)
    };
    if !bars {
        let needs: Vec<f64> = (0..count)
            .map(|c| {
                let gutter = if c + 1 == count { 0 } else { GUTTER };
                let longest = longest(c).max(natural_width(&headers[c]));
                (longest.max(3.0) + 0.6) * EM + f64::from(gutter)
            })
            .collect();
        let widths = column_widths(&needs, f64::from(TEXT_W));
        return (widths.iter().map(|w| *w as u32).collect(), vec![1; count]);
    }
    let name = (longest(0).max(natural_width(&headers[0])) + 0.6) * EM + f64::from(GUTTER);
    let name = (name as u32).clamp(TEXT_W / 5, TEXT_W * 2 / 5);
    let room = (TEXT_W - name) / (count as u32 - 1);
    let mut widths = vec![name];
    let mut spans = vec![1];
    for c in 1..count {
        let figure = ((longest(c) + 0.5) * EM) as u32;
        widths.extend([figure, room - figure]);
        spans.push(2);
    }
    (widths, spans)
}

/// Bars for every column after the first, if all of these hold measurements.
fn bars(headers: &[String], rows: &[Vec<String>]) -> Option<Vec<Bars>> {
    if !(2..=4).contains(&headers.len()) || !(3..=16).contains(&rows.len()) {
        return None;
    }
    let columns: Vec<Vec<Option<(f64, String)>>> = (1..headers.len())
        .map(|c| measurements(&headers[c], rows.iter().map(|r| r[c].as_str())))
        .collect::<Option<_>>()?;
    let mut tops: Vec<f64> = columns.iter().map(|c| scale(c)).collect();
    // Columns of one unit and size can be compared with each other.
    let units = columns.iter().flatten().flatten().map(|(_, unit)| unit);
    let alike = units.clone().zip(units.skip(1)).all(|(a, b)| a == b);
    let highest = tops.iter().copied().fold(0.0, f64::max);
    if alike && tops.iter().all(|top| top * 5.0 >= highest) {
        tops.fill(highest);
    }
    let share = |value: &Option<(f64, String)>, top: f64| {
        let (value, _) = value.as_ref()?;
        (*value <= top).then(|| value / top)
    };
    Some(
        columns
            .iter()
            .zip(tops)
            .map(|(column, top)| column.iter().map(|v| share(v, top)).collect())
            .collect(),
    )
}

/// The values of a column with their units, or nothing if they do not measure
/// one thing.
fn measurements<'a>(
    header: &str,
    values: impl Iterator<Item = &'a str>,
) -> Option<Vec<Option<(f64, String)>>> {
    const LABELS: [&str; 10] = [
        "版本", "年份", "排名", "名次", "序号", "编号", "version", "year", "rank", "id",
    ];
    let header = plain(header).to_lowercase();
    if LABELS.iter().any(|label| header.trim() == *label) {
        return None;
    }
    let mut out = Vec::new();
    for value in values {
        out.push(if is_blank(value) {
            None
        } else {
            Some(measurement(&plain(value))?)
        });
    }
    let numbers: Vec<f64> = out.iter().flatten().map(|(value, _)| *value).collect();
    let units = || out.iter().flatten().map(|(_, unit)| unit);
    let one_unit = units().zip(units().skip(1)).all(|(a, b)| a == b);
    let counted = numbers.iter().zip(1..).all(|(v, i)| *v == f64::from(i));
    let years = numbers.iter().all(|v| (1900.0..=2100.0).contains(v));
    let varied = numbers.iter().any(|v| *v != numbers[0]);
    let enough = numbers.len() >= 3 && numbers.len() * 3 >= out.len() * 2;
    (enough && one_unit && varied && !counted && !years).then_some(out)
}

/// "83.3%" as 83.3 and "%". Signed values are changes, which a bar from zero
/// would misrepresent.
fn measurement(value: &str) -> Option<(f64, String)> {
    let value = value.trim().trim_end_matches('*');
    let start = value.find(|c: char| c.is_ascii_digit())?;
    let (currency, number) = value.split_at(start);
    let end = number
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(number.len());
    let (number, unit) = number.split_at(end);
    let (currency, unit) = (currency.trim(), unit.trim());
    let known = matches!(currency, "" | "$" | "¥" | "€" | "£");
    let dated = unit.contains(|c: char| c.is_ascii_digit() || "年月日号季:：".contains(c));
    if !known || dated || unit.chars().count() > 6 {
        return None;
    }
    let number = number.replace(',', "").parse().ok()?;
    Some((number, format!("{currency}{unit}")))
}

/// The value at the end of the scale: 100 for scores and percentages, even if a
/// few values of another kind go beyond it, otherwise the highest value.
fn scale(column: &[Option<(f64, String)>]) -> f64 {
    let values: Vec<f64> = column.iter().flatten().map(|(value, _)| *value).collect();
    let scores = values.iter().copied().filter(|v| *v <= 100.0);
    let mut units = column.iter().flatten().map(|(_, unit)| unit.as_str());
    let hundred = units.all(|unit| unit.is_empty() || unit == "%")
        && scores.clone().count() * 10 >= values.len() * 7
        && scores.fold(0.0, f64::max) > 50.0;
    if hundred {
        100.0
    } else {
        values.iter().copied().fold(0.0, f64::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(header: &str, values: &[&str]) -> Option<Vec<Bars>> {
        let headers = ["Name".to_string(), header.to_string()];
        let rows: Vec<_> = values
            .iter()
            .map(|v| vec!["x".to_string(), v.to_string()])
            .collect();
        bars(&headers, &rows)
    }

    #[test]
    fn scores_get_bars_on_a_scale_of_one_hundred() {
        let bars = read("Score", &["90", "3471", "45*", "80", "—"]).unwrap();
        assert_eq!(
            bars,
            [[Some(0.9), None, Some(0.45), Some(0.8), None].to_vec()]
        );
        let bars = read("Latency", &["120 ms", "60 ms", "30 ms"]).unwrap();
        assert_eq!(bars, [[Some(1.0), Some(0.5), Some(0.25)].to_vec()]);
    }

    #[test]
    fn labels_and_mixed_columns_get_no_bars() {
        for (header, values) in [
            ("Rank", ["9", "4", "7"]),
            ("Place", ["1", "2", "3"]),
            ("Since", ["2024", "2025", "2026"]),
            ("Date", ["4 月 24 日", "7 月 31 日", "8 月 13 日"]),
            ("Change", ["+3", "-2", "+5"]),
            ("Size", ["3 GB", "4 MB", "5 KB"]),
            ("Version", ["4.1", "3.2", "2.0"]),
            ("Note", ["8 / 16", "fast", "—"]),
            ("Same", ["5", "5", "5"]),
        ] {
            assert!(read(header, &values).is_none(), "{header}");
        }
    }

    #[test]
    fn comparable_columns_share_a_scale() {
        let headers = ["Name", "New", "Old"].map(String::from);
        let rows = [["a", "80", "40"], ["b", "20", "10"], ["c", "60", "30"]]
            .map(|row| row.map(String::from).to_vec());
        let bars = bars(&headers, &rows).unwrap();
        assert_eq!(bars[1], [Some(0.4), Some(0.1), Some(0.3)]);
    }
}
