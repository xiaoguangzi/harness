// High-craft 16:9 PptxGenJS authoring helpers for Harness Office.
import PptxGenJS from "pptxgenjs";
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const PALETTES = {
  editorial: {
    name: "editorial",
    primary: "1F2937",
    accent: "C25934",
    secondary: "3B6E8C",
    ink: "27272A",
    muted: "6B7280",
    border: "D9D9D9",
    surface: "F6F5F1",
    paper: "FFFFFF",
    series: ["C25934", "3B6E8C", "5B8A72", "D49B54", "7C6F9F", "8D99AE"],
  },
  executive: {
    name: "executive",
    primary: "1B365D",
    accent: "2563EB",
    secondary: "0D9488",
    ink: "1F2937",
    muted: "64748B",
    border: "CBD5E1",
    surface: "F1F5F9",
    paper: "FFFFFF",
    series: ["1B365D", "2563EB", "0D9488", "D97706", "7C3AED", "64748B"],
  },
  slate: {
    name: "slate",
    primary: "1E293B",
    accent: "0F766E",
    secondary: "B45309",
    ink: "334155",
    muted: "64748B",
    border: "D1D5DB",
    surface: "F8FAFC",
    paper: "FFFFFF",
    series: ["0F766E", "334155", "B45309", "2563EB", "6D28D9", "94A3B8"],
  },
  forest: {
    name: "forest",
    primary: "14362B",
    accent: "1E7A5C",
    secondary: "B8860B",
    ink: "1F2E28",
    muted: "5F716A",
    border: "D4DFDA",
    surface: "F2F7F5",
    paper: "FFFFFF",
    series: ["1E7A5C", "B8860B", "2E6F95", "C05621", "6B5B95", "7A8B83"],
  },
  warm: {
    name: "warm",
    primary: "2B2118",
    accent: "C85A32",
    secondary: "2D6A7B",
    ink: "382E26",
    muted: "786D63",
    border: "E2DCD3",
    surface: "FAF7F2",
    paper: "FFFFFF",
    series: ["C85A32", "2D6A7B", "6C8A5C", "D49A3A", "8B6D8E", "9C948A"],
  },
};

export function getPalette(name = "executive") {
  return PALETTES[String(name || "executive").toLowerCase()] || PALETTES.executive;
}

export function resolveFont() {
  if (process.platform === "darwin") return "PingFang SC";
  if (process.platform === "win32") return "Microsoft YaHei";
  return "Noto Sans CJK SC";
}

export function createDeck({ title = "", author = "", palette = getPalette("executive"), font = resolveFont() } = {}) {
  const pptx = new PptxGenJS();
  pptx.layout = "LAYOUT_WIDE"; // 13.333 x 7.5 in
  pptx.title = title;
  if (author) pptx.author = author;
  pptx.theme = { headFontFace: font, bodyFontFace: font };
  return { pptx, palette, font };
}

