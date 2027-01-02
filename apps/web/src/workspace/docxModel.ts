/**
 * P4 Word: conversion between the server's docx view (blocks with runs,
 * styles, numbering, tables, protected placeholders) and a continuous
 * ProseMirror/Tiptap document, plus the diff/plan back to ordered docx actions.
 *
 * The document model mirrors GenOffice convert.ts (blocksToPmDoc /
 * pmDocToSavePlan) without importing its React/renderer app: block anchors are
 * stable block ids + docxIndex within one parse batch (doc revision), runs
 * carry bold/italic/underline/color marks, and protected structures become
 * non-editable placeholder nodes so they are visibly preserved.
 */
import type { DocxBlock, DocxRun, DocxTable, DocxView } from "@harness/sdk"

export type PmMark = { type: "bold" } | { type: "italic" } | { type: "underline" } | { type: "textStyle"; attrs: { color: string } }
export type PmText = { type: "text"; text: string; marks?: PmMark[] }
export type PmParagraph = {
  type: "paragraph" | "heading" | "listItem"
  attrs: {
    blockId: string
    docxIndex: number
    pid: string
    level?: number
    style?: string
    list?: { kind: "bullet" | "ordered"; numId: string; ilvl: number }
    align?: string
    protected?: boolean
    protectReason?: string
  }
  content?: PmText[]
}
export type PmTableCell = { type: "tableCell"; attrs: { row: number; col: number; docxIndex: number; blockId: string; protected?: boolean }; content: PmBlock[] }
export type PmTableRow = { type: "tableRow"; content: PmTableCell[] }
export type PmTable = { type: "table"; attrs: { blockId: string; docxIndex: number; protected?: boolean }; content: PmTableRow[] }
export type PmPlaceholder = {
  type: "docxPlaceholder"
  attrs: { blockId: string; docxIndex: number; kind: string; label: string; text?: string; dataUrl?: string; width?: number; height?: number }
}
export type PmBlock = PmParagraph | PmTable | PmPlaceholder | PmImage
export type PmImage = {
  type: "docxImage"
  attrs: {
    blockId: string
    docxIndex: number
    src: string
    width: number
    height: number
    alt?: string
    protected?: boolean
    protectReason?: string
  }
}
export type PmDoc = { type: "doc"; content: PmBlock[] }

export function collectMarks(run: DocxRun): PmMark[] {
  const marks: PmMark[] = []
  if (run.bold) marks.push({ type: "bold" })
  if (run.italic) marks.push({ type: "italic" })
  if (run.underline) marks.push({ type: "underline" })
  if (run.color && run.color !== "auto") marks.push({ type: "textStyle", attrs: { color: `#${run.color.toLowerCase()}` } })
  return marks
}

function normalizeRuns(runs: DocxRun[]): PmText[] {
  const out: Array<PmText | undefined> = []
  const keyOf = (marks: PmMark[]) => JSON.stringify(marks)
  let lastKey = ""
  for (const run of runs) {
    if (!run.text) continue
    const marks = collectMarks(run)
    const key = keyOf(marks)
    if (out.length && key === lastKey) {
      const prev = out[out.length - 1]!
      prev.text += run.text
    } else {
      out.push(marks.length ? { type: "text", text: run.text, marks } : { type: "text", text: run.text })
      lastKey = key
    }
  }
  return out as PmText[]
}

function paragraphAttrs(block: DocxBlock, revision: string): PmParagraph["attrs"] {
  const protectedBlock = !!block.protected
  const styleId = block.styleId ?? "Normal"
  const level = block.level ?? (/^Heading([1-9])/.exec(styleId)?.[1] ? Number(/^Heading([1-9])/.exec(styleId)![1]) : styleId === "Title" ? 1 : 2)
  return {
    blockId: block.blockId ?? `blk-${block.docxIndex}`,
    docxIndex: block.docxIndex,
    pid: `${revision}:${block.blockId ?? block.docxIndex}`,
    level,
    style: styleId,
    list: block.list,
    align: block.align,
    protected: protectedBlock,
    protectReason: block.protectReason ?? undefined,
  }
}

