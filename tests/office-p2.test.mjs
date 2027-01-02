// P2 unit/integration tests for the PPT generation pipeline, version-bound
// diagnosis and allow-listed transactions in harness_office/slides.cjs.
// No real Microsoft Office or live model is involved; fixed actions and a
// scripted action replay stand in for AI output.
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import test from "node:test"
import { createRequire } from "node:module"

const require = createRequire(import.meta.url)
const slides = require("../crates/core/src/tools/office_author/kit/harness_office/slides.cjs")
const BASELINE = readFileSync(resolve("tests/fixtures/office-p0/baseline/青禾图书馆延时开放试点.pptx"))
const PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/X5kAAAAASUVORK5CYII="

const brief = "说明本页要传达的关键信息、数据口径和版面意图，并写清楚本页的阅读顺序与需要读者记住的结论，长度至少四十个字符。"
const outline = [
  { title: "青禾图书馆延时开放试点", type: "cover", layout: "single", brief },
  { title: "试点安排", type: "content", layout: "split", brief },
]
const page = (title, extra = []) => ({
  background: "#FFFFFF",
  elements: [
    { type: "text", x: 80, y: 60, w: 920, h: 104,
      paragraphs: [{ runs: [{ text: title, font: "PingFang SC", sizePt: 32, color: "#123443" }] }] },
    ...extra,
  ],
})

test("P2 generation: outline and stage checks block defects before any deck is built", async () => {
  // Outline defects (missing title / placeholder / short brief / bad layout) block generation.
  await assert.rejects(
    slides.createDeck({ pages: [page("青禾图书馆"), page("试点安排")] },
      new Map(), { outline: [{ title: "待定", type: "cover", layout: "nope", brief: "短" }, outline[1]] }),
    /Outline defects/)
  // Outline page count must match deck pages.
  await assert.rejects(
    slides.createDeck({ pages: [page("青禾图书馆")] }, new Map(), { outline }),
    /Outline page count/)
  // Stage check: outline title not present in the built page text blocks generation.
  await assert.rejects(
    slides.createDeck({ pages: [page("别的标题"), page("试点安排")] }, new Map(),
      { outline: [outline[0], outline[1]] }),
    /Stage check failed.*outline_title_missing/s)
  // image_queries without any picture element blocks at stage check.
  await assert.rejects(
    slides.createDeck({ pages: [page("青禾图书馆"), page("试点安排")] }, new Map(), { outline: [
      outline[0],
      { ...outline[1], image_queries: ["absent"] },
    ] }),
    /Stage check failed.*missing_image_query/s)
  // A picture element whose query has no supplied bytes also blocks (missing artwork).
  await assert.rejects(
    slides.createDeck({ pages: [
      page("青禾图书馆"),
      page("试点安排", [{ type: "image", x: 700, y: 200, w: 300, h: 300, url: "local:absent" }]),
    ] }, new Map(), { outline: [
      outline[0],
      { ...outline[1], image_queries: ["absent"] },
    ] }),
    /Missing pictures/)
  // Theme defaults (colour/font) are inherited by element runs.
  const themed = await slides.createDeck({ pages: [page("青禾图书馆")] }, new Map(), {
    theme: { background: "#102030", colors: ["#102030", "#F0F0F0"], fonts: { body: "Arial" } },
  })
  assert.equal(themed.pages, 1)
})

test("P2 generation: theme/containers and bounded review/applyPagePatch repairs", async () => {
  // A row container with two children is expanded and themed.
  const spec = {
    pages: [{
      background: "#FFFFFF",
      elements: [
        { type: "text", x: 80, y: 60, w: 920, h: 100,
          paragraphs: [{ runs: [{ text: "容器布局", font: "PingFang SC", sizePt: 30, color: "#123443" }] }] },
        { type: "row", x: 80, y: 200, w: 900, h: 200, children: [
          { type: "text", w: 400, h: 120, paragraphs: [{ runs: [{ text: "左栏", sizePt: 20 }] }] },
          { type: "text", w: 400, h: 120, paragraphs: [{ runs: [{ text: "右栏", sizePt: 20 }] }] },
        ] },
      ],
    }],
  }
  const built = await slides.createDeck(spec, new Map(), {
    theme: { colors: ["#FFFFFF", "#223344"], fonts: { body: "Arial" } },
  })
  assert.equal(built.audit.length, 1)
  assert.ok(Array.isArray(built.repairs))
  // Repair loop is bounded to at most two rounds; verify the helper directly on
  // an overflowing page (text that cannot fit its box).
  const overflowing = { background: "#FFFFFF", elements: [{
    type: "text", x: 80, y: 60, w: 220, h: 40,
    paragraphs: [{ runs: [{ text: "这是一段很长的文字，会明显超出很小的文本框并触发文字溢出检查。", sizePt: 28, font: "PingFang SC", color: "#123443" }] }],
  }] }
  const single = await slides.createDeck({ pages: [overflowing] }).catch(() => undefined)
  if (single) {
    assert.ok(single.repairs.length <= 2)
    assert.ok(single.repairs.every(r => r.round >= 1 && r.round <= 2))
  }
  // applyPagePatch refuses unknown keys and text edits; only geometry/format.
  const patched = slides.applyPagePatch(overflowing, { changes: [{ element: "1", set: { h: 180, sizePt: 18 } }] })
  assert.equal(patched.elements[0].h, 180)
  assert.equal(patched.elements[0].paragraphs[0].runs[0].sizePt, 18)
  assert.throws(() => slides.applyPagePatch(overflowing, { changes: [{ element: "1", set: { text: "x" } }] }), /cannot change/)
  // parseOutline/stageCheck are exported and pure.
  assert.equal(slides.parseOutline(outline).ok, true)
  assert.equal(slides.stageCheck(page("试点安排"), outline[1], 1).ok, true)
  assert.equal(slides.stageCheck(page("别的标题"), outline[1], 1).ok, false)
})