export function addCover(pptx, { kicker = "", title, subtitle = "", meta = "", dark = true, palette = getPalette("executive"), font = resolveFont() }) {
  const slide = pptx.addSlide();
  slide.background = { color: dark ? palette.primary : palette.paper };
  const fg = dark ? "FFFFFF" : palette.primary;
  const subColor = dark ? "D7E3F4" : palette.muted;

  // Clean editorial left accent bar
  slide.addShape(pptx.ShapeType.rect, { x: 0, y: 0, w: 0.22, h: 7.5, fill: { color: palette.accent }, line: { type: "none" } });
  slide.addShape(pptx.ShapeType.rect, { x: 0.85, y: 1.55, w: 0.9, h: 0.06, fill: { color: palette.accent }, line: { type: "none" } });

  if (kicker) {
    slide.addText(kicker.toUpperCase(), {
      x: 0.85, y: 1.78, w: 11.4, h: 0.36,
      fontFace: font, fontSize: 11, bold: true, color: dark ? "93C5FD" : palette.accent, charSpacing: 1.5, margin: 0,
    });
  }
  slide.addText(String(title || "").replace(/[.。]$/, ""), {
    x: 0.85, y: kicker ? 2.22 : 1.9, w: 11.4, h: 1.9,
    fontFace: font, fontSize: 34, bold: true, color: fg, valign: "top", margin: 0, lineSpacingMultiple: 1.15,
  });
  if (subtitle) {
    slide.addText(subtitle, {
      x: 0.85, y: 4.3, w: 10.6, h: 0.95,
      fontFace: font, fontSize: 16, color: subColor, valign: "top", margin: 0, lineSpacingMultiple: 1.25,
    });
  }
  if (meta) {
    slide.addShape(pptx.ShapeType.line, { x: 0.85, y: 6.15, w: 11.4, h: 0, line: { color: dark ? "3B557D" : palette.border, pt: 0.75 } });
    slide.addText(meta, {
      x: 0.85, y: 6.32, w: 11.4, h: 0.4,
      fontFace: font, fontSize: 11, color: subColor, margin: 0,
    });
  }
  return slide;
}

export function addSectionDivider(pptx, { number = "", title, subtitle = "", palette = getPalette("executive"), font = resolveFont() }) {
  const slide = pptx.addSlide();
  slide.background = { color: palette.primary };
  slide.addShape(pptx.ShapeType.rect, { x: 0, y: 0, w: 0.22, h: 7.5, fill: { color: palette.accent }, line: { type: "none" } });
  if (number) {
    slide.addText(String(number), {
      x: 0.9, y: 2.0, w: 3, h: 0.85,
      fontFace: font, fontSize: 44, bold: true, color: palette.accent, margin: 0,
    });
  }
  slide.addText(String(title || "").replace(/[.。]$/, ""), {
    x: 0.9, y: number ? 2.95 : 2.6, w: 11.2, h: 1.2,
    fontFace: font, fontSize: 32, bold: true, color: "FFFFFF", margin: 0,
  });
  if (subtitle) {
    slide.addText(subtitle, {
      x: 0.9, y: 4.25, w: 10.5, h: 0.8,
      fontFace: font, fontSize: 15, color: "CBD5E1", margin: 0,
    });
  }
  return slide;
}

export function addHeader(slide, { kicker = "", title, subtitle = "", palette = getPalette("executive"), font = resolveFont() }) {
  slide.background = { color: palette.paper };
  let y = 0.36;
  if (kicker) {
    slide.addText(kicker.toUpperCase(), {
      x: 0.65, y, w: 12.0, h: 0.26,
      fontFace: font, fontSize: 9.5, bold: true, color: palette.accent, charSpacing: 1.2, margin: 0,
    });
    y += 0.24;
  }
  slide.addText(String(title || "").replace(/[.。]$/, ""), {
    x: 0.65, y, w: 12.03, h: 0.52,
    fontFace: font, fontSize: 22, bold: true, color: palette.primary, valign: "middle", margin: 0,
  });
  y += 0.52;
  if (subtitle) {
    slide.addText(subtitle, {
      x: 0.65, y, w: 12.03, h: 0.34,
      fontFace: font, fontSize: 11.5, color: palette.muted, valign: "top", margin: 0,
    });
    y += 0.34;
  }
  slide.addShape("line", { x: 0.65, y: y + 0.04, w: 12.03, h: 0, line: { color: palette.border, pt: 0.75 } });
  return y + 0.16;
}

export function addFooter(slide, { source = "", page = "", total = "", palette = getPalette("executive"), font = resolveFont() }) {
  slide.addShape("line", { x: 0.65, y: 6.96, w: 12.03, h: 0, line: { color: palette.border, pt: 0.5 } });
  if (source) {
    slide.addText(source, {
      x: 0.65, y: 7.03, w: 10.5, h: 0.3,
      fontFace: font, fontSize: 8.5, color: palette.muted, margin: 0,
    });
  }
  if (page !== "" && page !== null && page !== undefined) {
    const label = total ? `${page} / ${total}` : `${page}`;
    slide.addText(label, {
      x: 11.4, y: 7.03, w: 1.28, h: 0.3,
      fontFace: font, fontSize: 8.5, color: palette.muted, align: "right", margin: 0,
    });
  }
}