function tableToPm(block: DocxBlock, revision: string): PmTable {
  const table = block.table as DocxTable
  const rows: PmTableRow[] = (table.rows ?? []).map((row, r) => ({
    type: "tableRow",
    content: row.map((cell, c) => {
      const cellBlockId = `${block.blockId ?? `tbl-${block.docxIndex}`}:${r}:${c}`
      const cellProtected = !!cell.protected || !!cell.vMerge || (cell.colSpan ?? 1) > 1
      const paragraphs: DocxBlock[] = cell.rich.length
        ? cell.rich.map(para => ({
            docxIndex: block.docxIndex,
            blockId: cellBlockId,
            type: para.list ? "listItem" : "paragraph",
            runs: para.runs,
            text: para.runs.map(run => run.text).join(""),
            styleId: para.styleId,
            list: para.list,
            protected: cellProtected,
            protectReason: cellProtected ? "table-cell-protected" : undefined,
          } as DocxBlock))
        : [{ id: `${cellBlockId}:0`, docxIndex: block.docxIndex, blockId: cellBlockId, type: "paragraph", runs: cell.text ? [{ text: cell.text }] : [], text: cell.text } as DocxBlock]
      return {
        type: "tableCell" as const,
        attrs: { row: r, col: c, docxIndex: block.docxIndex, blockId: cellBlockId, protected: cellProtected },
        content: paragraphs.map((para, paraIndex) => ({
          type: "paragraph" as const,
          attrs: { blockId: cellBlockId, docxIndex: block.docxIndex, pid: `${revision}:${cellBlockId}:${paraIndex}`, protected: cellProtected },
          content: normalizeRuns(para.runs ?? []),
        })),
      }
    }),
  }))
  return {
    type: "table",
    attrs: { blockId: block.blockId ?? `tbl-${block.docxIndex}`, docxIndex: block.docxIndex, protected: !!block.protected },
    content: rows,
  }
}

/**
 * Convert a docx view into the editor document. Every visible block becomes
 * editable content, a table, an image, or a visible protected placeholder;
 * hidden blocks (sectPr, passthrough markers) are not shown.
 */
export function docxViewToPm(view: DocxView): PmDoc {
  const revision = view.revision ?? ""
  const content: PmBlock[] = []
  for (const block of view.blocks ?? []) {
    if (block.protected && (block.protectReason?.startsWith("passthrough") || block.protectReason === "hidden")) {
      if (block.docxIndex == null) continue
      if (block.docxIndex >= 0 && (view.sections ? true : true)) {
        content.push({
          type: "docxPlaceholder",
          attrs: {
            blockId: block.blockId ?? `blk-${block.docxIndex}`,
            docxIndex: block.docxIndex,
            kind: "passthrough",
            label: block.protectReason.replace(/^passthrough:?/, "") || block.label || "受保护结构",
            text: block.text,
          },
        })
      }
      continue
    }
    if (block.image) {
      content.push({
        type: "docxImage",
        attrs: {
          blockId: block.blockId ?? `blk-${block.docxIndex}`,
          docxIndex: block.docxIndex,
          src: block.image.dataUrl ?? "",
          width: block.image.widthPx ?? 240,
          height: block.image.heightPx ?? 160,
          alt: block.image.alt ?? "",
          protected: true,
          protectReason: block.image.metafile ? "metafile" : block.image.wrap ? "floating-image" : undefined,
        },
      })
      continue
    }
    if (block.table) {
      const table = tableToPm(block, revision)
      if (!table.content.length) {
        content.push({ type: "docxPlaceholder", attrs: { blockId: block.blockId ?? `blk-${block.docxIndex}`, docxIndex: block.docxIndex, kind: "table", label: block.label || "表格", text: block.text } })
      } else content.push(table)
      continue
    }
    if (block.type === "passthrough" || (block.protected && block.type !== "paragraph" && block.type !== "heading" && block.type !== "listItem")) {
      content.push({
        type: "docxPlaceholder",
        attrs: {
          blockId: block.blockId ?? `blk-${block.docxIndex}`,
          docxIndex: block.docxIndex,
          kind: block.protectReason ?? block.type,
          label: block.label || block.protectReason || "受保护结构",
          text: block.text,
        },
      })
      continue
    }
    const attrs = paragraphAttrs(block, revision)
    const runs = normalizeRuns(block.runs ?? [])
    content.push({
      type: attrs.list ? "listItem" : block.type === "heading" || /^Heading|^Title|^标题/.test(block.styleId ?? "") ? "heading" : "paragraph",
      attrs,
      content: runs.length ? runs : undefined,
    })
  }
  return { type: "doc", content }
}

