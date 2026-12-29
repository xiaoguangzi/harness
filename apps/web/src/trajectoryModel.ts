// Pure normalization and grouping for the read-only Trajectory view.
// No React or runtime imports so node --test can load it directly
// (same convention as transcript.ts: type-only imports only).

export type TrajectoryRaw = { type: string; [key: string]: unknown }

export type TrajectoryUsage = {
  input?: number
  output?: number
  cacheRead?: number
  cacheWrite?: number
}

export type TrajectoryKind =
  | "user" | "assistant" | "request" | "tool" | "thinking"
  | "retry" | "compact" | "subagent" | "note" | "other"

export type TrajectoryItem = {
  id: string
  kind: TrajectoryKind
  type: string
  /** Raw event, kept for the detail disclosure. */
  raw: TrajectoryRaw
  turn: number
  step: number
  timestamp?: number
  text?: string
  model?: string
  usage?: TrajectoryUsage
  durationMs?: number
  ttftMs?: number
  previousSystemBytes?: number
  toolName?: string
  toolId?: string
  input?: unknown
  output?: string
  isError?: boolean
  attempt?: number
  maxAttempts?: number
  waitMs?: number
  status?: string
  label?: string
}

export type TrajectoryGroup = {
  key: string
  turn: number
  step: number
  items: TrajectoryItem[]
  usage?: TrajectoryUsage
  durationMs?: number
}

export type TrajectorySummary = {
  requests: number
  toolCalls: number
  errors: number
  retries: number
  compactions: number
  subagents: number
  durationMs?: number
  usage?: TrajectoryUsage
}

export type TrajectoryFilter = { query: string; kinds: TrajectoryKind[] }

const str = (value: unknown): string | undefined =>
  typeof value === "string" ? value
  : typeof value === "number" && Number.isFinite(value) ? String(value)
  : undefined

const num = (value: unknown): number | undefined => {
  if (typeof value === "number" && Number.isFinite(value)) return value
  if (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))) return Number(value)
  return undefined
}

const pick = (obj: Record<string, unknown>, keys: string[]) => {
  for (const key of keys) {
    const value = obj[key]
    if (value !== undefined && value !== null) return value
  }
  return undefined
}

// Accept both snake_case and camelCase: the server schema is still settling.
const firstString = (obj: Record<string, unknown>, keys: string[]) => str(pick(obj, keys))
const firstNumber = (obj: Record<string, unknown>, keys: string[]) => num(pick(obj, keys))

export function clip(text: string, limit = 160): string {
  const flat = text.replace(/\s+/g, " ").trim()
  return flat.length > limit ? flat.slice(0, limit - 1) + "…" : flat
}

export function normalizeUsage(value: unknown): TrajectoryUsage | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined
  const obj = value as Record<string, unknown>
  const usage: TrajectoryUsage = {
    input: firstNumber(obj, ["input", "input_tokens", "prompt_tokens", "inputTokens"]),
    output: firstNumber(obj, ["output", "output_tokens", "completion_tokens", "outputTokens"]),
    cacheRead: firstNumber(obj, ["cacheRead", "cache_read", "cache_read_tokens", "cacheReadTokens"]),
    cacheWrite: firstNumber(obj, ["cacheWrite", "cache_write", "cache_write_tokens", "cacheWriteTokens"]),
  }
  return usage.input === undefined && usage.output === undefined
    && usage.cacheRead === undefined && usage.cacheWrite === undefined ? undefined : usage
}

export function mergeUsage(a?: TrajectoryUsage, b?: TrajectoryUsage): TrajectoryUsage | undefined {
  if (!a && !b) return undefined
  const add = (x?: number, y?: number) => x === undefined && y === undefined ? undefined : (x || 0) + (y || 0)
  return {
    input: add(a?.input, b?.input),
    output: add(a?.output, b?.output),
    cacheRead: add(a?.cacheRead, b?.cacheRead),
    cacheWrite: add(a?.cacheWrite, b?.cacheWrite),
  }
}

