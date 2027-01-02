import { useMemo, useState } from "react"
import { ArrowLeft, ArrowRight } from "lucide-react"
import Papa from "papaparse"

function Grid({ rows }: { rows: string[][] }) {
  const [page, set] = useState(0)
  const max = Math.max(1, Math.ceil((Math.min(rows.length, 10001) - 1) / 100))
  return <>
    <div className="bar">
      <span>{rows.length > 10001 ? "仅显示前 10,000 行" : Math.max(0, rows.length - 1) + " 行"}
        {rows.some(r => r.length > 150) && " · 仅前 150 列"} · 第 {page + 1} / {max} 页</span>
      <button title="上一页" disabled={!page} onClick={() => set(page - 1)}><ArrowLeft/></button>
      <button title="下一页" disabled={page + 1 >= max} onClick={() => set(page + 1)}><ArrowRight/></button>
    </div>
    <div className="grid-scroll"><table>
      <thead><tr>{rows[0]?.slice(0, 150).map((v, i) => <th key={i}>{v}</th>)}</tr></thead>
      <tbody>{rows.slice(page * 100 + 1, page * 100 + 101).map((row, i) =>
        <tr key={i}>{row.slice(0, 150).map((v, j) => <td key={j}>{v}</td>)}</tr>)}</tbody>
    </table></div>
  </>
}

export function Table({ text, separator }: { text: string; separator: string }) {
  const rows = useMemo(() => Papa.parse<string[]>(text, {
    delimiter: separator, skipEmptyLines: true, preview: 10002,
  }).data, [text, separator])
  return <Grid rows={rows}/>
}

function Node({ value, label, root = false }: { value: unknown; label: string; root?: boolean }) {
  const [open, show] = useState(root)
  const [limit, more] = useState(100)
  const names = useMemo(() => value && typeof value === "object" ? Object.keys(value) : null, [value])
  if (!names) return <div><b>{label}</b> {JSON.stringify(value)}</div>
  return <details open={open} onToggle={e => show(e.currentTarget.open)}>
    <summary>{label} {Array.isArray(value) ? "[" + names.length + "]" : "{" + names.length + "}"}</summary>
    {open && <div>
      {names.slice(0, limit).map(name => <Node key={name} label={name} value={(value as Record<string, unknown>)[name]}/>)}
      {names.length > limit && <button onClick={() => more(limit + 100)}>再显示 100 项</button>}
    </div>}
  </details>
}

export function JsonTree({ text }: { text: string }) {
  const value = useMemo(() => {
    try { return JSON.parse(text) } catch { return undefined }
  }, [text])
  if (value === undefined) return <pre className="plain">{text}</pre>
  return <div className="json-tree"><Node label="JSON" root value={value}/></div>
}
