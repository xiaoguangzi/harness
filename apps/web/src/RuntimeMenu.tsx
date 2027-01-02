import { useEffect, useState } from "react"
import { useQueryClient } from "@tanstack/react-query"
import { Square } from "lucide-react"
import { api, isTerminal, runtimeEvents, type RuntimeMcpTask, type RuntimeProcess, type RuntimeSnapshot, type RuntimeTask, type Task } from "@harness/sdk"

export type BackgroundView = {
  processes: RuntimeProcess[]
  remote: RuntimeMcpTask[]
  recovery: RuntimeTask[]
  records: Map<string, RuntimeTask>
}

// Keep this subscription local to the background view. A burst of task events
// should not render the complete transcript again. Runtime v1 events supply
// recovery state that the legacy task snapshot does not carry.
export function useBackgroundTasks(id: number | undefined, runtime?: RuntimeSnapshot, active = true): BackgroundView {
  const [records, update] = useState(() => new Map<string, RuntimeTask>())
  useEffect(() => {
    // A closed panel keeps no runtime connection open; reopening reloads the
    // snapshot so background recovery state stays complete.
    if (!id || !active) { update(previous => previous.size ? new Map() : previous); return }
    update(new Map())
    return runtimeEvents(id, event => {
      if (event.type === "runtime.reset") {
        update(new Map(event.snapshot.tasks.filter(visible).map(t => [t.id, t])))
      } else if ("task" in event) {
        const record = event.task
        update(previous => {
          const next = new Map(previous)
          if (visible(record)) next.set(record.id, record)
          else next.delete(record.id)
          return next
        })
      }
    })
  }, [id, active])
  const calls = runtime?.calls ?? [], processes = runtime?.processes ?? [], remote = runtime?.tasks ?? []
  const shown = new Set([...calls, ...processes, ...remote].map(t => t.runtime_task))
  // Only background work and interrupted work that needs review belong here;
  // ordinary foreground tool calls stay out of the sidebar. A subagent call
  // already has its entry in the agents list, so it is not a background
  // command to list here.
  const recovery = [...records.values()].filter(t => !shown.has(t.id) && isBackground(t) && !isAgentCall(t))
  return { processes, remote, recovery, records }
}

function visible(task: RuntimeTask) {
  return !isTerminal(task) || !!task.recovery && !["acknowledged", "adopted"].includes(task.recovery)
}

function isBackground(task: RuntimeTask) {
  return task.background || task.kind === "background_process" || task.kind === "service"
    || !!task.result_ref?.startsWith("process:") || !!task.recovery && task.recovery !== "acknowledged"
}

/** A background subagent run is registered as an `agent` task on the parent. */
function isAgentCall(task: RuntimeTask) {
  return task.kind === "subagent" || task.tool === "agent"
}

export default function BackgroundTasks({ id, view, select }: {
  id: number; view: BackgroundView; select?: (task: Task) => void
}) {
  const client = useQueryClient()
  const [error, report] = useState("")
  async function act(action: () => Promise<unknown>) {
    report("")
    try {
      await action()
      await client.invalidateQueries({ queryKey: ["tasks"] })
    } catch (e) { report(e instanceof Error ? e.message : String(e)) }
  }
  function cancel(record: RuntimeTask | undefined) {
    if (!record || isTerminal(record)) return null
    if (record.state === "cancelling") return <span>正在取消，等待执行器确认</span>
    if (record.cancel === "finish" && record.state === "running") return <span>操作已开始，等待安全完成</span>
    return <button aria-label={`取消 ${record.handle || record.tool} ${record.call_id || ""}`.trim()}
      onClick={() => act(() => api.cancelRuntimeTask(id, record.id))}><Square size={12}/>取消</button>
  }
  const stop = (handle: string) => act(async () => {
    const next = await api.stopProcess(id, handle)
    select?.(next)
  })
  const pending = view.recovery.filter(item => item.recovery && item.recovery !== "adopted").length
  return <div className="pane-scroll background-pane" aria-label="后台命令列表">
    {pending > 0 && <p className="note">{pending} 个任务需要确认</p>}
    {error && <p className="error">{error}</p>}
    {view.processes.map(process => <div key={process.id} className="runtime-item">
      <strong>{process.id} · {process.service ? "后台服务" : "后台命令"} · {Math.floor(process.elapsed_ms / 1000)} 秒</strong>
      <span>{process.command}</span>
      {process.runtime_task && view.records.get(process.runtime_task)?.result_ref && <Output id={id} task={process.runtime_task}/>}
      <button aria-label={`停止 ${process.id}`} onClick={() => stop(process.id)}><Square size={12}/>停止</button>
    </div>)}
    {view.remote.map(item => <div key={item.id} className="runtime-item">
      <strong>{item.id} · 后台任务 · {Math.floor(item.elapsed_ms / 1000)} 秒</strong>
      <span>{item.server} · {item.tool}</span>
      {item.status === "unknown" && <span>远端状态未知，仍保留写入锁</span>}
      {item.status === "cancelling" && <span>等待远端确认取消</span>}
      <button disabled={item.cancel_requested} aria-label={`停止 ${item.id}`} onClick={() => stop(item.id)}><Square size={12}/>停止</button>
    </div>)}
    {view.recovery.map(item => <div key={item.id} className="runtime-item">
      <strong>{item.agent_id && item.agent_id !== "main" ? item.agent_id + " · " : ""}{item.tool}</strong>
      <span>{item.handle || item.call_id} · {description(item)}</span>
      {item.result_ref?.startsWith("process:") && <Output id={id} task={item.id}/>}
      <div className="runtime-actions">
        {item.recovery === "adoptable" && item.state === "background" && <button
          onClick={() => act(() => api.recoverRuntimeTask(id, item.id, "adopt"))}>接管进程</button>}
        {isTerminal(item) && item.recovery && <button
          onClick={() => act(() => api.recoverRuntimeTask(id, item.id, "acknowledge"))}>已核对</button>}
        {cancel(item)}
      </div>
    </div>)}
  </div>
}

function description(item: RuntimeTask) {
  if (item.state === "cancelling") return "正在停止"
  switch (item.recovery) {
    case "adoptable": return "已核验本机进程，仍在运行"
    case "finished": return item.exit_code != null ? `已结束，退出码 ${item.exit_code}` : "进程已结束"
    case "remote_unknown": return "远端状态未知，请先核对执行结果"
    case "identity_unverified": return "进程身份无法核验，请检查本机任务"
    case "dropped": return "原确认请求已失效"
    case "review": return "执行中断，请核对已有结果"
  }
  return item.state === "waiting" ? "等待中" : item.background ? "后台运行中" : "执行中"
}

function Output({ id, task }: { id: number; task: string }) {
  const [text, setText] = useState("")
  return <details className="runtime-output" onToggle={event => {
    if (!event.currentTarget.open) return
    setText("正在读取…")
    void api.runtimeOutput(id, task).then(({ output }) => {
      setText((output.truncated ? "仅显示部分输出\n" : "") + (output.text || "暂无输出"))
    }).catch(() => setText("输出已过期或暂时无法读取"))
  }}>
    <summary>查看输出</summary>
    <pre>{text}</pre>
  </details>
}
