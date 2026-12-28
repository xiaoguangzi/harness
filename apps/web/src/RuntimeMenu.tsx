import { useEffect, useState } from "react"
import { Activity, Square } from "lucide-react"
import { api, isTerminal, runtimeEvents, type RuntimeTask, type Task } from "@harness/sdk"
import Menu from "./Menu"
import { callStatus } from "./runtime"

// Keep this subscription local to the disclosure. A burst of task events
// should not render the complete transcript again. Legacy snapshots provide
// the human-readable command and resource labels, which v1 deliberately omits.
export default function RuntimeMenu({ task, act, select }: {
  task: Task; act: (action: () => Promise<unknown>) => Promise<void>; select: (task: Task) => void
}) {
  const { id, runtime } = task
  const [records, update] = useState(() => new Map<string, RuntimeTask>())
  useEffect(() => runtimeEvents(id, event => {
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
  }), [id])
  const calls = runtime?.calls ?? [], processes = runtime?.processes ?? [], remote = runtime?.tasks ?? []
  const shown = new Set([...calls, ...processes, ...remote].map(t => t.runtime_task))
  const extra = [...records.values()].filter(t => !shown.has(t.id))
  if (!calls.length && !processes.length && !remote.length && !extra.length) return null

  function cancel(record: RuntimeTask | undefined) {
    if (!record || isTerminal(record)) return null
    if (record.state === "cancelling") return <span>正在取消，等待执行器确认</span>
    if (record.cancel === "finish" && record.state === "running") return <span>操作已开始，等待安全完成</span>
    return <button aria-label={`取消 ${record.handle || record.tool} ${record.call_id || ""}`.trim()}
      onClick={() => act(() => api.cancelRuntimeTask(id, record.id))}><Square size={12}/>取消</button>
  }
  const stop = (handle: string) => act(async () => select(await api.stopProcess(id, handle)))
  return <Menu className="runtime-menu" label="查看运行任务" trigger={<Activity size={16}/>}>
    {calls.map(call => <div key={call.id} className="runtime-item">
      <strong>{call.tool} #{call.id}</strong>
      <span>{callStatus(call)} · {Math.floor(call.elapsed_ms / 1000)} 秒</span>
      {cancel(records.get(call.runtime_task ?? ""))}
    </div>)}
    {processes.map(process => <div key={process.id} className="runtime-item">
      <strong>{process.id} · {process.service ? "后台服务" : "后台命令"} · {Math.floor(process.elapsed_ms / 1000)} 秒</strong>
      <span>{process.command}</span>
      <button aria-label={`停止 ${process.id}`} onClick={() => stop(process.id)}><Square size={12}/>停止</button>
    </div>)}
    {remote.map(item => <div key={item.id} className="runtime-item">
      <strong>{item.id} · MCP 任务 · {Math.floor(item.elapsed_ms / 1000)} 秒</strong>
      <span>{item.server} · {item.tool}</span>
      {item.status === "unknown" && <span>远端状态未知，仍保留写入锁</span>}
      {item.status === "cancelling" && <span>等待远端确认取消</span>}
      <button disabled={item.cancel_requested} aria-label={`停止 ${item.id}`} onClick={() => stop(item.id)}><Square size={12}/>停止</button>
    </div>)}
    {extra.map(item => <div key={item.id} className="runtime-item">
      <strong>{item.agent_id && item.agent_id !== "main" ? item.agent_id + " · " : ""}{item.tool}</strong>
      <span>{item.handle || item.call_id} · {item.state === "waiting" ? "等待中" : item.background ? "后台运行中" : "执行中"}</span>
      {cancel(item)}
    </div>)}
  </Menu>
}

function visible(task: RuntimeTask) {
  return !isTerminal(task)
}
