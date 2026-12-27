import { useEffect, useState } from "react"
import { useQueryClient } from "@tanstack/react-query"
import type { FileRef, Workspace } from "@harness/sdk"
import { key, usePanel } from "./state"

type Document = Awaited<ReturnType<Workspace["officeDocument"]>>
const pageSize = 100

export default function OfficeEditor({ ws, file, close }: { ws: Workspace; file: FileRef; close: () => void }) {
  const client = useQueryClient()
  const [doc, setDoc] = useState<Document>()
  const [changes, setChanges] = useState(new Map<number, string>())
  const [error, report] = useState("")
  const [saving, setSaving] = useState(false)
  const [search, setSearch] = useState("")
  const [page, setPage] = useState(0)
  const dirty = changes.size > 0

  // Pin the revision for this editing session, including across file watcher events.
  useEffect(() => {
    let active = true
    ws.officeDocument(file.path).then(result => { if (active) setDoc(result) })
      .catch(e => { if (active) report(e.message) })
    return () => { active = false }
  }, [ws, file.path])
  useEffect(() => {
    usePanel.setState({ dirty })
    const protect = (event: BeforeUnloadEvent) => event.preventDefault()
    if (dirty) window.addEventListener("beforeunload", protect)
    return () => {
      window.removeEventListener("beforeunload", protect)
      usePanel.setState({ dirty: false })
    }
  }, [dirty])

  async function save() {
    if (!doc || !dirty || saving) return
    setSaving(true)
    try {
      await ws.saveOffice(file.path, doc.revision, Array.from(changes, ([id, text]) => ({ id, text })))
      void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
      void client.invalidateQueries({ queryKey: ["changes"] })
      close()
    } catch (e) {
      report(e instanceof Error ? e.message : String(e))
      setSaving(false)
    }
  }
  const term = search.trim().toLowerCase()
  const rows = doc?.blocks.filter(b => !term || (b.label + " " + b.text).toLowerCase().includes(term)) ?? []
  return <>
    <div className="bar">
      <span>{dirty ? `已修改 ${changes.size} 项` : "编辑 Office 文件"}</span>
      <button disabled={saving} onClick={() => { if (!dirty || window.confirm("放弃当前未保存的修改？")) close() }}>取消</button>
      <button className="primary" disabled={!dirty || saving} onClick={save}>{saving ? "保存中…" : "保存"}</button>
    </div>
    {error && <p className="error">{error}</p>}
    {!doc && !error && <p className="hint">正在读取原件…</p>}
    {doc && <>
      <div className="bar">
        <input aria-label="查找原文或位置" placeholder="查找原文或位置" value={search} onChange={e => { setSearch(e.target.value); setPage(0) }}/>
        {rows.length > pageSize && <>
          <button disabled={!page} onClick={() => setPage(page - 1)}>上一页</button>
          {page + 1}/{Math.ceil(rows.length / pageSize)}
          <button disabled={(page + 1) * pageSize >= rows.length} onClick={() => setPage(page + 1)}>下一页</button>
        </>}
      </div>
      <div className={"pane-scroll office-fields" + (/\.docx$/i.test(file.path) ? " word-fields" : "")} key={page} onKeyDown={e => {
        if ((e.metaKey || e.ctrlKey) && e.key === "s") { e.preventDefault(); void save() }
      }}>
        {!rows.length && <p className="hint">{term ? "没有找到匹配内容" : "没有可编辑的内容"}</p>}
        {rows.slice(page * pageSize, (page + 1) * pageSize).map(b =>
          <label key={b.id}>
            <span>{b.label}{!b.editable ? " · 只读" : changes.has(b.id) ? " · 已修改" : ""}</span>
            <textarea rows={1} readOnly={!b.editable || saving} value={changes.get(b.id) ?? b.text}
              onChange={e => {
                const value = e.target.value.replace(/[\r\n\t]+/g, " ")
                const next = new Map(changes)
                if (value === b.text) next.delete(b.id)
                else next.set(b.id, value)
                setChanges(next)
              }}/>
          </label>)}
      </div>
    </>}
  </>
}
