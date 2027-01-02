import { useEffect, useRef, useState } from "react"
import { useQuery } from "@tanstack/react-query"
import { ArrowLeft, ChevronDown } from "lucide-react"
import { api, type Subagent, type SubagentTranscriptEntry, type TurnFile } from "@harness/sdk"
import Answer from "../Answer"
import { clockText, SubagentList, useSubagents } from "../SubagentTree"
import { waitReason } from "../runtime"
import { AgentMark, subagentName, subagentStatusLabel } from "../subagents"
import { ToolActivity } from "../ToolActivity"
import TurnChanges from "../TurnChanges"
import type { Step } from "../transcript"

function Transcript({ entries, cwd, worktree, running, index }: {
  entries: SubagentTranscriptEntry[]; cwd: string; worktree?: string; running: boolean; index: number
}) {
  const rows = []
  const root = worktree || cwd
  const files = new Map<string, TurnFile & { added: number; removed: number }>()
  const patches = new Map<string, string[]>()
  for (let i = 0; i < entries.length;) {
    const key = i
    const entry = entries[i]
    if (entry.type === "tool") {
      const steps: Step[] = []
      while (i < entries.length) {
        const tool = entries[i]
        if (tool.type !== "tool") break
        i++
        steps.push({ ...tool, failed: tool.is_error })
        const change = tool.change
        if (!change) continue
        const path = change.path.startsWith(root + "/") ? change.path.slice(root.length + 1) : change.path
        const file = files.get(path) || { path, added: 0, removed: 0, created: false }
        file.added += change.added
        file.removed += change.removed
        files.set(path, file)
        const diffs = patches.get(path) || []
        diffs.push(change.diff)
        patches.set(path, diffs)
      }
      rows.push(<ToolActivity key={key} steps={steps} running={running} cwd={worktree ? undefined : cwd}/>)
      continue
    }
    i++
    if (entry.type === "text") {
      rows.push(<Answer key={key} text={entry.text} streaming={false}/>)
    } else if (entry.type === "user") {
      // The initial assignment is in the header. Subsequent user entries
      // are instructions sent by the parent to this agent.
      if (key > 0) rows.push(<details key={key} className="agent-update">
        <summary><AgentMark index={index}/>1 个智能体已更新<ChevronDown size={13}/></summary>
        <p>{entry.text}</p>
      </details>)
    } else {
      rows.push(<p key={key} className={entry.type}>{entry.text}</p>)
    }
  }
  return <>
    {rows}
    {files.size > 0 && <TurnChanges files={Array.from(files.values())} patches={patches}/>}
  </>
}

function AgentDetail({ agent, index, task, cwd, onBack }: {
  agent: Subagent; index: number; task: number; cwd: string; onBack: () => void
}) {
  const [showPrompt, toggle] = useState(false)
  const detail = useQuery({
    queryKey: ["subagent", task, agent.id],
    queryFn: () => api.subagent(task, agent.id),
    refetchIntervalInBackground: false,
    refetchInterval: query => query.state.data?.status === "running" || agent.status === "running" ? 2000 : false,
  })
  const data = detail.data
  const current = data || agent
  const name = subagentName(current)
  const model = [current.model, current.effort && current.effort[0].toUpperCase() + current.effort.slice(1)].filter(Boolean).join(" · ")
  const first = data?.transcript[0]
  const prompt = first?.type === "user" ? first.text : ""
  const running = current.status === "running"
  return <section className="agent-detail" aria-label={`子智能体 ${name} 详情`}>
    <header className="agent-detail-head">
      <button autoFocus className="icon-button" title="返回列表" aria-label="返回列表" onClick={onBack}><ArrowLeft/></button>
      <AgentMark index={index}/>
      <button className="agent-detail-name" title={showPrompt ? "收起任务信息" : "查看任务信息"} aria-expanded={showPrompt}
        onClick={() => toggle(!showPrompt)}><span className="truncate">{name}</span></button>
      <span className="agent-model truncate" title={model}>{model}</span>
    </header>
    <div className="agent-body">
      {showPrompt && <div className="agent-info">
        <p>{current.agent_type} · {subagentStatusLabel(current.status)} · 用时 {clockText(current.seconds)} · {current.tool_calls} 次工具调用</p>
        {prompt && <p>{prompt}</p>}
      </div>}
      {current.worktree && <p className="note">
        工作树 · {current.worktree.branch}{current.worktree.automatic ? "（自动）" : ""}{current.worktree.exists ? "" : "（已移除）"}
        {current.worktree.report?.has_conflicts
          ? ` · 潜在冲突：${(current.worktree.report.conflicts || []).join(", ")}`
          : current.worktree.report?.main_advanced ? " · 主分支已前进，未自动合并" : ""}
      </p>}
      {current.worktree?.report?.message && <p className="hint">{current.worktree.report.message}</p>}
      {detail.error && <p className="error">{detail.error.message}</p>}
      {detail.isLoading && <p className="hint">读取中…</p>}
      {data && <Transcript index={index} entries={data.transcript} running={running} cwd={cwd} worktree={current.worktree?.dir}/>}
      {running && <p className="note">{waitReason(current.runtime) || "运行中…"}</p>}
      {data && !running && data.transcript.length <= (prompt ? 1 : 0) && <p className="hint">暂无执行记录</p>}
    </div>
  </section>
}

export default function AgentPane({ task, cwd }: { task: number; cwd: string }) {
  const agents = useSubagents(task)
  const list = agents.data || []
  const [selected, select] = useState<string>()
  const index = list.findIndex(agent => agent.id === selected)
  const previous = useRef<HTMLElement | null>(null)
  useEffect(() => {
    if (index < 0) previous.current?.focus({ preventScroll: true })
  }, [index])
  return <>
    {agents.error && <p className="error">{agents.error.message}</p>}
    {!list.length && !agents.error && <p className="hint">{agents.isLoading ? "读取中…" : "当前会话没有子智能体"}</p>}
    <div className="agent-list" hidden={index >= 0}>
      <SubagentList agents={list} task={task} onSelect={id => {
        previous.current = document.activeElement as HTMLElement
        select(id)
      }}/>
    </div>
    {index >= 0 && <AgentDetail key={selected} index={index} task={task} agent={list[index]} cwd={cwd} onBack={() => select(undefined)}/>}
  </>
}
