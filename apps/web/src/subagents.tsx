import { useId } from "react"
import type { Subagent } from "@harness/sdk"

export const subagentStatusLabels: Record<Subagent["status"], string> = {
  running: "运行中",
  completed: "已完成",
  failed: "失败",
  stopped: "已停止",
}

export function subagentStatusLabel(status: Subagent["status"]) {
  return subagentStatusLabels[status] || status
}

export function subagentName(agent: Subagent) {
  const label = agent.label?.replace(agent.agent_type + ": ", "")
  return agent.description?.trim() || label || agent.agent_type || "子智能体"
}

// The API preserves creation order. Use that order in every view, even when
// grouping by status, so two agents of the same type have distinct marks.
const marks = [
  { color: "#ff962e", light: "#ffce91", count: 2, path: "M3 2 17 16H8Q0 16 3 2Z M22 3 13 12 9 8Q11 0 22 3Z" },
  { color: "#ff5057", light: "#ffa39d", count: 4, path: "M12 13C5 13 5 2 12 2S19 13 12 13Z" },
  { color: "#6ac746", light: "#b9ec9c", count: 8, path: "M12 12V2Q12 0 14 1L19 6 13 12Z" },
  { color: "#ffbe30", light: "#ffe678", count: 8, path: "M10 10V4a2 2 0 0 1 4 0v6l-2 2Z" },
  { color: "#29a5b9", light: "#9fdfeb", count: 4, path: "M12 12V1A11 11 0 0 1 22 12Z" },
  { color: "#46a9bb", light: "#a1dae7", count: 2, path: "M4 3Q3 2 5 2H19Q21 2 20 4L13 18Q12 20 11 18Z" },
  { color: "#4189f4", light: "#93c4ff", count: 4, path: "M12 1.8a5.6 5.6 0 1 1 0 11.2 5.6 5.6 0 1 1 0-11.2" },
  { color: "#e96eab", light: "#ffbbdf", count: 5, path: "M12 12Q3 4 12 1Q21 4 12 12Z" },
]

export function AgentMark({ index }: { index: number }) {
  const id = useId()
  const mark = marks[index % marks.length]
  return <svg className="agent-mark" aria-hidden="true" viewBox="0 0 24 24">
    <defs><linearGradient id={id} x2="1" y2="1">
      <stop stopColor={mark.light}/><stop offset="1" stopColor={mark.color}/>
    </linearGradient></defs>
    <g fill={`url(#${id})`} fillOpacity=".88" stroke="var(--canvas)" strokeWidth=".65" strokeLinejoin="round">
      {Array.from({ length: mark.count }, (_, i) =>
        <path key={i} transform={`rotate(${360 * i / mark.count} 12 12)`} d={mark.path}/>)}
      {mark === marks[0] && <path d="m7 7 10 10M10 12a2 2 0 1 1 4 0 2 2 0 1 1-4 0" fill="none"/>}
      {mark === marks[1] && <circle cx="12" cy="12" r="5"/>}
      {mark === marks[3] && <path d="M6 6 18 18" stroke={mark.light} strokeWidth="3" strokeLinecap="round"/>}
      {mark === marks[4] && <path d="M4 12a8 8 0 0 0 8 8m0-16a8 8 0 0 1 8 8" fill="none"/>}
    </g>
  </svg>
}
