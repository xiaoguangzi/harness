// P3 Excel: pure workbook-model helpers shared by the Univer grid adapter,
// the fallback grid and the region operations. A1 display coordinates are
// converted to 0-based row/column here and nowhere else.
import type { DocumentCellEdit, DocumentCellStyle, DocumentCellValue, XlsxCell, XlsxFormulaState, XlsxSheetView, XlsxWorkbookView } from "@harness/sdk"

export const MAX_ROWS = 1_048_576
export const MAX_COLS = 16_384
const SHEET_MAX_LOADED_ROWS = 200_000
const SHEET_MAX_LOADED_COLS = 512

export type CellPos = { row: number; col: number }
export type RangeBox = { r1: number; c1: number; r2: number; c2: number }

/** "B2" -> {row:2, col:2} (1-based display coordinates). */
export function parseA1(address: string): CellPos | null {
  const m = /^\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})$/.exec(address.trim())
  if (!m) return null
  let col = 0
  for (const ch of m[1].toUpperCase()) col = col * 26 + ch.charCodeAt(0) - 64
  const row = Number(m[2])
  if (col < 1 || col > MAX_COLS || row < 1 || row > MAX_ROWS) return null
  return { row, col }
}

export function a1Of(pos: CellPos): string {
  let name = ""
  let col = pos.col
  while (col > 0) {
    const rem = (col - 1) % 26
    name = String.fromCharCode(65 + rem) + name
    col = Math.floor((col - 1) / 26)
  }
  return name + pos.row
}

/** Selection range "B2:D5" (ordered corners). */
export function parseRange(range: string): RangeBox | null {
  const [left, right] = range.trim().split(":")
  const a = parseA1(left)
  const b = right === undefined ? a : parseA1(right)
  if (!a || !b) return null
  return {
    r1: Math.min(a.row, b.row), c1: Math.min(a.col, b.col),
    r2: Math.max(a.row, b.row), c2: Math.max(a.col, b.col),
  }
}

export function rangeOf(box: RangeBox): string {
  const a = a1Of({ row: box.r1, col: box.c1 })
  const b = a1Of({ row: box.r2, col: box.c2 })
  return a === b ? a : a + ":" + b
}

export function inRange(box: RangeBox, pos: CellPos): boolean {
  return pos.row >= box.r1 && pos.row <= box.r2 && pos.col >= box.c1 && pos.col <= box.c2
}

export function rangeCells(box: RangeBox): string[] {
  const out: string[] = []
  for (let r = box.r1; r <= box.r2; r++) for (let c = box.c1; c <= box.c2; c++) out.push(a1Of({ row: r, col: c }))
  return out
}

export type CellDisplay = {
  /** Result text shown in the cell (cached / interactive / literal). */
  text: string
  /** Typed value when known (interactive/trusted formula result). */
  value?: DocumentCellValue
  /** Original formula, shown only in the formula bar. */
  formula: string
  state: XlsxFormulaState["state"] | "literal" | "empty"
  error?: string
  message?: string
  type?: string
}

/** Find the formula state record for a cell on a sheet. */
export function formulaStateOf(view: XlsxWorkbookView | undefined, sheet: string, cell: string) {
  return view?.eval?.formulas?.[`${sheet}!${cell}`]
}

/** Human trust label for the formula bar / tooltip. */
export function formulaTrustLabel(state: XlsxFormulaState["state"] | undefined): string {
  switch (state) {
    case "trusted": return "可信缓存"
    case "interactive": return "交互试算"
    case "pending": return "待重算"
    case "error": return "错误"
    default: return ""
  }
}

/** Compute what a cell shows: cached formula result (or interactive trial)
 *  for formula cells; literal display otherwise. Unknown formulas never show a
 *  fabricated value — a pending formula with a stale cache shows the cache
 *  only marked as pending in the formula bar. */