/** Sum of all reported token kinds; undefined when no field is present. */
export function usageTotal(usage?: TrajectoryUsage): number | undefined {
  if (!usage) return undefined
  // Normalized input already includes cached tokens.
  const parts = [usage.input, usage.output]
    .filter((value): value is number => value !== undefined)
  return parts.length ? parts.reduce((a, b) => a + b, 0) : undefined
}

export function formatTokens(value?: number): string {
  if (value === undefined || !Number.isFinite(value)) return ""
  if (value >= 1_000_000) return (value / 1_000_000).toFixed(value >= 10_000_000 ? 0 : 1).replace(/\.0$/, "") + "M"
  if (value >= 1_000) return (value / 1_000).toFixed(value >= 100_000 ? 0 : 1).replace(/\.0$/, "") + "K"
  return String(value)
}

export function formatDuration(ms?: number): string {
  if (ms === undefined || !Number.isFinite(ms) || ms < 0) return ""
  if (ms < 1000) return Math.round(ms) + " ms"
  const seconds = ms / 1000
  if (seconds < 60) return (seconds < 10 ? seconds.toFixed(1) : String(Math.round(seconds))) + " s"
  const minutes = Math.floor(seconds / 60)
  return minutes + " 分 " + Math.round(seconds % 60) + " 秒"
}

function formatValue(value: unknown, limit = 200): string {
  if (value === undefined || value === null) return ""
  if (typeof value === "string") return clip(value, limit)
  try { return clip(JSON.stringify(value), limit) } catch { return clip(String(value), limit) }
}

/** Short human-readable summary of a tool input (path, command, query…). */
export function summarizeInput(value: unknown, limit = 120): string {
  if (value === undefined || value === null) return ""
  if (typeof value === "string") return clip(value, limit)
  if (typeof value !== "object" || Array.isArray(value)) return clip(String(value), limit)
  const obj = value as Record<string, unknown>
  const preferred = ["path", "file_path", "filePath", "command", "cmd", "query", "url", "pattern", "name", "prompt", "agent", "description", "title", "text"]
  for (const key of preferred) {
    const entry = obj[key]
    if (typeof entry === "string" && entry.trim()) return clip(entry, limit)
    if (entry !== undefined) return clip(key + "=" + formatValue(entry, limit), limit)
  }
  return formatValue(obj, limit)
}

export function kindOf(event: TrajectoryRaw): TrajectoryKind {
  const type = String(event.type || "").toLowerCase()
  if (["user", "user_message", "message.user"].includes(type)) return "user"
  if (["assistant", "text", "response", "assistant_message", "message.assistant"].includes(type)) return "assistant"
  if (["request", "model_request", "model.request", "llm_request", "llm.request", "model_call"].includes(type)) return "request"
  if (["tool_call", "tool.call", "tool_use", "tool_result", "tool.result"].includes(type)) return "tool"
  if (["thinking", "reasoning"].includes(type)) return "thinking"
  if (["retry", "retry_wait", "model_retry"].includes(type)) return "retry"
  if (["compact", "compact_start", "compact_skipped", "compaction", "context.compact"].includes(type)) return "compact"
  if (["subagent", "subagent_status", "subagent.result", "agent"].includes(type)) return "subagent"
  if (["round_start", "round_model", "round_tools", "note", "error", "hook", "status", "cancelled", "done", "waiting", "wake", "browser.activity", "artifact.published", "permission", "user_question"].includes(type)) return "note"
  return "other"
}

const isToolResult = (event: TrajectoryRaw) => typeof event.type === "string" && ["tool_result", "tool.result"].includes(event.type.toLowerCase())
const isToolCall = (event: TrajectoryRaw) => typeof event.type === "string" && ["tool_call", "tool.call", "tool_use"].includes(event.type.toLowerCase())

function toolName(event: TrajectoryRaw): string {
  const name = firstString(event, ["name", "tool", "tool_name", "toolName"])
  if (name) return name
  const call = event.call && typeof event.call === "object" ? event.call as Record<string, unknown> : undefined
  return call ? firstString(call, ["name", "tool", "tool_name"]) || "tool" : "tool"
}

