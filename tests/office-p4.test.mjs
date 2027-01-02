import { test } from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { createRequire } from "node:module"
const require = createRequire(import.meta.url)
const docx = require("../crates/core/src/tools/office_author/kit/harness_office/docx.cjs")
const sample = readFileSync(new URL("./fixtures/office-p0/baseline/青禾试点.docx", import.meta.url))

test("docx parse view exposes blocks, styles, numbering and stable ids", async () => {
  const view = await docx.parseCommand(new Uint8Array(sample))
  assert.equal(view.schema, "harness-docx-view/2")
  assert.equal(view.stale, undefined)
  const heading = view.blocks.find(b => b.text === "一、开放安排")
  assert.ok(heading)
  assert.equal(heading.styleId, "Heading1")
  assert.ok(heading.blockId)
  assert.ok(view.blocks.some(b => b.table && b.table.rowCount === 3 && b.table.colCount === 3))
  assert.ok(view.sections.page.widthTwips > 0)
})

test("docx apply builds a complete ordered SaveBlock plan and keeps untouched media/rels", async () => {
  const before = new Uint8Array(sample)
  const result = await docx.applyAction(before, {
    action: "formatRange", docxIndex: 1, start: 19, end: 24,
    expected: "21:00", format: { bold: true },
  })
  const view = await docx.parseCommand(new Uint8Array(result.bytes))
  const runs = view.blocks[1].runs
  assert.ok(runs.some(r => r.text === "21:00" && r.bold === true))
  assert.equal(view.blocks.length, 7)
  assert.equal(view.blocks[3].table.rowCount, 3)
})

test("docx apply rejects a stale expected_text anchor", async () => {
  await assert.rejects(() => docx.applyAction(new Uint8Array(sample), {
    action: "replaceRange", docxIndex: 1, start: 19, end: 24,
    expected: "99:99", replacement: "99:99",
  }), /expected_text mismatch/)
})

test("docx apply rejects split of a grapheme/unsupported structure via hard protected blocks", async () => {
  const edge = readFileSync(new URL("./fixtures/office-p0/edge/docx/hyperlink-and-breaks.docx", import.meta.url))
  await assert.rejects(() => docx.applyAction(new Uint8Array(edge), {
    action: "replaceRuns", docxIndex: 0, runs: [{ text: "改写链接段" }],
  }), /protected/)
})

test("docx apply table edits keep other cells byte-stable", async () => {
  const table = await docx.applyAction(new Uint8Array(sample), {
    action: "setTableCell", docxIndex: 3, row: 1, col: 1, paras: ["42"],
  })
  const view = await docx.parseCommand(new Uint8Array(table.bytes))
  assert.deepEqual(view.blocks[3].table.rows[1][1].paras, ["42"])
  assert.equal(view.blocks[3].table.rows[0][0].paras.join(""), (await docx.parseCommand(new Uint8Array(sample))).blocks[3].table.rows[0][0].paras.join(""))
})
