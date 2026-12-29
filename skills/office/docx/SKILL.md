     1	---

> If a target document is already open in a document session (in the editor or via `doc_open`), `office(action="run"/"pack")` is refused for it. Use `doc_read`/`doc_apply`/`doc_save`/`doc_reload` from the document tools instead; `verify`/`render`/`unpack` remain available for read-only inspection.
     2	name: docx
     3	description: Create, edit, redline, comment on, and visually verify Word (.docx) documents using Python (python-docx / OOXML helpers) or Node (docx), with CJK-safe typography and LibreOffice visual QA.
     4	---
     5	
     6	# Word (.docx) Authoring & Editing Skill
     7	
     8	Build clean, publication-grade `.docx` documents with native Word structure, or make surgical format-preserving edits to existing documents and templates.
     9	
    10	## Bounded Workflow (Target 3-5 Rounds)
    11	
    12	1. **Plan structure first**: decide document type (report, memo, proposal, spec, contract), audience, page size (A4 for Chinese/international, US Letter for US), palette, and section outline.
    13	2. **Author in one script** via `office(action="run", runtime="python", output_path="...")` (or `runtime="node"` with `docx`). Use `harness_office.docx_helpers` so fonts, CJK fallbacks, tables, headers/footers, and page numbers are right on the first pass.
    14	3. **Verify & visually inspect in one call**: run `office(action="verify", path="...")`. Inspect the returned contact sheet PNG and structural report. Zoom in only on flagged pages with `office(action="render", path="...", pages=[...])`.
    15	4. **Targeted polish (max 1-2 passes)**: fix any clipping, orphan headings, awkward page breaks, table wrapping, or missing glyphs, then re-verify and deliver. Never loop endlessly on microscopic XML tweaks.
    16	
    17	## Creating New Documents
    18	
    19	### Typography & Layout Standards
    20	- **Page setup**: A4 (`210x297 mm`) for Chinese/international or US Letter (`8.5x11 in`) for US; comfortable `22-25.4 mm` (`0.87-1.0 in`) margins.
    21	- **CJK-safe fonts**: always set BOTH Latin (`w:ascii`, `w:hAnsi`) and East Asian (`w:eastAsia`) fonts on Normal, Title, Headings, and runs (`docx_helpers.create_document()` handles this automatically: macOS `PingFang SC` / `Songti SC`, Windows `Microsoft YaHei` / `SimSun`, Linux `Noto Sans CJK SC`).
    22	- **Clear hierarchy**:
    23	  - Concise title naming subject and purpose (no trailing period, remove Word's default blue bottom border under Title).
    24	  - Native `Heading 1` / `Heading 2` / `Heading 3` with `keep_with_next = True` so headings never sit orphaned at the bottom of a page.
    25	  - Body text `10.5-11.5 pt` (or `12 pt` for formal memos), `1.15-1.3` line spacing, `5-6 pt` space after paragraphs. Use spacing OR blank lines—never both.
    26	  - Avoid decorative dots or pipe separators in titles/metadata; use native bullets/numbering for lists.
    27	- **Tables**:
    28	  - Explicit column widths summing to the usable page width (`section_content_width`).
    29	  - Subtle light-gray borders (`#D9D9D9`), clean header fill with contrasting bold text, subtle zebra rows (`#F7F8FA`), cell padding (`6-8 pt`), `tblHeader` set so multi-page tables repeat headers, and `cantSplit` on rows.
    30	  - Left-align prose, right-align numbers/percentages/currency, include units in column headers.
    31	- **Page flow**:
    32	  - Let content flow naturally across pages; do not insert manual page breaks between every section unless structurally required (e.g., after a cover page).
    33	  - Add clean headers/footers with native Word `PAGE` / `NUMPAGES` fields (`add_header_footer`).
    34	- **Charts & visuals**:
    35	  - Render crisp high-DPI (`220-300 dpi`) matplotlib figures with matching palette and CJK font (`configure_matplotlib_cjk()`), embed at usable page width, and keep captions with their figures (`keep_with_next`).
    36	- **Summaries & callouts**:
    37	  - Use plain well-structured prose for executive summaries; reserve subtle left-accent callout panels only for key warnings, decisions, or takeaways.
    38	
    39	### Quick Python Recipe (`harness_office.docx_helpers`)
    40	
    41	```python
    42	from harness_office import get_palette, configure_matplotlib_cjk
    43	from harness_office.docx_helpers import (
    44	    create_document, add_title_block, add_heading, add_body,
    45	    add_bullets, add_styled_table, add_callout, add_header_footer,
    46	    add_figure, add_hyperlink,
    47	)
    48	
    49	palette = get_palette("editorial")  # editorial | executive | slate | forest | warm
    50	doc = create_document(page="a4", palette=palette)  # sets CJK + Latin fonts cleanly
    51	add_header_footer(doc, header_left="Q1 Operating Review", footer_left="Confidential", page_numbers=True)
    52	add_title_block(doc, title="Q1 2026 Operating Review", subtitle="Key Drivers & H2 Priorities", meta="Prepared by Strategy Team, April 2026", palette=palette)
    53	add_heading(doc, "1. Executive Summary", level=1, palette=palette)
    54	add_body(doc, "Revenue grew 18.4% YoY to $42.6M while gross margin expanded 210 bps.")
    55	add_styled_table(
    56	    doc,
    57	    headers=["Segment", "Q1 Revenue ($M)", "YoY Growth", "Gross Margin"],
    58	    rows=[
    59	        ["Enterprise", "26.4", "+24.1%", "78.2%"],
    60	        ["Mid-Market", "11.8", "+12.5%", "71.4%"],
    61	        ["Self-Serve", "4.4", "+4.8%", "66.0%"],
    62	    ],
    63	    col_ratios=[0.34, 0.24, 0.21, 0.21],
    64	    numeric_cols={1, 2, 3},
    65	    palette=palette,
    66	)
    67	add_callout(doc, "Key Decision", "Accelerate APAC enterprise hiring by 2 quarters to capture pipeline.", palette=palette)
    68	doc.save("report.docx")
    69	```
    70	
    71	## Editing Existing Documents & Templates
    72	
    73	- **Preserve formatting**: never overwrite `paragraph.text = ...` or `cell.text = ...` on styled templates (that strips run formatting!). Edit existing runs in place or use `docx_helpers.replace_plain_text(paragraph, old, new)` which preserves `w:pPr` and `w:rPr`.
    74	- **Match existing style**: on scoped edits, preserve the document's existing fonts, margins, numbering, and headers/footers—do not restyle untouched sections.
    75	- **Tracked changes & comments**:
    76	  - Use `office(action="unpack", path="input.docx", output_dir="tmp/unpacked")` to inspect/edit clean pretty-printed OOXML (`word/document.xml`, `word/comments.xml`), or use `docx_helpers.add_comment(...)`.
    77	  - Repack and XML-validate with `office(action="pack", input_dir="tmp/unpacked", output_path="output.docx")`.
    78	
    79	## Quality Gate Before Delivery
    80	
    81	Run `office(action="verify", path="output.docx")`. Confirm:
    82	- Zero OOXML/package errors, zero leftover placeholders (`TODO`, `TBD`, `Lorem ipsum`).
    83	- No accidental blank or near-empty trailing pages.
    84	- Every heading stays with its content; tables fit margins cleanly without clipped headers or broken wrapping.
    85	- All Chinese/CJK text renders cleanly with proper sans/serif fonts (zero tofu boxes or fallback glitches).