function toolId(event: TrajectoryRaw): string | undefined {
  return firstString(event, ["id", "tool_call_id", "toolCallId", "call_id", "callId"])
}

function timestampOf(event: TrajectoryRaw): number | undefined {
  const value = firstNumber(event, ["at", "timestamp", "time", "ts"])
  return value === undefined ? undefined : value < 1e12 ? value * 1000 : value
}

function durationOf(event: TrajectoryRaw): number | undefined {
  const direct = firstNumber(event, ["duration_ms", "durationMs", "elapsed_ms", "elapsedMs", "ms"])
  if (direct !== undefined) return direct
  const seconds = firstNumber(event, ["duration", "elapsed_seconds", "elapsedSeconds"])
  return seconds === undefined ? undefined : seconds * 1000
}

/**
 * Pair tool_call and tool_result events by id (exact), falling back to
 * name + turn in encounter order when ids are missing. Works when the result
 * arrives either after or before its call.
 */
export function pairTools(events: TrajectoryRaw[], turnOf: number[]): Map<number, { call?: number; result?: number }> {
  const pairs = new Map<number, { call?: number; result?: number }>()
  const pendingCalls = new Map<string, number[]>()
  const pendingResults = new Map<string, number[]>()
  const push = (map: Map<string, number[]>, key: string, index: number) => {
    const queue = map.get(key)
    if (queue) queue.push(index)
    else map.set(key, [index])
  }
  // Explicit ids match only by id; id-less events fall back to name + turn order.
  const keysOf = (event: TrajectoryRaw, index: number) => {
    const id = toolId(event)
    return id ? ["i:" + id] : ["n:" + toolName(event) + "@" + turnOf[index]]
  }
  events.forEach((event, index) => {
    const result = isToolResult(event)
    if (!result && !isToolCall(event)) return
    const keys = keysOf(event, index)
    const opposite = result ? pendingCalls : pendingResults
    for (const key of keys) {
      const queue = opposite.get(key)
      if (!queue?.length) continue
      const other = queue.shift()!
      const callIndex = result ? other : index
      const resultIndex = result ? index : other
      pairs.set(callIndex, { ...pairs.get(callIndex), result: resultIndex })
      pairs.set(resultIndex, { ...pairs.get(resultIndex), call: callIndex })
      return
    }
    for (const key of keys) push(result ? pendingResults : pendingCalls, key, index)
  })
  return pairs
}

function textOf(event: TrajectoryRaw): string | undefined {
  const direct = firstString(event, ["text", "content", "message", "prompt", "summary", "report", "preview", "thinking"])
  if (direct !== undefined) return direct
  const value = pick(event, ["content", "text", "input"])
  return value === undefined ? undefined : formatValue(value, 2000)
}

/**
 * Normalize a raw trajectory event list into display rows grouped by
 * turn and step. Unknown event types become "other" rows; missing fields are
 * simply omitted. Tool results are merged into their call row.
 */
