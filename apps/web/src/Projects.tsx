import { ProjectHistory } from "./ProjectHistory"
import { useState } from "react"
import { ArrowLeft, ChevronRight, CircleAlert, CircleCheck, CircleDashed, CircleHelp, Clock3, ShieldQuestion } from "lucide-react"
import type { Entry } from "./Navigation"
import { api, type LiveThread } from "./sessions"
import type { Row } from "./transcript"
import { AgentSummary, useSubagents } from "./SubagentTree"
import { usePanel } from "./workspace/state"

export type Project = { id: string; name: string; entries: Entry[]; main?: Entry }
export type ProjectView = Project & {
  selected: string
  threads: Entry[]
  live: Map<string, LiveThread>
  open: (entry: Entry) => void
  error?: string
}

// Session ids and project ids are stable. Titles may be edited or generated
// asynchronously. Older groups can exist without any coordinator.
export function groupProjects(entries: Entry[]): Project[] {
  const groups = new Map<string, Entry[]>()
  for (const entry of entries) {
    if (!entry.project_id || entry.archived) continue
    const group = groups.get(entry.project_id) ?? []
    group.push(entry)
    groups.set(entry.project_id, group)
  }
  return Array.from(groups, ([id, items]) => {
    const main = items.findLast(item => item.orchestrator)
    const name = main?.title || (/^project-\d{8}-/.test(id) ? items.at(-1)?.title : id) || "未命名项目"
    return { id, entries: items, main, name }
  })
}

const states = {
  attention: { label: "等你确认", icon: CircleHelp },
  interrupted: { label: "上次中断", icon: CircleAlert },
  error: { label: "执行失败", icon: CircleAlert },
  running: { label: "进行中", icon: CircleDashed },
  done: { label: "已完成", icon: CircleCheck },
  saved: { label: "历史会话", icon: Clock3 },
}
function threadState(entry: Entry, live?: LiveThread): keyof typeof states {
  const task = entry.task
  if (live?.waiting_on_user || task?.pending_questions || task?.pending_permissions) return "attention"
  if (task?.interrupted ?? entry.interrupted) return "interrupted"
  const status = live?.status ?? task?.status
  if (status === "error") return "error"
  if (status === "running" || status === "waiting") return "running"
  if (status === "idle" && task?.turns) return "done"
  return "saved"
}

export function ProjectTasks({ project }: { project: ProjectView }) {
  const { threads, main, selected, open, live } = project
  const agents = useSubagents(project.entries.find(item => item.key === selected)?.task?.id)
  return <div className="project-tasks" aria-label="项目任务">
    <ProjectHistory key={project.id} project={project}/>
    {main && main.key !== selected && <button className="return-project" onClick={() => open(main)}>
      <ArrowLeft/><span className="truncate">{project.name}</span><small>主对话</small>
    </button>}
    {!!agents.data?.length && <div className="summary-body">
      <h3>当前会话的子智能体</h3>
      <AgentSummary agents={agents.data} onOpen={() => usePanel.setState({ tab: "agents" })}/>
    </div>}
    {project.error && <p className="error" role="alert">{project.error}</p>}
    {!threads.length && <p className="hint">拆分出的任务会显示在这里。</p>}
    {(Object.keys(states) as (keyof typeof states)[]).map(state => {
      const items = threads.filter(item => threadState(item, live.get(item.key)) === state)
      if (!items.length) return null
      const { label, icon: Icon } = states[state]
      return <section key={state} className={"thread-group " + state}>
        <h3>{label}<span>{items.length}</span></h3>
        {items.map(item => {
          const info = live.get(item.key)
          const description = state === "interrupted" ? "打开会话后可继续" : info?.questions?.[0]?.request.question || (item.task?.pending_permissions ? "需要操作权限" :
            item.task?.status === "cancelled" ? "已停止" : info?.last_text?.trim())
          return <button key={item.key} className="thread-item" aria-current={item.key === selected ? "page" : undefined}
            onClick={() => open(item)} title={item.title}>
            <Icon/><span><strong className="truncate">{item.title}</strong>{description && <small>{description}</small>}</span>
          </button>
        })}
      </section>
    })}
  </div>
}

// Match the server-issued session id from each tool result. Never guess
// based on a title or reuse a numeric task id from a previous process.
export function ThreadLinks({ rows, project }: { rows: Row[]; project: ProjectView }) {
  const links = new Set<Entry>()
  for (const row of rows) {
    if (row.type !== "tools") continue
    for (const step of row.steps) {
      if (!["session_create", "history_read", "session_search"].includes(step.name) || !step.output || step.failed) continue
      try {
        const value = JSON.parse(step.output)
        for (const hit of Array.isArray(value) ? value : [value]) {
          const entry = project.entries.find(item => item.key === hit?.session_id)
          if (entry && entry.key !== project.selected && links.size < 5) links.add(entry)
        }
      } catch { /* Truncated or legacy tool result. */ }
    }
  }
  if (!links.size) return null
  return <div className="thread-links">{Array.from(links, item =>
    <button key={item.key} onClick={() => project.open(item)}><span className="truncate">{item.title}</span><ChevronRight size={13}/></button>
  )}</div>
}

type Act = (action: () => Promise<unknown>) => Promise<void>
function ThreadQuestion({ thread, question, act }: { thread: LiveThread; question: LiveThread["questions"][number]; act: Act }) {
  const [pending, setPending] = useState(false)
  const [custom, showCustom] = useState(!question.request.options.length)
  function answer(value: string | number) {
    if (pending) return
    setPending(true)
    void act(() => api.answer(thread.task, question.id, value)).finally(() => setPending(false))
  }
  return <form className="thread-question" onSubmit={e => {
    e.preventDefault()
    const reply = String(new FormData(e.currentTarget).get("reply") || "").trim()
    if (reply) answer(reply)
  }}>
    <p>{question.request.question}</p>
    <div>{question.request.options.map((opt, i) =>
      <button type="button" disabled={pending} key={i} title={opt.description} onClick={() => answer(i)}>{opt.label}</button>
    )}
      {!custom && <button className="custom-answer" type="button" onClick={() => showCustom(true)}>其他…</button>}
    </div>
    {custom && <div><input name="reply" autoFocus={!!question.request.options.length} placeholder="输入回答" aria-label="其他回答" required/>
      <button disabled={pending}>提交</button><button type="button" disabled={pending} onClick={() => answer("")}>跳过</button></div>}
  </form>
}

export function ProjectDecisions({ project, act }: { project: ProjectView; act: Act }) {
  return project.threads.map(item => {
    const info = project.live.get(item.key)
    if (threadState(item, info) !== "attention") return null
    return <section key={item.key} className="project-decision">
      <button onClick={() => project.open(item)}><CircleHelp size={15}/>等你确认 · <span className="truncate">{item.title}</span><ChevronRight size={13}/></button>
      {info?.questions?.map(q => <ThreadQuestion key={info.task + "-" + q.id} thread={info} question={q} act={act}/>)}
      {!!item.task?.pending_permissions && <button onClick={() => project.open(item)}><ShieldQuestion size={15}/>查看权限请求</button>}
    </section>
  })
}
