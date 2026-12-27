import { useEffect, useRef, useState } from "react"
import { Search, X } from "lucide-react"
import { request } from "./sessions"
import type { ProjectView } from "./Projects"

type Hit = { session_id: string; title: string; position: number; text: string; role: string }

export function ProjectHistory({ project }: { project: ProjectView }) {
  const [show, setShow] = useState(false)
  return <>
    <button className="history-open" onClick={() => setShow(true)}><Search size={16}/>搜索历史对话</button>
    {show && <HistoryDialog project={project} close={() => setShow(false)}/>}
  </>
}

function HistoryDialog({ project, close }: { project: ProjectView; close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null)
  const [query, search] = useState("")
  const [hits, results] = useState<Hit[]>()
  const [near, context] = useState<Hit[]>()
  const [error, fail] = useState("")
  const [busy, wait] = useState(false)
  useEffect(() => dialog.current?.showModal(), [])
  async function find(args: object, show: (hits: Hit[]) => void) {
    wait(true); fail("")
    try { show(await request<Hit[]>("history", { ...args, project_id: project.id })) }
    catch (e) { fail(String(e)) }
    finally { wait(false) }
  }
  function open(id: string) {
    const entry = project.entries.find(e => e.key === id)
    if (entry) { close(); project.open(entry) }
    else fail("会话已移动或不在当前列表中")
  }
  const shown = near ?? hits
  return <dialog className="project-history" ref={dialog} aria-label="搜索历史对话" onCancel={close}>
    <header><strong className="truncate">{project.name}</strong><button aria-label="关闭历史搜索" onClick={close}><X size={18}/></button></header>
    {error && <p role="alert" className="error">{error}</p>}
    <fieldset disabled={busy}>
      <form onSubmit={e => { e.preventDefault(); context(undefined); void find({ query }, results) }}>
        <footer><input aria-label="搜索项目会话" autoFocus required placeholder="搜索本项目的对话原文" value={query} onChange={e => search(e.target.value)}/><button>搜索</button></footer>
      </form>
      {near && <button onClick={() => context(undefined)}>返回搜索</button>}
      {shown?.length === 0 && <p>没有匹配的消息。</p>}
      {shown?.map(h => <article key={h.session_id + ":" + h.position}>
        <small>{h.title} · 第 {h.position + 1} 条 · {h.role === "user" ? "用户" : "助手"}</small>
        <pre>{h.text}</pre>
        <footer>{!near && <button onClick={() => void find({ session_id: h.session_id, position: h.position }, context)}>查看上下文</button>}
          <button onClick={() => open(h.session_id)}>打开会话</button></footer>
      </article>)}
      {busy && <p>正在加载…</p>}
    </fieldset>
  </dialog>
}
