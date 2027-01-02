// P3 Excel: pure mapping between Harness' XLSX workbook view (xlsx-gateway
// model + formula trust state) and Univer's workbook snapshot (IWorkbookData).
// Nothing here imports Univer at runtime — types are structural so the module
// can be unit-tested and used without loading Univer.
import type { DocumentCellEdit, DocumentCellStyle, DocumentCellValue, XlsxFormulaState, XlsxWorkbookView } from "@harness/sdk"
import { a1Of, cellDisplay, columnWidthPx, formulaStateOf, parseA1, rangeOf, rowHeightPx } from "./xlsxModel"

// Univer CellValueType enum values (kept as constants to avoid a runtime import).
const UNIVER_STRING = 1
const UNIVER_NUMBER = 2
const UNIVER_BOOLEAN = 3
const UNIVER_FORCE_STRING = 4

// Univer BorderStyleTypes enum values.
const BORDER_STYLE: Record<string, number> = {
  thin: 1, hair: 2, dotted: 3, dashed: 4, dashDot: 5, dashDotDot: 6, double: 7,
  medium: 8, mediumDashed: 9, mediumDashDot: 10, mediumDashDotDot: 11, slantDashDot: 12, thick: 13,
}

type UniverStyle = Record<string, unknown>
export type UniverCellData = { v?: DocumentCellValue | null; t?: number; s?: string; f?: string; p?: unknown }
export type UniverWorksheet = {
  id: string; name: string; rowCount: number; columnCount: number
  cellData: Record<number, Record<number, UniverCellData>>
  mergeData: { startRow: number; endRow: number; startColumn: number; endColumn: number }[]
  rowData: Record<number, { h?: number; hd?: number; ia?: number }>
  columnData: Record<number, { w?: number; hd?: number }>
  freeze: { xSplit: number; ySplit: number; startRow: number; startColumn: number }
  defaultRowHeight: number; defaultColumnWidth: number; zoomRatio: number
}
export type UniverWorkbook = {
  id: string; name: string; sheetOrder: string[]
  styles: Record<string, UniverStyle>
  sheets: Record<string, UniverWorksheet>
}

export type Projection = {
  workbook: UniverWorkbook
  /** Univer style key -> Harness style (for diffing style-only edits). */
  styleOwners: Record<string, string>
}

function hexToRgb(hex: string): string | undefined {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex.trim())
  return m ? "#" + m[1].toUpperCase() : undefined
}

/** Harness cell style -> Univer IStyleData (only present fields). */
export function toUniverStyle(style: DocumentCellStyle): UniverStyle {
  const out: UniverStyle = {}
  if (style.bold) out.bl = 1
  if (style.italic) out.it = 1
  if (style.underline) out.ul = { s: 1 }
  if (style.strikethrough) out.st = { s: 1 }
  if (style.fontFamily) out.ff = style.fontFamily
  if (style.fontSize) out.fs = style.fontSize
  if (style.fontColor) {
    const rgb = hexToRgb(style.fontColor)
    if (rgb) out.cl = { rgb }
  }
  if (style.fillColor) {
    const rgb = hexToRgb(style.fillColor)
    if (rgb) out.bg = { rgb }
  }
  if (style.numberFormat) out.n = { pattern: style.numberFormat }
  if (style.horizontalAlignment) {
    const align = style.horizontalAlignment === "general" ? undefined : style.horizontalAlignment === "justify" ? "justify" : style.horizontalAlignment === "centerContinuous" ? "center" : style.horizontalAlignment === "distributed" ? undefined : style.horizontalAlignment
    if (align) out.ht = align
  }
  if (style.borderTop || style.borderBottom || style.borderLeft || style.borderRight) {
    const border: Record<string, unknown> = {}
    const side = (border?: { style: string; color?: string } | null) => {
      if (!border) return undefined
      const styleType = BORDER_STYLE[border.style]
      if (!styleType) return undefined
      const color = border.color ? hexToRgb(border.color) : undefined
      return { s: styleType, cl: color ? { rgb: color } : { rgb: "#000000" } }
    }
    const top = side(style.borderTop); if (top) border.t = top
    const bottom = side(style.borderBottom); if (bottom) border.b = bottom
    const left = side(style.borderLeft); if (left) border.l = left
    const right = side(style.borderRight); if (right) border.r = right
    if (Object.keys(border).length) out.bd = border
  }
  return out
}