/** Plain text of a PM node (concatenated text leaves). */
export function pmNodeText(node: any): string {
  if (!node) return ""
  if (node.type === "text") return node.text ?? ""
  if (!node.content) return ""
  return node.content.map(pmNodeText).join("")
}

/** Range selection in a block, in UTF-16 code units. */
export type BlockRangeSelection = {
  unit: "text-range"
  blockId: string
  docxIndex: number
  revision: string
  start: number
  end: number
  expectedText: string
  /** selected plain text (for the composer tag, truncated for display) */
  text: string
  /** nearest paragraph text (for AI context) */
  paragraphText: string
}

/** Convert PM marks back into a docx run list. */
export function pmTextToRuns(text: string, marks: PmMark[]): DocxRun {
  const bold = marks.some(m => m.type === "bold") || undefined
  const italic = marks.some(m => m.type === "italic") || undefined
  const underline = marks.some(m => m.type === "underline") || undefined
  const colorMark = marks.find((m): m is Extract<PmMark, { type: "textStyle" }> => m.type === "textStyle")
  const color = colorMark?.attrs.color?.replace("#", "").toUpperCase()
  return { text, ...(bold ? { bold } : {}), ...(italic ? { italic } : {}), ...(underline ? { underline } : {}), ...(color ? { color } : {}) }
}

export function pmInlineToRuns(content: any[] | undefined): DocxRun[] {
  const runs: DocxRun[] = []
  for (const node of content ?? []) {
    if (node.type === "text") {
      const run = pmTextToRuns(node.text ?? "", node.marks ?? [])
      if (run.text) runs.push(run)
    } else if (node.type === "hardBreak") {
      // hard breaks are mapped to a space; DOCX line breaks inside runs are
      // not part of the supported range model.
      runs.push({ text: " " })
    }
  }
  return runs.length ? runs : [{ text: "" }]
}

/** What the server side represents per changed paragraph. */
export type DocxParagraphPatch = {
  docxIndex: number
  blockId: string
  runs: DocxRun[]
  style?: string
  type?: "paragraph" | "heading" | "listItem"
  list?: { kind: "bullet" | "ordered"; numId: string; ilvl: number } | null
  isNew?: boolean
}

export function sameRuns(a: DocxRun[], b: DocxRun[]): boolean {
  const norm = (runs: DocxRun[]) => runs.flatMap(run => {
    const out: string[] = []
    for (const ch of run.text) out.push(JSON.stringify([ch, !!run.bold, !!run.italic, !!run.underline, run.color ?? ""]))
    return out
  })
  const x = norm(a)
  const y = norm(b)
  if (x.length !== y.length) return false
  for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return false
  return true
}

/** A list of applied docx actions (from diffing base vs edited PM doc). */
export type DocxPlanAction =
  | { action: "replaceRuns"; docxIndex: number; runs: DocxRun[]; style?: string; type?: string; list?: { kind: "bullet" | "ordered"; numId: string; ilvl: number } }
  | { action: "setStyle"; docxIndex: number; style: string }
  | { action: "setList"; docxIndex: number; kind: "bullet" | "ordered"; numId: string; ilvl: number }
  | { action: "deleteParagraph"; docxIndex: number }
  | { action: "insertParagraph"; after?: number; before?: number; runs: DocxRun[]; style?: string; list?: { kind: "bullet" | "ordered"; numId: string; ilvl: number } }
  | { action: "replaceTableCellRuns"; docxIndex: number; row: number; col: number; paras: Array<{ runs: DocxRun[] }> }
  | { action: "tableEdit"; docxIndex: number; edit: "insert_row" | "delete_row" | "insert_column" | "delete_column"; index: number }
  | { action: "imageSize"; docxIndex: number; widthPx: number; heightPx: number }

