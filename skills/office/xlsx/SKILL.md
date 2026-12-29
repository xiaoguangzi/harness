     1	---

> If a target document is already open in a document session (in the editor or via `doc_open`), `office(action="run"/"pack")` is refused for it. Use `doc_read`/`doc_apply`/`doc_save`/`doc_reload` from the document tools instead; `verify`/`render`/`unpack` remain available for read-only inspection.
     2	name: xlsx
     3	description: Create, edit, recalculate, and visually verify Excel (.xlsx) workbooks using openpyxl (Python) or ExcelJS (Node), with live Excel formulas, financial-model styling, LibreOffice recalculation, and zero-error auditing.
     4	---
     5	
     6	# Excel (.xlsx) Authoring & Editing Skill
     7	
     8	Create audit-ready, formula-driven `.xlsx` workbooks—from clean operational trackers to multi-tab financial models—and edit existing workbooks without breaking formulas or formatting.
     9	
    10	## Bounded Workflow (Target 3-5 Rounds)
    11	
    12	1. **Design workbook structure**: define tabs and calculation flow (`Inputs / Assumptions` -> `Model / Build` -> `Outputs / Summary & Charts`). For simple datasets, one cleanly sectioned tab is better than unnecessary empty tabs.
    13	2. **Author in one script** via `office(action="run", runtime="python", output_path="model.xlsx")` using `openpyxl` + `harness_office.xlsx_helpers`.
    14	3. **Recalculate, audit & visually inspect in ONE call**: run `office(action="verify", path="model.xlsx", recalc=true)`. This runs headless LibreOffice to evaluate and cache **every formula**, scans **every cell** for `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `Err:`, checks formula coverage & column-width overflow risk, and renders a visual contact sheet!
    15	4. **Fix any errors (max 1-2 passes)**: zero formula errors is mandatory before delivery. Re-verify after fixes.
    16	
    17	## Core Spreadsheet Standards
    18	
    19	### 1. Dynamic Formulas Always (Zero Hardcoded Totals)
    20	- **Every calculated cell MUST be a live Excel formula** (`=SUM(C6:C15)`, `=IFERROR(D6/C6, 0)`, `=SUMIFS(...)`, `=AVERAGE(...)`, `=NPV(...)`, `=IRR(...)`). Never pre-compute totals, margins, YoY growth, or variances in Python and write static numbers!
    21	- Put editable drivers/assumptions in clearly labeled input cells and reference them via formulas (`=Assumptions!$C$5`), so changing an assumption updates the entire workbook dynamically.
    22	- Protect divisions with `IFERROR(..., 0)` or explicit checks where zero denominators can occur.
    23	- Use standard Excel functions compatible with both Excel and LibreOffice (`SUM`, `SUMIFS`, `INDEX`/`MATCH`, `IF`, `IFERROR`, `NPV`, `IRR`, `AVERAGE`, `COUNTIF`). Avoid fragile volatile or Excel-only beta functions unless requested.
    24	
    25	### 2. Industry Visual & Color Standards
    26	- **Color coding for models**:
    27	  - **Hardcoded inputs / assumptions**: Blue font (`#0000FF`) + subtle input tint (`#F2F6FC`)
    28	  - **Same-sheet formulas**: Black font (`#1F2937`)
    29	  - **Cross-sheet links**: Green font (`#008000`)
    30	- **Number formatting (explicit on every numeric cell)**:
    31	  - Currency: `$#,##0;($#,##0);"-"` or `¥#,##0;(¥#,##0);"-"` (state scale in header/subtitle, e.g., `USD Millions`)
    32	  - Integers: `#,##0`
    33	  - Percentages: `0.0%`
    34	  - Multiples: `0.0"x"`
    35	  - Dates: `yyyy-mm-dd`
    36	  - Years: text `"2026"` or integer `0` (never `2,026`!)
    37	- **Layout polish**:
    38	  - Clear title block at top (`Row 1` bold title, `Row 2` subtitle/units/currency/as-of date).
    39	  - Freeze header rows/label columns (`ws.freeze_panes = "B6"`), turn off noisy gridlines on presentation summary tabs (`ws.views.sheetView[0].showGridLines = False`).
    40	  - Header rows: solid deep fill with white bold text; totals: bold text, thin top border, double bottom border (`double`), subtle tinted fill (`#EEF2F7`).
    41	  - **Zero `###` truncation**: always call `autofit_columns(ws)` (which accounts for double-width CJK characters + numeric formatting padding!).
    42	  - Set landscape fit-to-1-page-wide print setup (`setup_print(ws)`) so PDF/visual renders never split columns awkwardly across pages.
    43	- **Native Excel Charts**:
    44	  - Add clean native `BarChart` / `LineChart` / `PieChart` anchored to an uncluttered area beside or below tables (`add_native_chart`), never overlapping data cells.
    45	
    46	### Quick Python Recipe (`harness_office.xlsx_helpers`)
    47	
    48	```python
    49	import openpyxl
    50	from harness_office import get_palette
    51	from harness_office.xlsx_helpers import (
    52	    style_title_block, style_header_row, style_data_cell, style_total_row,
    53	    autofit_columns, setup_print, add_native_chart, FMT_USD, FMT_PCT,
    54	)
    55	
    56	palette = get_palette("executive")
    57	wb = openpyxl.Workbook()
    58	ws = wb.active
    59	ws.title = "P&L Forecast"
    60	
    61	style_title_block(ws, "3-Year SaaS P&L Forecast", "All monetary figures in $K unless noted; Blue = Inputs, Black = Formulas", cols=5, palette=palette)
    62	
    63	headers = ["Metric", "FY2025A", "FY2026E", "FY2027E", "FY2028E"]
    64	header_row = 4
    65	for col, text in enumerate(headers, 1):
    66	    ws.cell(header_row, col, text)
    67	style_header_row(ws, header_row, 1, 5, palette=palette)
    68	
    69	# Row 5: Revenue (FY25 input, FY26-28 formulas referencing growth assumption)
    70	ws.cell(5, 1, "Revenue ($K)")
    71	style_data_cell(ws.cell(5, 1), kind="label")
    72	ws.cell(5, 2, 12000); style_data_cell(ws.cell(5, 2), kind="input", num_format=FMT_USD)
    73	for col in (3, 4, 5):
    74	    prev = openpyxl.utils.get_column_letter(col - 1)
    75	    curr = openpyxl.utils.get_column_letter(col)
    76	    ws.cell(5, col, f"={prev}5*(1+{curr}6)")
    77	    style_data_cell(ws.cell(5, col), kind="formula", num_format=FMT_USD)
    78	
    79	ws.cell(6, 1, "YoY Growth %")
    80	style_data_cell(ws.cell(6, 1), kind="label")
    81	for col, val in [(3, 0.25), (4, 0.22), (5, 0.18)]:
    82	    ws.cell(6, col, val)
    83	    style_data_cell(ws.cell(6, col), kind="input", num_format=FMT_PCT)
    84	
    85	ws.freeze_panes = "B5"
    86	autofit_columns(ws, min_width=12, max_width=36)
    87	setup_print(ws, landscape=True, fit_width=1)
    88	add_native_chart(ws, kind="bar", title="Revenue Forecast ($K)", data_min_col=2, data_max_col=5, data_min_row=5, data_max_row=5, cat_min_col=2, cat_max_col=5, cat_row=4, anchor="A9", palette=palette)
    89	wb.save("forecast.xlsx")
    90	```
    91	
    92	## Editing Existing Workbooks
    93	
    94	- Load with `openpyxl.load_workbook(path)` (default `data_only=False` to preserve all formulas!). To inspect cached values separately, open a second read-only handle with `data_only=True`.
    95	- Never destroy existing formulas, named ranges, or styles outside the requested edit scope.
    96	
    97	## Quality Gate Before Delivery
    98	
    99	Run `office(action="verify", path="model.xlsx", recalc=true)`. Confirm:
   100	- `formula_errors == 0` (zero `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `Err:`).
   101	- Formula count matches expected calculated cells (not accidentally overwritten with constants).
   102	- Contact sheet shows clean alignment, zero `###` truncation, legible numbers, and non-overlapping charts.