/** Canonical style key for dedupe (stable order). */
export function styleKey(style: DocumentCellStyle): string {
  return JSON.stringify(toUniverStyle(style))
}

/**
 * Project a Harness workbook view into a Univer workbook snapshot.
 * - The currently active sheet is loaded fully; all sheets are projected so
 *   switching tabs needs no reload (Univer keeps one workbook per mount).
 * - Formula cells carry the original formula in `f` and the displayed result
 *   (trusted cache / interactive trial / error text) in `v`; a pending formula
 *   with no cache keeps its formula and an empty cached value, never a made-up
 *   number.
 * - Row heights / column widths / hidden rows+cols / merges / freeze panes are
 *   mapped. Style objects are interned into `styles` keyed `s0…`.
 */
export function projectToUniver(view: XlsxWorkbookView, activeSheetName?: string): Projection | undefined {
  const model = view.model
  if (!model || !model.sheets.length) return undefined
  const styles: Record<string, UniverStyle> = {}
  const styleOwners: Record<string, string> = {}
  const styleIndex = new Map<string, string>()
  const internStyle = (style: DocumentCellStyle): string | undefined => {
    if (!style || Object.keys(style).length === 0) return undefined
    const univerStyle = toUniverStyle(style)
    if (Object.keys(univerStyle).length === 0) return undefined
    const key = JSON.stringify(univerStyle)
    let id = styleIndex.get(key)
    if (!id) {
      id = `s${styleIndex.size}`
      styleIndex.set(key, id)
      styles[id] = univerStyle
      styleOwners[id] = styleKey(style)
    }
    return id
  }
  const sheets: Record<string, UniverWorksheet> = {}
  const sheetOrder: string[] = []
  for (const sheet of model.sheets) {
    const sheetId = `sheet-${sheet.sheetId}`
    sheetOrder.push(sheetId)
    const rowCount = Math.min(1_048_576, Math.max(sheet.maxRow + 20, 100))
    const colCount = Math.min(16_384, Math.max(sheet.maxCol + 5, 20))
    const cellData: Record<number, Record<number, UniverCellData>> = {}
    for (const cell of Object.values(sheet.cells)) {
      const pos = parseA1(cell.address)
      if (!pos) continue
      const cellDataRow = cellData[pos.row - 1] ?? (cellData[pos.row - 1] = {})
      const item: UniverCellData = {}
      const display = cellDisplay(view, sheet, cell.address)
      const state = formulaStateOf(view, sheet.name, cell.address)
      if (cell.formula) {
        item.f = cell.formula
        if (display.state === "error") {
          item.v = display.text
          item.t = UNIVER_STRING
        } else if (display.text !== "") {
          const typed = typedForFormula(state, display.text)
          item.v = typed.value
          item.t = typed.t
        } else {
          item.v = ""
          item.t = UNIVER_STRING
        }
      } else if (cell.type === "boolean" || typeof cell.value === "boolean") {
        item.v = Boolean(cell.value)
        item.t = UNIVER_BOOLEAN
      } else if (cell.type === "number" || typeof cell.value === "number") {
        item.v = cell.value
        item.t = UNIVER_NUMBER
      } else if (cell.value !== undefined && cell.value !== null) {
        item.v = typeof cell.value === "string" ? cell.value : String(cell.value)
        // Force strings for text that could be mistaken for numbers ("00123").
        item.t = UNIVER_FORCE_STRING
      } else if (cell.formula === undefined) {
        // Empty cell with only style info: no value.
      }
      const styleId = cell.style ? internStyle(cell.style) : undefined
      if (styleId) item.s = styleId
      if (item.v !== undefined || item.f !== undefined || item.s !== undefined) cellDataRow[pos.col - 1] = item
    }
    const rowData: UniverWorksheet["rowData"] = {}
    for (const [rowStr, spec] of Object.entries(sheet.rows)) {
      const row = Number(rowStr)
      if (!row) continue
      const entry: { h?: number; hd?: number; ia?: number } = {}
      if (spec.height !== undefined) entry.h = rowHeightPx(sheet, row)
      if (spec.hidden) entry.hd = 1
      if (entry.h !== undefined || entry.hd !== undefined) rowData[row - 1] = entry
    }
    const columnData: UniverWorksheet["columnData"] = {}
    for (const col of sheet.cols) {
      for (let c = col.min; c <= Math.min(col.max, col.min + 200); c++) {
        const entry: { w?: number; hd?: number } = { w: columnWidthPx(sheet, c) }
        if (col.hidden) entry.hd = 1
        columnData[c - 1] = entry
      }
    }
    const mergeData = sheet.merges
      .map(ref => {
        const [a, b] = ref.split(":")
        const p1 = parseA1(a); const p2 = parseA1(b ?? a)
        if (!p1 || !p2) return undefined
        return {
          startRow: Math.min(p1.row, p2.row) - 1, endRow: Math.max(p1.row, p2.row) - 1,
          startColumn: Math.min(p1.col, p2.col) - 1, endColumn: Math.max(p1.col, p2.col) - 1,
        }
      })
      .filter((m): m is NonNullable<typeof m> => !!m)
    const freeze = sheet.freeze
      ? {
          xSplit: sheet.freeze.xSplit || 0,
          ySplit: sheet.freeze.ySplit || 0,
          startRow: 0, startColumn: 0,
        }
      : { xSplit: 0, ySplit: 0, startRow: 0, startColumn: 0 }
    sheets[sheetId] = {
      id: sheetId,
      name: sheet.name,
      rowCount,
      columnCount: colCount,
      cellData,
      mergeData,
      rowData,
      columnData,
      freeze,
      defaultRowHeight: 25,
      defaultColumnWidth: 88,
      zoomRatio: 1,
    }
  }
  const active = model.sheets.find(s => s.name === activeSheetName) ?? model.sheets[0]
  const workbook: UniverWorkbook = {
    id: "harness-workbook",
    name: active?.name ?? "Workbook",
    sheetOrder,
    styles,
    sheets,
  }
  return { workbook, styleOwners }
}

