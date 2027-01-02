import { useShallow } from "zustand/react/shallow"
import { useEffect, useMemo, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { MessageSquarePlus } from "lucide-react"
import type { DocumentCellStyle, Workspace } from "@harness/sdk"
import { a1Of, cellDisplay, inRange, parseA1, rangeOf, type RangeBox } from "./xlsxModel"
import { useOfficeUi, type OfficeAnnotation } from "./state"

/** Fast, clean spreadsheet preview (Codex-style): renders the real XLSX grid
 *  with formatting, merges, column widths and cached formula results — no
 *  DocumentSession, no write lease, never blocks the Agent. Clicking a cell or
 *  dragging a range can attach a region annotation to the chat. */
export default function SheetPreview({ ws, path, onAnnotate, onEdit }: {
  ws: Workspace
  path: string
  onAnnotate?: (item: OfficeAnnotation) => void
  onEdit?: (sheet?: string, range?: string) => void
}) {
  const client = useQueryClient()
  const [sheetName, setSheetName] = useState("")
  const [box, setBox] = useState<RangeBox | null>(null)
  const [note, setNote] = useState("")
  const [openNote, setOpenNote] = useState(false)
  const annos = useOfficeUi(useShallow(s => s.annotations[path] ?? []))

  const query = useQuery({
    queryKey: ["sheet-preview", ws.id, path],
    queryFn: () => ws.xlsxView({ path }),
    staleTime: 0,
    refetchOnWindowFocus: true,
  })
  // Re-fetch when the underlying file changes on disk (agent edits / saves).
  useEffect(() => {
    const onFocus = () => void query.refetch()
    return () => { void onFocus }
  }, [])

  const view = query.data
  const model = view?.model
  const sheets = model?.sheets.filter(s => s.state !== "hidden") ?? []
  const sheet = sheets.find(s => s.name === sheetName) ?? sheets[0]
  useEffect(() => {
    if (sheet && sheet.name !== sheetName) setSheetName(sheet.name)
  }, [sheet?.name, sheetName])

  // Keep the view fresh when workspace file watch invalidates the shared key.
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState === "visible") void client.invalidateQueries({ queryKey: ["sheet-preview", ws.id, path] })
    }, 15_000)
    return () => window.clearInterval(id)
  }, [client, ws.id, path])

  const bounds = useMemo(() => {
    if (!sheet) return { maxRow: 1, maxCol: 8 }
    let maxRow = 1, maxCol = 8
    const cells = Object.values(sheet.cells ?? {})
    for (const c of cells) {
      if (c.row > maxRow) maxRow = c.row
      if (c.col > maxCol) maxCol = c.col
    }
    const loaded = sheet.loadedRange
    if (loaded) { maxRow = Math.min(Math.max(maxRow, 20), Math.max(loaded.maxRow, 1)); maxCol = Math.max(maxCol, loaded.maxCol) }
    return { maxRow: Math.min(maxRow + 2, 1000), maxCol: Math.min(Math.max(maxCol + 1, 8), 60) }
  }, [sheet])

  if (query.isLoading) return <p className="office-loading">正在读取工作簿…</p>
  if (query.error) return <p className="error">表格读取失败：{query.error.message}</p>
  if (!sheet) return <p className="office-loading">工作簿中没有可见工作表。</p>

  const merges = new Set<string>()
  for (const m of sheet.merges ?? []) {
    // Support A1:B2 merge ranges.
    const [start, end] = m.split(":")
    const a = parseA1(start), b = parseA1(end ?? start)
    if (a && b) {
      for (let r = a.row; r <= b.row; r++) for (let c = a.col; c <= b.col; c++) {
        if (r !== a.row || c !== a.col) merges.add(`${r}:${c}`)
      }
    }
  }

  function colWidth(col: number) {
    const spec = sheet.cols.find(c => col >= c.min && col <= c.max)
    return Math.max(48, Math.round((spec?.width ?? 10) * 7.2 + 10))
  }

  function commitAnnotation() {
    if (!box) return
    const range = rangeOf(box)
    const values: string[] = []
    for (let r = box.r1; r <= Math.min(box.r2, box.r1 + 6); r++) {
      const rowVals: string[] = []
      for (let c = box.c1; c <= Math.min(box.c2, box.c1 + 8); c++) {
        rowVals.push(cellDisplay(view, sheet, a1Of({ row: r, col: c })).text)
      }
      values.push(rowVals.join(" | "))
    }
    onAnnotate?.({
      id: crypto.randomUUID(), path, label: `选区 ${sheet.name}!${range}`, quote: values.join("\n"), detail: note.trim() || undefined,
    })
    setNote("")
    setOpenNote(false)
  }

  return <div className="sheet-preview">
    <div className="sheet-preview-bar">
      <span className="office-hint-text">点击单元格或拖选区域后可批注给 AI</span>
      <span className="grow"/>
      {box && <span className="sheet-range-badge">{sheet.name}!{rangeOf(box)}</span>}
      {box && <button onClick={() => setOpenNote(!openNote)}><MessageSquarePlus size={13}/>批注选区</button>}
      {box && onEdit && <button onClick={() => onEdit(sheet.name, rangeOf(box))}>编辑此表</button>}
    </div>
    {(openNote && box) && <div className="office-annotate-pop" role="dialog" aria-label="批注选区">
      <div className="office-annotate-quote">{sheet.name}!{rangeOf(box)}</div>
      <input autoFocus value={note} onChange={e => setNote(e.target.value)} placeholder="例如：这一列改成环比增长率，保留两位小数"
        onKeyDown={e => { if (e.key === "Enter" && !e.nativeEvent.isComposing) commitAnnotation(); if (e.key === "Escape") setOpenNote(false) }}/>
      <div className="office-annotate-actions">
        <button onClick={() => setOpenNote(false)}>取消</button>
        <button className="primary" onClick={commitAnnotation}>添加批注</button>
      </div>
    </div>}
    {annos.length > 0 && <div className="office-anno-strip">
      {annos.map(a => <span className="office-anno-chip" key={a.id}>{a.label}：{(a.detail || "").slice(0, 20) || "待 AI 处理"}
        <button aria-label="移除批注" onClick={() => useOfficeUi.getState().removeAnnotation(path, a.id)}>×</button></span>)}
    </div>}
    <div className="sheet-grid-wrap">
      <table className="sheet-grid">
        <thead><tr><th className="corner"/>{Array.from({ length: bounds.maxCol }, (_, i) => i + 1).map(c =>
          sheet.cols.find(s => c >= s.min && c <= s.max)?.hidden ? null : <th key={c} style={{ minWidth: colWidth(c) }}>{colLetter(c)}</th>)}</tr></thead>
        <tbody>
          {Array.from({ length: bounds.maxRow }, (_, i) => i + 1).map(r => {
            if (sheet.rows?.[String(r)]?.hidden) return null
            return <tr key={r}>
              <th className="row-head">{r}</th>
              {Array.from({ length: bounds.maxCol }, (_, i) => i + 1).map(c => {
                if (merges.has(`${r}:${c}`)) return null
                if (sheet.cols.find(s => c >= s.min && c <= s.max)?.hidden) return null
                const cell = a1Of({ row: r, col: c })
                const pos = { row: r, col: c }
                const disp = cellDisplay(view, sheet, cell)
                const raw = sheet.cells[cell]
                const selected = box ? inRange(box, pos) : false
                const mergeSpan = mergeSpanOf(sheet.merges ?? [], cell)
                return <td key={cell} colSpan={mergeSpan.colSpan} rowSpan={mergeSpan.rowSpan}
                  data-cell={cell} aria-selected={selected} className={selected ? "selected" : ""}
                  style={cellStyle(raw?.style)} title={disp.formula || disp.text}
                  onMouseDown={e => { setBox({ r1: r, c1: c, r2: r, c2: c }); (e.currentTarget as HTMLElement).dataset.drag = "1" }}
                  onMouseEnter={e => { if (e.buttons === 1 && box) setBox({ ...box, r2: r, c2: c }) }}
                  onDoubleClick={() => setOpenNote(true)}>
                  {disp.text}
                </td>
              })}
            </tr>
          })}
        </tbody>
      </table>
    </div>
    <div className="sheet-tabs-row" role="tablist" aria-label="工作表">
      {sheets.map(s => <button key={s.name} role="tab" aria-selected={s.name === sheet.name}
        className={s.name === sheet.name ? "active" : ""} onClick={() => { setSheetName(s.name); setBox(null) }}>{s.name}</button>)}
      <span className="grow"/>
      {box && <button className="link-btn" onClick={() => { void query.refetch() }}>刷新数据</button>}
    </div>
  </div>
}

