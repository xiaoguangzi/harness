import { useEffect, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Square } from "lucide-react"
import { api, type Subagent } from "@harness/sdk"
import { waitReason } from "./runtime"
import { AgentMark, subagentName, subagentStatusLabel } from "./subagents"

export function clockText(seconds: number) {
  const total = Math.max(0, Math.round(seconds))
  if (total < 60) return `${total} 秒`
  const minutes = Math.floor(total / 60)
  return minutes < 60 ? `${minutes} 分 ${total % 60} 秒` : `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`
}

function timeLabel(agent: Subagent, now: number) {
  if (agent.status === "running" || !agent.updated_at) return clockText(agent.seconds)
  const mins = Math.floor((now / 1000 - agent.updated_at) / 60)
  if (mins < 1) return "刚刚"
  if (mins < 60) return `${mins}分钟前`
  if (mins < 1440) return `${Math.floor(mins / 60)}小时前`
  return `${Math.floor(mins / 1440)}天前`
}

export function useSubagents(task?: number) {
  return useQuery({
    queryKey: ["subagents", task],
    queryFn: () => api.subagents(task!),
    enabled: !!task,
    refetchIntervalInBackground: false,
    refetchInterval: query => query.state.data?.some(agent => agent.status === "running") ? 2000 : false,
  })
}

export function AgentSummary({ agents, onOpen }: { agents: Subagent[]; onOpen: () => void }) {
  const counts = (["running", "failed", "stopped", "completed"] as const).flatMap(status => {
    const count = agents.filter(agent => agent.status === status).length
    return count ? [`${count} ${status === "completed" ? "完成" : subagentStatusLabel(status)}`] : []
  }).join(" · ")
  return <button className="agent-summary" aria-label={`子智能体，${counts}`} title={counts} onClick={onOpen}>
    <span className="agent-marks">{agents.slice(0, 4).map((agent, index) => <AgentMark index={index} key={agent.id}/>)}</span>
    <span className="truncate">{counts}</span>
  </button>
}

function preview(agent: Subagent) {
  if (agent.status === "running") return waitReason(agent.runtime) || agent.last_call || agent.preview || ""
  if (agent.status === "stopped") return "已停止"
  return agent.preview?.replace(/^#{1,6}\s+/, "").replace(/\*\*|`/g, "") || ""
}

export function SubagentList({ task, agents, onSelect }: {
  task: number; agents: Subagent[]; onSelect: (id: string) => void
}) {
  const client = useQueryClient()
  const [pending, setPending] = useState<string>()
  const [error, report] = useState("")
  const [limit, setLimit] = useState(10)
  const [now, tick] = useState(Date.now)
  useEffect(() => {
    const timer = setInterval(() => tick(Date.now()), 60000)
    return () => clearInterval(timer)
  }, [])
  async function stop(agent: Subagent) {
    setPending(agent.id)
    report("")
    try {
      await api.stopSubagent(task, agent.id)
      void client.invalidateQueries({ queryKey: ["subagents", task] })
    } catch (cause) { report(String(cause)) }
    finally { setPending(undefined) }
  }
  const positions = new Map(agents.map((agent, index) => [agent.id, index]))
  const groups = [
    { title: "运行中", list: agents.filter(a => a.status === "running") },
    { title: "失败", list: agents.filter(a => a.status === "failed") },
    { title: "已结束", list: agents.filter(a => a.status === "completed" || a.status === "stopped"), limit },
  ]
  return <>
    {error && <p className="error">{error}</p>}
    {groups.map(group => group.list.length > 0 && <section key={group.title} className="agent-group">
      <h3>{group.title} · {group.list.length}</h3>
      {group.list.slice(0, group.limit).map(agent => {
        const name = subagentName(agent)
        const summary = preview(agent)
        return <div key={agent.id} className="agent-row">
          <button className="agent-row-main" onClick={() => onSelect(agent.id)}
            title={`${name} · ${subagentStatusLabel(agent.status)} · ${agent.tool_calls} 次工具调用 · 用时 ${clockText(agent.seconds)}`}>
            <AgentMark index={positions.get(agent.id)!}/>
            <span className="agent-name truncate">{name}</span>
            <span className="agent-time">{timeLabel(agent, now)}</span>
            <span className="agent-preview truncate" title={summary}>{summary}</span>
          </button>
          {agent.status === "running" && <button className="agent-stop" title="停止子智能体" aria-label={`停止子智能体 ${name}`}
            disabled={!!pending} onClick={() => void stop(agent)}><Square/></button>}
        </div>
      })}
      {group.limit && group.list.length > limit && <button className="agent-more" onClick={() => setLimit(group.list.length)}>
        再显示 {group.list.length - limit} 个
      </button>}
    </section>)}
  </>
}