/** Map an evaluator result to Univer's typed cell value (t + v). */
function typedForFormula(state: XlsxFormulaState | undefined, text: string): { value: DocumentCellValue; t: number } {
  const fstate = state?.state
  if (fstate === "interactive" || fstate === "trusted") {
    if (state?.type === "boolean") return { value: text === "TRUE", t: UNIVER_BOOLEAN }
    if (state?.type === "number") {
      const n = Number(text)
      if (Number.isFinite(n)) return { value: n, t: UNIVER_NUMBER }
    }
    return { value: text, t: UNIVER_FORCE_STRING }
  }
  // Pending formula with a cached value from the file: show the cache as text
  // (never claim it is a verified number) while the formula bar marks 待重算.
  const n = Number(text)
  if (text !== "" && Number.isFinite(n) && !/^0\d/.test(text)) return { value: n, t: UNIVER_NUMBER }
  return { value: text, t: UNIVER_FORCE_STRING }
}

/** Univer range (0-based inclusive) -> A1 range string ("B2:C2", or "B2"). */
export function univerRangeToA1(range: { startRow: number; endRow: number; startColumn: number; endColumn: number }): string {
  const r1 = Math.min(range.startRow, range.endRow) + 1
  const r2 = Math.max(range.startRow, range.endRow) + 1
  const c1 = Math.min(range.startColumn, range.endColumn) + 1
  const c2 = Math.max(range.startColumn, range.endColumn) + 1
  return rangeOf({ r1, c1, r2, c2 })
}

