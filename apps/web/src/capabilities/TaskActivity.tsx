import { useState } from "react"
import Menu from "../Menu"
import { Minimize2 } from "lucide-react"
import { api, type Task } from "@harness/sdk"

export function progressLabel(phase: string) {
  return ({ waiting: "正在等待模型响应…", receiving: "正在接收模型响应…", thinking: "模型正在思考…",
    tool_input: "模型正在准备工具调用…", text: "正在生成回复…", tool: "正在执行工具…" } as Record<string, string>)[phase] || "正在处理…"
}

type Props = { task: Task; failed: (message: string) => void; refresh: () => void }

export function ContextMeter({ task, percent, title, compacting, failed, refresh }: Omit<Props, "task"> & {
  task?: Task; percent: number; title: string; compacting: boolean
}) {
  const [focus, setFocus] = useState("")
  const [pending, setPending] = useState(false)
  const disabled = !task || task.status === "running" || task.status === "waiting" || pending || compacting
  return <Menu className="meter-menu" label={`上下文占用 ${percent}%`} title={title}
    trigger={<svg width="15" height="15" viewBox="0 0 16 16" fill="none" strokeWidth="2.2" aria-hidden="true">
      <circle cx="8" cy="8" r="5.6" stroke="var(--line-strong)"/>
      <circle cx="8" cy="8" r="5.6" stroke="currentColor" transform="rotate(-90 8 8)" pathLength="100" strokeDasharray={`${percent} 100`} strokeLinecap="round"/>
    </svg>}>
    <div className="context-detail"><strong>上下文占用 {percent}%</strong><p>{title}</p></div>
    {task && <form className="compact-control" onSubmit={async event => {
      event.preventDefault()
      if (disabled) return
      setPending(true)
      const menu = event.currentTarget.closest("details")!
      try {
        await api.send(task.id, "/compact" + (focus.trim() ? " " + focus.trim() : ""))
        setFocus("")
        refresh()
        menu.open = false
      } catch (error) { failed(String(error)) }
      finally { setPending(false) }
    }}>
      <label>压缩时保留的重点<input aria-label="压缩保留重点" placeholder="可选，例如计划和测试结果" value={focus} onChange={event => setFocus(event.target.value)}/></label>
      <p>通过当前模型整理历史，原始会话记录仍保留。</p>
      <button className="primary" disabled={disabled}><Minimize2 size={13}/>{compacting ? "正在压缩上下文…" : "开始压缩"}</button>
    </form>}
  </Menu>
}