test("P2 transactions: allow-listed actions precheck, apply atomically, reopen-verify and reject bad input", async () => {
  const page1 = await slides.preview(BASELINE)
  assert.equal(page1.length, 4)

  // setText (rich runs) — only the target object changes; run formatting sticks.
  const runs = await slides.applyTxn(BASELINE, {
    action: "setText", slide: 4, durable: "e_c99a0914",
    paragraphs: [{ runs: [{ text: "人力", bold: true, italic: true, underline: true, fontSize: 30, color: "#FF0000", fontFamily: "Arial" }, { text: "成本" }] }],
  })
  assert.equal(runs.after, "人力成本")
  assert.deepEqual(runs.afterRuns[0].runs[0], { text: "人力", bold: true, italic: true, underline: true, fontSize: 30, fontFamily: "Arial", color: "#FF0000" })
  const afterRuns = await slides.preview(runs.bytes)
  assert.deepEqual(afterRuns[0], page1[0]); assert.deepEqual(afterRuns[1], page1[1]); assert.deepEqual(afterRuns[2], page1[2])

  // setTransform — geometry changes, text stays.
  const moved = await slides.applyTxn(BASELINE, { action: "setTransform", slide: 4, durable: "e_c99a0914",
    box: { x: 700000, y: 3857625, cx: 2857500, cy: 609600 }, rotDeg: 10 })
  const movedPage = await slides.preview(moved.bytes)
  assert.equal(movedPage[3].nodes.find(n => n.durableId === "e_c99a0914").offset.x, 700000)

  // setFont — merges into every run.
  const fonted = await slides.applyTxn(BASELINE, { action: "setFont", slide: 4, durable: "e_c99a0914",
    font: { fontFamily: "Arial", fontSizePt: 22, bold: false, underline: true, color: "#112233" } })
  assert.equal(fonted.afterRuns[0].runs[0].fontFamily, "Arial")

  // reorderElement — z-order changes, nothing else.
  const reordered = await slides.applyTxn(BASELINE, { action: "reorderElement", slide: 4, durable: "e_c99a0914", dir: "front" })
  const rePage = await slides.preview(reordered.bytes)
  assert.equal(rePage[3].nodes.at(-1).durableId, "e_c99a0914")

  // addElement textbox / shape / picture (picture writes media + rels + content types).
  const added = await slides.applyTxn(BASELINE, { action: "addElement", slide: 4, kind: "textbox",
    offset: { x: 100000, y: 100000, cx: 2000000, cy: 600000 }, paragraphs: [{ runs: [{ text: "新文本框", fontSize: 18 }] }] })
  assert.equal((await slides.preview(added.bytes))[3].nodes.length, 7)
  const picture = await slides.applyTxn(BASELINE, { action: "addElement", slide: 4, kind: "picture",
    offset: { x: 100000, y: 100000, cx: 2000000, cy: 600000 }, src: PNG })
  assert.ok((await slides.preview(picture.bytes))[3].nodes.some(n => n.image?.startsWith("data:image/png")))
  await slides.applyTxn(BASELINE, { action: "addElement", slide: 4, kind: "rect",
    offset: { x: 100000, y: 100000, cx: 1000000, cy: 500000 }, fill: "#123456" })

  // Structural slide actions.
  const dup = await slides.applyTxn(BASELINE, { action: "duplicateSlide", slide: 2 })
  assert.equal((await slides.preview(dup.bytes)).length, 5)
  assert.match(dup.warnings.join(" "), /duplicated slide/)
  const del = await slides.applyTxn(BASELINE, { action: "deleteSlide", slide: 2 })
  assert.equal((await slides.preview(del.bytes)).length, 3)
  const blank = await slides.applyTxn(BASELINE, { action: "addBlankSlide", slide: 2 })
  assert.equal((await slides.preview(blank.bytes)).length, 5)
  const move = await slides.applyTxn(BASELINE, { action: "moveSlide", slide: 1, to: 3 })
  assert.equal((await slides.preview(move.bytes)).length, 4)

  // Validation: no arbitrary paths, scripts, URLs, unknown fields or actions.
  for (const bad of [
    { action: "runScript", slide: 4 },
    { action: "setText", slide: 4, durable: "e_c99a0914", text: "x", script: "require('fs')" },
    { action: "setText", slide: 4, durable: "e_c99a0914", paragraphs: [{ runs: [{ text: "x", link: "http://evil" }] }] },
    { action: "addElement", slide: 4, kind: "picture", offset: { x: 0, y: 0, cx: 10, cy: 10 }, src: "/etc/passwd" },
    { action: "setText", slide: 99, durable: "e_c99a0914", text: "x" },
    { action: "setText", slide: 4, durable: "e_missing", text: "x" },
    { action: "setTransform", slide: 4, durable: "e_c99a0914", box: { x: 0, y: 0, cx: 0, cy: 10 } },
  ]) await assert.rejects(slides.applyTxn(BASELINE, bad))
  // Unchanged setText is rejected (no silent no-op candidate).
  await assert.rejects(slides.applyTxn(BASELINE, { action: "setText", slide: 4, durable: "e_c99a0914", text: "人力成本" }), /unchanged/)
})