export function cellDisplay(view: XlsxWorkbookView | undefined, sheet: XlsxSheetView, cell: string): CellDisplay {
  const c: XlsxCell | undefined = sheet.cells[cell]
  const state = formulaStateOf(view, sheet.name, cell)
  if (c?.formula || state) {
    const formula = c?.formula ?? state?.formula ?? ""
    if (state?.state === "error") return { text: state.error ?? "#VALUE!", formula, state: "error", error: state.error }
    if (state?.state === "pending") {
      const cached = state.cached ?? c?.cached
      return { text: cached !== undefined && cached !== null ? String(cached) : "", formula, state: "pending", message: state.message }
    }
    if (state?.state === "interactive" || state?.state === "trusted") {
      return { text: state.value === undefined || state.value === null ? "" : formatValue(state.value, state.type), formula, state: state.state, type: state.type, value: state.value }
    }
    const cached = c?.cached
    if (cached !== undefined && cached !== null) return { text: String(cached), formula, state: "trusted" }
    return { text: "", formula, state: "pending", message: "尚未计算" }
  }
  if (!c || c.value === undefined || c.value === null) return { text: "", formula: "", state: "empty" }
  if (c.type === "error") return { text: String(c.value), formula: "", state: "error", error: String(c.value) }
  if (c.display !== undefined) return { text: c.display, formula: "", state: "literal", type: c.type }
  return { text: formatValue(c.value, c.type), formula: "", state: "literal", type: c.type }
}

function formatValue(value: DocumentCellValue, type?: string): string {
  if (typeof value === "boolean") return value ? "TRUE" : "FALSE"
  if (type === "string") return String(value)
  return String(value)
}

/** Editable text placed in the formula bar: original formula for formulas,
 *  typed literal text otherwise (string as typed — leading zeros preserved). */
export function cellInputText(view: XlsxWorkbookView | undefined, sheet: XlsxSheetView, cell: string): string {
  const c = sheet.cells[cell]
  const state = formulaStateOf(view, sheet.name, cell)
  if (c?.formula) return c.formula
  if (state?.formula) return state.formula
  if (!c || c.value === undefined || c.value === null) return ""
  if (typeof c.value === "boolean") return c.value ? "TRUE" : "FALSE"
  return String(c.value)
}

export type ParseMode = "auto" | "string" | "number" | "boolean" | "formula"

/** Default interpretation for grid input: `=...` -> formula, explicit modes
 *  force types, auto keeps leading-zero numeric-looking strings as text
 *  (00123 stays "00123"), true/false -> boolean, otherwise number or text. */
export function parseCellInput(raw: string, mode: ParseMode = "auto"): { ok: true; edit: Pick<DocumentCellEdit, "value" | "formula" | "blank"> } | { ok: false; error: string } {
  if (raw.length > 32_767) return { ok: false, error: "单元格文本超过 32767 字符" }
  if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(raw)) return { ok: false, error: "包含非法控制字符" }
  if (mode === "formula" || (mode === "auto" && raw.startsWith("="))) {
    const checked = validateFormulaText(raw)
    if (!checked.ok) return { ok: false, error: checked.error }
    return { ok: true, edit: { formula: checked.formula } }
  }
  if (mode === "string") return { ok: true, edit: { value: raw } }
  if (mode === "boolean") {
    const lower = raw.trim().toLowerCase()
    if (lower === "true") return { ok: true, edit: { value: true } }
    if (lower === "false") return { ok: true, edit: { value: false } }
    return { ok: false, error: "布尔值请输入 true 或 false" }
  }
  if (mode === "number") {
    const trimmed = raw.trim()
    const n = Number(trimmed)
    if (!trimmed || !Number.isFinite(n) || !/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(trimmed)) {
      return { ok: false, error: "请输入有效数字（如 42 或 13.5）" }
    }
    return { ok: true, edit: { value: n } }
  }
  if (raw === "") return { ok: true, edit: { blank: true } }
  const trimmed = raw
  if (/^(?:true|false)$/i.test(trimmed.trim())) return { ok: true, edit: { value: trimmed.trim().toLowerCase() === "true" } }
  // Leading zeros (00123) or a trailing/leading space stay text.
  if (/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(trimmed) && !/^0\d/.test(trimmed) && trimmed === trimmed.trim()) {
    const n = Number(trimmed)
    if (Number.isFinite(n)) return { ok: true, edit: { value: n } }
  }
  return { ok: true, edit: { value: raw } }
}

