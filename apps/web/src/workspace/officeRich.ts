import type { DocumentBlock, DocumentCellValue, DocumentSheet } from "@harness/sdk"

export type CellInputType = "auto" | "string" | "number" | "boolean"
export type CellInputMode = "value" | "formula"

const NUMBER_RE = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/

export function sheetOf(block: DocumentBlock): DocumentSheet {
  return block.sheet ?? block.sheet_index ?? 1
}

export function sheetKeyOf(block: DocumentBlock): string {
  return String(sheetOf(block))
}

export function cellFieldKey(sheet: DocumentSheet, cell: string): string {
  return "xlsx:cell:" + encodeURIComponent(String(sheet)) + ":" + cell
}

export function cellValueDraftKey(sheet: DocumentSheet, cell: string): string {
  return "xlsx:val:" + encodeURIComponent(String(sheet)) + ":" + cell
}

export function cellFormulaDraftKey(sheet: DocumentSheet, cell: string): string {
  return "xlsx:formula:" + encodeURIComponent(String(sheet)) + ":" + cell
}

/** Convert a cell input string according to the explicit type selector. */
export function parseCellValue(raw: string, type: CellInputType): { ok: true; value: DocumentCellValue } | { ok: false; error: string } {
  const trimmed = raw.trim()
  if (type === "string") return { ok: true, value: raw }
  if (type === "boolean") {
    const lower = trimmed.toLowerCase()
    if (lower === "true") return { ok: true, value: true }
    if (lower === "false") return { ok: true, value: false }
    return { ok: false, error: "布尔值请输入 true 或 false" }
  }
  if (type === "number") {
    if (!trimmed) return { ok: false, error: "请输入数字" }
    if (!NUMBER_RE.test(trimmed)) return { ok: false, error: "请输入有效数字（如 42 或 13.5）" }
    const value = Number(trimmed)
    if (!Number.isFinite(value)) return { ok: false, error: "数字超出范围" }
    return { ok: true, value }
  }
  // auto: numeric-looking input stays a number; everything else is preserved as text.
  if (trimmed && NUMBER_RE.test(trimmed)) {
    const value = Number(trimmed)
    if (Number.isFinite(value)) return { ok: true, value }
  }
  return { ok: true, value: raw }
}

/** Basic client-side formula validation (the server performs the authoritative check). */
export function validateFormula(raw: string): { ok: true; formula: string } | { ok: false; error: string } {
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
  return { ok: true, formula }
}

export function normalizeFormula(raw: string): string {
  const trimmed = raw.trim()
  const formula = (trimmed.startsWith("=") ? trimmed.slice(1) : trimmed).trim()
  return formula
}

export function paragraphLabel(block: DocumentBlock): string {
  return block.block_id ?? ("block-" + block.id)
}
