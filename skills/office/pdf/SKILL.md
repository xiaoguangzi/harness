     1	---

> If a target document is already open in a document session (in the editor or via `doc_open`), `office(action="run"/"pack")` is refused for it. Use `doc_read`/`doc_apply`/`doc_save`/`doc_reload` from the document tools instead; `verify`/`render`/`unpack` remain available for read-only inspection.
     2	name: pdf
     3	description: Create, inspect, fill AcroForms, merge/split, and visually verify PDF documents using HTML-to-PDF (Chromium/Playwright) or ReportLab (with CJK font auto-registration), pypdf, pdfplumber, and Poppler rendering.
     4	---
     5	
     6	# PDF Authoring, Form Filling & Verification Skill
     7	
     8	Create crisp, publication-grade PDFs (with flawless Chinese/English typography), inspect/extract/transform existing PDFs, and accurately fill and verify interactive AcroForm PDFs.
     9	
    10	## Bounded Workflow (Target 3-5 Rounds)
    11	
    12	1. **Pick the right engine**:
    13	   - **Rich modern reports, executive briefs, CJK-heavy layouts, dashboards**: **HTML + CSS -> Headless Chrome/Playwright** (`pdf_helpers.html_to_pdf(html, "out.pdf")`) — gives CSS Flexbox/Grid, crisp tables, SVG/matplotlib charts, `@page` headers/footers/page numbers, and native system CJK fonts with zero glyph glitches!
    14	   - **Programmatic invoices, structured specs, multi-page tabular reports (or when Chrome is unavailable)**: **ReportLab** via `harness_office.pdf_helpers.create_pdf_doc(...)`, which automatically registers macOS/Windows/Linux CJK TrueType/TTC fonts so Chinese text never renders as tofu boxes.
    15	   - **Merge / split / watermark / fill AcroForms**: `pypdf` + `pdfplumber` + `harness_office.pdf_helpers`.
    16	2. **Build in one script** via `office(action="run", runtime="python", output_path="report.pdf")`.
    17	3. **Verify & visually inspect in one call**: run `office(action="verify", path="report.pdf")`. Inspect page count, extracted text sanity, AcroForm field audit (if fillable), and the returned **contact sheet PNG** directly in the response.
    18	4. **Targeted polish (max 1-2 passes)**: zoom into any page with `office(action="render", path="report.pdf", pages=[...])`, fix pagination/wrapping/clipping, re-verify, and deliver.
    19	
    20	## Design & CJK Typography Standards
    21	
    22	- **Print CSS (`@page`)** when using `html_to_pdf`:
    23	  - `@page { size: A4; margin: 20mm 18mm 20mm 18mm; }` (or `letter`).
    24	  - Use `break-inside: avoid` on tables/cards/figures and `break-after: avoid` on headings so headings never orphan at page bottoms.
    25	  - Set font stack with explicit system CJK faces: `'PingFang SC', 'Hiragino Sans GB', 'Microsoft YaHei', 'Noto Sans CJK SC', -apple-system, BlinkMacSystemFont, 'Helvetica Neue', sans-serif`.
    26	  - Include `-webkit-print-color-adjust: exact; print-color-adjust: exact;` so subtle header/card fills print faithfully.
    27	- **ReportLab CJK safety**:
    28	  - Never use built-in `Helvetica` for Chinese text (ReportLab's Helvetica lacks CJK glyphs and renders black squares!). Always use `pdf_helpers.register_cjk_font()` which returns a verified CJK font name.
    29	- **ASCII hyphens**: use plain `-` rather than exotic Unicode non-breaking hyphens that fail in some PDF viewers.
    30	
    31	### Quick Python Recipes (`harness_office.pdf_helpers`)
    32	
    33	**Option A - HTML + CSS to PDF (best visual fidelity & CJK):**
    34	```python
    35	from harness_office.pdf_helpers import html_to_pdf
    36	
    37	html = """<!doctype html>
    38	<html lang="zh-CN"><head><meta charset="utf-8"><style>
    39	@page { size: A4; margin: 18mm 18mm 20mm 18mm; }
    40	body { font-family: 'PingFang SC','Microsoft YaHei','Noto Sans CJK SC',sans-serif; color:#1f2937; font-size:10.5pt; line-height:1.55; -webkit-print-color-adjust:exact; print-color-adjust:exact; }
    41	h1 { font-size:20pt; margin:0 0 6px; color:#111827; }
    42	h2 { font-size:13pt; margin:20px 0 8px; color:#1e3a5f; border-bottom:1px solid #e5e7eb; padding-bottom:4px; break-after:avoid; }
    43	table { width:100%; border-collapse:collapse; margin:12px 0; font-size:9.5pt; }
    44	th { background:#1e3a5f; color:#fff; text-align:left; padding:7px 10px; }
    45	td { border-bottom:1px solid #e5e7eb; padding:7px 10px; }
    46	.num { text-align:right; font-variant-numeric:tabular-nums; }
    47	</style></head><body>
    48	<h1>Q1 2026 Operating Review</h1>
    49	<p style="color:#6b7280">Strategy & Finance, April 2026</p>
    50	<h2>Executive Summary</h2>
    51	<p>Revenue grew 18.4% YoY while gross margin expanded 2.1 percentage points.</p>
    52	</body></html>"""
    53	
    54	html_to_pdf(html, "report.pdf", header_title="Q1 2026 Operating Review", page_numbers=True)
    55	```
    56	
    57	**Option B - ReportLab with automatic CJK font registration:**
    58	```python
    59	from harness_office.pdf_helpers import create_pdf_doc, make_styles, add_pdf_table
    60	from reportlab.platypus import Paragraph, Spacer
    61	
    62	doc, story = create_pdf_doc("report.pdf", page="a4", title="Q1 Report", footer_left="Confidential")
    63	styles = make_styles()  # auto-registers CJK font
    64	story.append(Paragraph("Q1 2026 Operating Review", styles["Title"]))
    65	story.append(Paragraph("Revenue grew 18.4% YoY while gross margin expanded 210 bps.", styles["Body"]))
    66	story.append(Spacer(1, 10))
    67	story.append(add_pdf_table([["Segment", "Revenue ($M)", "YoY"], ["Enterprise", "26.4", "+24.1%"]], numeric_cols={1, 2}))
    68	doc.build(story)
    69	```
    70	
    71	## Filling & Verifying Interactive AcroForms
    72	
    73	Visual rendering alone is NOT enough for fillable PDFs—widgets can show stale appearance streams while `/AcroForm/Fields` holds old values.
    74	1. Inspect fields first: `pdf_helpers.inspect_form_fields("form.pdf")`.
    75	2. Fill cleanly (interactive by default; `flatten=True` only when requested):
    76	   ```python
    77	   from harness_office.pdf_helpers import fill_form_fields
    78	   report = fill_form_fields("form.pdf", "filled.pdf", {"full_name": "Alice Chen", "agree": "/Yes"}, flatten=False)
    79	   ```
    80	3. `fill_form_fields` automatically reattaches orphaned widgets, updates `/AcroForm/Fields`, reopens the saved PDF to verify every field's effective `/V` value, and confirms clean widget removal when `flatten=True`.
    81	4. Run `office(action="verify", path="filled.pdf")` to visually verify every rendered page.