export type DocxPlan = { actions: DocxPlanAction[]; unsupported: string[] }

const LIST_NUM_ID = "1001"

/**
 * Diff the edited PM document against the base view and produce an ordered,
 * minimal docx action plan. Protected nodes are never changed by the editor;
 * if one did change, the plan is rejected ("unsupported") instead of silently
 * rewriting it.
 */
export function pmDocToPlan(baseView: DocxView, edited: PmDoc, alreadyApplied: number[] = []): DocxPlan {
  const actions: DocxPlanAction[] = []
  const unsupported: string[] = []
  const appliedSet = new Set(alreadyApplied.map(value => String(value)))
  const baseByIndex = new Map<number, DocxBlock>()
  for (const b of baseView.blocks ?? []) if (b.docxIndex != null) baseByIndex.set(b.docxIndex, b)
  const baseById = new Map<string, DocxBlock>()
  for (const b of baseView.blocks ?? []) if (b.blockId) baseById.set(b.blockId, b)
  const seenIndexes = new Set<number>()
  let lastAnchor: number | undefined
  for (const node of edited.content ?? []) {
    const attrs: any = (node as any).attrs ?? {}
    const docxIndex: number | undefined = attrs.docxIndex
    const blockId: string | undefined = attrs.blockId
    if (node.type === "docxPlaceholder") {
      seenIndexes.add(docxIndex ?? -1)
      lastAnchor = docxIndex ?? lastAnchor
      continue
    }
    if (node.type === "docxImage") {
      const base = docxIndex != null ? baseByIndex.get(docxIndex) : undefined
      if (!base?.image) { unsupported.push(`image:${blockId ?? docxIndex}`); continue }
      seenIndexes.add(docxIndex!)
      lastAnchor = docxIndex
      if (attrs.protectReason) continue
      const width = Number(attrs.width), height = Number(attrs.height)
      if (Math.abs(width - (base.image.widthPx ?? width)) > 0.5 || Math.abs(height - (base.image.heightPx ?? height)) > 0.5) {
        actions.push({ action: "imageSize", docxIndex: docxIndex!, widthPx: width, heightPx: height })
      }
      continue
    }
    if (node.type === "table") {
      const base = docxIndex != null ? baseByIndex.get(docxIndex) : undefined
      if (!base?.table) { unsupported.push(`table:${blockId ?? docxIndex}`); continue }
      seenIndexes.add(docxIndex!)
      lastAnchor = docxIndex
      diffTable(base, node, actions, unsupported)
      continue
    }
    // Paragraph / heading / listItem
    let base = (docxIndex != null ? baseByIndex.get(docxIndex) : undefined) ?? (blockId ? baseById.get(blockId) : undefined)
    if (base && seenIndexes.has(base.docxIndex!)) {
      // A second block reusing the same anchor is a split/insert (Enter) copy.
      base = undefined
    }
    const inlineContent = node.type === "listItem" && Array.isArray(node.content as any) && (node.content as any[])[0]?.type === "paragraph"
      ? (node.content as any[]).flatMap(p => p.content ?? [])
      : node.content
    const runs = pmInlineToRuns(inlineContent)
    const style = attrs.style ?? "Normal"
    const type: DocxParagraphPatch["type"] = node.type === "heading" ? "heading" : node.type === "listItem" ? "listItem" : "paragraph"
    const list = node.type === "listItem" ? (attrs.list ?? { kind: "bullet", numId: LIST_NUM_ID, ilvl: 0 }) : null
    if (!base || attrs.pid?.startsWith("new:")) {
      if (base && appliedSet.has(String(base.docxIndex))) { lastAnchor = base.docxIndex; continue }
      // New paragraph inserted after the previous anchor (or before the first).
      if (!runs.some(r => r.text.length) && !list) continue
      const safeStyle = style && /^[A-Za-z0-9_-]{1,80}$/.test(style) ? style : "Normal"
      const action: DocxPlanAction = { action: "insertParagraph", runs, style: safeStyle, ...(list ? { list } : {}) }
      if (lastAnchor === undefined) {
        const firstBase = (baseView.blocks ?? []).find(b => b.docxIndex != null)
        if (firstBase) action.before = firstBase.docxIndex!
        else action.after = 0
      } else action.after = lastAnchor
      actions.push(action)
      lastAnchor = (lastAnchor ?? 0) + 1
      continue
    }
    seenIndexes.add(base.docxIndex!)
    lastAnchor = base.docxIndex
    if (base.protected) {
      const baseRuns = (base.runs ?? []).map(r => ({ ...r }))
      if (!sameRuns(baseRuns, runs)) unsupported.push(`protected:${base.blockId}`)
      continue
    }
    if (!sameRuns(base.runs ?? [], runs)) {
      actions.push({ action: "replaceRuns", docxIndex: base.docxIndex!, runs, ...(style !== (base.styleId ?? "Normal") ? { style } : {}), type })
    } else if (style !== (base.styleId ?? "Normal")) {
      actions.push({ action: "setStyle", docxIndex: base.docxIndex!, style })
    }
    if (list) {
      const baseList = base.list
      if (!baseList || baseList.kind !== list.kind) {
        actions.push({ action: "setList", docxIndex: base.docxIndex!, kind: list.kind, numId: list.numId || LIST_NUM_ID, ilvl: list.ilvl ?? 0 })
      }
    } else if (base.list) {
      actions.push({ action: "delete_paragraph_list" as any as DocxPlanAction, ...({} as any) })
      unsupported.push(`list-remove:${base.blockId}`)
    }
  }
  // Deleted blocks: base paragraphs/tables that are no longer present. Only
  // plain paragraphs may be deleted (protected/table/image deletion is refused).
  for (const block of baseView.blocks ?? []) {
    if (block.docxIndex == null) continue
    if (seenIndexes.has(block.docxIndex)) continue
    if (block.protected || block.table || block.image || block.type === "passthrough") {
      if (!(block.protectReason ?? "").startsWith("passthrough")) unsupported.push(`delete-protected:${block.blockId}`)
      continue
    }
    actions.push({ action: "deleteParagraph", docxIndex: block.docxIndex })
  }
  return { actions, unsupported }
}