/** A cell's value text as Univer stores it (for diffing captured edits). */
function cellValueOf(cell: UniverCellData | undefined): { has: boolean; value?: DocumentCellValue | null; formula?: string; styleKey?: string } {
  if (!cell) return { has: false }
  return { has: true, value: cell.v as DocumentCellValue | null | undefined, formula: cell.f, styleKey: cell.s }
}

export type CapturedBatch = {
  edits: DocumentCellEdit[]
  /** true when every edit is style-only (writeValue=false). */
  styleOnly: boolean
  /** cells the user changed that are outside the loaded model (rejected). */
  unloaded: string[]
}

/**
 * Diff a live Univer snapshot against the projection we loaded to obtain the
 * user's edits. Only cells whose content/formula/style actually changed are
 * emitted. Formula cells whose computed value changed while their formula
 * stayed the same (Univer's own recalculation of dependents) are ignored —
 * server-side formula state owns those results.
 */
export function captureEdits(projection: Projection, live: UniverWorkbook, sheetId: string, loaded: { maxRow: number; maxCol: number }): CapturedBatch {
  const base = projection.workbook.sheets[sheetId]
  const now = live.sheets[sheetId]
  const edits: DocumentCellEdit[] = []
  const unloaded: string[] = []
  if (!base || !now) return { edits, styleOnly: false, unloaded }
  const styleKeyOf = (s?: string) => (s ? projection.styleOwners[s] ?? s : "")
  const coordinates = new Set<string>()
  for (const rows of [base.cellData, now.cellData]) {
    for (const [row, cols] of Object.entries(rows)) for (const col of Object.keys(cols)) coordinates.add(row + ":" + col)
  }
  for (const coordinate of coordinates) {
    const [rowStr, colStr] = coordinate.split(":")
    const row = Number(rowStr), col = Number(colStr)
    const address = a1Of({ row: row + 1, col: col + 1 })
    const before = cellValueOf(base.cellData[row]?.[col])
    const after = cellValueOf(now.cellData[row]?.[col])
    const beforeStyle = styleKeyOf(before.styleKey)
    const afterStyle = styleKeyOf(after.styleKey)
    const styleChanged = beforeStyle !== afterStyle
    const beforeFormula = before.formula
    const afterFormula = after.formula
    let contentEdit: Pick<DocumentCellEdit, "value" | "formula" | "blank"> | undefined
    if (beforeFormula !== undefined || afterFormula !== undefined) {
      if (beforeFormula !== afterFormula) {
        if (afterFormula === undefined) contentEdit = after.has && after.value !== undefined && after.value !== null && after.value !== "" ? { value: after.value as DocumentCellValue } : { blank: true }
        else contentEdit = { formula: afterFormula }
      } else {
        // Same formula, computed value may differ (Univer recalculation): ignore.
      }
    } else {
      const beforeVal = before.value === undefined ? null : before.value
      const afterVal = after.value === undefined ? null : after.value
      const equal = beforeVal === afterVal || (beforeVal === null && afterVal === "") || (beforeVal === "" && afterVal === null)
      if (!equal) {
        contentEdit = afterVal === null || afterVal === "" ? (beforeVal === null ? undefined : { blank: true }) : { value: afterVal as DocumentCellValue }
      }
    }
    if (!contentEdit && !styleChanged) continue
    if (!contentEdit && styleChanged) {
      const style = parseUniverStyle(live.styles?.[after.styleKey ?? ""])
      if (!style) continue
      edits.push({ cell: address, style })
      continue
    }
    if ((row + 1) > loaded.maxRow && (col + 1) > loaded.maxCol) {
      unloaded.push(address)
      continue
    }
    edits.push({ cell: address, ...contentEdit, ...(styleChanged ? { style: parseUniverStyle(live.styles?.[after.styleKey ?? ""]) } : {}) })
  }
  return { edits, styleOnly: edits.length > 0 && edits.every(e => e.value === undefined && e.formula === undefined && e.blank === undefined && e.style), unloaded }
}

