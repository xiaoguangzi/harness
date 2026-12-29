     1	---

> If a target document is already open in a document session (in the editor or via `doc_open`), `office(action="run"/"pack")` is refused for it. Use `doc_read`/`doc_apply`/`doc_save`/`doc_reload` from the document tools instead; `verify`/`render`/`unpack` remain available for read-only inspection.
     2	name: pptx
     3	description: Create, edit, and visually verify PowerPoint (.pptx) presentations using PptxGenJS (Node) or python-pptx, with editorial 16:9 layouts, native charts, CJK-safe typography, geometry checks, and rendered slide QA.
     4	---
     5	
     6	# PowerPoint (.pptx) Authoring & Editing Skill
     7	
     8	Create executive, visually varied 16:9 presentations with clean hierarchy and zero layout collisions—or edit existing decks/templates while preserving slide masters and styling.
     9	
    10	## Bounded Workflow (Target 3-5 Rounds)
    11	
    12	1. **Outline slide-by-slide before coding**: for each slide, pick a clear one-line title (topic or evidence-backed takeaway, **no trailing period**), 1 core visual/layout pattern, and concise scannable copy.
    13	2. **Build in one script**:
    14	   - **New decks (recommended)**: `office(action="run", runtime="node", output_path="deck.pptx")` using `pptxgenjs` + `harness_office/pptx_helpers.js`.
    15	   - **Editing existing decks / templates**: `office(action="run", runtime="python", output_path="deck.pptx")` using `python-pptx` + `harness_office.pptx_helpers` (or `office(action="unpack")` / `pack` for surgical slide XML edits).
    16	3. **Verify & visually inspect in one call**: run `office(action="verify", path="deck.pptx")`. It checks OOXML integrity, slide bounds, CJK-aware text overflow, text-box overlaps, tiny fonts, missing CJK `a:ea` fonts, and renders a **labeled contact sheet PNG** directly in the response.
    17	4. **Targeted polish (max 1-2 passes)**: zoom into any flagged slide with `office(action="render", path="deck.pptx", pages=[3, 7])`, fix overflow/overlap/alignment in the builder script, re-run & re-verify, then deliver.
    18	
    19	## Visual & Editorial Standards
    20	
    21	- **Canvas**: 16:9 widescreen (`13.333 x 7.5 in`), generous outer margins (`0.65 in` left/right, `0.5 in` top, `0.45 in` bottom), target **35-45% open whitespace**.
    22	- **One-line titles**: `22-26 pt` bold, max 1 line (never wrap onto 2 cramped lines), **no trailing period**. Move nuance or source/scope into a concise `12-13 pt` muted subtitle.
    23	- **Layout variety (never repeat plain bullet walls!)**:
    24	  - **Cover**: bold editorial title, concise subtitle, metadata/date, strong visual anchor (accent band, dark canvas, or custom graphic). No slide number on cover.
    25	  - **KPI Hero Strip**: 3-4 big bold figures (`32-40 pt`) with short labels & deltas + 1-2 synthesis insights below.
    26	  - **Chart + Takeaway Split**: native editable PowerPoint chart (or 300-DPI transparent matplotlib visual) on left `60%`, 2-3 crisp insight cards on right `35%`.
    27	  - **Card Grid (2x2 or 3-col)**: subtle light surface cards with crisp top/left accent rules, short bold titles, 2-3 concise lines each.
    28	  - **Two-Column Comparison**: clean side-by-side comparison highlighting the recommended option.
    29	  - **Process / Timeline**: numbered horizontal steps with clear milestones.
    30	  - **Executive Table**: max 5-7 columns, max 7-8 rows, clean header band, subtle row dividers, right-aligned numbers, bold highlight row.
    31	  - **Section Divider / Closing**: full dark or accent-toned transition slide for breathing room.
    32	- **Anti-clutter rules**:
    33	  - Keep body copy concise (`12-15 pt`, never below `10.5 pt` except subtle `8.5-9.5 pt` footnotes/sources).
    34	  - Never stack borders inside borders or heavy drop shadows everywhere; use alignment, whitespace, and subtle surface fills (`#F5F6F8`).
    35	  - Place source citations in the footer (`9 pt` muted) and richer presenter talking points in **Speaker Notes**.
    36	- **CJK Font Safety**:
    37	  - Always use `pptx_helpers.js` (`resolveFont()` -> `PingFang SC` on macOS, `Microsoft YaHei` on Windows, `Noto Sans CJK SC` on Linux) AND call `await finalizePptxCjk("deck.pptx", font)` (or Python `ensure_pptx_cjk_fonts`) so `<a:ea typeface="..."/>` is explicitly written for LibreOffice & PowerPoint!
    38	
    39	### Quick Node Recipe (`pptxgenjs` + `pptx_helpers.js`)
    40	
    41	```javascript
    42	import {
    43	  createDeck, getPalette, addCover, addHeader, addKpiStrip,
    44	  addCards, addCompare, addTimeline, addCleanTable, addNativeChart,
    45	  addFooter, saveDeck,
    46	} from "harness_office/pptx_helpers.js";
    47	
    48	const palette = getPalette("executive"); // executive | editorial | slate | forest | warm
    49	const { pptx, font } = createDeck({ title: "Q1 Business Review", palette });
    50	
    51	// Slide 1: Cover
    52	addCover(pptx, {
    53	  kicker: "Q1 2026 EXECUTIVE REVIEW",
    54	  title: "Enterprise Expansion Accelerated Growth to 18.4% YoY",
    55	  subtitle: "Financial Performance, Product Adoption & H2 Investment Plan",
    56	  meta: "Strategy & Finance, April 2026",
    57	  palette, font,
    58	});
    59	
    60	// Slide 2: KPIs + Chart + Insight Cards
    61	const s2 = pptx.addSlide();
    62	addHeader(s2, {
    63	  kicker: "FINANCIAL SNAPSHOT",
    64	  title: "Revenue reached $42.6M with 210 bps gross margin expansion",
    65	  subtitle: "All figures in USD millions; YoY compares Q1 2026 vs Q1 2025",
    66	  palette, font,
    67	});
    68	addKpiStrip(s2, [
    69	  { value: "$42.6M", label: "Q1 Revenue", note: "+18.4% YoY" },
    70	  { value: "74.8%", label: "Gross Margin", note: "+210 bps" },
    71	  { value: "126%", label: "Net Retention", note: "Enterprise 134%" },
    72	  { value: "$8.2M", label: "Free Cash Flow", note: "19.2% margin" },
    73	], { y: 1.55, h: 1.25, palette, font });
    74	addNativeChart(s2, pptx, {
    75	  type: "bar",
    76	  x: 0.65, y: 3.05, w: 7.4, h: 3.7,
    77	  categories: ["Q2'25", "Q3'25", "Q4'25", "Q1'26"],
    78	  series: [{ name: "Revenue ($M)", values: [36.0, 38.2, 40.5, 42.6] }],
    79	  palette, font,
    80	});
    81	addCards(s2, [
    82	  { title: "Enterprise Momentum", body: "14 new $250K+ logos closed, driving 62% of net new ARR." },
    83	  { title: "Cloud Efficiency", body: "Unit compute cost fell 19% after inference tiering rollout." },
    84	], { x: 8.35, y: 3.05, w: 4.33, h: 3.7, cols: 1, palette, font });
    85	addFooter(s2, { source: "Source: Q1 2026 Finance Close", page: 2, total: 2, palette, font });
    86	
    87	await saveDeck(pptx, "review.pptx", font);
    88	```
    89	
    90	## Editing Existing Presentations & Templates
    91	
    92	- Inspect existing layouts, slide dimensions, fonts, and placeholders first with `python-pptx` (`pptx_helpers.summarize_deck("input.pptx")`).
    93	- Preserve the template's slide size, slide master, font family, and color tokens.
    94	- Replace text inside existing runs (`run.text = ...`) rather than wiping paragraphs/placeholders, so font sizes and colors stay intact.
    95	
    96	## Quality Gate Before Delivery
    97	
    98	Run `office(action="verify", path="deck.pptx")`. Confirm:
    99	- Zero OOXML errors, zero out-of-bounds shapes, zero text overlaps or clipped text boxes.
   100	- Visual contact sheet shows clean whitespace, sharp contrast, aligned columns, legible tables/charts, and flawless CJK rendering.
