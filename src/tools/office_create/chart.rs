//! Native, editable DrawingML charts with their data embedded as a workbook.

use anyhow::{Result, anyhow, ensure};
use rust_xlsxwriter::Workbook;
use serde::Deserialize;

use super::emf::{Align, Emf, Point, text_width};
use super::ooxml::{NS_A, NS_R, Package, Rels, Theme, WHITE, XML_HEAD, advance, esc};

const MAX_CATEGORIES: usize = 60;
const MAX_SERIES: usize = 6;
/// Room between two groups of bars and inside a group, in bar widths.
const GAP: f64 = 0.6;
const INNER_GAP: f64 = 0.1;
/// Hole of a doughnut, as a share of its diameter.
const HOLE: f64 = 0.58;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Chart {
    kind: Kind,
    categories: Vec<String>,
    series: Vec<Series>,
    /// The slices are explained beside the chart, so it needs no legend.
    #[serde(skip)]
    pub(super) explained: bool,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Column,
    Bar,
    Line,
    Pie,
    Doughnut,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Series {
    name: String,
    values: Vec<Option<f64>>,
}

impl Chart {
    pub(super) fn is_round(&self) -> bool {
        matches!(self.kind, Kind::Pie | Kind::Doughnut)
    }

    pub(super) fn is_bar(&self) -> bool {
        self.kind == Kind::Bar
    }

    /// The number of bars, columns or points.
    pub(super) fn marks(&self) -> usize {
        self.categories.len() * self.series.len()
    }

    /// Values are written next to their marks, unless these are too many.
    fn is_labelled(&self) -> bool {
        self.is_round() || self.marks() <= 16
    }

    fn has_legend(&self) -> bool {
        !self.explained && (self.is_round() || self.series.len() > 1)
    }

    /// The slices of a pie or doughnut with their shares of the whole.
    pub(super) fn shares(&self) -> Vec<(&str, f64)> {
        let values = self.series.first().map_or(&[][..], |s| &s.values);
        let value = |v: &Option<f64>| v.unwrap_or(0.0).abs();
        let total = values.iter().map(value).sum::<f64>().max(f64::MIN_POSITIVE);
        let names = self.categories.iter().map(String::as_str);
        names.zip(values.iter().map(|v| value(v) / total)).collect()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_CATEGORIES).contains(&self.categories.len()),
            "chart.categories needs 1–{MAX_CATEGORIES} entries"
        );
        ensure!(
            (1..=MAX_SERIES).contains(&self.series.len()),
            "chart.series needs 1–{MAX_SERIES} entries"
        );
        ensure!(
            !self.is_round() || self.series.len() == 1,
            "a pie or doughnut chart takes exactly one series"
        );
        for series in &self.series {
            ensure!(
                series.values.len() == self.categories.len(),
                "chart series {:?} has {} values for {} categories",
                series.name,
                series.values.len(),
                self.categories.len()
            );
        }
        Ok(())
    }

    fn workbook(&self) -> Result<Vec<u8>> {
        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        let fail = |e| anyhow!("chart data: {e}");
        for (row, category) in self.categories.iter().enumerate() {
            sheet
                .write_string(row as u32 + 1, 0, category)
                .map_err(fail)?;
        }
        for (i, series) in self.series.iter().enumerate() {
            let column = i as u16 + 1;
            sheet.write_string(0, column, &series.name).map_err(fail)?;
            for (row, value) in series.values.iter().enumerate() {
                if let Some(value) = value {
                    sheet
                        .write_number(row as u32 + 1, column, *value)
                        .map_err(fail)?;
                }
            }
        }
        workbook.save_to_buffer().map_err(fail)
    }

    /// Writes `{dir}/charts/chart{index}.xml` and its embedded data.
    pub(super) fn write(
        &self,
        package: &mut Package,
        dir: &str,
        index: usize,
        theme: Theme,
        points: f64,
    ) -> Result<()> {
        self.validate()?;
        let embedding = format!("Microsoft_Excel_Worksheet{index}.xlsx");
        package.add(&format!("{dir}/embeddings/{embedding}"), &self.workbook()?)?;
        let mut rels = Rels::default();
        let data = rels.add("package", &format!("../embeddings/{embedding}"));
        package.add(
            &format!("{dir}/charts/_rels/chart{index}.xml.rels"),
            rels.xml().as_bytes(),
        )?;
        package.part(
            &format!("{dir}/charts/chart{index}.xml"),
            "drawingml.chart",
            &self.xml(theme, &data, (points * 100.0) as u32),
        )
    }

    /// The chart as a metafile of the given size in twentieths of a point, for
    /// viewers that show no native charts. Text is `size` points.
    pub(super) fn picture(&self, theme: Theme, width: f64, height: f64, size: f64) -> Vec<u8> {
        let mut sketch = Sketch {
            emf: Emf::new(width, height),
            theme,
            size,
            em: size * 20.0,
        };
        if self.is_round() {
            self.draw_round(&mut sketch, width, height);
            return sketch.emf.finish();
        }
        let mut top = 0.0;
        if self.has_legend() {
            let names = self.series.iter().map(|s| s.name.as_str());
            sketch.legend(names, width);
            top = 2.0 * sketch.em;
        }
        match self.kind {
            Kind::Bar => self.draw_bars(&mut sketch, top, width, height),
            _ => self.draw_columns(&mut sketch, top, width, height),
        }
        sketch.emf.finish()
    }

    /// The lowest and highest value, with the zero line in between.
    fn range(&self) -> (f64, f64) {
        let values = || self.series.iter().flat_map(|s| &s.values).flatten();
        let low = values().copied().fold(0.0, f64::min);
        let high = values().copied().fold(0.0, f64::max);
        (low, if high > low { high } else { low + 1.0 })
    }

    /// Columns or lines over a horizontal axis.
    fn draw_columns(&self, sketch: &mut Sketch, top: f64, width: f64, height: f64) {
        let (em, theme) = (sketch.em, sketch.theme);
        let (mut low, mut high) = self.range();
        let mut left = 0.0;
        let mut ticks = Vec::new();
        if !self.is_labelled() {
            let step = tick(high - low);
            low = (low / step).floor() * step;
            high = (high / step).ceil() * step;
            let count = ((high - low) / step).round() as usize;
            ticks.extend((0..=count).map(|i| low + i as f64 * step));
            let widest = ticks.iter().map(|t| text_width(&tidy(*t), em));
            left = widest.fold(0.0, f64::max) + 0.7 * em;
        }
        let slot = (width - left) / self.categories.len() as f64;
        // Lines tolerate skipped names; columns get them on up to two lines.
        let longest = self.categories.iter().map(|c| text_width(c, em));
        let stride = match self.kind {
            Kind::Line => (longest.fold(0.0, f64::max) * 1.1 / slot).ceil().max(1.0) as usize,
            _ => 1,
        };
        let names: Vec<_> = self
            .categories
            .iter()
            .map(|c| wrap(c, slot * stride as f64 * 0.94 / em, 2))
            .collect();
        let lines = names.iter().map(Vec::len).max().unwrap_or(1) as f64;
        // Headroom for the topmost label, then the names under the plot.
        let (top, bottom) = (top + 1.6 * em, height - (0.6 + 1.3 * lines) * em);
        let y = |value: f64| bottom - (value - low) / (high - low) * (bottom - top);
        for value in ticks {
            let at = y(value);
            sketch.rule((left, at), (width, at), theme.rule);
            let place = (left - 0.7 * em, at + 0.35 * em);
            sketch.text(place, Align::Right, theme.muted, &tidy(value));
        }
        let center = |category: usize| left + (category as f64 + 0.5) * slot;
        let count = self.series.len() as f64;
        let bar = slot / (count + INNER_GAP * (count - 1.0) + GAP);
        for (i, series) in self.series.iter().enumerate() {
            let color = theme.series[i];
            if self.kind == Kind::Line {
                let points: Vec<Option<Point>> = series
                    .values
                    .iter()
                    .enumerate()
                    .map(|(c, v)| v.map(|v| (center(c), y(v))))
                    .collect();
                for stretch in points.split(Option::is_none) {
                    let stretch: Vec<Point> = stretch.iter().flatten().copied().collect();
                    if stretch.len() > 1 {
                        sketch.emf.line(&stretch, 45.0, color);
                    }
                    for point in stretch {
                        sketch.emf.dot(point, 55.0, color);
                    }
                }
            }
            for (c, value) in series.values.iter().enumerate() {
                let Some(value) = *value else { continue };
                let mut x = center(c);
                if self.kind != Kind::Line {
                    let offset = i as f64 * (1.0 + INNER_GAP) - (slot / bar - GAP) / 2.0;
                    let (from, to) = (y(value.max(0.0)), y(value.min(0.0)));
                    sketch
                        .emf
                        .rect(x + offset * bar, from, bar, to - from, color);
                    x += (offset + 0.5) * bar;
                }
                if self.is_labelled() {
                    let at = (x, y(value.max(0.0)) - 0.5 * em);
                    sketch.value(at, Align::Center, &value.to_string());
                }
            }
        }
        sketch.rule((left, y(0.0)), (width, y(0.0)), theme.muted);
        for (c, name) in names.iter().enumerate().step_by(stride) {
            for (l, line) in name.iter().enumerate() {
                let at = (center(c), bottom + (1.5 + 1.3 * l as f64) * em);
                sketch.text(at, Align::Center, theme.muted, line);
            }
        }
    }

    /// Horizontal bars, the first category on top.
    fn draw_bars(&self, sketch: &mut Sketch, top: f64, width: f64, height: f64) {
        let (em, theme) = (sketch.em, sketch.theme);
        let (low, high) = self.range();
        let longest = self.categories.iter().map(|c| text_width(c, em));
        let names = longest.fold(0.0, f64::max).min(width * 0.34);
        let left = names + 0.8 * em;
        // Room for the value behind the longest bar.
        let right = width - 3.6 * em;
        let x = |value: f64| left + (value - low) / (high - low) * (right - left);
        let slot = (height - top) / self.categories.len() as f64;
        let count = self.series.len() as f64;
        let bar = slot / (count + INNER_GAP * (count - 1.0) + GAP);
        for (c, category) in self.categories.iter().enumerate() {
            let middle = top + (c as f64 + 0.5) * slot;
            let lines = wrap(category, names / em, 2);
            for (l, line) in lines.iter().enumerate() {
                let drop = l as f64 - (lines.len() - 1) as f64 / 2.0;
                let at = (names, middle + (0.35 + 1.2 * drop) * em);
                sketch.text(at, Align::Right, theme.ink, line);
            }
            for (i, series) in self.series.iter().enumerate() {
                let Some(value) = series.values[c] else {
                    continue;
                };
                let offset = i as f64 * (1.0 + INNER_GAP) - (slot / bar - GAP) / 2.0;
                let y = middle + offset * bar;
                let (from, to) = (x(value.min(0.0)), x(value.max(0.0)));
                sketch.emf.rect(from, y, to - from, bar, theme.series[i]);
                let at = (to + 0.5 * em, y + bar / 2.0 + 0.35 * em);
                sketch.value(at, Align::Left, &value.to_string());
            }
        }
    }

    /// A pie or doughnut with its legend on the right.
    fn draw_round(&self, sketch: &mut Sketch, width: f64, height: f64) {
        let (em, theme) = (sketch.em, sketch.theme);
        let shares = self.shares();
        let radius = height.min(width) / 2.0;
        let longest = self.categories.iter().map(|c| text_width(c, em));
        let (gap, legend) = if self.has_legend() {
            let names = longest.fold(0.0, f64::max).min(width * 0.45);
            (3.0 * em, names + 1.6 * em)
        } else {
            (0.0, 0.0)
        };
        let left = (width - 2.0 * radius - gap - legend) / 2.0;
        let center = (left + radius, radius);
        let hole = if self.kind == Kind::Doughnut {
            HOLE
        } else {
            0.0
        };
        let at = |turn: f64, reach: f64| {
            let (sin, cos) = (turn * std::f64::consts::TAU).sin_cos();
            (center.0 + sin * reach, center.1 - cos * reach)
        };
        let mut turn = 0.0;
        for (i, (_, share)) in shares.iter().enumerate() {
            let end = turn + share;
            let steps = (share * 180.0).ceil() as usize + 1;
            let arc = |reach: f64| {
                (0..=steps).map(move |s| at(turn + share * s as f64 / steps as f64, reach))
            };
            let mut outline: Vec<Point> = arc(radius).collect();
            outline.extend(arc(radius * hole).rev());
            let color = theme.series[i % theme.series.len()];
            sketch.emf.polygon(&outline, color);
            if *share >= 0.04 {
                let (x, y) = at((turn + end) / 2.0, radius * (1.0 + hole.max(0.24)) / 2.0);
                let label = format!("{:.0}%", share * 100.0);
                let place = (x, y + 0.35 * em);
                sketch
                    .emf
                    .text(place, Align::Center, sketch.size, true, WHITE, &label);
            }
            turn = end;
        }
        // Thin seams between the slices.
        let mut turn = 0.0;
        for (_, share) in &shares {
            let seam = [at(turn, radius * hole), at(turn, radius)];
            sketch.emf.line(&seam, 30.0, theme.paper);
            turn += share;
        }
        if !self.has_legend() {
            return;
        }
        let x = left + 2.0 * radius + gap;
        let top = radius - self.categories.len() as f64 * 0.8 * em;
        for (i, category) in self.categories.iter().enumerate() {
            let y = top + (i as f64 * 1.6 + 1.15) * em;
            let name = wrap(category, (legend - 1.6 * em) / em + 0.1, 1).concat();
            let color = theme.series[i % theme.series.len()];
            sketch.key((x, y), color, &name);
        }
    }

    fn xml(&self, theme: Theme, data: &str, size: u32) -> String {
        let colors = theme.series;
        let solid = |c: &str| format!(r#"<a:solidFill><a:srgbClr val="{c}"/></a:solidFill>"#);
        let text = |size: u32, color: &str| {
            format!(
                r#"<c:txPr><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="{size}">{}</a:defRPr></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr>"#,
                solid(color)
            )
        };
        let points = self.categories.len();
        let categories: String = self
            .categories
            .iter()
            .enumerate()
            .map(|(i, c)| format!(r#"<c:pt idx="{i}"><c:v>{}</c:v></c:pt>"#, esc(c)))
            .collect();
        let labelled = self.is_labelled();
        let labels = |color: &str, position: &str, percent: bool| {
            format!(
                r#"<c:dLbls><c:spPr><a:noFill/><a:ln><a:noFill/></a:ln></c:spPr>{}{position}<c:showLegendKey val="0"/><c:showVal val="{}"/><c:showCatName val="0"/><c:showSerName val="0"/><c:showPercent val="{}"/><c:showBubbleSize val="0"/></c:dLbls>"#,
                text(size, color),
                u8::from(!percent),
                u8::from(percent)
            )
        };
        let series: String = self
            .series
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let column = (b'B' + i as u8) as char;
                let values: String = s
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(j, v)| v.map(|v| format!(r#"<c:pt idx="{j}"><c:v>{v}</c:v></c:pt>"#)))
                    .collect();
                let color = colors[i % colors.len()];
                let style = match self.kind {
                    Kind::Line => format!(
                        r#"<c:spPr><a:ln w="31750" cap="rnd">{}<a:round/></a:ln></c:spPr><c:marker><c:symbol val="circle"/><c:size val="6"/><c:spPr>{}<a:ln>{}</a:ln></c:spPr></c:marker>"#,
                        solid(color),
                        solid(color),
                        solid(color)
                    ),
                    Kind::Column | Kind::Bar => format!(
                        r#"<c:spPr>{}</c:spPr><c:invertIfNegative val="0"/>"#,
                        solid(color)
                    ),
                    Kind::Pie | Kind::Doughnut => (0..points)
                        .map(|p| {
                            format!(
                                r#"<c:dPt><c:idx val="{p}"/><c:bubble3D val="0"/><c:spPr>{}<a:ln w="19050">{}</a:ln></c:spPr></c:dPt>"#,
                                solid(colors[p % colors.len()]),
                                solid(theme.paper)
                            )
                        })
                        .collect(),
                };
                let smooth = if self.kind == Kind::Line { r#"<c:smooth val="0"/>"# } else { "" };
                format!(
                    r#"<c:ser><c:idx val="{i}"/><c:order val="{i}"/><c:tx><c:strRef><c:f>Sheet1!${column}$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>{}</c:v></c:pt></c:strCache></c:strRef></c:tx>{style}<c:cat><c:strRef><c:f>Sheet1!$A$2:$A${end}</c:f><c:strCache><c:ptCount val="{points}"/>{categories}</c:strCache></c:strRef></c:cat><c:val><c:numRef><c:f>Sheet1!${column}$2:${column}${end}</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="{points}"/>{values}</c:numCache></c:numRef></c:val>{smooth}</c:ser>"#,
                    esc(&s.name),
                    end = points + 1
                )
            })
            .collect();
        let axis_ids = r#"<c:axId val="1001"/><c:axId val="1002"/>"#;
        let plot = match self.kind {
            Kind::Column | Kind::Bar => format!(
                r#"<c:barChart><c:barDir val="{}"/><c:grouping val="clustered"/><c:varyColors val="0"/>{series}{}<c:gapWidth val="{:.0}"/><c:overlap val="-{:.0}"/>{axis_ids}</c:barChart>"#,
                if self.kind == Kind::Bar { "bar" } else { "col" },
                if labelled {
                    labels(theme.ink, r#"<c:dLblPos val="outEnd"/>"#, false)
                } else {
                    String::new()
                },
                GAP * 100.0,
                INNER_GAP * 100.0
            ),
            Kind::Line => format!(
                r#"<c:lineChart><c:grouping val="standard"/><c:varyColors val="0"/>{series}{}<c:marker val="1"/>{axis_ids}</c:lineChart>"#,
                if labelled {
                    labels(theme.ink, r#"<c:dLblPos val="t"/>"#, false)
                } else {
                    String::new()
                }
            ),
            Kind::Pie => format!(
                r#"<c:pieChart><c:varyColors val="1"/>{series}{}<c:firstSliceAng val="0"/></c:pieChart>"#,
                labels(WHITE, "", true)
            ),
            Kind::Doughnut => format!(
                r#"<c:doughnutChart><c:varyColors val="1"/>{series}{}<c:firstSliceAng val="0"/><c:holeSize val="{:.0}"/></c:doughnutChart>"#,
                labels(WHITE, "", true),
                HOLE * 100.0
            ),
        };
        let axes = if self.is_round() {
            String::new()
        } else {
            // A bar chart lists its first category on top.
            let (cat_pos, val_pos, cat_order) = if self.kind == Kind::Bar {
                ("l", "b", "maxMin")
            } else {
                ("b", "l", "minMax")
            };
            let none = "<a:ln><a:noFill/></a:ln>";
            format!(
                r#"<c:catAx><c:axId val="1001"/><c:scaling><c:orientation val="{cat_order}"/></c:scaling><c:delete val="0"/><c:axPos val="{cat_pos}"/><c:numFmt formatCode="General" sourceLinked="0"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="low"/><c:spPr><a:ln w="9525">{}</a:ln></c:spPr>{}<c:crossAx val="1002"/><c:crosses val="autoZero"/><c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/><c:noMultiLvlLbl val="0"/></c:catAx><c:valAx><c:axId val="1002"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="{}"/><c:axPos val="{val_pos}"/>{}<c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/><c:spPr>{none}</c:spPr>{}<c:crossAx val="1001"/><c:crosses val="{}"/><c:crossBetween val="between"/></c:valAx>"#,
                solid(theme.muted),
                text(size, theme.muted),
                u8::from(labelled),
                if labelled {
                    String::new()
                } else {
                    format!(
                        r#"<c:majorGridlines><c:spPr><a:ln w="6350">{}</a:ln></c:spPr></c:majorGridlines>"#,
                        solid(theme.rule)
                    )
                },
                text(size, theme.muted),
                if self.kind == Kind::Bar {
                    "max"
                } else {
                    "autoZero"
                }
            )
        };
        let legend = if self.has_legend() {
            format!(
                r#"<c:legend><c:legendPos val="{}"/><c:overlay val="0"/>{}</c:legend>"#,
                if self.is_round() { "r" } else { "t" },
                text(size, theme.muted)
            )
        } else {
            String::new()
        };
        format!(
            r#"{XML_HEAD}<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="{NS_A}" xmlns:r="{NS_R}"><c:roundedCorners val="0"/><c:chart><c:autoTitleDeleted val="1"/><c:plotArea><c:layout/>{plot}{axes}</c:plotArea>{legend}<c:plotVisOnly val="1"/><c:dispBlanksAs val="gap"/></c:chart><c:spPr><a:noFill/><a:ln><a:noFill/></a:ln></c:spPr>{}<c:externalData r:id="{data}"><c:autoUpdate val="0"/></c:externalData></c:chartSpace>"#,
            text(size, theme.muted)
        )
    }
}

/// A metafile with the text size and colors of one chart.
struct Sketch {
    emf: Emf,
    theme: Theme,
    size: f64,
    /// The text size in twentieths of a point.
    em: f64,
}

impl Sketch {
    fn text(&mut self, at: Point, align: Align, color: &str, text: &str) {
        self.emf.text(at, align, self.size, false, color, text);
    }

    fn value(&mut self, at: Point, align: Align, text: &str) {
        self.text(at, align, self.theme.ink, text);
    }

    fn rule(&mut self, from: Point, to: Point, color: &str) {
        self.emf.line(&[from, to], 10.0, color);
    }

    /// A colored square and a name on the baseline `y`.
    fn key(&mut self, (x, y): Point, color: &str, name: &str) {
        let side = 0.7 * self.em;
        self.emf.rect(x, y - side, side, side, color);
        let at = (x + 1.6 * side, y);
        self.text(at, Align::Left, self.theme.ink, name);
    }

    /// The names of the series centered on the first line.
    fn legend<'a>(&mut self, names: impl Iterator<Item = &'a str> + Clone, width: f64) {
        let step = |name: &str| text_width(name, self.em) + 2.8 * self.em;
        let total = names.clone().map(step).sum::<f64>() - 1.6 * self.em;
        let mut x = ((width - total) / 2.0).max(0.0);
        for (i, name) in names.enumerate() {
            let next = x + text_width(name, self.em) + 2.8 * self.em;
            self.key((x, self.em), self.theme.series[i], name);
            x = next;
        }
    }
}

/// A round step that covers `range` in four to eight intervals.
fn tick(range: f64) -> f64 {
    let raw = range / 5.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 2.5, 5.0]
        .into_iter()
        .map(|step| step * magnitude)
        .find(|step| *step >= raw)
        .unwrap_or(10.0 * magnitude)
}

/// `value` without the noise of binary fractions.
fn tidy(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Breaks `text` into lines of `room` em, cutting it off after `limit` lines.
fn wrap(text: &str, room: f64, limit: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0.0;
    for c in text.chars() {
        let line = lines.len() - 1;
        if used + advance(c) > room && !lines[line].is_empty() {
            if lines.len() == limit {
                lines[line].pop();
                lines[line].push('…');
                break;
            }
            // Words move to the next line whole.
            let word = match lines[line].rfind(' ') {
                Some(space) if c != ' ' => lines[line].split_off(space + 1),
                _ => String::new(),
            };
            used = word.chars().map(advance).sum();
            lines.push(word);
        }
        used += advance(c);
        if let Some(line) = lines.last_mut() {
            line.push(c);
        }
    }
    lines.iter().map(|line| line.trim().to_string()).collect()
}
