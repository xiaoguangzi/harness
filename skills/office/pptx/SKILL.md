---
name: pptx
description: Create, edit, and visually verify PowerPoint (.pptx) presentations using PptxGenJS (Node) or python-pptx, with editorial 16:9 layouts, native charts, CJK-safe typography, geometry checks, and rendered slide QA.
---

# PowerPoint (.pptx) Authoring & Editing Skill

Create executive, visually varied 16:9 presentations with clean hierarchy and zero layout collisions—or edit existing decks/templates while preserving slide masters and styling.

## Bounded Workflow (Target 3-5 Rounds)

1. **Outline slide-by-slide before coding**: for each slide, pick a clear one-line title (topic or evidence-backed takeaway, **no trailing period**), 1 core visual/layout pattern, and concise scannable copy.
2. **Build in one script**:
   - **New decks (recommended)**: `office(action="run", runtime="node", output_path="deck.pptx")` using `pptxgenjs` + `harness_office/pptx_helpers.js`.
   - **Editing existing decks / templates**: `office(action="run", runtime="python", output_path="deck.pptx")` using `python-pptx` + `harness_office.pptx_helpers` (or `office(action="unpack")` / `pack` for surgical slide XML edits).
3. **Verify & visually inspect in one call**: run `office(action="verify", path="deck.pptx")`. It checks OOXML integrity, slide bounds, CJK-aware text overflow, text-box overlaps, tiny fonts, missing CJK `a:ea` fonts, and renders a **labeled contact sheet PNG** directly in the response.
4. **Targeted polish (max 1-2 passes)**: zoom into any flagged slide with `office(action="render", path="deck.pptx", pages=[3, 7])`, fix overflow/overlap/alignment in the builder script, re-run & re-verify, then deliver.

## Visual & Editorial Standards

- **Canvas**: 16:9 widescreen (`13.333 x 7.5 in`), generous outer margins (`0.65 in` left/right, `0.5 in` top, `0.45 in` bottom), target **35-45% open whitespace**.
- **One-line titles**: `22-26 pt` bold, max 1 line (never wrap onto 2 cramped lines), **no trailing period**. Move nuance or source/scope into a concise `12-13 pt` muted subtitle.
- **Layout variety (never repeat plain bullet walls!)**:
  - **Cover**: bold editorial title, concise subtitle, metadata/date, strong visual anchor (accent band, dark canvas, or custom graphic). No slide number on cover.
  - **KPI Hero Strip**: 3-4 big bold figures (`32-40 pt`) with short labels & deltas + 1-2 synthesis insights below.
  - **Chart + Takeaway Split**: native editable PowerPoint chart (or 300-DPI transparent matplotlib visual) on left `60%`, 2-3 crisp insight cards on right `35%`.
  - **Card Grid (2x2 or 3-col)**: subtle light surface cards with crisp top/left accent rules, short bold titles, 2-3 concise lines each.
  - **Two-Column Comparison**: clean side-by-side comparison highlighting the recommended option.
  - **Process / Timeline**: numbered horizontal steps with clear milestones.
  - **Executive Table**: max 5-7 columns, max 7-8 rows, clean header band, subtle row dividers, right-aligned numbers, bold highlight row.
  - **Section Divider / Closing**: full dark or accent-toned transition slide for breathing room.
- **Anti-clutter rules**:
  - Keep body copy concise (`12-15 pt`, never below `10.5 pt` except subtle `8.5-9.5 pt` footnotes/sources).
  - Never stack borders inside borders or heavy drop shadows everywhere; use alignment, whitespace, and subtle surface fills (`#F5F6F8`).
  - Place source citations in the footer (`9 pt` muted) and richer presenter talking points in **Speaker Notes**.
- **CJK Font Safety**:
  - Always use `pptx_helpers.js` (`resolveFont()` -> `PingFang SC` on macOS, `Microsoft YaHei` on Windows, `Noto Sans CJK SC` on Linux) AND call `await finalizePptxCjk("deck.pptx", font)` (or Python `ensure_pptx_cjk_fonts`) so `<a:ea typeface="..."/>` is explicitly written for LibreOffice & PowerPoint!

### Quick Node Recipe (`pptxgenjs` + `pptx_helpers.js`)

```javascript
import {
  createDeck, getPalette, addCover, addHeader, addKpiStrip,
  addCards, addCompare, addTimeline, addCleanTable, addNativeChart,
  addFooter, saveDeck,
} from "harness_office/pptx_helpers.js";

const palette = getPalette("executive"); // executive | editorial | slate | forest | warm
const { pptx, font } = createDeck({ title: "Q1 Business Review", palette });

// Slide 1: Cover
addCover(pptx, {
  kicker: "Q1 2026 EXECUTIVE REVIEW",
  title: "Enterprise Expansion Accelerated Growth to 18.4% YoY",
  subtitle: "Financial Performance, Product Adoption & H2 Investment Plan",
  meta: "Strategy & Finance, April 2026",
  palette, font,
});

// Slide 2: KPIs + Chart + Insight Cards
const s2 = pptx.addSlide();
addHeader(s2, {
  kicker: "FINANCIAL SNAPSHOT",
  title: "Revenue reached $42.6M with 210 bps gross margin expansion",
  subtitle: "All figures in USD millions; YoY compares Q1 2026 vs Q1 2025",
  palette, font,
});
addKpiStrip(s2, [
  { value: "$42.6M", label: "Q1 Revenue", note: "+18.4% YoY" },
  { value: "74.8%", label: "Gross Margin", note: "+210 bps" },
  { value: "126%", label: "Net Retention", note: "Enterprise 134%" },
  { value: "$8.2M", label: "Free Cash Flow", note: "19.2% margin" },
], { y: 1.55, h: 1.25, palette, font });
addNativeChart(s2, pptx, {
  type: "bar",
  x: 0.65, y: 3.05, w: 7.4, h: 3.7,
  categories: ["Q2'25", "Q3'25", "Q4'25", "Q1'26"],
  series: [{ name: "Revenue ($M)", values: [36.0, 38.2, 40.5, 42.6] }],
  palette, font,
});
addCards(s2, [
  { title: "Enterprise Momentum", body: "14 new $250K+ logos closed, driving 62% of net new ARR." },
  { title: "Cloud Efficiency", body: "Unit compute cost fell 19% after inference tiering rollout." },
], { x: 8.35, y: 3.05, w: 4.33, h: 3.7, cols: 1, palette, font });
addFooter(s2, { source: "Source: Q1 2026 Finance Close", page: 2, total: 2, palette, font });

await saveDeck(pptx, "review.pptx", font);
```

## Editing Existing Presentations & Templates

- Inspect existing layouts, slide dimensions, fonts, and placeholders first with `python-pptx` (`pptx_helpers.summarize_deck("input.pptx")`).
- Preserve the template's slide size, slide master, font family, and color tokens.
- Replace text inside existing runs (`run.text = ...`) rather than wiping paragraphs/placeholders, so font sizes and colors stay intact.

## Quality Gate Before Delivery

Run `office(action="verify", path="deck.pptx")`. Confirm:
- Zero OOXML errors, zero out-of-bounds shapes, zero text overlaps or clipped text boxes.
- Visual contact sheet shows clean whitespace, sharp contrast, aligned columns, legible tables/charts, and flawless CJK rendering.