export function buildTrajectory(events: unknown): { items: TrajectoryItem[]; groups: TrajectoryGroup[]; summary: TrajectorySummary } {
  const list: TrajectoryRaw[] = Array.isArray(events)
    ? events.filter((event): event is TrajectoryRaw =>
      !!event && typeof event === "object" && typeof (event as TrajectoryRaw).type === "string")
    : []

  // Explicit turn/step fields win; otherwise each user message starts a new
  // turn and each model request starts a new step within it.
  const turnOf: number[] = []
  const stepOf: number[] = []
  let turn = 0
  let step = 0
  list.forEach((event, index) => {
    const explicitTurn = firstNumber(event, ["turn", "turn_index", "turnIndex"])
    const explicitStep = firstNumber(event, ["step", "step_index", "stepIndex"])
    const kind = kindOf(event)
    if (explicitTurn !== undefined) { turn = explicitTurn; step = explicitStep ?? 0 }
    else if (kind === "user") { turn += 1; step = 0 }
    else if (kind === "request") { if (explicitStep !== undefined) step = explicitStep; else step += 1 }
    else if (explicitStep !== undefined) step = explicitStep
    turnOf[index] = turn
    stepOf[index] = step
  })

  const pairs = pairTools(list, turnOf)
  const items: TrajectoryItem[] = []
  let previousMain: TrajectoryRaw | undefined
  let measuredSummary = false
  let afterCompact = false

  list.forEach((event, index) => {
    const kind = kindOf(event)
    const mergeIntoCall = kind === "tool" && isToolResult(event) && pairs.get(index)?.call !== undefined
    if (mergeIntoCall) return

    const pair = pairs.get(index)
    const eventIndex = kind === "tool" && isToolResult(event) && pair?.call !== undefined ? pair.call : index
    const item: TrajectoryItem = {
      id: "t" + index,
      kind,
      type: event.type,
      raw: event,
      turn: turnOf[eventIndex] ?? turn,
      step: stepOf[eventIndex] ?? step,
      timestamp: timestampOf(event),
      model: firstString(event, ["model", "model_name", "modelName"]),
      usage: normalizeUsage(event.usage) ?? normalizeUsage(event.tokens),
      durationMs: durationOf(event),
    }
    const ttft = firstNumber(event, ["ttft_ms", "ttftMs", "time_to_first_token_ms", "timeToFirstTokenMs", "first_token_ms"])
    const ttftSeconds = firstNumber(event, ["ttft_seconds", "ttftSeconds"])
    if (ttft !== undefined) item.ttftMs = ttft
    else if (ttftSeconds !== undefined) item.ttftMs = ttftSeconds * 1000

    if (kind === "user") {
      item.text = textOf(event)
    } else if (kind === "assistant") {
      item.text = textOf(event) ?? ""
    } else if (kind === "request") {
      item.text = firstString(event, ["error", "summary", "label", "phase", "note"])
      item.isError = event.ok === false
      if (event.purpose === "compact") {
        measuredSummary = true
        item.status = "生成压缩摘要"
        if (previousMain?.model === event.model && typeof previousMain?.system_bytes === "number")
          item.previousSystemBytes = previousMain.system_bytes
        // Older traces reported HTTP success even for a truncated summary.
        if (event.stop_reason === "max_tokens") item.isError = true
      } else if (event.purpose === "main") {
        if (afterCompact || event.after_compaction === true) item.status = "压缩后首轮"
        if (!item.isError) {
          previousMain = event
          afterCompact = false
        }
        measuredSummary = false
      }
    } else if (event.type === "round_start") {
      item.text = "开始第 " + item.step + " 轮"
    } else if (event.type === "round_model" || event.type === "round_tools") {
      const fields = event.type === "round_model"
        ? [["准备", "prepare_ms"], ["估算上下文", "estimate_ms"], ["压缩", "compact_ms"]]
        : [["工具", "tools_ms"], ["折叠", "fold_ms"], ["保存", "save_round_ms"]]
      fields.push(["本轮累计", "round_elapsed_ms"])
      item.text = fields.flatMap(([title, key]) => typeof event[key] === "number" ? [title + " " + formatDuration(event[key])] : []).join(" · ")
    } else if (kind === "tool") {
      if (isToolResult(event) && pair?.call === undefined) {
        // Orphan result: show it on its own.
        item.toolName = toolName(event)
        item.toolId = toolId(event)
        item.output = textOf(event)
        item.isError = event.is_error === true || event.isError === true || event.error === true || !!firstString(event, ["error"])
      } else {
        const call = pair?.call !== undefined ? list[pair.call] : event
        const result = pair?.result !== undefined ? list[pair.result] : undefined
        const callIndex = pair?.call !== undefined ? pair.call : index
        const resultIndex = pair?.result !== undefined ? pair.result : isToolResult(event) ? index : undefined
        item.toolName = toolName(call)
        item.toolId = toolId(call)
        item.input = pick(call, ["input", "arguments", "args"])
        if (!item.input && isToolCall(event)) item.input = pick(event, ["input", "arguments", "args"])
        item.timestamp = timestampOf(call)
        item.turn = turnOf[callIndex] ?? item.turn
        item.step = stepOf[callIndex] ?? item.step
        if (result) {
          item.output = textOf(result)
          item.isError = result.is_error === true || result.isError === true || result.error === true || !!firstString(result, ["error"])
          const resultAt = timestampOf(result)
          item.durationMs = durationOf(result)
            ?? (item.timestamp !== undefined && resultAt !== undefined ? Math.max(0, resultAt - item.timestamp) : undefined)
        }
        if (resultIndex !== undefined && resultIndex !== index) item.id = "t" + callIndex
      }
    } else if (kind === "thinking") {
      item.text = textOf(event) ?? ""
    } else if (kind === "retry") {
      item.text = firstString(event, ["message", "error", "reason"]) ?? ""
      item.attempt = firstNumber(event, ["attempt", "retry", "index"])
      item.maxAttempts = firstNumber(event, ["max", "max_attempts", "maxAttempts", "total"])
      const waitMs = firstNumber(event, ["wait_ms", "waitMs"])
      const wait = firstNumber(event, ["wait"])
      item.waitMs = waitMs ?? (wait !== undefined ? wait * 1000 : undefined)
    } else if (kind === "compact") {
      item.text = firstString(event, ["summary", "message", "trigger"])
      item.status = firstString(event, ["trigger", "status"])
      if (event.type === "compact_start") {
        item.text = "开始压缩上下文"
        measuredSummary = false
      } else if (event.type === "compact_skipped") {
        item.text = "提前压缩未完成，继续使用原历史"
        measuredSummary = false
      } else {
        afterCompact = true
        previousMain = undefined
        // The report repeats usage and duration already counted by the
        // summary request(s). Preserve the report itself for inspection.
        if (measuredSummary) {
          item.usage = undefined
          item.durationMs = undefined
        }
        measuredSummary = false
        if (typeof event.before === "number" && typeof event.after === "number")
          item.text = "压缩完成 · " + formatTokens(event.before) + " → " + formatTokens(event.after) + " token"
      }
    } else if (kind === "subagent") {
      if (!item.model) item.model = firstString(event, ["model"])
      item.label = firstString(event, ["label", "name", "id"])
      item.status = firstString(event, ["status", "state"])
      item.text = firstString(event, ["description", "preview", "report", "message", "text"])
        ?? (event.input !== undefined ? summarizeInput(event.input) : undefined)
    } else {
      item.text = textOf(event) ?? formatValue(event, 200)
      item.status = firstString(event, ["status"])
      item.label = firstString(event, ["label", "name"])
    }
    items.push(item)
  })

  const groups = groupItems(items)
  const summary: TrajectorySummary = {
    requests: items.filter(item => item.kind === "request").length,
    toolCalls: items.filter(item => item.kind === "tool").length,
    errors: items.filter(item =>
      ((item.kind === "tool" || item.kind === "request") && item.isError) || item.type.toLowerCase() === "error").length,
    retries: items.filter(item => item.kind === "retry").length,
    compactions: items.filter(item => item.kind === "compact" && !["compact_start", "compact_skipped"].includes(item.type)).length,
    subagents: items.filter(item => item.kind === "subagent").length,
    usage: items.reduce<TrajectoryUsage | undefined>((sum, item) => mergeUsage(sum, item.usage), undefined),
  }
  const timestamps = items.map(item => item.timestamp).filter((value): value is number => value !== undefined)
  if (timestamps.length > 1) {
    const first = Math.min(...timestamps)
    const last = Math.max(...timestamps)
    if (last > first) summary.durationMs = last - first
  }
  return { items, groups, summary }
}