export function validateFormulaText(raw: string): { ok: true; formula: string } | { ok: false; error: string } {
  if (new TextEncoder().encode(raw).length > 8192) return { ok: false, error: "公式不能超过 8 KB" }
  if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffe\uffff]/.test(raw)) return { ok: false, error: "公式包含非法控制字符" }
  if (/[\r\n\t]/.test(raw)) return { ok: false, error: "公式不能包含换行或制表符" }
  const trimmed = raw.trim()
  if (!trimmed) return { ok: false, error: "公式不能为空" }
  const formula = (trimmed.startsWith("=") ? trimmed.slice(1) : trimmed).trim()
  if (!formula) return { ok: false, error: "公式不能为空" }
  if (formula.startsWith("=")) return { ok: false, error: "公式开头只能有一个 =" }
  let depth = 0
  let quoted = false
  for (const ch of formula) {
    if (ch === '"') quoted = !quoted
    else if (!quoted && ch === "(") depth++
    else if (!quoted && ch === ")") {
      depth--
      if (depth < 0) return { ok: false, error: "公式括号不匹配" }
    }
  }
  if (quoted) return { ok: false, error: "公式引号未闭合" }
  if (depth !== 0) return { ok: false, error: "公式括号不匹配" }
  return { ok: true, formula: "=" + formula }
}

/** Client-side precheck mirrored from the server: reads protection, merged
 *  ranges, shared/array formulas and the loaded range so a whole batch is
 *  refused before any request. Extra server-side checks still apply. */
export function precheckEdits(sheet: XlsxSheetView, edits: DocumentCellEdit[]): { ok: true; edits: DocumentCellEdit[] } | { ok: false; error: string } {
  if (!edits.length) return { ok: false, error: "没有要写入的单元格" }
  if (sheet.state && sheet.state !== "visible") return { ok: false, error: `工作表“${sheet.name}”处于隐藏状态，不能编辑` }
  if (sheet.protection) return { ok: false, error: `工作表“${sheet.name}”受保护，整批拒绝` }
  if (sheet.truncated || !sheet.loadedRange) {
    return { ok: false, error: `工作表“${sheet.name}”包含未加载区域，不允许写回` }
  }
  const { loadedRange } = sheet
  const mergeBoxes = sheet.merges.map(parseRange).filter((b): b is RangeBox => !!b)
  const protectedBoxes = sheet.protectedRanges.map(item => ({ box: parseRange(item.sqref), name: item.name }))
  const written = new Set<string>()
  for (const edit of edits) {
    const pos = parseA1(edit.cell)
    if (!pos) return { ok: false, error: `无效的单元格地址: ${edit.cell}` }
    const address = a1Of(pos)
    if (pos.row > loadedRange.maxRow && pos.col > loadedRange.maxCol) {
      return { ok: false, error: `单元格 ${address} 超出已加载范围（未加载区域）` }
    }
    if (pos.row > SHEET_MAX_LOADED_ROWS || pos.col > SHEET_MAX_LOADED_COLS) {
      return { ok: false, error: `单元格 ${address} 超出已加载范围（未加载区域）` }
    }
    if (protectedBoxes.some(item => item.box && inRange(item.box, pos))) {
      return { ok: false, error: `单元格 ${address} 位于受保护范围，整批拒绝` }
    }
    for (const box of mergeBoxes) {
      if (!inRange(box, pos)) continue
      const anchor = a1Of({ row: box.r1, col: box.c1 })
      if (address !== anchor) return { ok: false, error: `单元格 ${address} 位于合并区域 ${rangeOf(box)} 内，整批拒绝` }
    }
    const existing = sheet.cells[address]
    if (existing?.formula) {
      if (existing.formulaType === "array" || existing.formulaType === "dataTable") {
        return { ok: false, error: `单元格 ${address} 是数组公式或模拟运算表，整批拒绝` }
      }
      if (existing.formulaType === "shared") {
        return { ok: false, error: `单元格 ${address} 是共享公式，整批拒绝` }
      }
    }
    const writes = edit.value !== undefined || edit.formula !== undefined || edit.blank === true
    if (writes) {
      if (written.has(address)) return { ok: false, error: `同一批中重复写入单元格 ${address}` }
      written.add(address)
    }
  }
  return { ok: true, edits }
}

