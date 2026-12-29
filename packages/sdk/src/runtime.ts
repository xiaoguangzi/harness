/** Runtime v1 has a per-session cursor independent of transcript IDs. */
export type RuntimeState = "queued" | "running" | "waiting" | "background" | "cancelling"
  | "completed" | "failed" | "cancelled" | "interrupted"
export type RuntimeTask = {
  id: string
  session_id: string
  agent_id: string | null
  call_id: string | null
  parent: string | null
  tool: string
  kind: string
  state: RuntimeState
  durability?: "ephemeral" | "recoverable" | "adoptable"
  phase: string
  cancel: "cancel" | "cooperate" | "finish"
  wait: null | { reason: "hook" | "permission" | "approval" | "user_question" | "capacity" }
    | { reason: "resource"; owner_task: string | null; background: string | null; queued: boolean }
    | { reason: "parent"; tasks: string[] }
  access: string | null
  input_digest?: string
  background: boolean
  handle: string | null
  seq: number
  created_at: number
  updated_at: number
  elapsed_ms: number
  timing: {
    tool_queue_ms: number; tool_exec_ms: number; hook_ms: number; permission_ms: number
    resource_wait_ms: number; capacity_wait_ms: number; dependency_wait_ms: number; handoff_ms: number | null
  }
  duration_ms?: number
  exit_code?: number
  error?: string
  result_ref?: string
  recovery?: "adoptable" | "adopted" | "finished" | "dropped" | "remote_unknown" | "review" | "identity_unverified" | "acknowledged"
}
export type RuntimeTasks = { v: 1; session_id: string; seq: number; tasks: RuntimeTask[]; processes?: RuntimeTask[] }
export type RuntimeEvent = { v: 1; seq: number; at: number; session_id: string } & (
  | { type: "runtime.reset"; snapshot: RuntimeTasks }
  | { type: "queue.changed"; queue: { agent_id: string | null; pending: number } }
  | { type: `task.${string}`; task: RuntimeTask }
)
export type RuntimeSample = { count: number; total: number; max: number; last: number }
export type RuntimeMetrics = {
  tool_queue_ms: RuntimeSample; tool_exec_ms: RuntimeSample; hook_ms: RuntimeSample
  permission_ms: RuntimeSample; resource_wait_ms: RuntimeSample; capacity_wait_ms: RuntimeSample
  dependency_wait_ms: RuntimeSample; message_response_ms: RuntimeSample; steer_boundary_ms: RuntimeSample
  handoff_ms: RuntimeSample; worktree_setup_ms: RuntimeSample; worktree_setup_failures: number; resource_contention_count: number
  conflict_refusal_count: number; capacity_refusal_count: number; background_slots_in_use: number
  subagent_slots_in_use: number; worktree_merge_conflicts: number; recovery_count: number
  recovered_interrupted: number; recovered_adopted: number; completed_by_kind: Record<string, number>
}
export type RuntimeOutput = { v: 1; task_id: string; output: { text: string; offset: number; end: number; truncated: boolean } }
export type RuntimeWaitResult = { v: 1; seq: number; tasks: RuntimeTask[]; reason: "completed" | "timeout" }

export function isTerminal(task: RuntimeTask) {
  return ["completed", "failed", "cancelled", "interrupted"].includes(task.state)
}

/** Start from a consistent snapshot unless an explicit cursor is supplied.
 * Reconnect from the last delivered event. On retention gaps or a server
 * restart, replace the entire view using runtime.reset. */
export function runtimeEvents(id: number, receive: (event: RuntimeEvent) => void, after?: number) {
  const controller = new AbortController()
  const { signal } = controller
  const url = `/api/tasks/${id}/runtime`
  let cursor = after
  let timer: ReturnType<typeof setTimeout> | undefined
  async function connect() {
    try {
      if (cursor === undefined) {
        const response = await fetch(url, { signal })
        if (response.status === 404) return
        if (!response.ok) throw new Error("Runtime snapshot unavailable")
        const snapshot: RuntimeTasks = await response.json()
        if (signal.aborted || snapshot.v !== 1) return
        receive({ type: "runtime.reset", v: 1, seq: snapshot.seq, at: Date.now(), session_id: snapshot.session_id, snapshot })
        cursor = snapshot.seq
      }
      const response = await fetch(url + "/events?after=" + cursor, { signal })
      if (response.status === 404) return
      if (!response.ok || !response.body) throw new Error("Runtime stream unavailable")
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
      let buffer = ""
      try {
        while (!signal.aborted) {
          const chunk = await reader.read()
          if (chunk.done) break
          buffer += chunk.value
          const frames = buffer.split(/\r?\n\r?\n/)
          buffer = frames.pop()!
          for (const frame of frames) {
            const data = /^data: *(.*)$/m.exec(frame)
            if (!data || signal.aborted) continue
            const event = JSON.parse(data[1]) as RuntimeEvent
            if (event.v !== 1) return
            if (event.type !== "runtime.reset") {
              if (event.seq <= cursor) continue
              if (event.seq !== cursor + 1) {
                cursor = undefined
                throw new Error("Runtime cursor gap")
              }
            }
            receive(event)
            cursor = event.seq
          }
        }
      } finally { await reader.cancel() }
    } catch (error) {
      if (!signal.aborted) console.warn("Runtime stream disconnected", error)
    }
    if (!signal.aborted) timer = setTimeout(connect, 1000)
  }
  void connect()
  return () => { controller.abort(); clearTimeout(timer) }
}
