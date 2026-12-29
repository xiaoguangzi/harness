import { useState, type FormEvent } from "react"
import type { DraftSummary, Workspace } from "@harness/sdk"
import {
  discardRecoverableDraft,
  EXTERNAL_CHANGE_TEXT,
  resolveConflict,
  restoreDraft,
  useDocuments,
  type DocEntry,
} from "./documents"
import { usePanel } from "./state"

export function AutoSaveToggle() {
  const autoSave = useDocuments(state => state.autoSave)
  const setAutoSave = useDocuments(state => state.setAutoSave)
  return <label className="autosave-toggle" title="编辑停顿后自动保存（文本 600ms，Office 1200ms）">
    <input type="checkbox" checked={autoSave} onChange={event => setAutoSave(event.target.checked)}/> 自动保存
  </label>
}

export function StatusLabel({ entry }: { entry: DocEntry | undefined }) {
  if (!entry) return <span>正在读取原件…</span>
  if (entry.saving) return <span>保存中…</span>
  if (entry.conflict) return <span className="error">冲突：磁盘文件已更新</span>
  if (entry.error) return <span className="error">保存失败</span>
  if (entry.dirty) return <span>未保存</span>
  if (entry.lastSavedAt) return <span>已保存</span>
  return <span>已同步</span>
}

export function DraftPrompt({ ws, draft }: { ws: Workspace; draft: DraftSummary }) {
  const [error, setError] = useState("")
  const when = new Date(draft.updated_at).toLocaleString()
  return <div className="bar draft-prompt">
    <span>发现未保存的草稿（{when}）{draft.disk_changed ? " · 磁盘文件已变化" : ""}</span>
    <button onClick={async () => {
      setError("")
      const result = await restoreDraft(ws, draft.doc_id)
      if (!result.ok) setError(result.error || "恢复草稿失败")
      else if (result.snapshot && result.snapshot.format !== "text") usePanel.getState().preview({ path: result.snapshot.path }, true)
    }}>恢复草稿</button>
    <button onClick={() => void discardRecoverableDraft(ws, draft.doc_id)}>丢弃草稿</button>
    {error && <span className="error">{error}</span>}
  </div>
}

export function ConflictBar({ path }: { path: string }) {
  const entry = useDocuments(state => state.docs[path])
  const [saveAsOpen, setSaveAsOpen] = useState(false)
  const [target, setTarget] = useState("")
  const [error, setError] = useState("")
  if (!entry?.conflict) return null
  async function reload() {
    if (!window.confirm("放弃当前草稿并重新加载磁盘上的版本？")) return
    setError("")
    const result = await resolveConflict(path, "reload")
    if (!result.ok) setError(result.error || "重新加载失败")
  }
  async function overwrite() {
    if (!window.confirm("将把磁盘上的外部版本备份为同目录的冲突副本（name.conflict-YYYYMMDD-HHMMSS.ext），然后用当前草稿覆盖原文件。继续？")) return
    setError("")
    const result = await resolveConflict(path, "overwrite")
    if (!result.ok) setError(result.error || "覆盖失败")
  }
  async function submitSaveAs(event: FormEvent) {
    event.preventDefault()
    const trimmed = target.trim()
    if (!trimmed) return
    setError("")
    const result = await resolveConflict(path, "save_as", trimmed)
    if (!result.ok) {
      setError(result.error || "另存为失败")
      return
    }
    if (result.snapshot) {
      setSaveAsOpen(false)
      setTarget("")
      usePanel.getState().preview({ path: result.snapshot.path }, true)
    }
  }
  return <>
    <div className="bar conflict-bar">
      <span className="error">{EXTERNAL_CHANGE_TEXT}</span>
      <button onClick={() => void reload()}>重新加载</button>
      <button onClick={() => void overwrite()}>覆盖磁盘</button>
      {saveAsOpen
        ? <form onSubmit={submitSaveAs}>
            <input aria-label="另存为路径" placeholder="工作区内相对路径" value={target} onChange={event => setTarget(event.target.value)}/>
            <button type="submit">确认另存为</button>
            <button type="button" onClick={() => setSaveAsOpen(false)}>取消另存</button>
          </form>
        : <button onClick={() => setSaveAsOpen(true)}>另存为…</button>}
      {entry.notice && <span className="hint">{entry.notice}</span>}
    </div>
    {error && <p className="error">{error}</p>}
  </>
}

export function DraftBanner({ ws }: { ws: Workspace }) {
  const drafts = useDocuments(state => state.drafts)
  const [error, setError] = useState("")
  if (!drafts.length) return null
  return <div className="draft-banner">
    <strong>发现 {drafts.length} 份未保存的草稿</strong>
    {drafts.map(draft => <div className="bar draft-prompt" key={draft.doc_id}>
      <span title={draft.path}>{draft.path} · {new Date(draft.updated_at).toLocaleString()}{draft.disk_changed ? " · 磁盘已变化" : ""}</span>
      <button onClick={async () => {
        setError("")
        const result = await restoreDraft(ws, draft.doc_id)
        if (!result.ok) {
          setError(result.error || "恢复草稿失败")
          return
        }
        if (result.snapshot) {
          usePanel.getState().preview({ path: result.snapshot.path }, result.snapshot.format !== "text")
        }
      }}>恢复草稿</button>
      <button onClick={() => void discardRecoverableDraft(ws, draft.doc_id)}>丢弃草稿</button>
    </div>)}
    {error && <p className="error">{error}</p>}
  </div>
}
