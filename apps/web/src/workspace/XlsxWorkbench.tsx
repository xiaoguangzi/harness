// P3 Excel workbench: the grid surface used when the session is locked to the
// restricted Node xlsx-gateway engine. It renders the Univer grid (read-only
// comparison or editable) with the Harness editable table grid as fallback,
// maps the workbook model (sheets, merges, freeze, row/column sizes, styles,
// number/date/percent formats, formulas + cached results, protection) and
// drives region transactions (cell edit, rectangle paste, region clear,
// fill-down, style changes) as ONE server transaction each.
import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import {
  applyCellBatch, canSendSelectionToAi, refreshXlsxView, setComposing, undoLastChange, type DocEntry
} from "./documents"
import { useXlsxSelection } from "./state"
import type { DocumentCellEdit, DocumentCellStyle, XlsxSheetView } from "@harness/sdk"
import {
  a1Of, cellDisplay, cellInputText, cellStyleOf, clearRangeEdits, fillDown, formulaTrustLabel, formulaStateOf,
  inRange, isColHidden, isRowHidden, makeStyleEdit, parseA1, parseCellInput, parseRange, pasteBlock,
  precheckEdits, rangeCells, rangeOf, rangeToTsv, shiftFormula, type CellPos, type ParseMode, type RangeBox,
} from "./xlsxModel"
import { describeFormulaState, sheetReadOnlyReason } from "./univerXlsx"
import UniverGrid, { type UniverSelection } from "./UniverGrid"

type Mode = "univer-edit" | "univer-view" | "table"

const NUMBER_FORMATS: [string, string][] = [
  ["常规", "General"], ["整数", "0"], ["两位小数", "0.00"], ["千分位", "#,##0"],
  ["百分比", "0.00%"], ["百分比整数", "0%"], ["日期", "yyyy-mm-dd"], ["日期时间", "yyyy-mm-dd hh:mm"],
]

function columnLabel(col: number): string {
  let name = ""
  let c = col
  while (c > 0) {
    const rem = (c - 1) % 26
    name = String.fromCharCode(65 + rem) + name
    c = Math.floor((c - 1) / 26)
  }
  return name
}

