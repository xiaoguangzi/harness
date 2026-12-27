---
name: xlsx
description: Create, edit, recalculate, and visually verify Excel (.xlsx) workbooks using openpyxl (Python) or ExcelJS (Node), with live Excel formulas, financial-model styling, LibreOffice recalculation, and zero-error auditing.
---

# Excel (.xlsx) Authoring & Editing Skill

Create audit-ready, formula-driven `.xlsx` workbooks—from clean operational trackers to multi-tab financial models—and edit existing workbooks without breaking formulas or formatting.

## Bounded Workflow (Target 3-5 Rounds)

1. **Design workbook structure**: define tabs and calculation flow (`Inputs / Assumptions` -> `Model / Build` -> `Outputs / Summary & Charts`). For simple datasets, one cleanly sectioned tab is better than unnecessary empty tabs.
2. **Author in one script** via `office(action="run", runtime="python", output_path="model.xlsx")` using `openpyxl` + `harness_office.xlsx_helpers`.
3. **Recalculate, audit & visually inspect in ONE call**: run `office(action="verify", path="model.xlsx", recalc=true)`. This runs headless LibreOffice to evaluate and cache **every formula**, scans **every cell** for `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `Err:`, checks formula coverage & column-width overflow risk, and renders a visual contact sheet!
4. **Fix any errors (max 1-2 passes)**: zero formula errors is mandatory before delivery. Re-verify after fixes.

## Core Spreadsheet Standards

### 1. Dynamic Formulas Always (Zero Hardcoded Totals)
- **Every calculated cell MUST be a live Excel formula** (`=SUM(C6:C15)`, `=IFERROR(D6/C6, 0)`, `=SUMIFS(...)`, `=AVERAGE(...)`, `=NPV(...)`, `=IRR(...)`). Never pre-compute totals, margins, YoY growth, or variances in Python and write static numbers!
- Put editable drivers/assumptions in clearly labeled input cells and reference them via formulas (`=Assumptions!$C$5`), so changing an assumption updates the entire workbook dynamically.
- Protect divisions with `IFERROR(..., 0)` or explicit checks where zero denominators can occur.
- Use standard Excel functions compatible with both Excel and LibreOffice (`SUM`, `SUMIFS`, `INDEX`/`MATCH`, `IF`, `IFERROR`, `NPV`, `IRR`, `AVERAGE`, `COUNTIF`). Avoid fragile volatile or Excel-only beta functions unless requested.

### 2. Industry Visual & Color Standards
- **Color coding for models**:
  - **Hardcoded inputs / assumptions**: Blue font (`#0000FF`) + subtle input tint (`#F2F6FC`)
  - **Same-sheet formulas**: Black font (`#1F2937`)
  - **Cross-sheet links**: Green font (`#008000`)
- **Number formatting (explicit on every numeric cell)**:
  - Currency: `$#,##0;($#,##0);"-"` or `¥#,##0;(¥#,##0);"-"` (state scale in header/subtitle, e.g., `USD Millions`)
  - Integers: `#,##0`
  - Percentages: `0.0%`
  - Multiples: `0.0"x"`
  - Dates: `yyyy-mm-dd`
  - Years: text `"2026"` or integer `0` (never `2,026`!)
- **Layout polish**:
  - Clear title block at top (`Row 1` bold title, `Row 2` subtitle/units/currency/as-of date).
  - Freeze header rows/label columns (`ws.freeze_panes = "B6"`), turn off noisy gridlines on presentation summary tabs (`ws.views.sheetView[0].showGridLines = False`).
  - Header rows: solid deep fill with white bold text; totals: bold text, thin top border, double bottom border (`double`), subtle tinted fill (`#EEF2F7`).
  - **Zero `###` truncation**: always call `autofit_columns(ws)` (which accounts for double-width CJK characters + numeric formatting padding!).
  - Set landscape fit-to-1-page-wide print setup (`setup_print(ws)`) so PDF/visual renders never split columns awkwardly across pages.
- **Native Excel Charts**:
  - Add clean native `BarChart` / `LineChart` / `PieChart` anchored to an uncluttered area beside or below tables (`add_native_chart`), never overlapping data cells.

### Quick Python Recipe (`harness_office.xlsx_helpers`)

```python
import openpyxl
from harness_office import get_palette
from harness_office.xlsx_helpers import (
    style_title_block, style_header_row, style_data_cell, style_total_row,
    autofit_columns, setup_print, add_native_chart, FMT_USD, FMT_PCT,
)

palette = get_palette("executive")
wb = openpyxl.Workbook()
ws = wb.active
ws.title = "P&L Forecast"

style_title_block(ws, "3-Year SaaS P&L Forecast", "All monetary figures in $K unless noted; Blue = Inputs, Black = Formulas", cols=5, palette=palette)

headers = ["Metric", "FY2025A", "FY2026E", "FY2027E", "FY2028E"]
header_row = 4
for col, text in enumerate(headers, 1):
    ws.cell(header_row, col, text)
style_header_row(ws, header_row, 1, 5, palette=palette)

# Row 5: Revenue (FY25 input, FY26-28 formulas referencing growth assumption)
ws.cell(5, 1, "Revenue ($K)")
style_data_cell(ws.cell(5, 1), kind="label")
ws.cell(5, 2, 12000); style_data_cell(ws.cell(5, 2), kind="input", num_format=FMT_USD)
for col in (3, 4, 5):
    prev = openpyxl.utils.get_column_letter(col - 1)
    curr = openpyxl.utils.get_column_letter(col)
    ws.cell(5, col, f"={prev}5*(1+{curr}6)")
    style_data_cell(ws.cell(5, col), kind="formula", num_format=FMT_USD)

ws.cell(6, 1, "YoY Growth %")
style_data_cell(ws.cell(6, 1), kind="label")
for col, val in [(3, 0.25), (4, 0.22), (5, 0.18)]:
    ws.cell(6, col, val)
    style_data_cell(ws.cell(6, col), kind="input", num_format=FMT_PCT)

ws.freeze_panes = "B5"
autofit_columns(ws, min_width=12, max_width=36)
setup_print(ws, landscape=True, fit_width=1)
add_native_chart(ws, kind="bar", title="Revenue Forecast ($K)", data_min_col=2, data_max_col=5, data_min_row=5, data_max_row=5, cat_min_col=2, cat_max_col=5, cat_row=4, anchor="A9", palette=palette)
wb.save("forecast.xlsx")
```

## Editing Existing Workbooks

- Load with `openpyxl.load_workbook(path)` (default `data_only=False` to preserve all formulas!). To inspect cached values separately, open a second read-only handle with `data_only=True`.
- Never destroy existing formulas, named ranges, or styles outside the requested edit scope.

## Quality Gate Before Delivery

Run `office(action="verify", path="model.xlsx", recalc=true)`. Confirm:
- `formula_errors == 0` (zero `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `Err:`).
- Formula count matches expected calculated cells (not accidentally overwritten with constants).
- Contact sheet shows clean alignment, zero `###` truncation, legible numbers, and non-overlapping charts.