/** Style-only edit (writeValue=false): content stays; `styleReset` clears to default. */
export function makeStyleEdit(cell: string, style: DocumentCellStyle): DocumentCellEdit {
  return { cell, style }
}

/** Fill-down: replicating a source cell's content/formula/pattern down a
 *  column (currently the only fill pattern shipped; repeated pattern fill is
 *  rejected explicitly rather than guessed). */
export function fillDown(anchor: CellPos, source: DocumentCellEdit | undefined, targetEnd: number): { ok: true; cells: string[] } | { ok: false; error: string } {
  if (!source) return { ok: false, error: "起始单元格没有可填充的内容" }
  if (targetEnd <= anchor.row) return { ok: false, error: "向下填充需要选择起始格下方的区域" }
  const cells: string[] = []
  for (let r = anchor.row + 1; r <= targetEnd; r++) cells.push(a1Of({ row: r, col: anchor.col }))
  return { ok: true, cells }
}

/** Shift relative A1 references in a formula by row/column deltas (used for
 *  filling a formula down). Absolute `$` references stay fixed; references
 *  into quoted sheet names are shifted by their own relative parts. */
export function shiftFormula(formula: string, rowDelta: number, colDelta: number): string {
  const body = formula.replace(/^=/, "")
  let out = ""
  let i = 0
  while (i < body.length) {
    const ch = body[i]
    if (ch === '"') {
      let j = i + 1
      while (j < body.length && body[j] !== '"') j++
      out += body.slice(i, Math.min(body.length, j + 1))
      i = Math.min(body.length, j + 1)
      continue
    }
    if (ch === "'") {
      let j = i + 1
      while (j < body.length && body[j] !== "'") j++
      const prefix = body.slice(i, Math.min(body.length, j + 1))
      i = Math.min(body.length, j + 1)
      if (body[i] === "!") {
        out += prefix + "!"
        i++
        const m = /^(\$?[A-Za-z]{1,3})(\$?)(\d+)/.exec(body.slice(i))
        if (m) {
          out += shiftRef(m[1], m[2], m[3], rowDelta, colDelta)
          i += m[0].length
        }
      } else out += prefix
      continue
    }
    const ref = /^(\$?[A-Za-z]{1,3})(\$?)(\d+)(?![A-Za-z0-9_(])/.exec(body.slice(i))
    if (ref && !/[A-Za-z0-9_$]/.test(body[i - 1] ?? "")) {
      // Identifier followed by "(" is a function, not a reference.
      if (body[i + ref[0].length] === "(") { out += ref[0]; i += ref[0].length; continue }
      out += shiftRef(ref[1], ref[2], ref[3], rowDelta, colDelta)
      i += ref[0].length
      continue
    }
    out += ch
    i++
  }
  return "=" + out
}

function shiftRef(colText: string, rowAbs: string, rowText: string, rowDelta: number, colDelta: number): string {
  const colAbs = colText.startsWith("$")
  let col = 0
  for (const c of colText.replace("$", "").toUpperCase()) col = col * 26 + c.charCodeAt(0) - 64
  let row = Number(rowText)
  if (!colAbs) col += colDelta
  if (rowAbs !== "$") row += rowDelta
  if (col < 1 || col > MAX_COLS || row < 1 || row > MAX_ROWS) return "#REF!"
  let name = ""
  let c = col
  while (c > 0) {
    const rem = (c - 1) % 26
    name = String.fromCharCode(65 + rem) + name
    c = Math.floor((c - 1) / 26)
  }
  return (colAbs ? "$" : "") + name + (rowAbs === "$" ? "$" : "") + row
}

/** Region clear: one edit per cell with `blank`. */
export function clearRangeEdits(box: RangeBox): DocumentCellEdit[] {
  const out: DocumentCellEdit[] = []
  for (let r = box.r1; r <= box.r2; r++) for (let c = box.c1; c <= box.c2; c++) out.push({ cell: a1Of({ row: r, col: c }), blank: true })
  return out
}

/** Rectangular paste: parse TSV / newline text into a block and map each
 *  field onto its target starting at `anchor`. Every field is one parsed edit. */
export function pasteBlock(raw: string, anchor: CellPos): { ok: true; edits: DocumentCellEdit[]; box: RangeBox; rows: number; cols: number } | { ok: false; error: string } {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\r/g, "\n")
  const lines = normalized.endsWith("\n") ? normalized.slice(0, -1).split("\n") : normalized.split("\n")
  if (lines.length === 0 || (lines.length === 1 && lines[0] === "")) return { ok: false, error: "剪贴板内容为空" }
  const rows = lines.map(line => splitTsv(line))
  const width = Math.max(...rows.map(row => row.length))
  if (anchor.row + rows.length - 1 > MAX_ROWS || anchor.col + width - 1 > MAX_COLS) {
    return { ok: false, error: "粘贴区域超出工作表边界" }
  }
  if (rows.length * width > 5000) return { ok: false, error: "粘贴区域过大（上限 5000 格）" }
  const edits: DocumentCellEdit[] = []
  for (let r = 0; r < rows.length; r++) {
    for (let c = 0; c < width; c++) {
      const field = rows[r][c] ?? ""
      const parsed = parseCellInput(field, "auto")
      if (!parsed.ok) return { ok: false, error: `${a1Of({ row: anchor.row + r, col: anchor.col + c })}: ${parsed.error}` }
      edits.push({ cell: a1Of({ row: anchor.row + r, col: anchor.col + c }), ...parsed.edit })
    }
  }
  return {
    ok: true,
    edits,
    box: { r1: anchor.row, c1: anchor.col, r2: anchor.row + rows.length - 1, c2: anchor.col + width - 1 },
    rows: rows.length,
    cols: width,
  }
}

