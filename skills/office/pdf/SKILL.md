---
name: pdf
description: Create, inspect, fill AcroForms, merge/split, and visually verify PDF documents using HTML-to-PDF (Chromium/Playwright) or ReportLab (with CJK font auto-registration), pypdf, pdfplumber, and Poppler rendering.
---

# PDF Authoring, Form Filling & Verification Skill

Create crisp, publication-grade PDFs (with flawless Chinese/English typography), inspect/extract/transform existing PDFs, and accurately fill and verify interactive AcroForm PDFs.

## Bounded Workflow (Target 3-5 Rounds)

1. **Pick the right engine**:
   - **Rich modern reports, executive briefs, CJK-heavy layouts, dashboards**: **HTML + CSS -> Headless Chrome/Playwright** (`pdf_helpers.html_to_pdf(html, "out.pdf")`) — gives CSS Flexbox/Grid, crisp tables, SVG/matplotlib charts, `@page` headers/footers/page numbers, and native system CJK fonts with zero glyph glitches!
   - **Programmatic invoices, structured specs, multi-page tabular reports (or when Chrome is unavailable)**: **ReportLab** via `harness_office.pdf_helpers.create_pdf_doc(...)`, which automatically registers macOS/Windows/Linux CJK TrueType/TTC fonts so Chinese text never renders as tofu boxes.
   - **Merge / split / watermark / fill AcroForms**: `pypdf` + `pdfplumber` + `harness_office.pdf_helpers`.
2. **Build in one script** via `office(action="run", runtime="python", output_path="report.pdf")`.
3. **Verify & visually inspect in one call**: run `office(action="verify", path="report.pdf")`. Inspect page count, extracted text sanity, AcroForm field audit (if fillable), and the returned **contact sheet PNG** directly in the response.
4. **Targeted polish (max 1-2 passes)**: zoom into any page with `office(action="render", path="report.pdf", pages=[...])`, fix pagination/wrapping/clipping, re-verify, and deliver.

## Design & CJK Typography Standards

- **Print CSS (`@page`)** when using `html_to_pdf`:
  - `@page { size: A4; margin: 20mm 18mm 20mm 18mm; }` (or `letter`).
  - Use `break-inside: avoid` on tables/cards/figures and `break-after: avoid` on headings so headings never orphan at page bottoms.
  - Set font stack with explicit system CJK faces: `'PingFang SC', 'Hiragino Sans GB', 'Microsoft YaHei', 'Noto Sans CJK SC', -apple-system, BlinkMacSystemFont, 'Helvetica Neue', sans-serif`.
  - Include `-webkit-print-color-adjust: exact; print-color-adjust: exact;` so subtle header/card fills print faithfully.
- **ReportLab CJK safety**:
  - Never use built-in `Helvetica` for Chinese text (ReportLab's Helvetica lacks CJK glyphs and renders black squares!). Always use `pdf_helpers.register_cjk_font()` which returns a verified CJK font name.
- **ASCII hyphens**: use plain `-` rather than exotic Unicode non-breaking hyphens that fail in some PDF viewers.

### Quick Python Recipes (`harness_office.pdf_helpers`)

**Option A - HTML + CSS to PDF (best visual fidelity & CJK):**
```python
from harness_office.pdf_helpers import html_to_pdf

html = """<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><style>
@page { size: A4; margin: 18mm 18mm 20mm 18mm; }
body { font-family: 'PingFang SC','Microsoft YaHei','Noto Sans CJK SC',sans-serif; color:#1f2937; font-size:10.5pt; line-height:1.55; -webkit-print-color-adjust:exact; print-color-adjust:exact; }
h1 { font-size:20pt; margin:0 0 6px; color:#111827; }
h2 { font-size:13pt; margin:20px 0 8px; color:#1e3a5f; border-bottom:1px solid #e5e7eb; padding-bottom:4px; break-after:avoid; }
table { width:100%; border-collapse:collapse; margin:12px 0; font-size:9.5pt; }
th { background:#1e3a5f; color:#fff; text-align:left; padding:7px 10px; }
td { border-bottom:1px solid #e5e7eb; padding:7px 10px; }
.num { text-align:right; font-variant-numeric:tabular-nums; }
</style></head><body>
<h1>Q1 2026 Operating Review</h1>
<p style="color:#6b7280">Strategy & Finance, April 2026</p>
<h2>Executive Summary</h2>
<p>Revenue grew 18.4% YoY while gross margin expanded 2.1 percentage points.</p>
</body></html>"""

html_to_pdf(html, "report.pdf", header_title="Q1 2026 Operating Review", page_numbers=True)
```

**Option B - ReportLab with automatic CJK font registration:**
```python
from harness_office.pdf_helpers import create_pdf_doc, make_styles, add_pdf_table
from reportlab.platypus import Paragraph, Spacer

doc, story = create_pdf_doc("report.pdf", page="a4", title="Q1 Report", footer_left="Confidential")
styles = make_styles()  # auto-registers CJK font
story.append(Paragraph("Q1 2026 Operating Review", styles["Title"]))
story.append(Paragraph("Revenue grew 18.4% YoY while gross margin expanded 210 bps.", styles["Body"]))
story.append(Spacer(1, 10))
story.append(add_pdf_table([["Segment", "Revenue ($M)", "YoY"], ["Enterprise", "26.4", "+24.1%"]], numeric_cols={1, 2}))
doc.build(story)
```

## Filling & Verifying Interactive AcroForms

Visual rendering alone is NOT enough for fillable PDFs—widgets can show stale appearance streams while `/AcroForm/Fields` holds old values.
1. Inspect fields first: `pdf_helpers.inspect_form_fields("form.pdf")`.
2. Fill cleanly (interactive by default; `flatten=True` only when requested):
   ```python
   from harness_office.pdf_helpers import fill_form_fields
   report = fill_form_fields("form.pdf", "filled.pdf", {"full_name": "Alice Chen", "agree": "/Yes"}, flatten=False)
   ```
3. `fill_form_fields` automatically reattaches orphaned widgets, updates `/AcroForm/Fields`, reopens the saved PDF to verify every field's effective `/V` value, and confirms clean widget removal when `flatten=True`.
4. Run `office(action="verify", path="filled.pdf")` to visually verify every rendered page.