function colLetter(col: number): string {
  let out = ""
  while (col > 0) { const m = (col - 1) % 26; out = String.fromCharCode(65 + m) + out; col = Math.floor((col - 1) / 26) }
  return out
}

function mergeSpanOf(merges: string[], cell: string): { rowSpan: number; colSpan: number } {
  for (const m of merges) {
    const [s, e] = m.split(":")
    if (s === cell) {
      const a = parseA1(s), b = parseA1(e ?? s)
      if (a && b) return { rowSpan: b.row - a.row + 1, colSpan: b.col - a.col + 1 }
    }
  }
  return { rowSpan: 1, colSpan: 1 }
}

function cellStyle(style?: DocumentCellStyle): React.CSSProperties {
  if (!style) return {}
  const css: React.CSSProperties = {}
  if (style.bold) css.fontWeight = 700
  if (style.italic) css.fontStyle = "italic"
  if (style.fontColor) css.color = style.fontColor
  if (style.fillColor) css.background = style.fillColor
  if (style.fontFamily) css.fontFamily = style.fontFamily
  if (style.fontSize) css.fontSize = Math.max(10, Math.round(style.fontSize * 96 / 72)) + "px"
  if (style.horizontalAlignment) css.textAlign = style.horizontalAlignment === "centerContinuous" ? "center" : style.horizontalAlignment === "general" ? "left" : style.horizontalAlignment as React.CSSProperties["textAlign"]
  if (style.borderBottom) css.borderBottom = "1px solid #cbd5e1"
  return css
}
