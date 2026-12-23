//! A workbook renderer: a titled, ruled report table per sheet with typed
//! columns, totals, data bars, frozen headers, an optional chart and, once a
//! table is long enough to need them, filters.

use anyhow::{Context, Result, anyhow, ensure};
use rust_xlsxwriter::{
    Chart, ChartAxisTickType, ChartDataLabel, ChartDataLabelPosition, ChartFont, ChartFormat,
    ChartLegendPosition, ChartLine, ChartPoint, ChartSolidFill, ChartType,
    ConditionalFormatDataBar, DocProperties, ExcelDateTime, Format, FormatAlign, FormatBorder,
    Formula, Workbook, XlsxError,
};
use serde::Deserialize;
use serde_json::Value;

use super::formula::evaluate;
use super::ooxml::{LATIN_FONT, Theme, WHITE, em_width, is_chinese};

const MAX_SHEETS: usize = 20;
const MAX_ROWS: usize = 5_000;
const MAX_COLUMNS: usize = 50;
const MAX_CELLS: usize = 100_000;
/// A chart with more marks than this has an axis instead of values on them.
const MAX_LABELS: usize = 16;
/// Tables longer than this get filter buttons, which cover part of the header.
const FILTER_ROWS: usize = 15;
const MAX_WIDTH: f64 = 52.0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    title: Option<String>,
    author: Option<String>,
    sheets: Vec<Sheet>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sheet {
    name: String,
    title: Option<String>,
    note: Option<String>,
    columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
    chart: Option<SheetChart>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
    name: String,
    #[serde(default)]
    format: Kind,
    total: Option<Total>,
    #[serde(default)]
    bar: bool,
}

#[derive(Default, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    General,
    Text,
    Integer,
    Decimal,
    Percent,
    Date,
    Cny,
    Usd,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Total {
    Sum,
    Average,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SheetChart {
    kind: String,
    /// Column name for the categories.
    x: String,
    /// Column names plotted as series.
    y: Vec<String>,
}

fn number_format(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::General => None,
        Kind::Text => Some("@"),
        Kind::Integer => Some("#,##0"),
        Kind::Decimal => Some("#,##0.00"),
        Kind::Percent => Some("0.0%"),
        Kind::Date => Some("yyyy-mm-dd"),
        // Quick Look needs the quotes.
        Kind::Cny => Some("\"¥\"#,##0.00"),
        Kind::Usd => Some("\"$\"#,##0.00"),
    }
}

fn column_letters(mut column: usize) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (column % 26) as u8) as char);
        if column < 26 {
            return out;
        }
        column = column / 26 - 1;
    }
}

fn number(value: &serde_json::Number) -> Result<f64> {
    let float = value
        .as_f64()
        .filter(|f| f.is_finite())
        .ok_or_else(|| anyhow!("number {value} cannot be stored in XLSX"))?;
    ensure!(
        !(value.is_i64() || value.is_u64()) || float.abs() <= 9_007_199_254_740_991.0,
        "integer {value} exceeds Excel's exact range; pass it as a string"
    );
    Ok(float)
}

/// The formula in a cell of the sheet's row `row`, counted from 1.
fn formula(value: &Value, row: u32) -> Option<String> {
    let object = value.as_object().filter(|o| o.len() == 1)?;
    let formula = object.get("formula")?.as_str()?;
    Some(formula.replace("{row}", &row.to_string()))
}

/// The numbers of the table and the results of its formulas, as far as they are
/// known. The table starts in the sheet's row `first`, counted from 0.
fn results(rows: &[Vec<Value>], first: u32) -> Vec<Vec<Option<f64>>> {
    // Formulas may build on each other in any order.
    const PASSES: usize = 8;
    let mut known: Vec<Vec<Option<f64>>> = rows
        .iter()
        .map(|row| row.iter().map(Value::as_f64).collect())
        .collect();
    let mut open = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            if let Some(formula) = formula(value, first + r as u32 + 1) {
                open.push((r, c, formula));
            }
        }
    }
    for _ in 0..PASSES {
        let before = open.len();
        open.retain(|(r, c, formula)| {
            let cell = |row: usize, column: usize| {
                let row = known.get(row.checked_sub(first as usize)?)?;
                *row.get(column)?
            };
            let result = evaluate(formula, &cell);
            known[*r][*c] = result;
            result.is_none()
        });
        if open.is_empty() || open.len() == before {
            break;
        }
    }
    known
}

