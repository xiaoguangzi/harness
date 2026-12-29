import { useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { ChevronRight, FolderOpen, Plus, RefreshCw } from "lucide-react"
import { api, type Memory, type MemoryDraft, type MemoryScope, type MemoryType } from "@harness/sdk"

const types: Record<MemoryType, string> = { user: "关于你", feedback: "工作方式", project: "项目背景", reference: "参考位置" }
const scopes: Record<MemoryScope, { title: string; about: string }> = {
  user: { title: "所有项目", about: "关于你和你的工作习惯，在每个项目中都会用到。" },
  project: { title: "此项目", about: "只用于当前仓库，它的所有工作树共用。" },
}
type Editing = { draft: MemoryDraft; original?: Memory }

export default function MemorySection({ invoke }: { invoke: (command: string) => void }) {
  const client = useQueryClient()
  const state = useQuery({ queryKey: ["memory"], queryFn: api.memory, staleTime: 0 })
  const [query, search] = useState("")
  const [open, setOpen] = useState("")
  const [editing, edit] = useState<Editing>()
  const [pending, setPending] = useState(false)
  const [error, fail] = useState("")
  const learning = state.data?.learning
  const memories = state.data?.memories ?? []
  const words = query.trim().toLowerCase()
  const shown = memories.filter(m => [m.name, m.description, m.body].some(text => text.toLowerCase().includes(words)))
  const refresh = () => client.invalidateQueries({ queryKey: ["memory"] })

  async function act(action: () => Promise<unknown>) {
    setPending(true); fail("")
    try { await action() }
    catch (reason) { fail(reason instanceof Error ? reason.message : String(reason)) }
    // A refused change means the list is out of date too.
    finally { await refresh(); setPending(false) }
  }
  function start(next?: Editing) {
    if (editing && !window.confirm("放弃未保存的修改？")) return
    fail(""); edit(next)
  }
  const change = (part: Partial<MemoryDraft>) => edit(now => now && { ...now, draft: { ...now.draft, ...part } })
  const form = editing && <form className="settings-form memory-form" aria-label={editing.original ? "编辑记忆" : "新建记忆"} onSubmit={event => {
    event.preventDefault()
    const { draft, original } = editing
    void act(async () => {
      const saved = await api.saveMemory(draft, original)
      setOpen(saved.path); edit(undefined)
    })
  }}>
    <label>名称<input required autoFocus maxLength={80} value={editing.draft.name} placeholder="简短、具体" onChange={event => change({ name: event.target.value })}/></label>
    <label>说明<input required maxLength={200} value={editing.draft.description} placeholder="一句话说明什么时候用得上，新对话会看到说明和正文摘要" onChange={event => change({ description: event.target.value })}/></label>
    <div className="settings-fields">
      <label>适用范围<select value={editing.draft.scope} onChange={event => change({ scope: event.target.value as MemoryScope })}>
        {Object.entries(scopes).map(([key, { title }]) => <option key={key} value={key}>{title}</option>)}
      </select></label>
      <label>类型<select value={editing.draft.type} onChange={event => change({ type: event.target.value as MemoryType })}>
        {Object.entries(types).map(([key, title]) => <option key={key} value={key}>{title}</option>)}
      </select></label>
    </div>
    <label>正文<textarea required rows={8} value={editing.draft.body} placeholder="内容、原因和适用情况，支持 Markdown。请勿保存密码和密钥。" onChange={event => change({ body: event.target.value })}/></label>
    <div className="settings-actions">
      <button type="button" disabled={pending} onClick={() => { fail(""); edit(undefined) }}>取消</button>
      <button className="primary" disabled={pending}>保存</button>
    </div>
  </form>

  return <div className="settings-content memory-settings">
    <div className="settings-intro schedule-intro">
      <div><h2 id="settings-title">记忆</h2><p>手动记忆保存在 Markdown 文件中，优先于自动生成的任务摘要。新对话会带上相关记忆。</p></div>
      <button className="primary" disabled={pending || !state.data} onClick={() => start({ draft: { scope: "project", type: "project", name: "", description: "", body: "" } })}><Plus size={14}/>新建</button>
    </div>
    <section className="settings-group memory-tools">
      <label className="switch-row"><input type="checkbox" disabled={pending || !state.data} checked={state.data?.enabled ?? true} onChange={event => { const enabled = event.target.checked; void act(() => api.enableMemory(enabled)) }}/>
        <span><strong>在对话中使用记忆</strong><small>关闭后，新对话不再读取和保存记忆，也不能搜索历史对话。已有文件会保留。</small></span></label>
      {learning && <>
        <label className="switch-row"><input type="checkbox" disabled={pending || !state.data?.enabled} checked={learning.enabled} onChange={event => {
          const enabled = event.target.checked
          void act(() => api.configureLearning({ enabled, model: learning.model, limit: learning.limit }))
        }}/>
          <span><strong>自动学习会话</strong><small>会话空闲两分钟后，将对话文本发送给整理模型，消耗模型额度。关闭会暂停学习，保留已有摘要。</small></span></label>
        <details className="memory-learning">
          <summary><ChevronRight size={14}/><span><strong>学习设置与任务摘要</strong><small>今日已请求 {learning.calls} / {learning.limit} 次 · 本工作区 {learning.items.length} 条</small></span></summary>
          <form className="settings-form memory-form" key={JSON.stringify([learning.model, learning.limit])} onSubmit={event => {
            event.preventDefault()
            const fields = new FormData(event.currentTarget)
            void act(() => api.configureLearning({ enabled: learning.enabled, model: String(fields.get("model")).trim() || null, limit: Number(fields.get("limit")) }))
          }}>
            <label>整理模型<input name="model" defaultValue={learning.model ?? ""} placeholder="提供商/模型，留空使用默认模型"/></label>
            <label>每日请求上限（所有工作区共用，UTC）<input required type="number" min={0} max={10000} name="limit" defaultValue={learning.limit}/></label>
            <div className="settings-actions">
              <button type="button" disabled={pending || !state.data?.enabled || !learning.enabled || learning.calls >= learning.limit} onClick={() => void act(() => api.learnMemory())}>立即学习</button>
              <button disabled={pending}>保存设置</button>
            </div>
            <small>立即学习最多处理 3 条近期非运行会话，包含升级前已开启记忆的会话。重复执行可继续补充。</small>
          </form>
          {learning.digests.filter(d => d.body.toLowerCase().includes(words)).map(d => <details key={d.project}>
            <summary><ChevronRight size={14}/><strong>新对话摘要 · {d.project || "工作区"}</strong></summary>
            <pre>{d.body}</pre>
          </details>)}
          {learning.items.filter(item => item.body.toLowerCase().includes(words)).map(item => <details key={item.id}>
            <summary><ChevronRight size={14}/><span><strong>{item.body.slice(0, 60)}</strong><small>{new Date(item.updated * 1000).toLocaleString()} · {item.project || "工作区"} · {item.session}</small></span></summary>
            <pre>{item.body}</pre>
            <button className="danger" disabled={pending} onClick={() => { if (window.confirm("删除这条摘要并停止学习此会话？原对话会保留。")) void act(() => api.forgetTask(item.id)) }}>忘记此会话</button>
          </details>)}
        </details>
      </>}
      <div className="memory-bar">
        <input type="search" aria-label="搜索记忆" placeholder="搜索名称和内容" value={query} onChange={event => search(event.target.value)}/>
        <button className="settings-secondary" disabled={!memories.length} title="在对话中检查过时、重复和多余的记忆，修改前会先列出方案" onClick={() => invoke("memory tidy")}>让 Harness 整理</button>
        <button className="settings-icon-button" aria-label="刷新记忆" title="刷新" disabled={state.isFetching} onClick={() => void refresh()}><RefreshCw size={14}/></button>
      </div>
    </section>
    {(error || state.error) && <p role="alert" className="settings-error">{error || String(state.error)}</p>}
    {/* A draft stays when its memory is gone or no longer matches the search. */}
    {!shown.some(m => m.path === editing?.original?.path) && form}
    {state.data && (["user", "project"] as const).map(scope => {
      const items = shown.filter(m => m.scope === scope)
      const { title, about } = scopes[scope]
      return <section className="settings-group" key={scope} aria-label={title}>
        <div className="settings-section-heading">
          <div><h3>{title}<span className="settings-count">{items.length}</span></h3><p title={scope === "project" ? state.data.project : undefined}>{about}</p></div>
          <button className="settings-secondary" title={state.data.folders[scope]} onClick={() => void act(() => api.openMemoryFolder(scope))}><FolderOpen size={14}/>打开文件夹</button>
        </div>
        {!items.length && <p className="note">{words ? "没有匹配的记忆。" : "还没有记忆。在对话中说「记住……」，或点「新建」。"}</p>}
        {items.map(m => editing?.original?.path === m.path ? <div className="memory-entry" key={m.path}>{form}</div> :
          <details className="memory-entry" key={m.path} open={open === m.path} onToggle={event => {
            const now = event.currentTarget.open
            setOpen(path => now ? m.path : path === m.path ? "" : path)
          }}>
            <summary><ChevronRight size={14}/><span><strong>{m.name}</strong><small>{m.description}</small></span><small className="memory-type">{types[m.type]}</small></summary>
            <pre>{m.body}</pre>
            <div className="settings-actions">
              <span className="note" title={m.path}>{new Date(m.updated * 1000).toLocaleString()}</span>
              <button disabled={pending} onClick={() => start({ original: m, draft: { scope: m.scope, type: m.type, name: m.name, description: m.description, body: m.body } })}>编辑</button>
              <button className="danger" disabled={pending} onClick={() => { if (window.confirm(`删除记忆「${m.name}」？\n文件会被永久删除，无法恢复。`)) void act(() => api.deleteMemory(m)) }}>删除</button>
            </div>
          </details>)}
      </section>
    })}
  </div>
}