export function addKpiStrip(slide, stats, { x = 0.65, y = 1.6, w = 12.03, h = 1.25, gap = 0.22, palette = getPalette("executive"), font = resolveFont() } = {}) {
  const count = stats.length || 1;
  const cardW = (w - gap * (count - 1)) / count;
  stats.forEach((item, idx) => {
    const cx = x + idx * (cardW + gap);
    slide.addShape("roundRect", {
      x: cx, y, w: cardW, h,
      fill: { color: palette.surface },
      line: { color: palette.border, pt: 0.6 },
      rectRadius: 0.06,
    });
    slide.addShape("rect", {
      x: cx, y, w: cardW, h: 0.06,
      fill: { color: idx === 0 ? palette.accent : palette.primary },
      line: { type: "none" },
    });
    slide.addText(String(item.value ?? ""), {
      x: cx + 0.18, y: y + 0.16, w: cardW - 0.36, h: 0.52,
      fontFace: font, fontSize: 26, bold: true, color: idx === 0 ? palette.accent : palette.primary, margin: 0,
    });
    slide.addText(String(item.label ?? ""), {
      x: cx + 0.18, y: y + 0.68, w: cardW - 0.36, h: 0.28,
      fontFace: font, fontSize: 10.5, bold: true, color: palette.ink, margin: 0,
    });
    if (item.note) {
      slide.addText(String(item.note), {
        x: cx + 0.18, y: y + 0.94, w: cardW - 0.36, h: 0.24,
        fontFace: font, fontSize: 9.5, color: palette.muted, margin: 0,
      });
    }
  });
}

export function addCards(slide, items, { x = 0.65, y = 1.65, w = 12.03, h = 4.9, cols = 2, gapX = 0.25, gapY = 0.24, palette = getPalette("executive"), font = resolveFont() } = {}) {
  const rows = Math.ceil(items.length / cols) || 1;
  const cw = (w - gapX * (cols - 1)) / cols;
  const ch = (h - gapY * (rows - 1)) / rows;
  items.forEach((item, idx) => {
    const r = Math.floor(idx / cols);
    const c = idx % cols;
    const cx = x + c * (cw + gapX);
    const cy = y + r * (ch + gapY);
    slide.addShape("roundRect", {
      x: cx, y: cy, w: cw, h: ch,
      fill: { color: palette.surface },
      line: { color: palette.border, pt: 0.6 },
      rectRadius: 0.06,
    });
    slide.addShape("rect", {
      x: cx, y: cy + 0.16, w: 0.06, h: Math.max(0.32, ch - 0.32),
      fill: { color: palette.series[idx % palette.series.length] },
      line: { type: "none" },
    });
    slide.addText(String(item.title ?? ""), {
      x: cx + 0.22, y: cy + 0.16, w: cw - 0.36, h: 0.36,
      fontFace: font, fontSize: 13.5, bold: true, color: palette.primary, margin: 0,
    });
    slide.addText(String(item.body ?? item.text ?? ""), {
      x: cx + 0.22, y: cy + 0.56, w: cw - 0.36, h: Math.max(0.4, ch - 0.7),
      fontFace: font, fontSize: 11.5, color: palette.ink, valign: "top", margin: 0, lineSpacingMultiple: 1.25,
    });
  });
}