function splitTsv(line: string): string[] {
  const out: string[] = []
  let current = ""
  let quoted = false
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]
    if (quoted) {
      if (ch === '"') {
        if (line[i + 1] === '"') { current += '"'; i++ } else quoted = false
      } else current += ch
    } else if (ch === '"' && current === "") {
      quoted = true
    } else if (ch === "\t") {
      out.push(current); current = ""
    } else current += ch
  }
  out.push(current)
  return out
}

/** Serialize a region to TSV for clipboard copy. Values are the stored cell
 *  contents (formula text for formulas), never the cached display. */
export function rangeToTsv(sheet: XlsxSheetView, box: RangeBox): string {
  const lines: string[] = []
  for (let r = box.r1; r <= box.r2; r++) {
    const fields: string[] = []
    for (let c = box.c1; c <= box.c2; c++) {
      const cell = sheet.cells[a1Of({ row: r, col: c })]
      let text = ""
      if (cell) {
        if (cell.formula) text = cell.formula
        else if (typeof cell.value === "boolean") text = cell.value ? "TRUE" : "FALSE"
        else if (cell.value !== undefined && cell.value !== null) text = String(cell.value)
      }
      fields.push(/[\t\n"]/.test(text) ? '"' + text.replaceAll('"', '""') + '"' : text)
    }
    lines.push(fields.join("\t"))
  }
  return lines.join("\n")
}

/** A cell's full style for the Univer adapter and fallback grid. */
export function cellStyleOf(sheet: XlsxSheetView, cell: string): DocumentCellStyle {
  return sheet.cells[cell]?.style ?? {}
}

/** Format column width (Excel char units) into pixels for Univer / the grid. */
export function columnWidthPx(sheet: XlsxSheetView, col: number): number {
  const spec = sheet.cols.find(c => col >= c.min && col <= c.max)
  const chars = spec ? spec.width : 8.43
  return Math.max(0, Math.round(chars * 7 + 5))
}

export function rowHeightPx(sheet: XlsxSheetView, row: number): number {
  const spec = sheet.rows[String(row)]
  const points = spec?.height ?? 15
  return Math.max(0, Math.round(points * 96 / 72))
}

export function isRowHidden(sheet: XlsxSheetView, row: number): boolean {
  return !!sheet.rows[String(row)]?.hidden
}

export function isColHidden(sheet: XlsxSheetView, col: number): boolean {
  return !!sheet.cols.find(c => col >= c.min && col <= c.max)?.hidden
}