fn fail(e: XlsxError) -> anyhow::Error {
    anyhow!("XLSX: {e}")
}

struct Styles {
    title: Format,
    note: Format,
    header: Format,
    body: Format,
    /// The first column, if it names the rows.
    name: Format,
    total: Format,
}

fn styles(theme: Theme) -> Styles {
    let base = Format::new()
        .set_font_name(LATIN_FONT)
        .set_font_size(10.5)
        .set_align(FormatAlign::VerticalCenter);
    let body = base
        .clone()
        .set_font_color(theme.ink)
        .set_text_wrap()
        .set_border_bottom(FormatBorder::Thin)
        .set_border_bottom_color(theme.rule);
    Styles {
        title: base
            .clone()
            .set_font_size(22)
            .set_bold()
            .set_font_color(theme.dark),
        note: base.clone().set_font_size(9.5).set_font_color(theme.muted),
        header: base
            .clone()
            .set_bold()
            .set_font_size(9.5)
            .set_font_color(theme.muted)
            .set_border_bottom(FormatBorder::Medium)
            .set_border_bottom_color(theme.dark)
            .set_text_wrap(),
        name: body.clone().set_bold().set_font_color(theme.dark),
        body,
        total: base
            .set_bold()
            .set_font_color(theme.dark)
            .set_background_color(theme.tint)
            .set_border_top(FormatBorder::Thin)
            .set_border_top_color(theme.dark),
    }
}

