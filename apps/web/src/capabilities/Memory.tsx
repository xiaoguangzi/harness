import { lazy, Suspense, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { ChevronRight, FolderOpen, Plus, RefreshCw } from "lucide-react"
import { api, type Memory, type MemoryDraft, type MemoryScope, type MemoryType } from "@harness/sdk"

const Streamdown = lazy(async () => ({ default: (await import("streamdown/core")).Streamdown }))
const disallowed = ["a", "img", "form", "input", "iframe", "video", "audio", "object", "embed"]
function Markdown({ body }: { body: string }) {
  return <div className="memory-summary"><Suspense fallback={<div className="memory-summary-raw">{body}</div>}>
    <Streamdown mode="static" skipHtml disallowedElements={disallowed} unwrapDisallowed>{body}</Streamdown>
  </Suspense></div>
}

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
      <div><h2 id="settings-title">记忆</h2><p>说「记住……」或点击「新建」保存记忆。新对话会读取这些 Markdown 笔记。</p></div>
      <button className="primary" disabled={pending || !state.data} onClick={() => start({ draft: { scope: "project", type: "project", name: "", description: "", body: "" } })}><Plus size={14}/>新建</button>
    </div>
    <section className="settings-group memory-tools">
      <label className="switch-row"><input type="checkbox" disabled={pending || !state.data} checked={state.data?.enabled ?? true} onChange={event => { const enabled = event.target.checked; void act(() => api.enableMemory(enabled)) }}/>
        <span><strong>在对话中使用记忆</strong><small>关闭后，新对话不再读取和保存记忆，也不能搜索历史对话。已有文件会保留。</small></span></label>
      <div className="memory-bar">
        <input type="search" aria-label="搜索记忆" placeholder="搜索记忆名称和内容" value={query} onChange={event => search(event.target.value)}/>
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
            <Markdown body={m.body}/>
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