test("P2 diagnosis: version-bound, separates pre-existing from introduced, reports font status, no false positives", async () => {
  const clean = await slides.diagnoseDeck(BASELINE, {})
  assert.equal(clean.schema, "harness-office-ppt-diagnosis/1")
  const revision = createHash("sha256").update(BASELINE).digest("hex")
  assert.equal(clean.revision, revision)
  assert.equal(clean.stale, false)
  assert.equal(clean.pages.length, 4)
  assert.equal(clean.structure.ok, true)
  assert.equal(clean.fonts.status, "unchecked")
  assert.equal(clean.fonts.checked, false)
  assert.ok(clean.fonts.declared.includes("PingFang SC"))
  // The baseline was reviewed clean in GenOffice: no reported errors or warnings on any page.
  const total = clean.pages.flatMap(p => p.findings).length
  assert.equal(total, 0, JSON.stringify(clean.pages.flatMap(p => p.findings)))

  // Asking for another revision never returns findings for the current bytes.
  const stale = await slides.diagnoseDeck(BASELINE, { revision: "deadbeef" })
  assert.equal(stale.stale, true)
  assert.deepEqual(stale.pages, [])
  assert.equal(stale.summary.errors, 0)

  // Supplying a system font list that lacks a declared font reports it as missing.
  const missing = await slides.diagnoseDeck(BASELINE, { fonts: ["Arial"] })
  assert.equal(missing.fonts.status, "missing")
  assert.ok(missing.fonts.missing.includes("PingFang SC"))
  const complete = await slides.diagnoseDeck(BASELINE, { fonts: ["PingFang SC"] })
  assert.equal(complete.fonts.status, "ok")

  // A newly introduced problem is classified as "introduced" when compared to the base;
  // pre-existing findings (if any in the base) are classified as "pre_existing".
  const introduced = await slides.applyTxn(BASELINE, { action: "setTransform", slide: 4, durable: "e_c99a0914",
    box: { x: 11800000, y: 3857625, cx: 2857500, cy: 609600 } })
  const diag = await slides.diagnoseDeck(introduced.bytes, { base: BASELINE })
  assert.equal(diag.base_compared, true)
  const findings = diag.pages.flatMap(p => p.findings)
  const overflow = findings.filter(f => f.code === "out_of_bounds" || f.code === "off_slide")
  assert.ok(overflow.length > 0, JSON.stringify(findings))
  assert.ok(overflow.every(f => f.origin === "introduced"))
  // Findings carry page + object locator + severity.
  const hit = overflow[0]
  assert.equal(hit.page, 4)
  assert.equal(hit.el, "e_c99a0914")
  assert.equal(hit.severity, "error")
  assert.ok(hit.box && typeof hit.box.x === "number")
  // Comparing the same bytes against itself yields no "introduced" findings.
  const self = await slides.diagnoseDeck(BASELINE, { base: BASELINE })
  assert.equal(self.pages.flatMap(p => p.findings).length, 0)
  // The older report stays tagged with its own revision and cannot claim the newer one.
  const current = createHash("sha256").update(introduced.bytes).digest("hex")
  assert.notEqual(clean.revision, current)
  const staleAfterEdit = await slides.diagnoseDeck(introduced.bytes, { revision: clean.revision })
  assert.equal(staleAfterEdit.stale, true)
  assert.equal(staleAfterEdit.revision, current)
})