fn write_sheet(
    workbook: &mut Workbook,
    sheet: &Sheet,
    fallback: Option<&str>,
    theme: Theme,
    styles: &Styles,
) -> Result<usize> {
    ensure!(
        (1..=MAX_COLUMNS).contains(&sheet.columns.len()),
        "columns needs 1–{MAX_COLUMNS} entries"
    );
    ensure!(sheet.rows.len() <= MAX_ROWS, "rows exceeds {MAX_ROWS}");
    let last_column = (sheet.columns.len() - 1) as u16;
    let worksheet = workbook
        .add_worksheet()
        .set_name(&sheet.name)
        .map_err(fail)?;
    worksheet.set_screen_gridlines(false);
    // Viewers that cache results recalculate an empty one but trust a 0.
    worksheet.set_formula_result_default("");

    let mut header_row = 0u32;
    if let Some(title) = sheet.title.as_deref().or(fallback) {
        let (latin, east_asia) = theme.display_fonts();
        let chinese = title.chars().any(is_chinese);
        let face = if chinese { east_asia } else { latin };
        let format = styles.title.clone().set_font_name(face);
        worksheet
            .write_string_with_format(0, 0, title, &format)
            .map_err(fail)?;
        worksheet.set_row_height(0, 40).map_err(fail)?;
        header_row = 1;
    }
    if let Some(note) = &sheet.note {
        worksheet
            .write_string_with_format(header_row, 0, note, &styles.note)
            .map_err(fail)?;
        header_row += 1;
    }
    if header_row > 0 {
        worksheet.set_row_height(header_row, 12).map_err(fail)?;
        header_row += 1;
    }
    let first = header_row + 1;
    worksheet.set_row_height(header_row, 27).map_err(fail)?;

    let mut widths: Vec<f64> = sheet
        .columns
        .iter()
        .map(|c| em_width(&c.name) * 1.9 + 4.0)
        .collect();
    let mut sums = vec![(0.0, 0usize); sheet.columns.len()];
    let mut unknown = vec![false; sheet.columns.len()];
    let known = results(&sheet.rows, first);
    let mut cells = 0;
    let filter = sheet.rows.len() > FILTER_ROWS;
    // Figures and dates sit on the right, and so do their headers.
    let right: Vec<bool> = (0..sheet.columns.len())
        .map(|c| {
            let mut values = sheet
                .rows
                .iter()
                .filter_map(|r| r.get(c))
                .filter(|v| !v.is_null())
                .peekable();
            sheet.columns[c].format != Kind::Text
                && (sheet.columns[c].format != Kind::General
                    || values.peek().is_some() && values.all(Value::is_number))
        })
        .collect();
    let aligned = |format: &Format, c: usize| {
        if right[c] {
            format.clone().set_align(FormatAlign::Right).set_indent(1)
        } else {
            format.clone().set_align(FormatAlign::Left).set_indent(1)
        }
    };
    for (i, column) in sheet.columns.iter().enumerate() {
        let mut format = aligned(&styles.header, i);
        if filter && right[i] {
            // Clear of the filter button.
            format = format.set_indent(2);
        }
        worksheet
            .write_string_with_format(header_row, i as u16, &column.name, &format)
            .map_err(fail)?;
    }
    for (r, row) in sheet.rows.iter().enumerate() {
        ensure!(
            row.len() <= sheet.columns.len(),
            "rows[{r}] has more cells than columns"
        );
        let at = first + r as u32;
        cells += row.len();
        for (c, column) in sheet.columns.iter().enumerate() {
            let named = c == 0 && !right[0] && sheet.columns.len() > 1;
            let style = if named { &styles.name } else { &styles.body };
            let mut format = aligned(style, c);
            if let Some(code) = number_format(column.format) {
                format = format.set_num_format(code);
            }
            let col = c as u16;
            let mut shown = 0.0;
            match row.get(c).unwrap_or(&Value::Null) {
                Value::Null => {
                    worksheet.write_blank(at, col, &format).map_err(fail)?;
                }
                Value::Bool(b) => {
                    worksheet
                        .write_boolean_with_format(at, col, *b, &format)
                        .map_err(fail)?;
                }
                Value::Number(n) => {
                    let n = number(n)?;
                    sums[c].0 += n;
                    sums[c].1 += 1;
                    shown = em_width(&format!("{n:.2}")) * 2.0 + 3.0;
                    worksheet
                        .write_number_with_format(at, col, n, &format)
                        .map_err(fail)?;
                }
                Value::String(s) => {
                    ensure!(
                        s.chars().count() <= 4_000,
                        "rows[{r}][{c}] exceeds 4000 characters"
                    );
                    shown = s.lines().map(em_width).fold(0.0, f64::max) * 1.8 + 3.0;
                    match (column.format == Kind::Date)
                        .then(|| ExcelDateTime::parse_from_str(s).ok())
                        .flatten()
                    {
                        Some(date) => worksheet
                            .write_datetime_with_format(at, col, &date, &format)
                            .map_err(fail)?,
                        None => worksheet
                            .write_string_with_format(at, col, s, &format)
                            .map_err(fail)?,
                    };
                }
                // Only an explicit object is a formula; strings stay data.
                Value::Object(_) => {
                    let formula = formula(&row[c], at + 1).with_context(|| {
                        format!("rows[{r}][{c}] object must be {{\"formula\": \"…\"}}")
                    })?;
                    let mut formula = Formula::new(formula);
                    shown = 16.0;
                    if let Some(result) = known[r][c] {
                        formula = formula.set_result(result.to_string());
                        sums[c].0 += result;
                        sums[c].1 += 1;
                    } else {
                        unknown[c] = true;
                    }
                    worksheet
                        .write_formula_with_format(at, col, formula, &format)
                        .map_err(fail)?;
                }
                Value::Array(_) => {
                    anyhow::bail!("rows[{r}][{c}] must be a scalar or a formula object")
                }
            }
            widths[c] = widths[c].max(shown);
        }
    }

    let last = first + sheet.rows.len().saturating_sub(1) as u32;
    if !sheet.rows.is_empty() {
        if filter {
            worksheet
                .autofilter(header_row, 0, last, last_column)
                .map_err(fail)?;
        }
        for (c, column) in sheet.columns.iter().enumerate() {
            if column.bar {
                let bar = ConditionalFormatDataBar::new()
                    .set_fill_color(theme.soft)
                    .set_solid_fill(true);
                worksheet
                    .add_conditional_format(first, c as u16, last, c as u16, &bar)
                    .map_err(fail)?;
            }
        }
        if sheet.columns.iter().any(|c| c.total.is_some()) {
            for (c, column) in sheet.columns.iter().enumerate() {
                let mut format = aligned(&styles.total, c);
                if let Some(code) = number_format(column.format) {
                    format = format.set_num_format(code);
                }
                let col = c as u16;
                match column.total {
                    Some(total) => {
                        let (sum, count) = sums[c];
                        let (function, result) = match total {
                            Total::Sum => ("SUM", sum),
                            Total::Average => ("AVERAGE", sum / count.max(1) as f64),
                        };
                        let letters = column_letters(c);
                        // SUBTOTAL would hide the function's intent from readers.
                        let mut formula = Formula::new(format!(
                            "{function}({letters}{}:{letters}{})",
                            first + 1,
                            last + 1
                        ));
                        if !unknown[c] {
                            formula = formula.set_result(result.to_string());
                        }
                        worksheet
                            .write_formula_with_format(last + 1, col, formula, &format)
                            .map_err(fail)?;
                    }
                    None if c == 0 => {
                        let label = if column.name.is_ascii() {
                            "Total"
                        } else {
                            "合计"
                        };
                        worksheet
                            .write_string_with_format(last + 1, col, label, &format)
                            .map_err(fail)?;
                    }
                    None => {
                        worksheet
                            .write_blank(last + 1, col, &format)
                            .map_err(fail)?;
                    }
                }
            }
        }
    }
    worksheet.set_freeze_panes(first, 0).map_err(fail)?;
    for (c, width) in widths.iter().enumerate() {
        worksheet
            .set_column_width(c as u16, width.clamp(12.0, MAX_WIDTH))
            .map_err(fail)?;
    }
    // Airier rows than the default, still high enough for wrapped text.
    for (r, row) in sheet.rows.iter().enumerate() {
        let lines = row
            .iter()
            .filter_map(Value::as_str)
            .map(|s| {
                s.split('\n')
                    .map(|l| (em_width(l) * 1.8 / (MAX_WIDTH - 4.0)).ceil().max(1.0))
                    .sum::<f64>()
            })
            .fold(1.0, f64::max);
        worksheet
            .set_row_height(first + r as u32, (lines * 15.0 + 9.0).min(409.0))
            .map_err(fail)?;
    }
    if sheet.columns.iter().any(|c| c.total.is_some()) && !sheet.rows.is_empty() {
        worksheet.set_row_height(last + 1, 27).map_err(fail)?;
    }
    worksheet.set_landscape().set_print_fit_to_pages(1, 0);

    if let Some(spec) = &sheet.chart {
        ensure!(!sheet.rows.is_empty(), "a chart needs rows");
        let chart = chart(spec, sheet, theme, (header_row, last))?;
        worksheet
            .insert_chart(header_row, last_column + 2, &chart)
            .map_err(fail)?;
    }
    Ok(cells)
}