export default function XlsxWorkbench({ path, ws, entry, readOnly, tableModeHint }: {
  path: string
  ws: DocEntry["ws"]
  entry: DocEntry
  readOnly: boolean
  /** True when the browser environment cannot mount Univer. */
  tableModeHint?: boolean
}) {
  const snapshot = entry.snapshot
  const revision = snapshot?.view_revision ?? ""
  const view = entry.xlsxView
  const synced = view && view.revision === revision ? view : undefined
  const model = synced?.model
  const sheets = model?.sheets ?? []
  const [activeSheet, setActiveSheet] = useState("")
  const [mode, setMode] = useState<Mode>(() => tableModeHint ? "table" : "univer-edit")
  const [univerReason, setUniverReason] = useState("")
  const [selection, setSelection] = useState<{ sheet: string; anchor: CellPos; target: CellPos } | null>(null)
  const [univerSelection, setUniverSelection] = useState<UniverSelection | null>(null)
  const [draft, setDraft] = useState<string | null>(null)
  const [typeMode, setTypeMode] = useState<ParseMode>("auto")
  const [status, setStatus] = useState("")
  const [error, setError] = useState("")
  const [busy, setBusy] = useState(false)
  const [editingCell, setEditingCell] = useState<string | null>(null)
  const [cellDraft, setCellDraft] = useState("")
  const [origin, setOrigin] = useState({ row: 1, col: 1 })
  const gridRef = useRef<HTMLDivElement>(null)

  const sheet = sheets.find(item => item.name === activeSheet) ?? sheets[0]
  const sheetName = sheet?.name ?? ""

  // Keep the active sheet valid as sheets change.
  useEffect(() => {
    if (sheet && sheet.name !== activeSheet) setActiveSheet(sheet.name)
  }, [sheet, activeSheet])

  // Load/refresh the read-only workbook view whenever the view revision
  // changes (commit, undo, reload, candidate accept, external change).
  useEffect(() => {
    if (!snapshot || !revision) return
    if (entry.xlsxView?.revision === revision) return
    let cancelled = false
    const timer = window.setTimeout(() => {
      if (cancelled) return
      void refreshXlsxView(ws, path)
    }, 0)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [path, revision, entry.xlsxView?.revision, snapshot, ws])

  useEffect(() => {
    if (entry.xlsxViewError) setError(entry.xlsxViewError)
  }, [entry.xlsxViewError])

  // Selection box (from either grid). Univer reports A1 strings; the table
  // grid keeps anchor/target positions.
  const box: RangeBox | null = useMemo(() => {
    if (mode !== "table" && univerSelection && univerSelection.sheet === sheetName) {
      return parseRange(univerSelection.range)
    }
    if (selection && selection.sheet === sheetName) {
      return {
        r1: Math.min(selection.anchor.row, selection.target.row),
        c1: Math.min(selection.anchor.col, selection.target.col),
        r2: Math.max(selection.anchor.row, selection.target.row),
        c2: Math.max(selection.anchor.col, selection.target.col),
      }
    }
    return null
  }, [mode, univerSelection, selection, sheetName])

  const activeCell = useMemo(() => {
    if (mode !== "table" && univerSelection && univerSelection.sheet === sheetName) return univerSelection.active
    if (selection) return a1Of(selection.anchor)
    return "A1"
  }, [mode, univerSelection, selection, sheetName])

  const activePos = parseA1(activeCell) ?? { row: 1, col: 1 }
  const activeDisplay = sheet ? cellDisplay(synced, sheet, activeCell) : null
  const activeState = sheet ? formulaStateOf(synced, sheet.name, activeCell) : undefined
  const activeFormulaText = sheet ? cellInputText(synced, sheet, activeCell) : ""
  const formulaDraft = draft ?? activeFormulaText
  const activeStyle = sheet ? cellStyleOf(sheet, activeCell) : {}

  // Reset the formula bar draft when the active cell / revision changes.
  useEffect(() => { setDraft(null) }, [activeCell, sheetName, revision])

  const blockedReason = useMemo(() => {
    if (readOnly) return "文档为只读"
    if (!sheet) return "未找到工作表"
    if (synced?.stale) return "视图版本已过期，请重新加载"
    const reason = sheetReadOnlyReason(synced, sheet.name)
    if (reason) return reason
    if (entry.inspect?.backend === "rust") return "尚未启用 Excel 受限引擎"
    return ""
  }, [readOnly, sheet, synced, entry.inspect?.backend])

  const editable = !blockedReason

  const runBatch = useCallback(async (sheetNameForEdit: string, edits: DocumentCellEdit[]): Promise<boolean> => {
    if (!sheet) return false
    if (blockedReason) { setError(blockedReason); return false }
    if (edits.length === 0) { setError("没有要写入的单元格"); return false }
    const check = precheckEdits(sheet, edits)
    if (!check.ok) { setError(check.error); return false }
    setBusy(true)
    setError("")
    setStatus(`正在提交 ${edits.length} 格…`)
    const result = await applyCellBatch(path, sheetNameForEdit, edits)
    setBusy(false)
    if (!result.ok) {
      setError(result.error ?? "提交失败")
      setStatus("")
      // The server state is unchanged; reload the view so no local edit remains.
      void refreshXlsxView(ws, path)
      return false
    }
    setStatus(`已提交 ${edits.length} 格（单个可撤销事务）`)
    setDraft(null)
    return true
  }, [blockedReason, path, sheet, ws])

  // ---- commit single cell from the formula bar ----
  async function commitFormulaBar() {
    if (!sheet || draft === null) return
    const raw = draft
    const current = activeFormulaText
    if (raw === current) { setDraft(null); return }
    const mode: ParseMode = raw.startsWith("=") ? "formula" : typeMode
    const parsed = parseCellInput(raw, mode)
    if (!parsed.ok) { setError(parsed.error); return }
    const ok = await runBatch(sheet.name, [{ cell: activeCell, ...parsed.edit }])
    if (!ok) setDraft(raw)
  }

  async function commitCellEditor(cell: string, raw: string) {
    if (!sheet) return
    const original = cellInputText(synced, sheet, cell)
    if (raw === original) { setEditingCell(null); return }
    const parsed = parseCellInput(raw, raw.startsWith("=") ? "formula" : "auto")
    if (!parsed.ok) { setError(parsed.error); return }
    const ok = await runBatch(sheet.name, [{ cell, ...parsed.edit }])
    if (ok) { setEditingCell(null); setCellDraft("") } else setCellDraft(raw)
  }

  // ---- rectangle paste ----
  async function pasteFromClipboard() {
    if (!sheet || !box) return
    let text = ""
    try {
      text = await navigator.clipboard.readText()
    } catch {
      setError("无法读取剪贴板，请直接在网格上按 Ctrl/Cmd+V 粘贴")
      return
    }
    await pasteText(text)
  }

  async function pasteText(text: string) {
    if (!sheet) return
    const start = box ? { row: box.r1, col: box.c1 } : activePos
    const parsed = pasteBlock(text, start)
    if (!parsed.ok) { setError(parsed.error); return }
    const ok = await runBatch(sheet.name, parsed.edits)
    if (ok) {
      if (mode === "table") setSelection({ sheet: sheet.name, anchor: { row: parsed.box.r1, col: parsed.box.c1 }, target: { row: parsed.box.r2, col: parsed.box.c2 } })
    }
  }

  async function copySelection() {
    if (!sheet || !box) return
    try {
      await navigator.clipboard.writeText(rangeToTsv(sheet, box))
      setStatus(`已复制 ${rangeOf(box)}`)
    } catch {
      setError("无法写入剪贴板")
    }
  }

  // ---- region ops ----
  async function clearSelection() {
    if (!sheet || !box) return
    const edits = clearRangeEdits(box)
    await runBatch(sheet.name, edits)
  }

  async function clearFormatting() {
    if (!sheet || !box) return
    const edits = rangeCells(box).map(cell => ({ cell, styleReset: true }))
    await runBatch(sheet.name, edits)
  }

  async function fillDownSelection() {
    if (!sheet || !box) return
    if (box.r2 <= box.r1) { setError("向下填充需要选择至少两行"); return }
    const sourceCell = a1Of({ row: box.r1, col: box.c1 })
    const source = sheet.cells[sourceCell]
    const sourceFormula = source?.formula
    const sourceValue = source?.value
    const sourceStyle = source?.style
    const targetCells = fillDown({ row: box.r1, col: box.c1 }, source ? { cell: sourceCell, ...(sourceFormula ? { formula: sourceFormula } : { value: sourceValue ?? "" }) } : undefined, box.r2)
    if (!targetCells.ok) { setError(targetCells.error); return }
    const edits: DocumentCellEdit[] = []
    for (const cell of targetCells.cells) {
      const pos = parseA1(cell)!
      if (sourceFormula) edits.push({ cell, formula: shiftFormula(sourceFormula, pos.row - box.r1, 0) })
      else edits.push({ cell, value: sourceValue ?? "" })
    }
    // Fill is per column in the selection rectangle: replicate each column's top cell down.
    for (let c = box.c1 + 1; c <= box.c2; c++) {
      const head = a1Of({ row: box.r1, col: c })
      const cell = sheet.cells[head]
      for (let r = box.r1 + 1; r <= box.r2; r++) {
        const target = a1Of({ row: r, col: c })
        if (cell?.formula) edits.push({ cell: target, formula: shiftFormula(cell.formula, r - box.r1, 0) })
        else edits.push({ cell: target, value: cell?.value ?? "" })
      }
    }
    // Style replication is deliberate: filled cells keep the top cell's style.
    const styled = sourceStyle ? edits.map(edit => ({ ...edit, style: sourceStyle })) : edits
    await runBatch(sheet.name, styled)
  }

  async function applyStyle(patch: DocumentCellStyle | "reset") {
    if (!sheet || !box) return
    const edits: DocumentCellEdit[] = patch === "reset"
      ? rangeCells(box).map(cell => ({ cell, styleReset: true }))
      : rangeCells(box).map(cell => makeStyleEdit(cell, patch))
    await runBatch(sheet.name, edits)
  }

  async function undo() {
    setBusy(true)
    const result = await undoLastChange(path)
    setBusy(false)
    if (!result.ok) { setError(result.error ?? "撤销失败"); return }
    setStatus("已撤销上一步（生成新版本）")
    void refreshXlsxView(ws, path)
  }

  // ---- selection to composer ----
  function sendSelectionToComposer() {
    if (!sheet || !box) return
    const gate = canSendSelectionToAi(path)
    if (!gate.ok) { setError(gate.reason ?? "输入法组合中，请先确认输入再引用选区"); return }
    const rows = Math.min(box.r2 - box.r1 + 1, 6)
    const cols = Math.min(box.c2 - box.c1 + 1, 8)
    const lines: string[] = []
    for (let r = box.r1; r < box.r1 + rows; r++) {
      const parts: string[] = []
      for (let c = box.c1; c < box.c1 + cols; c++) {
        const cell = a1Of({ row: r, col: c })
        const d = cellDisplay(synced, sheet, cell)
        parts.push(d.text === "" ? "∅" : d.text.length > 20 ? d.text.slice(0, 20) + "…" : d.text)
      }
      lines.push(parts.join(" "))
    }
    let preview = lines.join(" / ")
    if (box.r2 - box.r1 + 1 > rows || box.c2 - box.c1 + 1 > cols) preview += " …"
    useXlsxSelection.getState().set({
      path, docId: entry.docId, revision, sheet: sheet.name, range: rangeOf(box), preview,
    })
    setStatus(`已将选区 ${sheet.name}!${rangeOf(box)} 放入对话输入框（不会自动发送）`)
  }

  // ---- keyboard shortcuts on the grid container ----
  function onGridKeyDown(event: React.KeyboardEvent) {
    if (event.nativeEvent.isComposing) return
    const mod = event.metaKey || event.ctrlKey
    const target = event.target as HTMLElement | null
    const typing = !!target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")
    if (mod && event.key.toLowerCase() === "s") return
    if (mod && event.key.toLowerCase() === "c" && !typing) { event.preventDefault(); void copySelection(); return }
    if (mod && event.key.toLowerCase() === "x" && !typing) { event.preventDefault(); void copySelection().then(() => clearSelection()); return }
    if (mod && event.key.toLowerCase() === "v" && !typing && mode === "table") {
      // Table grid handles paste through the paste event; let it through.
      return
    }
    if (event.key === "Delete" || event.key === "Backspace") {
      if (typing) return
      event.preventDefault()
      void clearSelection()
      return
    }
    if (event.key === "F2" || event.key === "Enter") {
      if (typing || mode !== "table" || !sheet) return
      event.preventDefault()
      setEditingCell(activeCell)
      setCellDraft(cellInputText(synced, sheet, activeCell))
      return
    }
    if (event.key.startsWith("Arrow") && !typing && mode === "table" && sheet) {
      event.preventDefault()
      const d = { ArrowUp: [-1, 0], ArrowDown: [1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1] }[event.key]!
      const next = {
        row: Math.min(Math.max(activePos.row + d[0], 1), 1_048_576),
        col: Math.min(Math.max(activePos.col + d[1], 1), 16_384),
      }
      const nextCell = a1Of(next)
      setSelection(event.shiftKey && selection
        ? { ...selection, target: next }
        : { sheet: sheet.name, anchor: next, target: next })
      const { row, col } = next
      if (row < origin.row || row >= origin.row + 40 || col < origin.col || col >= origin.col + 12) {
        setOrigin({ row: 1 + Math.floor((row - 1) / 40) * 40, col: 1 + Math.floor((col - 1) / 12) * 12 })
      }
      requestAnimationFrame(() => gridRef.current?.querySelector<HTMLElement>(`[data-cell="${nextCell}"]`)?.focus())
    }
  }

  // Table-grid pointer selection (click / shift-click / drag).
  function cellPointerDown(pos: CellPos, event: React.MouseEvent) {
    if (!sheet) return
    if (event.button !== 0) return
    if (editingCell === a1Of(pos) && (event.target as HTMLElement).tagName === "INPUT") return
    event.preventDefault()
    dragStart.current = true
    if (event.shiftKey && selection && selection.sheet === sheet.name) setSelection({ ...selection, target: pos })
    else setSelection({ sheet: sheet.name, anchor: pos, target: pos })
    if (editingCell) { void commitCellEditor(editingCell, cellDraft); setEditingCell(null) }
  }
  const dragStart = useRef(false)
  function cellPointerEnter(pos: CellPos) {
    if (!dragStart.current || !sheet || mode !== "table") return
    setSelection(prev => prev && prev.sheet === sheet.name ? { ...prev, target: pos } : { sheet: sheet.name, anchor: pos, target: pos })
  }
  useEffect(() => {
    const up = () => { dragStart.current = false }
    window.addEventListener("mouseup", up)
    return () => window.removeEventListener("mouseup", up)
  }, [])

  // Version-bound rebuild key for Univer: only when the view matches the
  // session revision (otherwise the previous workbook stays on screen).
  const revisionKey = synced ? `${synced.revision}:${sheets.map(s => s.name).join("|")}` : ""
  const onUniverSelection = useCallback((sel: UniverSelection | null) => {
    setUniverSelection(sel)
  }, [])
  const onUniverCommit = useCallback(async (sheetNameForEdit: string, edits: DocumentCellEdit[]) => {
    const ok = await runBatch(sheetNameForEdit, edits)
    return { ok }
  }, [runBatch])
  const onUniverUnavailable = useCallback((reason: string) => {
    setUniverReason(reason)
    setMode("table")
  }, [])

  // When a rejected Univer edit happens, reload the view by bumping revision.
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<string>).detail
      setError(detail)
      void refreshXlsxView(ws, path)
    }
    window.addEventListener("harness-xlsx-commit-failed", handler)
    return () => window.removeEventListener("harness-xlsx-commit-failed", handler)
  }, [])

  if (!snapshot) return <p className="hint">正在读取原件…</p>
  if (!synced) return <div className="xlsx-workbench"><p className="hint">正在加载工作簿视图…{entry.xlsxViewError ? `（${entry.xlsxViewError}）` : ""}</p></div>

  const stateLabel = activeState ? describeFormulaState(activeState) : ""
  const trust = activeDisplay?.state === "literal" || activeDisplay?.state === "empty" ? "" : formulaTrustLabel(activeDisplay?.state)
  const originRows = 40
  const originCols = 12
  const columns = Array.from({ length: Math.min(originCols, 16_385 - origin.col) }, (_, i) => origin.col + i)

  return <div className="xlsx-workbench" onKeyDown={onGridKeyDown} onPaste={event => {
    if (mode !== "table") return
    const text = event.clipboardData.getData("text/plain")
    if (!text) return
    event.preventDefault()
    void pasteText(text)
  }}>
    <div className="bar xlsx-toolbar">
      <input key={activeCell} aria-label="定位单元格" title="输入地址并回车" defaultValue={activeCell}
        onKeyDown={event => {
          if (event.key !== "Enter") return
          const pos = parseA1(event.currentTarget.value)
          if (!pos) { event.currentTarget.value = activeCell; return }
          const next = a1Of(pos)
          if (sheet) setSelection({ sheet: sheet.name, anchor: pos, target: pos })
          if (mode === "table") {
            if (pos.row < origin.row || pos.row >= origin.row + originRows || pos.col < origin.col || pos.col >= origin.col + originCols) {
              setOrigin({ row: 1 + Math.floor((pos.row - 1) / originRows) * originRows, col: 1 + Math.floor((pos.col - 1) / originCols) * originCols })
            }
            requestAnimationFrame(() => gridRef.current?.querySelector<HTMLElement>(`[data-cell="${next}"]`)?.focus())
          }
          event.currentTarget.value = next
        }}/>
      <i>fx</i>
      <input className="xlsx-formula-bar" aria-label="公式栏" value={formulaDraft} readOnly={!editable || busy}
        placeholder={activeDisplay?.state === "pending" ? "公式待重算" : ""}
        onChange={event => setDraft(event.target.value)}
        onKeyDown={event => {
          if (event.nativeEvent.isComposing) return
          if (event.key === "Enter") { event.preventDefault(); void commitFormulaBar() }
          else if (event.key === "Escape") { setDraft(null) }
        }}/>
      {!editable && <span title={blockedReason}>只读</span>}
      <select aria-label="值类型" value={typeMode} onChange={event => setTypeMode(event.target.value as ParseMode)}>
        <option value="auto">自动</option><option value="string">文本</option>
        <option value="number">数字</option><option value="boolean">布尔</option>
      </select>
      <span className="xlsx-selection-label" title={box ? rangeOf(box) : "未选择区域"}>
        {sheetName}!{box ? rangeOf(box) : activeCell}
        {box && (box.r2 > box.r1 || box.c2 > box.c1) ? `（${(box.r2 - box.r1 + 1) * (box.c2 - box.c1 + 1)} 格）` : ""}
      </span>
      {trust && <span className={`xlsx-trust xlsx-trust-${activeDisplay?.state}`} title={stateLabel || trust}>
        结果：{trust}{activeDisplay?.value !== undefined && activeDisplay?.state !== "literal" ? ` · ${activeDisplay?.text}` : ""}
      </span>}
    </div>

    <div className="bar xlsx-format-bar" role="toolbar" aria-label="区域操作与格式">
      <button disabled={!editable || !box || busy} title="向下填充（以选区首行为源，整列为一个事务）" onClick={() => void fillDownSelection()}>向下填充</button>
      <button disabled={!editable || !box || busy} title="清除选区内容（保留格式）" onClick={() => void clearSelection()}>清除内容</button>
      <button disabled={!editable || !box || busy} title="清除选区格式（内容不变）" onClick={() => void clearFormatting()}>清除格式</button>
      <button disabled={!editable || busy} title="从剪贴板粘贴为矩形区域（TSV）" onClick={() => void pasteFromClipboard()}>粘贴</button>
      <button disabled={!box} title="复制选区为 TSV" onClick={() => void copySelection()}>复制</button>
      <span className="xlsx-sep"/>
      <button aria-pressed={!!activeStyle.bold} disabled={!editable || !box || busy} onClick={() => void applyStyle({ bold: !activeStyle.bold })}><b>B</b></button>
      <button aria-pressed={!!activeStyle.italic} disabled={!editable || !box || busy} onClick={() => void applyStyle({ italic: !activeStyle.italic })}><i>I</i></button>
      <button aria-pressed={!!activeStyle.underline} disabled={!editable || !box || busy} onClick={() => void applyStyle({ underline: !activeStyle.underline })}><u>U</u></button>
      <label className="xlsx-color">填充
        <input type="color" aria-label="填充颜色" disabled={!editable || !box || busy}
          value={activeStyle.fillColor ?? "#ffff00"}
          onChange={event => void applyStyle({ fillColor: event.target.value.toUpperCase() })}/>
      </label>
      <label className="xlsx-color">字体
        <input type="color" aria-label="字体颜色" disabled={!editable || !box || busy}
          value={activeStyle.fontColor ?? "#000000"}
          onChange={event => void applyStyle({ fontColor: event.target.value.toUpperCase() })}/>
      </label>
      <select aria-label="数字格式" value={NUMBER_FORMATS.find(([, code]) => code === activeStyle.numberFormat)?.[1] ?? ""} disabled={!editable || !box || busy}
        onChange={event => { if (event.target.value) void applyStyle({ numberFormat: event.target.value }) }}>
        <option value="">数字格式</option>
        {NUMBER_FORMATS.map(([label, code]) => <option key={code} value={code}>{label}</option>)}
      </select>
      <span className="xlsx-sep"/>
      <button disabled={busy || !(entry.inspect?.history?.length)} title="撤销最近一次事务（区域批次或 AI 修改，生成新版本）" onClick={() => void undo()}>撤销上一步</button>
      <button disabled={!box || busy} title="把选区放入对话输入框（不自动发送）" onClick={() => sendSelectionToComposer()}>选区交给 AI</button>
      <span className="grow"/>
      
    </div>

    {(error || status) && <div className="xlsx-status" role={error ? "alert" : "status"}>
      {error ? <span className="error">{error}</span> : <span>{status}</span>}
    </div>}
    {univerReason && <p className="hint">Univer 网格不可用（{univerReason}），已切换到表格兜底网格。</p>}
    {sheet?.truncated && <p className="error">工作表包含未加载区域，已禁止写回（不会把未加载行当作空行写入）。</p>}
    {sheet?.protection && <p className="hint">工作表受保护：只读显示，所有写入整批拒绝。</p>}
    {sheet?.protectedRanges.length ? <p className="hint">受保护范围：{sheet.protectedRanges.map(r => r.sqref).join("、")}（相交写入整批拒绝）</p> : null}
    <div className="xlsx-surface">
      {mode !== "table" && sheet && (
        <UniverGrid
          key="univer"
          view={synced}
          activeSheet={sheet.name}
          editable={editable && mode === "univer-edit"}
          revisionKey={revisionKey || "pending"}
          onSelection={onUniverSelection}
          onCommit={onUniverCommit}
          onUnavailable={onUniverUnavailable}
        />
      )}
      {mode === "table" && sheet && (
        <div className="cell-grid xlsx-table-grid" ref={gridRef} tabIndex={0} aria-label={`表格网格 ${sheet.name}`} style={{ outline: "none" }}>
          <table className="xlsx-table">
            <thead><tr><th/>{columns.map(c =>
              <th key={c} style={{ width: Math.max(48, colWidth(sheet, c)) }}>{columnLabel(c)}</th>)}</tr></thead>
            <tbody>{Array.from({ length: originRows }, (_, i) => {
              const row = origin.row + i
              if (row > 1_048_576) return null
              const hidden = isRowHidden(sheet, row)
              return <tr key={row} style={hidden ? { display: "none" } : undefined}>
                <th>{row}</th>
                {columns.map(c => {
                  const cell = a1Of({ row, col: c })
                  const pos = { row, col: c }
                  const display = cellDisplay(synced, sheet, cell)
                  const selected = !!box && inRange(box, pos)
                  const isActive = activeCell === cell
                  const isEditing = editingCell === cell
                  const raw = sheet.cells[cell]
                  const state = formulaStateOf(synced, sheet.name, cell)
                  const style = raw?.style
                  const colHidden = isColHidden(sheet, c)
                  if (colHidden) return null
                  return <td key={cell} aria-selected={selected} data-cell={cell}
                    className={[
                      "xlsx-cell",
                      selected ? "selected" : "",
                      isActive ? "active" : "",
                      display.state === "pending" ? "formula-pending" : "",
                      display.state === "error" ? "formula-error" : "",
                      display.formula && display.state !== "pending" ? "formula-cell" : "",
                    ].join(" ")}
                    style={cellCss(style)}
                    title={display.formula ? `${display.formula}${state?.state ? ` · ${describeFormulaState(state)}` : ""}` : display.text}
                    onMouseDown={event => cellPointerDown(pos, event)}
                    onMouseEnter={() => cellPointerEnter(pos)}
                    onDoubleClick={() => {
                      if (!editable || raw?.formulaType === "shared" || raw?.formulaType === "array") return
                      setEditingCell(cell)
                      setCellDraft(cellInputText(synced, sheet, cell))
                    }}>
                    {isEditing ? <input className="xlsx-cell-input" autoFocus value={cellDraft} onChange={event => setCellDraft(event.target.value)}
                      onCompositionStart={() => setComposing(path, true)}
                      onCompositionEnd={() => setComposing(path, false)}
                      onBlur={() => { void commitCellEditor(cell, cellDraft) }}
                      onKeyDown={event => {
                        if (event.nativeEvent.isComposing) return
                        if (event.key === "Enter") { event.preventDefault(); void commitCellEditor(cell, cellDraft) }
                        else if (event.key === "Escape") { event.preventDefault(); setEditingCell(null); setCellDraft("") }
                      }}/> : <span className="xlsx-cell-text">{display.text}</span>}
                  </td>
                })}</tr>
            })}</tbody>
          </table>
          <div className="xlsx-pager">
            <button disabled={origin.row <= 1} onClick={() => setOrigin({ ...origin, row: Math.max(1, origin.row - originRows) })}>↑ 上一段行</button>
            <button disabled={origin.row + originRows > 1_048_576} onClick={() => setOrigin({ ...origin, row: origin.row + originRows })}>↓ 下一段行</button>
            <button disabled={origin.col <= 1} onClick={() => setOrigin({ ...origin, col: Math.max(1, origin.col - originCols) })}>← 上一段列</button>
            <button disabled={origin.col + originCols > 16_384} onClick={() => setOrigin({ ...origin, col: origin.col + originCols })}>→ 下一段列</button>
          </div>
        </div>
      )}
    </div>
    <div className="bar sheet-tabs" role="tablist" aria-label="工作表">
      {sheets.map(item => <button key={item.name} role="tab" aria-selected={item.name === sheetName} aria-pressed={item.name === sheetName}
        title={item.protection ? "受保护（只读）" : item.state !== "visible" ? "隐藏" : undefined}
        onClick={() => { setActiveSheet(item.name); setSelection(null); setUniverSelection(null); setOrigin({ row: 1, col: 1 }); setDraft(null) }}>
        {item.name}{item.protection ? " 🔒" : ""}
      </button>)}
      <span className="grow"/>
      <span className="hint-inline" title="公式缓存与日期系统">
        {model?.date1904 ? "1904 日期系统" : "1900 日期系统"} · 计算：{model?.calcMode === "manual" ? "手动" : "自动"}
        {model?.fullCalcOnLoad ? " · 打开时全量重算" : ""}
      </span>
    </div>
    {entry.lastCommit?.result?.formulas && entry.lastCommit.snapshot.view_revision === revision && <details className="xlsx-formulas">
      <summary>上次提交：{entry.lastCommit.result.ops.length ? "区域事务" : "修改"} · {Object.keys(entry.lastCommit.result.formulas).length} 个公式状态</summary>
      <ul>
        {Object.entries(entry.lastCommit.result.formulas).slice(0, 40).map(([key, state]) =>
          <li key={key}><code>{key}</code> {state.formula} → {state.state === "trusted" ? `可信缓存 ${state.value ?? ""}` : state.state === "interactive" ? `交互试算 ${state.value ?? ""}` : state.state === "error" ? `错误 ${state.error ?? ""}` : `待重算${state.message ? "：" + state.message : ""}`}</li>)}
      </ul>
    </details>}
    {activeDisplay?.state === "pending" && <p className="hint-inline xlsx-pending-note" role="status">当前格公式待重算{activeDisplay.message ? `（${activeDisplay.message}）` : ""}：显示为缓存或留空，不当作确定结果。</p>}
    {activeDisplay?.state === "error" && <p className="error" role="status">当前格公式错误：{activeDisplay.error}</p>}
    {entry.inspect?.history && entry.inspect.history.length > 0 && <p className="hint-inline xlsx-history">历史版本 {entry.inspect.history.length} 条（{entry.inspect.history.slice(-3).map(h => `${h.summary}${h.undone ? "（已撤销）" : ""}`).join(" · ")}）</p>}
  </div>
}