export function addCompare(slide, left, right, { x = 0.65, y = 1.65, w = 12.03, h = 4.95, gap = 0.3, palette = getPalette("executive"), font = resolveFont() } = {}) {
  const colW = (w - gap) / 2;
  [
    { side: left, sx: x, highlight: false },
    { side: right, sx: x + colW + gap, highlight: true },
  ].forEach(({ side, sx, highlight }) => {
    slide.addShape("roundRect", {
      x: sx, y, w: colW, h,
      fill: { color: highlight ? palette.surface : palette.paper },
      line: { color: highlight ? palette.accent : palette.border, pt: highlight ? 1.2 : 0.75 },
      rectRadius: 0.06,
    });
    slide.addShape("rect", {
      x: sx, y, w: colW, h: 0.54,
      fill: { color: highlight ? palette.primary : palette.surface },
      line: { type: "none" },
    });
    slide.addText(String(side.title ?? ""), {
      x: sx + 0.24, y: y + 0.08, w: colW - 0.48, h: 0.38,
      fontFace: font, fontSize: 14, bold: true, color: highlight ? "FFFFFF" : palette.primary, valign: "middle", margin: 0,
    });
    const bullets = (side.bullets || []).map((b) => ({
      text: String(b),
      options: { bullet: true, breakLine: true, paraSpaceAfter: 8 },
    }));
    slide.addText(bullets, {
      x: sx + 0.26, y: y + 0.72, w: colW - 0.52, h: h - 0.9,
      fontFace: font, fontSize: 12.5, color: palette.ink, valign: "top", margin: 0, lineSpacingMultiple: 1.25,
    });
  });
}

export function addTimeline(slide, steps, { x = 0.65, y = 2.0, w = 12.03, h = 4.2, palette = getPalette("executive"), font = resolveFont() } = {}) {
  const n = steps.length || 1;
  const gap = 0.22;
  const stepW = (w - gap * (n - 1)) / n;
  // Connecting horizontal track
  slide.addShape("line", {
    x: x + stepW / 2, y: y + 0.32, w: w - stepW, h: 0,
    line: { color: palette.border, pt: 2.0 },
  });
  steps.forEach((step, idx) => {
    const sx = x + idx * (stepW + gap);
    const color = palette.series[idx % palette.series.length];
    slide.addShape("ellipse", {
      x: sx + stepW / 2 - 0.28, y: y + 0.04, w: 0.56, h: 0.56,
      fill: { color },
      line: { color: palette.paper, pt: 1.5 },
    });
    slide.addText(String(step.step ?? idx + 1), {
      x: sx + stepW / 2 - 0.28, y: y + 0.04, w: 0.56, h: 0.56,
      fontFace: font, fontSize: 13, bold: true, color: "FFFFFF", align: "center", valign: "middle", margin: 0,
    });
    slide.addShape("roundRect", {
      x: sx, y: y + 0.82, w: stepW, h: h - 0.82,
      fill: { color: palette.surface },
      line: { color: palette.border, pt: 0.6 },
      rectRadius: 0.06,
    });
    slide.addText(String(step.title ?? ""), {
      x: sx + 0.16, y: y + 0.96, w: stepW - 0.32, h: 0.45,
      fontFace: font, fontSize: 12.5, bold: true, color: palette.primary, margin: 0,
    });
    slide.addText(String(step.body ?? step.text ?? ""), {
      x: sx + 0.16, y: y + 1.44, w: stepW - 0.32, h: h - 1.62,
      fontFace: font, fontSize: 10.8, color: palette.ink, valign: "top", margin: 0, lineSpacingMultiple: 1.22,
    });
  });
}

export function addCleanTable(slide, headers, rows, { x = 0.65, y = 1.65, w = 12.03, colW = null, numericCols = [], palette = getPalette("executive"), font = resolveFont() } = {}) {
  const numSet = new Set(numericCols);
  const tableRows = [
    headers.map((h, idx) => ({
      text: String(h),
      options: {
        bold: true, color: "FFFFFF", fill: { color: palette.primary },
        align: numSet.has(idx) ? "right" : "left", valign: "middle", fontSize: 11, fontFace: font,
      },
    })),
    ...rows.map((row, rIdx) =>
      row.map((val, cIdx) => ({
        text: String(val ?? ""),
        options: {
          color: palette.ink,
          fill: { color: rIdx % 2 === 1 ? palette.surface : palette.paper },
          align: numSet.has(cIdx) ? "right" : "left",
          valign: "middle",
          fontSize: 10.5,
          fontFace: font,
        },
      }))
    ),
  ];
  slide.addTable(tableRows, {
    x, y, w,
    colW: colW || undefined,
    border: { type: "solid", pt: 0.5, color: palette.border },
    margin: [6, 8, 6, 8],
    autoPage: false,
  });
}