function diffTable(base: DocxBlock, node: any, actions: DocxPlanAction[], unsupported: string[]): void {
  const table = base.table as DocxTable
  if (node.attrs?.protected) return
  const rows: any[] = node.content ?? []
  const baseRows = table.rows ?? []
  if (rows.length !== baseRows.length) {
    // Row count change: emit insert/delete row edits in order (conservative:
    // only a single appended/removed row is supported here).
    if (rows.length === baseRows.length + 1) {
      actions.push({ action: "tableEdit", docxIndex: base.docxIndex, edit: "insert_row", index: baseRows.length })
      // The new row is empty; cell edits for it follow as a new action batch
      // after the structural edit, which cannot be combined atomically in one
      // tree action. Mark for a follow-up by adding the row edit only.
      return
    }
    if (rows.length === baseRows.length - 1) {
      actions.push({ action: "tableEdit", docxIndex: base.docxIndex, edit: "delete_row", index: baseRows.length - 1 })
      return
    }
    unsupported.push(`table-structure:${base.blockId}`)
    return
  }
  rows.forEach((row: any, r: number) => {
    const cells: any[] = row.content ?? []
    const baseCells = baseRows[r] ?? []
    if (cells.length !== baseCells.length) { unsupported.push(`table-cols:${base.blockId}`); return }
    cells.forEach((cell: any, c: number) => {
      const baseCell = baseCells[c]
      const paras: any[] = cell.content ?? []
      const runsList = paras.map(p => ({ runs: pmInlineToRuns(p.content) }))
      const baseRuns = baseCell.rich.length
        ? baseCell.rich.map(p => p.runs)
        : [baseCell.text ? [{ text: baseCell.text }] : [{ text: "" }]]
      const same = runsList.length === baseRuns.length && runsList.every((p, i) => sameRuns(p.runs, baseRuns[i]))
      if (!same) {
        if (baseCell.protected) { unsupported.push(`table-cell-protected:${base.blockId}:${r}:${c}`); return }
        actions.push({ action: "replaceTableCellRuns", docxIndex: base.docxIndex, row: r, col: c, paras: runsList })
      }
    })
  })
}