/// A native chart of the columns in `spec` between the header and the last row.
fn chart(
    spec: &SheetChart,
    sheet: &Sheet,
    theme: Theme,
    (header, last): (u32, u32),
) -> Result<Chart> {
    let kind = match spec.kind.as_str() {
        "column" => ChartType::Column,
        "bar" => ChartType::Bar,
        "line" => ChartType::Line,
        "pie" => ChartType::Pie,
        "doughnut" => ChartType::Doughnut,
        other => anyhow::bail!("unknown chart kind {other:?}"),
    };
    let round = matches!(kind, ChartType::Pie | ChartType::Doughnut);
    let index = |name: &str| {
        sheet
            .columns
            .iter()
            .position(|c| c.name == name)
            .map(|i| i as u16)
            .with_context(|| format!("chart refers to unknown column {name:?}"))
    };
    let x = index(&spec.x)?;
    ensure!((1..=6).contains(&spec.y.len()), "chart.y needs 1–6 columns");
    let font = |color: &str| {
        let mut font = ChartFont::new();
        font.set_name(LATIN_FONT).set_size(10).set_color(color);
        font
    };
    let filled = |color: &str| {
        let mut format = ChartFormat::new();
        format.set_solid_fill(ChartSolidFill::new().set_color(color));
        format
    };
    let labelled = round || sheet.rows.len() * spec.y.len() <= MAX_LABELS;
    let mut chart = Chart::new(kind);
    for (color, name) in theme.series.into_iter().zip(&spec.y) {
        let y = index(name)?;
        let first = header + 1;
        let series = chart.add_series();
        series
            .set_categories((sheet.name.as_str(), first, x, last, x))
            .set_values((sheet.name.as_str(), first, y, last, y))
            .set_name((sheet.name.as_str(), header, y))
            .set_gap(60)
            .set_overlap(-10);
        let mut label = ChartDataLabel::new();
        match kind {
            ChartType::Pie | ChartType::Doughnut => {
                let mut seam = ChartLine::new();
                seam.set_color(WHITE).set_width(1.5);
                let slices: Vec<ChartPoint> = (0..sheet.rows.len())
                    .map(|i| {
                        let mut format = filled(theme.series[i % theme.series.len()]);
                        ChartPoint::new().set_format(format.set_line(&seam))
                    })
                    .collect();
                series.set_points(&slices);
                label.show_percentage().set_font(&font(WHITE));
            }
            ChartType::Line => {
                let mut line = ChartLine::new();
                line.set_color(color).set_width(2.5);
                series.set_format(ChartFormat::new().set_line(&line));
                label.set_position(ChartDataLabelPosition::Above);
                label.show_value().set_font(&font(theme.ink));
            }
            _ => {
                series.set_format(&mut filled(color));
                label.show_value().set_font(&font(theme.ink));
            }
        }
        if labelled {
            series.set_data_label(&label);
        }
    }
    chart.title().set_hidden();
    chart.set_hole_size(58);
    if spec.y.len() == 1 && !round {
        chart.legend().set_hidden();
    } else if !round {
        chart.legend().set_position(ChartLegendPosition::Top);
    }
    chart.legend().set_font(&font(theme.muted));
    if !round {
        // The library calls the horizontal axis of a bar chart its x axis.
        let bar = kind == ChartType::Bar;
        let mut line = ChartLine::new();
        line.set_color(theme.muted);
        let mut grid = ChartLine::new();
        grid.set_color(theme.rule);
        let muted = font(theme.muted);
        let names = if bar { chart.y_axis() } else { chart.x_axis() };
        names
            .set_font(&muted)
            .set_format(ChartFormat::new().set_line(&line));
        names.set_major_tick_type(ChartAxisTickType::None);
        if bar {
            // The first row on top.
            names.set_reverse();
        }
        let values = if bar { chart.x_axis() } else { chart.y_axis() };
        values.set_font(&muted).set_major_gridlines(!labelled);
        if labelled {
            values.set_hidden(true);
        } else {
            values.set_major_gridlines_line(&grid);
            values.set_format(ChartFormat::new().set_no_line());
        }
    }
    chart
        .chart_area()
        .set_format(ChartFormat::new().set_no_border());
    chart.set_width(640).set_height(360);
    Ok(chart)
}