function colWidth(sheet: XlsxSheetView, col: number): number {
  const spec = sheet.cols.find(item => col >= item.min && col <= item.max)
  return Math.round((spec?.width ?? 8.43) * 7 + 5)
}

function cellCss(style: DocumentCellStyle | undefined): React.CSSProperties | undefined {
  if (!style) return undefined
  const css: React.CSSProperties = {}
  if (style.bold) css.fontWeight = 700
  if (style.italic) css.fontStyle = "italic"
  if (style.underline) css.textDecoration = "underline"
  if (style.fontColor) css.color = style.fontColor
  if (style.fillColor) css.background = style.fillColor
  if (style.fontFamily) css.fontFamily = style.fontFamily
  if (style.fontSize) css.fontSize = Math.max(8, Math.round(style.fontSize * 96 / 72)) + "px"
  if (style.horizontalAlignment) css.textAlign = style.horizontalAlignment === "centerContinuous" ? "center" : style.horizontalAlignment === "general" ? "left" : style.horizontalAlignment as React.CSSProperties["textAlign"]
  if (style.borderTop) css.borderTop = borderCss(style.borderTop)
  if (style.borderBottom) css.borderBottom = borderCss(style.borderBottom)
  if (style.borderLeft) css.borderLeft = borderCss(style.borderLeft)
  if (style.borderRight) css.borderRight = borderCss(style.borderRight)
  return Object.keys(css).length ? css : undefined
}

function borderCss(border: { style: string; color?: string }): string {
  const width = border.style === "thick" ? 2 : 1
  const kind = border.style === "dashed" || border.style === "mediumDashed" ? "dashed" : border.style === "dotted" ? "dotted" : border.style === "double" ? "double" : "solid"
  return `${width}px ${kind} ${border.color ?? "#000000"}`
}
