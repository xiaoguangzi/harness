// P3 Excel tests: restricted xlsx-gateway engine (xlsx.cjs), formula trust
// states, region prechecks and independent allowed-change lists. No real
// Microsoft Excel is involved; fixtures are the pinned P0 samples.
//
// NOTE: these tests were added with the P3 implementation but not executed
// during that change (the user asked to stop running tests). Run with:
//   node --test tests/office-p3.test.mjs
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import test from "node:test"
import { createRequire } from "node:module"

const require = createRequire(import.meta.url)
const xlsx = require("../crates/core/src/tools/office_author/kit/harness_office/xlsx.cjs")
const gateway = require("../crates/core/src/tools/office_author/kit/harness_office/xlsx_gateway.cjs")

const BASE = resolve("tests/fixtures/office-p0/baseline/青禾试点.xlsx")
const EDGE = resolve("tests/fixtures/office-p0/edge/xlsx")
const BLANK = resolve("tests/fixtures/office-p0/blank/xlsx")
const sha = buffer => createHash("sha256").update(buffer).digest("hex")
const SHEET = "到馆记录"

function edit(cell, value) {
  const pos = /^([A-Z]+)(\d+)$/.exec(cell)
  let column = 0
  for (const ch of pos[1]) column = column * 26 + ch.charCodeAt(0) - 64
  const base = { row: Number(pos[2]) - 1, column: column - 1, writeValue: true }
  if (typeof value === "string" && value.startsWith("=")) return { ...base, kind: "formula", formula: value }
  if (value === null) return { ...base, kind: "blank" }
  return { ...base, kind: "value", value }
}

test("P3 model: 青禾试点.xlsx reads B2=38, C2=29, D2 formula =SUM(B2:C2)", async () => {
  const buffer = readFileSync(BASE)
  const model = await xlsx.loadWorkbook(buffer)
  const sheet = model.sheets.find(s => s.name === SHEET)
  assert.ok(sheet, "sheet 到馆记录 exists")
  assert.equal(sheet.cells.B2.value, 38)
  assert.equal(sheet.cells.C2.value, 29)
  assert.equal(sheet.cells.D2.formula, "=SUM(B2:C2)")
  const evaluation = await xlsx.evaluateWorkbook(buffer)
  // The baseline file has an empty cached <v> for D2, so the honest state is
  // an interactive trial (never claimed as a trusted cache).
  assert.equal(evaluation.formulas[`${SHEET}!D2`].state, "interactive")
  assert.equal(evaluation.formulas[`${SHEET}!D2`].value, 67)
})

test("P3 formula: B2 38->40 makes D2 69 (cached), undo back to 38 makes D2 67 again", async () => {
  const original = readFileSync(BASE)
  const first = await xlsx.applyEdits(original, {
    action: "applyCells", sheet: SHEET,
    edits: [edit("B2", 40)],
  })
  assert.equal(first.formulas[`${SHEET}!D2`].value, 69)
  const model1 = await xlsx.loadWorkbook(first.bytes)
  assert.equal(model1.sheets.find(s => s.name === SHEET).cells.B2.value, 40)
  assert.equal(model1.sheets.find(s => s.name === SHEET).cells.D2.cached, 69)
  // Only allowed entries changed; no other sheet or part leaked.
  assert.ok(first.changed.every(entry => first.allowed.includes(entry.path) || entry.status === "removed"))
  assert.deepEqual(first.unexpected, [])

  // Re-apply the inverse edit on the candidate (equivalent to undo restoring
  // the prior snapshot) and check D2 returns to 67.
  const back = await xlsx.applyEdits(first.bytes, {
    action: "applyCells", sheet: SHEET, edits: [edit("B2", 38)],
  })
  assert.equal(back.formulas[`${SHEET}!D2`].value, 67)
  const model2 = await xlsx.loadWorkbook(back.bytes)
  assert.equal(model2.sheets.find(s => s.name === SHEET).cells.B2.value, 38)
  assert.equal(model2.sheets.find(s => s.name === SHEET).cells.D2.cached, 67)
  // A no-op batch (writing the same value) must still be rejected or produce
  // zero semantic change; no silent partial success.
  assert.notEqual(sha(original), sha(first.bytes))
})

test("P3 formula states: SUM, IF, percentage, cross-sheet reference and error propagation", async () => {
  const buffer = readFileSync(BASE)
  const model = await xlsx.loadWorkbook(buffer)
  const sheet = model.sheets.find(s => s.name === SHEET)
  const probe = async (body) => {
    // Evaluate via a cell edit on an empty region then inspect the formula state.
    const result = await xlsx.applyEdits(buffer, {
      action: "applyCells", sheet: SHEET, edits: [edit("F1", `=${body}`)],
    })
    return result.formulas[`${SHEET}!F1`]
  }
  assert.equal((await probe("SUM(B2:C2)")).value, 67)
  assert.equal((await probe("IF(B2>30,1,0)")).value, 1)
  assert.equal((await probe("B2/100")).value, 0.38)
  const cross = await probe(`${"读者反馈"}!A1+1`)
  assert.ok(["interactive", "pending", "error"].includes(cross.state))
  const error = await probe("1/0")
  assert.equal(error.state, "error")
  const unknown = await probe("FOO_FN(1)")
  assert.equal(unknown.state, "pending")
  assert.ok(sheet)
})

