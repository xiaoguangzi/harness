import { useEffect, useMemo, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { api } from "@harness/sdk"
import { deletionWarning } from "./workspace/location"
import type { Session } from "@harness/sdk"
import { fetchTasks } from "./taskRuntime"

const titleOf = (session: Session) => session.title || "未命名会话"

function failure(reason: unknown) {
  const text = String(reason).replace(/^Error: /, "")
  if (text.includes("in use by a running task")) return "会话正在被运行中的任务使用，请先停止任务。"
  if (text.includes("no saved session")) return "会话已不存在或已被删除。"
  return text
}

export default function ArchivedSessions({ onDeleted }: { onDeleted?: (ids: string[]) => void }) {
  const client = useQueryClient()
  const sessions = useQuery({ queryKey: ["sessions"], queryFn: api.sessions, refetchInterval: 3000, refetchIntervalInBackground: false })
  // The window shell already polls the shared task list; read the same
  // normalized data instead of adding a second timer or a raw observer.
  const tasks = useQuery({ queryKey: ["tasks"], queryFn: fetchTasks })
  const archived = useMemo(() => (sessions.data || []).filter(session => session.archived), [sessions.data])
  const [selected, setSelected] = useState<Set<string>>(() => new Set())
  const [pending, setPending] = useState(false)
  const [error, setError] = useState("")
  const [notice, setNotice] = useState("")
  const running = (session: Session) => tasks.data?.some(task => task.session_id === session.id && (task.status === "running" || task.status === "waiting"))
  const selectable = archived.filter(session => !running(session))
  const selectedItems = selectable.filter(session => selected.has(session.id))
  const allSelected = selectable.length > 0 && selectedItems.length === selectable.length

  useEffect(() => {
    setSelected(previous => {
      if (!previous.size) return previous
      const next = new Set([...previous].filter(id => archived.some(session => session.id === id)))
      return next.size === previous.size ? previous : next
    })
  }, [archived])

  function toggle(id: string) {
    setSelected(previous => {
      const next = new Set(previous)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  function toggleAll() {
    if (allSelected) setSelected(new Set())
    else setSelected(new Set(selectable.map(session => session.id)))
  }

  function forget(ids: string[]) {
    setSelected(previous => {
      const next = new Set(previous)
      for (const id of ids) next.delete(id)
      return next
    })
  }

  async function restore(session: Session) {
    if (pending) return
    setPending(true); setError(""); setNotice("")
    try {
      await api.archiveSession(session.id, false)
      forget([session.id])
      setNotice(`已取消归档「${titleOf(session)}」`)
      await client.invalidateQueries({ queryKey: ["sessions"] })
    } catch (reason) { setError(failure(reason)) }
    finally { setPending(false) }
  }

  async function remove(items: Session[]) {
    if (pending || !items.length) return
    if (items.length === 1) {
      if (!window.confirm(`删除会话「${titleOf(items[0])}」？\n${deletionWarning}`)) return
    } else {
      const names = items.slice(0, 5).map(session => `「${titleOf(session)}」`).join("、")
      if (!window.confirm(`删除选中的 ${items.length} 个已归档会话？\n将删除：${names}${items.length > 5 ? " 等" : ""}。\n${deletionWarning}`)) return
    }
    setPending(true); setError(""); setNotice("")
    const deleted: string[] = []
    const failures: string[] = []
    for (const session of items) {
      try {
        await api.deleteSession(session.id)
        deleted.push(session.id)
      } catch (reason) {
        failures.push(failure(reason))
      }
    }
    if (deleted.length) {
      forget(deleted)
      onDeleted?.(deleted)
      setNotice(deleted.length === 1 ? `已删除会话「${titleOf(items.find(session => session.id === deleted[0])!)}」` : `已删除 ${deleted.length} 个会话`)
      await Promise.all([client.invalidateQueries({ queryKey: ["sessions"] }), client.invalidateQueries({ queryKey: ["tasks"] })])
    }
    if (failures.length) setError(`${failures.length} 个会话删除失败：${failures[0]}`)
    setPending(false)
  }

  return <div className="settings-content archived-page">
    <div className="settings-intro"><h2 id="settings-title">已归档会话</h2><p>当前项目中已归档的会话不再显示在侧栏列表里。可以在这里取消归档，或永久删除不再需要的会话。</p></div>
    <section className="settings-group">
      <div className="settings-section-heading">
        <div><h3>已归档会话 <span className="settings-count">{archived.length}</span></h3><p>{deletionWarning}</p></div>
        {archived.length > 0 && <div className="settings-actions">
          {selectedItems.length > 0 && <span className="note">已选择 {selectedItems.length} 个</span>}
          <button type="button" disabled={pending || !selectable.length} onClick={toggleAll}>{allSelected ? "取消全选" : "全选"}</button>
          <button type="button" className="danger" disabled={pending || !selectedItems.length} onClick={() => void remove(selectedItems)}>删除所选</button>
        </div>}
      </div>
      {sessions.isPending ? <p className="note">正在读取…</p> : sessions.isError ? null : !archived.length ? <p className="note">暂无已归档会话。</p> : <div className="archived-session-list">
        {archived.map(session => {
          const active = running(session)
          const reason = active ? "请先停止任务" : pending ? "正在处理会话" : ""
          return <div className="archived-session-row" key={session.id}>
            <input type="checkbox" aria-label={`选择 ${titleOf(session)}`} checked={selected.has(session.id)} disabled={pending || active} title={reason || undefined} onChange={() => toggle(session.id)}/>
            <div className="archived-session-copy">
              <strong title={titleOf(session)}>{titleOf(session)}</strong>
              <span className="note">{new Date(session.updated * 1000).toLocaleString()} · {session.model || "未知模型"}{active ? " · 运行中" : ""}</span>
            </div>
            <div className="settings-actions">
              <button type="button" disabled={pending || active} title={reason || undefined} onClick={() => void restore(session)}>取消归档</button>
              <button type="button" className="archived-session-delete" disabled={pending || active} title={reason || "删除会话"} onClick={() => void remove([session])}>删除</button>
            </div>
          </div>
        })}
      </div>}
    </section>
    {sessions.error && <p role="alert" className="settings-error">读取已归档会话失败：{String(sessions.error)}</p>}
    {error && <p role="alert" className="settings-error">{error}</p>}
    {notice && <p role="status" className="settings-feedback">{notice}</p>}
  </div>
}