export function groupItems(items: TrajectoryItem[]): TrajectoryGroup[] {
  const groups: TrajectoryGroup[] = []
  for (const item of items) {
    let group = groups[groups.length - 1]
    if (!group || group.turn !== item.turn || group.step !== item.step) {
      group = { key: item.turn + ":" + item.step, turn: item.turn, step: item.step, items: [] }
      groups.push(group)
    }
    group.items.push(item)
  }
  for (const group of groups) {
    group.usage = group.items.reduce<TrajectoryUsage | undefined>((sum, item) => mergeUsage(sum, item.usage), undefined)
    const elapsed = group.items.flatMap(item => typeof item.raw.round_elapsed_ms === "number" ? [item.raw.round_elapsed_ms] : [])
    if (elapsed.length) {
      group.durationMs = Math.max(...elapsed)
      continue
    }
    const durations = group.items.map(item => item.durationMs).filter((value): value is number => value !== undefined)
    if (durations.length) group.durationMs = durations.reduce((a, b) => a + b, 0)
  }
  return groups
}

function haystack(item: TrajectoryItem): string {
  return [
    item.type, item.kind, item.text, item.model, item.toolName, item.toolId,
    item.status, item.label, summarizeInput(item.input, 400),
    item.output ? clip(item.output, 400) : "",
  ].filter(Boolean).join(" ").toLowerCase()
}