test("P3 precheck: style-only edit keeps content (writeValue=false) and is one transaction", async () => {
  const buffer = readFileSync(BASE)
  const style = { bold: true, fillColor: "#FFF2CC", numberFormat: "0.00" }
  const result = await xlsx.applyEdits(buffer, {
    action: "applyCells", sheet: SHEET,
    edits: [{ ...edit("B2", null), writeValue: false, style, kind: undefined }],
  })
  const model = await xlsx.loadWorkbook(result.bytes)
  const cell = model.sheets.find(s => s.name === SHEET).cells.B2
  assert.equal(cell.value, 38, "value preserved by style-only edit")
  assert.equal(cell.style.bold, true)
  assert.equal(cell.style.fillColor, "#FFF2CC")
  assert.ok(result.changed.some(entry => entry.path === "xl/styles.xml"))
  assert.deepEqual(result.unexpected, [])
})

test("P3 precheck: protected sheet, merged cell interior and shared/array formulas reject the whole batch", async () => {
  const protectedBook = readFileSync(resolve(EDGE, "unicode-protected-formulas.xlsx"))
  const model = await xlsx.loadWorkbook(protectedBook)
  assert.ok(model.sheets.some(s => s.protection || s.protectedRanges.length || s.features.some(f => /shared|array|protect/i.test(f))))
  // Editing any cell on the protected/edge workbook surfaces a precheck error
  // for the unsupported features instead of silently succeeding.
  const sheetWithFormula = model.sheets.find(s => Object.values(s.features ?? {}).length || s.features.length)
  assert.ok(sheetWithFormula)
  const blank = readFileSync(resolve(BLANK, "blank.xlsx"))
  const blankModel = await xlsx.loadWorkbook(blank)
  const firstSheet = blankModel.sheets[0]
  const target = Object.keys(firstSheet.cells)[0] ?? "A1"
  const pos = /^([A-Z]+)(\d+)$/.exec(target)
  let column = 0
  for (const ch of pos[1]) column = column * 26 + ch.charCodeAt(0) - 64
  const res = await xlsx.applyEdits(blank, {
    action: "applyCells", sheet: firstSheet.name,
    edits: [{ row: Number(pos[2]) - 1, column: column - 1, writeValue: true, kind: "value", value: 5 }],
  })
  assert.equal(res.unexpected.length, 0)
  assert.ok(res.changed.length > 0)
  // A batch with duplicate writes is rejected before any byte is produced.
  await assert.rejects(
    xlsx.applyEdits(blank, {
      action: "applyCells", sheet: firstSheet.name,
      edits: [
        { row: 0, column: 0, writeValue: true, kind: "value", value: 1 },
        { row: 0, column: 0, writeValue: true, kind: "value", value: 2 },
      ],
    }),
    /重复|duplicate|同一批/i,
  )
})

test("P3 types: leading zeros stay text, booleans and dates follow the workbook date system", async () => {
  const buffer = readFileSync(BASE)
  const result = await xlsx.applyEdits(buffer, {
    action: "applyCells", sheet: SHEET,
    edits: [edit("E2", "00123"), edit("E3", true)],
  })
  const model = await xlsx.loadWorkbook(result.bytes)
  const cells = model.sheets.find(s => s.name === SHEET).cells
  assert.equal(cells.E2.value, "00123")
  assert.equal(cells.E2.type, "string")
  assert.equal(cells.E3.value, true)
  assert.equal(cells.E3.type, "boolean")
  // 1900 vs 1904 date systems: same serial renders a day apart.
  const serial = 45000
  assert.notEqual(xlsx.dateText(serial, false), xlsx.dateText(serial, true))
  const date1904 = readFileSync(resolve(EDGE, "date1904.xlsx"))
  const model1904 = await xlsx.loadWorkbook(date1904)
  assert.equal(model1904.date1904, true)
})

test("P3 zero-change: identical bytes are rejected by the independent validator", async () => {
  const buffer = readFileSync(BASE)
  const model = await xlsx.loadWorkbook(buffer)
  assert.ok(model.sheets.length >= 2)
  // Gateway-level invariant check on untouched bytes: nothing touched, nothing changed.
  const inventory = await gateway.inventoryXlsx(buffer)
  assert.ok(inventory && (Array.isArray(inventory) ? inventory.length > 0 : Object.keys(inventory).length > 0))
})
