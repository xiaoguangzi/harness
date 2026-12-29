import { useState } from "react"
import Menu from "../Menu"
import { Database, Minimize2 } from "lucide-react"
import { api, type Task, type TokenUsage } from "@harness/sdk"
import { formatTokens } from "../trajectoryModel"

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
    trigger={<>
      <svg width="15" height="15" viewBox="0 0 16 16" fill="none" strokeWidth="2.2" aria-hidden="true">
        <circle cx="8" cy="8" r="5.6" stroke="var(--line-strong)"/>
        <circle cx="8" cy="8" r="5.6" stroke="currentColor" transform="rotate(-90 8 8)" pathLength="100" strokeDasharray={`${percent} 100`} strokeLinecap="round"/>
      </svg>
      <span className="meter-percent">{percent}%</span>
    </>}>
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

/** Total tokens used by this task, with the input/cache/output breakdown. */
export function TokenUsageMenu({ usage }: { usage?: TokenUsage }) {
  if (!usage || !usage.requests) return null
  const total = usage.input_tokens + usage.output_tokens
  const cacheRead = usage.cache_read_tokens
  const uncached = Math.max(0, usage.input_tokens - cacheRead)
  const hit = usage.input_tokens > 0 ? Math.round(100 * cacheRead / usage.input_tokens) : 0
  return <Menu className="usage-menu" label={`Token 用量 ${total.toLocaleString()} tok`} title="Token 用量"
    trigger={<><Database size={14}/><span>{formatTokens(total)} tok</span></>}>
    <div className="usage-detail">
      <div className="usage-head"><span><Database size={14}/>Token 用量</span><strong>{total.toLocaleString()} tok</strong></div>
      <dl>
        <div><dt>缓存命中</dt><dd>{usage.input_tokens > 0 ? hit + "%" : "—"}</dd></div>
        <div><dt>未缓存输入</dt><dd>{uncached.toLocaleString()} tok</dd></div>
        <div><dt>缓存读取</dt><dd>{cacheRead.toLocaleString()} tok</dd></div>
        <div><dt>输出</dt><dd>{usage.output_tokens.toLocaleString()} tok</dd></div>
      </dl>
    </div>
  </Menu>
}