/** Filter by event kind and free text, then regroup the survivors. */
export function filterTrajectory(items: TrajectoryItem[], filter: TrajectoryFilter): { items: TrajectoryItem[]; groups: TrajectoryGroup[] } {
  const query = filter.query.trim().toLowerCase()
  const kinds = filter.kinds.length ? new Set(filter.kinds) : undefined
  const matched = items.filter(item => {
    if (kinds && !kinds.has(item.kind)) return false
    return !query || haystack(item).includes(query)
  })
  return { items: matched, groups: groupItems(matched) }
}

export const KIND_LABELS: Record<TrajectoryKind, string> = {
  user: "用户消息",
  assistant: "回复",
  request: "模型请求",
  tool: "工具调用",
  thinking: "思考",
  retry: "重试",
  compact: "压缩",
  subagent: "子代理",
  note: "事件",
  other: "其他",
}

// Preserve the raw export. Only the reading view coalesces streaming chunks.
export function readingRows(events: TrajectoryRaw[]): TrajectoryItem[] {
  const rows: TrajectoryRaw[] = []
  let turn = 0, step = 0
  let fragment: TrajectoryRaw | undefined
  let request: TrajectoryRaw | undefined
  const noise = new Set(["request_progress", "queue", "status", "context", "waiting_tasks", "turn_changes", "done"])
  for (const event of events) {
    if (!event || typeof event !== "object" || typeof event.type !== "string") continue
    if (noise.has(event.type)) continue
    if (event.type === "user" || event.type === "wake") {
      turn++
      step = 0
    }
    if (event.type === "round_model" || event.type === "round_tools") {
      if (request) request[event.type] = event
      continue
    }
    if (event.type === "round_start") {
      request = undefined
      step++
      fragment = undefined
      continue
    }
    if (event.type === "text" || event.type === "thinking") {
      if (fragment?.type === event.type) {
        fragment.text = String(fragment.text ?? "") + String(event.text ?? "")
        continue
      }
    }
    fragment = undefined
    if (event.type === "thinking_end" || event.type === "text_end") continue
    const row = { ...event, turn: Math.max(1, turn), step }
    if (event.type === "text" || event.type === "thinking") fragment = row
    if (event.type === "request") request = row
    rows.push(row)
  }
  const { items } = buildTrajectory(rows)
  return items.filter(item => {
    if (item.kind === "thinking" && (!item.text?.trim() || item.text.trim() === "The chain of thought has been cleared.")) return false
    if (item.type === "error") item.isError = true
    if (item.type === "wake") item.text = "收到后台任务通知，继续处理"
    if (item.type === "cancelled") item.text = "已停止"
    if (item.kind === "other" || item.kind === "note" && item.text?.startsWith('{"type":')) return false
    return true
  })
}