pub(super) fn render(document: Value, theme: Theme) -> Result<(Vec<u8>, String)> {
    let spec: Spec = serde_json::from_value(document).context("invalid xlsx document")?;
    ensure!(
        (1..=MAX_SHEETS).contains(&spec.sheets.len()),
        "sheets must contain 1–{MAX_SHEETS} sheets"
    );
    let mut workbook = Workbook::new();
    let title = spec.title.as_deref();
    workbook.set_properties(
        &DocProperties::new()
            .set_title(title.unwrap_or_default())
            .set_author(spec.author.as_deref().unwrap_or_default()),
    );
    let styles = styles(theme);
    let mut cells = 0;
    for (i, sheet) in spec.sheets.iter().enumerate() {
        // The workbook title heads the first sheet unless it has its own.
        let fallback = title.filter(|_| i == 0);
        cells += write_sheet(&mut workbook, sheet, fallback, theme, &styles)
            .map_err(|e| anyhow!("sheets[{i}]: {e:#}"))?;
        ensure!(cells <= MAX_CELLS, "workbook exceeds {MAX_CELLS} cells");
    }
    let bytes = workbook.save_to_buffer().map_err(fail)?;
    let count = spec.sheets.len();
    let plural = if count == 1 { "" } else { "s" };
    Ok((bytes, format!("{count} sheet{plural}, {cells} cells")))
}
