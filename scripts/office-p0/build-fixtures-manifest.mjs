#!/usr/bin/env node
// Build tests/fixtures/office-p0/manifest.json from the fixture tree.
// Records sha256, size, format, category, provenance and expected live
// behavior (verified separately by verify.mjs / bench-office.mjs). No network.

import { createHash } from "node:crypto"
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs"
import { dirname, join, relative, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
export const FIXTURE_ROOT = join(ROOT, "tests/fixtures/office-p0")
export const MANIFEST_PATH = join(FIXTURE_ROOT, "manifest.json")

const PLAN_DIR = "/Users/guang/.codex/visualizations/2026/12/30/01a2c462-7134-77a0-8426-001d7c549b02"

export const BASELINE = {
  "baseline/青禾图书馆延时开放试点.pptx": {
    origin: `${PLAN_DIR}/青禾图书馆延时开放试点.pptx`,
    sha256: "db2ed349ce6ffc48b7b1240a140c66a9d81aa4eb82f792714f87506c543c1772",
    title: "青禾图书馆延时开放试点（4 页 PPT 基线）",
    notes: "青禾 PPT 基线：第 4 页标题与“人力成本”段是 P2 验收目标。",
  },
  "baseline/青禾试点.xlsx": {
    origin: `${PLAN_DIR}/青禾试点.xlsx`,
    sha256: "eccabe920325178a7992cea8f392e54611d83d1bd6629d1da7b8d93f99dde610",
    title: "青禾试点（Excel 基线）",
    notes: "B2=38 C2=29 D2=SUM(B2:C2)，缓存值 67；改 B2=40 后目标 69（当前不重算）。",
  },
  "baseline/青禾试点.docx": {
    origin: `${PLAN_DIR}/青禾试点.docx`,
    sha256: "6f1a1507df79c51f825b6df9cde538f9bc9949a15083d9a358c884562962cfe1",
    title: "青禾试点（Word 基线）",
    notes: "含“21:00”待加粗段落、评估段与值班表格。",
  },
}

export const SUPPLEMENTAL = {
  "supplemental/青禾-编辑验证.pptx": {
    origin: `${PLAN_DIR}/青禾-编辑验证.pptx`,
    sha256: "b728e71d1efd18dadedcf4fb0f1871d639967f7364c809d0dc380cc670272377",
    title: "青禾编辑验证（PPT 补充基线）",
    notes: "上一轮手工编辑验证产物，仅作对照，不作为 P2 验收目标。",
  },
}

// Per-fixture expected Harness behavior in the current working tree.
// Populated from the P0 probe (target/debug/harness + HTTP API) and marked
// `observed: true` only where verified against the live server.
const EXPECTED = {
  "blank/pptx/blank.pptx": { scenario: "空白 PPT（0 形状）", open: 200, blocks: 0, slides_pages: 1, slides_nodes: 0, unique_editable_shape: false },
  "blank/pptx/no-text-shapes.pptx": { scenario: "仅无文本框形状", open: 200, blocks: 0, slides_pages: 1, slides_nodes: 1, unique_editable_shape: false },
  "blank/xlsx/blank.xlsx": { scenario: "空白薄（1 空表）", open: 200, blocks: 1, note: "空表骨架 block editable=false,label 空", unique_editable_cell: false },
  "blank/xlsx/blank-two-sheets.xlsx": { scenario: "双空表", open: 200, blocks: 2, note: "第一表为空表骨架，第二表 A1=首格", unique_editable_cell: false },
  "blank/docx/blank.docx": { scenario: "空白文档（仅 sectPr）", open: 200, blocks: 0, unique_paragraph: false },
  "blank/docx/single-empty-paragraph.docx": { scenario: "单空段落", open: 200, blocks: 1, unique_paragraph: true },
  "edge/pptx/complex-text.pptx": { scenario: "多 run 混合格式 + 越界对象", open: 200, blocks: 3, slides_off_slide: true, protected_text: true, pdf: 200 },
  "edge/pptx/chart-and-offslide.pptx": { scenario: "图表 + 完全出界对象", open: 200, blocks: 2, slides_off_slide: true, pdf: 200 },
  "edge/pptx/missing-xml-part.pptx": { scenario: "未声明 r:embed 前缀（XML 缺陷）", open: 400, error_code: "invalid_input", fallback_content: 200, note: "DocumentStore 拒绝（未知前缀 r）；默认 files/content 仍由 LibreOffice 返回 PDF" },
  "edge/xlsx/unicode-protected-formulas.xlsx": { scenario: "Unicode 表名/受保护表/公式/布尔/错误值", open: 200, blocks: 20, formula_no_cache: true, protected_sheet: true, unique_editable_cell: false },
  "edge/xlsx/shared-string-missing.xlsx": { scenario: "共享字符串索引越界", open: 400, error_code: "invalid_input", note: "只读文本抽取显示 [shared string #9] 占位" },
  "edge/xlsx/date1904.xlsx": { scenario: "1904 日期系统与数字日期", open: 200, blocks: 2, date1904: true, note: "仅显示原始序列值 1/45291，无日期换算" },
  "edge/docx/hyperlink-and-breaks.docx": { scenario: "超链接 + 分页符 + 重复段落", open: 200, blocks: 6, read_only_paragraph: true, duplicate_paragraph: true, note: "超链接段与分页段 editable=false；重复段落靠 sha+序号去重 block_id" },
  "edge/docx/deep-inline-and-sdt.docx": { scenario: "sdt/域/多 run 内联", open: 200, blocks: 4, note: "sdt 内容可读，域/修订等结构不支持编辑" },
  "edge/docx/corrupt-part.docx": { scenario: "styles.xml 损坏（正文完好）", open: 200, blocks: 1, note: "只解析 word/document.xml，不因 styles.xml 失败；样式渲染降级未验证" },
  "invalid/pptx/not-a-zip.pptx": { scenario: "非 ZIP", open: 400, error_code: "invalid_input", content_default: 200 },
  "invalid/pptx/broken-slide-xml.pptx": { scenario: "slide XML 未闭合", open: 400, error_code: "invalid_input" },
  "invalid/pptx/missing-content-types.pptx": { scenario: "缺 [Content_Types].xml", open: 200, blocks: 1, note: "DocumentStore 未校验 [Content_Types].xml" },
  "invalid/xlsx/not-a-zip.xlsx": { scenario: "非 ZIP", open: 400, error_code: "invalid_input", content_default: 200 },
  "invalid/xlsx/missing-workbook.xlsx": { scenario: "缺 xl/workbook.xml", open: 200, content_default: 400, note: "打开会话成功，但工作簿读取报 missing part xl/workbook.xml" },
  "invalid/xlsx/truncated-sheet.xlsx": { scenario: "sheet XML 截断", open: 400, error_code: "invalid_input" },
  "invalid/docx/not-a-zip.docx": { scenario: "非 ZIP", open: 400, error_code: "invalid_input", content_default: 200 },
  "invalid/docx/missing-document.docx": { scenario: "缺 word/document.xml", open: 400, error_code: "invalid_input" },
  "invalid/docx/missing-body-close.docx": { scenario: "body 未闭合", open: 400, error_code: "invalid_input" },
}

function walk(dir, base = dir) {
  const out = []
  for (const name of readdirSync(dir).sort()) {
    const full = join(dir, name)
    const stat = statSync(full)
    if (stat.isDirectory()) { if (name !== "screenshots") out.push(...walk(full, base)) }
    else if (/\.(pptx|xlsx|docx)$/i.test(name)) out.push(full)
  }
  return out
}

export function buildFixtureManifest() {
  const files = []
  for (const full of walk(FIXTURE_ROOT)) {
    const rel = relative(FIXTURE_ROOT, full).replaceAll("\\", "/")
    const bytes = readFileSync(full)
    const format = rel.split(".").pop().toLowerCase()
    const category = rel.startsWith("baseline/") ? "baseline"
      : rel.startsWith("supplemental/") ? "supplemental"
      : rel.startsWith("blank/") ? "blank"
      : rel.startsWith("edge/") ? "edge" : "invalid"
    const known = BASELINE[rel] || SUPPLEMENTAL[rel]
    const expected = EXPECTED[rel] || {}
    files.push({
      path: rel,
      format,
      category,
      bytes: bytes.length,
      sha256: createHash("sha256").update(bytes).digest("hex"),
      title: known?.title ?? expected.scenario ?? null,
      provenance: known?.origin
        ? { kind: "copied_from_plan", origin: known.origin, copied_unmodified: true }
        : { kind: "generated", script: "scripts/office-p0/generate_fixtures.py", deterministic: true, note: "固定 ZIP 时间 2026-01-01" },
      baseline_expected_sha256: known?.sha256 ?? null,
      notes: known?.notes ?? expected.note ?? null,
      expected: Object.keys(expected).length ? { observed: true, ...expected } : null,
    })
  }
  const byCategory = {}
  for (const f of files) byCategory[f.category] = (byCategory[f.category] || 0) + 1
  return {
    schema: "harness-office-p0-fixtures/1",
    generated_by: "node scripts/office-p0/build-fixtures-manifest.mjs",
    fixture_root: "tests/fixtures/office-p0",
    counts: { total: files.length, by_category: byCategory },
    baseline_sha256: Object.fromEntries(Object.entries(BASELINE).map(([path, v]) => [path, v.sha256])),
    baseline_origins: Object.fromEntries(Object.entries(BASELINE).map(([path, v]) => [path, v.origin])),
    supplemental_sha256: Object.fromEntries(Object.entries(SUPPLEMENTAL).map(([path, v]) => [path, v.sha256])),
    files,
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const manifest = buildFixtureManifest()
  writeFileSync(MANIFEST_PATH, JSON.stringify(manifest, null, 2) + "\n")
  console.log(`wrote ${MANIFEST_PATH} (${manifest.counts.total} files: ${JSON.stringify(manifest.counts.by_category)})`)
  for (const f of manifest.files) if (f.category === "baseline" && f.sha256 !== f.baseline_expected_sha256) {
    console.error(`baseline sha mismatch ${f.path}: ${f.sha256} != ${f.baseline_expected_sha256}`)
    process.exit(1)
  }
}