export function addNativeChart(slide, pptx, { type = "bar", x = 0.65, y = 1.7, w = 7.4, h = 4.6, categories = [], series = [], title = "", palette = getPalette("executive"), font = resolveFont() }) {
  const chartMap = {
    bar: pptx.ChartType.bar,
    column: pptx.ChartType.bar,
    line: pptx.ChartType.line,
    pie: pptx.ChartType.pie,
    doughnut: pptx.ChartType.doughnut,
  };
  const chartType = chartMap[String(type).toLowerCase()] || pptx.ChartType.bar;
  const data = series.map((s) => ({
    name: s.name || "Series",
    labels: categories,
    values: s.values,
  }));
  slide.addChart(chartType, data, {
    x, y, w, h,
    barDir: String(type).toLowerCase() === "hbar" ? "bar" : "col",
    chartColors: palette.series.slice(0, Math.max(series.length, categories.length)),
    showLegend: series.length > 1 || type === "pie" || type === "doughnut",
    legendPos: "b",
    showTitle: Boolean(title),
    title: title || undefined,
    titleFontFace: font,
    titleFontSize: 12,
    catAxisLabelFontFace: font,
    catAxisLabelFontSize: 10,
    valAxisLabelFontFace: font,
    valAxisLabelFontSize: 10,
    valGridLine: { color: palette.border, style: "dash", size: 0.5 },
    catGridLine: { style: "none" },
    showValue: series.length <= 2 && categories.length <= 8,
    dataLabelFontFace: font,
    dataLabelFontSize: 9.5,
    dataLabelColor: palette.ink,
  });
}

export function addCallout(slide, { title, body, x = 0.65, y = 5.5, w = 12.03, h = 1.1, palette = getPalette("executive"), font = resolveFont() }) {
  slide.addShape("roundRect", {
    x, y, w, h,
    fill: { color: palette.surface },
    line: { color: palette.border, pt: 0.6 },
    rectRadius: 0.05,
  });
  slide.addShape("rect", {
    x, y, w: 0.08, h,
    fill: { color: palette.accent },
    line: { type: "none" },
  });
  slide.addText(String(title || ""), {
    x: x + 0.24, y: y + 0.12, w: w - 0.4, h: 0.3,
    fontFace: font, fontSize: 11.5, bold: true, color: palette.primary, margin: 0,
  });
  slide.addText(String(body || ""), {
    x: x + 0.24, y: y + 0.44, w: w - 0.4, h: Math.max(0.4, h - 0.54),
    fontFace: font, fontSize: 11, color: palette.ink, valign: "top", margin: 0, lineSpacingMultiple: 1.2,
  });
}

export async function saveDeck(pptx, outputPath, cjkFont = resolveFont()) {
  await pptx.writeFile({ fileName: outputPath });
  // Ensure <a:ea typeface="..."> is present for CJK text so LibreOffice/PowerPoint render crisply.
  const py = process.env.HARNESS_OFFICE_PYTHON || "python3";
  const kitDir = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
  spawnSync(
    py,
    ["-c", "import sys; from harness_office.pptx_helpers import ensure_pptx_cjk_fonts; ensure_pptx_cjk_fonts(sys.argv[1], sys.argv[2])", outputPath, cjkFont],
    { env: { ...process.env, PYTHONPATH: kitDir }, stdio: "ignore" }
  );
}