/** Univer IStyleData -> Harness style delta (used for captured style edits). */
export function parseUniverStyle(style: UniverStyle | undefined): DocumentCellStyle | undefined {
  if (!style || typeof style !== "object") return undefined
  const out: DocumentCellStyle = {}
  if (style.bl === 1) out.bold = true
  if (style.it === 1) out.italic = true
  const ul = style.ul as { s?: number } | undefined
  if (ul?.s === 1) out.underline = true
  const st = style.st as { s?: number } | undefined
  if (st?.s === 1) out.strikethrough = true
  if (typeof style.ff === "string") out.fontFamily = style.ff
  if (typeof style.fs === "number") out.fontSize = style.fs
  const cl = style.cl as { rgb?: string } | undefined
  if (cl?.rgb) out.fontColor = cl.rgb.startsWith("#") ? cl.rgb.toUpperCase() : "#" + String(cl.rgb).toUpperCase()
  const bg = style.bg as { rgb?: string } | undefined
  if (bg?.rgb) out.fillColor = bg.rgb.startsWith("#") ? bg.rgb.toUpperCase() : "#" + String(bg.rgb).toUpperCase()
  const n = style.n as { pattern?: string } | undefined
  if (n?.pattern) out.numberFormat = n.pattern
  if (typeof style.ht === "string" && ["left", "center", "right", "justify"].includes(style.ht)) out.horizontalAlignment = style.ht as DocumentCellStyle["horizontalAlignment"]
  const bd = style.bd as Record<string, { s?: number; cl?: { rgb?: string } }> | undefined
  if (bd) {
    const reverse: Record<number, string> = {}
    for (const [name, value] of Object.entries(BORDER_STYLE)) reverse[value] = name
    const side = (key: string) => {
      const b = bd[key]
      if (!b || !b.s || !reverse[b.s]) return undefined
      const color = b.cl?.rgb ? (b.cl.rgb.startsWith("#") ? b.cl.rgb : "#" + b.cl.rgb) : undefined
      return { style: reverse[b.s], ...(color ? { color: color.toUpperCase() } : {}) }
    }
    const top = side("t"); if (top) out.borderTop = top
    const bottom = side("b"); if (bottom) out.borderBottom = bottom
    const left = side("l"); if (left) out.borderLeft = left
    const right = side("r"); if (right) out.borderRight = right
  }
  return Object.keys(out).length ? out : undefined
}

/** Formatting preview for status text: "可信缓存 67" etc. */
export function describeFormulaState(state: XlsxFormulaState | undefined): string {
  if (!state) return ""
  if (state.state === "trusted") return "可信缓存"
  if (state.state === "interactive") return "交互试算"
  if (state.state === "pending") return state.message ? `待重算（${state.message}）` : "待重算"
  if (state.state === "error") return `错误 ${state.error ?? ""}`.trim()
  return ""
}

/** Check whether a sheet is editable under the current view (protection,
 *  hidden state, truncated load) — returns a reason when not. */
export function sheetReadOnlyReason(view: XlsxWorkbookView | undefined, name: string): string | undefined {
  const sheet = view?.model?.sheets.find(s => s.name === name)
  if (!sheet) return "工作表未加载"
  if (sheet.state && sheet.state !== "visible") return "工作表已隐藏"
  if (sheet.protection) return "工作表受保护（只读）"
  if (sheet.truncated || !sheet.loadedRange) return "存在未加载区域"
  if (sheet.protectedRanges.length) return `含受保护范围：${sheet.protectedRanges.map(r => r.sqref).join("、")}`
  return undefined
}
