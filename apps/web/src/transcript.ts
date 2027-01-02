import type { MediaBlock, TaskEvent } from "@harness/sdk"

export type Step = {
  name: string; id?: string; parent?: string; input: unknown; output?: string
  failed?: boolean; interrupted?: boolean; images?: MediaBlock[]; durationMs?: number; round?: number
  // A provider may reuse ids after a call finishes. Distinguish occurrences
  // within each tools row, retaining the original wire id for matching.
  key?: string; parentKey?: string
}

// A code script's calls run under the call that ran the script. Fold them
// under that parent, so the panel lists them in the script's detail instead
// of as unrelated rows.
export function toolTree(steps: Step[]) {
  const ids = new Set(steps.map(step => step.key ?? step.id).filter((id): id is string => !!id))
  const children = new Map<string, Step[]>()
  const roots: Step[] = []
  for (const step of steps) {
    const parent = step.parentKey ?? step.parent
    if (parent && parent !== (step.key ?? step.id) && ids.has(parent)) {
      const list = children.get(parent) ?? []
      list.push(step)
      children.set(parent, list)
    } else {
      roots.push(step)
    }
  }
  return { roots, children }
}

/**
 * Counts what was actually done, each call once. A script that called tools
 * is only their wrapper: it counts through them, and as a failure of its own
 * when none of them failed. A script without calls counts as one.
 */
export function traceCounts(rows: Row[]) {
  const counts = { calls: 0, failures: 0, pending: 0, interrupted: 0 }
  const add = (step: Step) => {
    counts.calls++
    if (step.failed) counts.failures++
    else if (step.interrupted) counts.interrupted++
    else if (step.output === undefined) counts.pending++
  }
  for (const row of rows) {
    if (row.type !== "tools") continue
    const { roots, children } = toolTree(row.steps)
    for (const root of roots) {
      const nested = children.get(root.key ?? root.id ?? "")
      if (!nested) { add(root); continue }
      nested.forEach(add)
      if (root.failed && !nested.some(step => step.failed)) counts.failures++
    }
  }
  return counts
}

type Content =
  | { type: "text"; text: string; at?: number }
  | { type: "note" | "error"; text: string }
  | { type: "tools"; steps: Step[] }
  | { type: "thinking"; text: string; streaming: boolean; startedAt: number; elapsed?: number }
  | Extract<TaskEvent, { type: "user" | "permission" | "user_question" | "turn_changes" | "artifact.published" }>
// Keys are unique across resets: a reset starts a new generation, so React
// never reuses a component (and its open state) from a discarded transcript.
// `forkTurn` is set for display only, on the final reply of a finished turn:
// the prompt it answers, or null when it ends the whole conversation.
export type Row = Content & { key: string; forkTurn?: number | null }
export function rowKey(generation: number, index: number) { return `${generation}:${index}` }

export type Transcript = { rows: Row[]; streaming: boolean; next: number; generation: number }
export const empty: Transcript = { rows: [], streaming: false, next: 0, generation: 0 }

export type Trace = { type: "trace"; key: string; rows: Row[]; live: boolean }
export type Item = Row | Trace

export type TurnRange = {
  /** First row of the turn, always a user row except before the first prompt. */
  start: number
  /** One past the turn's last row. */
  end: number
  /** Fork position offered by the turn's final reply; undefined when it cannot be forked. */
  fork?: number | null
  /** The last turn of a running transcript owns the live activity group. */
  live: boolean
}

// Only the server's numbers say where a conversation can be cut. A message
// sent mid-turn has none and may belong to the running prompt, so a reply
// gets its turn from the next numbered prompt rather than by counting.
export function turns(rows: Row[], running: boolean): TurnRange[] {
  const starts = [0]
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index]
    if (row.type === "user" && row.turn != null && index > starts[starts.length - 1]) starts.push(index)
  }
  const turns: TurnRange[] = []
  let turn = -1
  for (let index = 0; index < starts.length; index++) {
    const start = starts[index]
    if (start >= rows.length) break
    const end = index + 1 < starts.length ? starts[index + 1] : rows.length
    const first = rows[start]
    const numbered = first.type === "user" && first.turn != null ? first.turn : null
    // A failed prompt's retry reuses its number; nothing was completed.
    if (numbered != null) turn = numbered
    let fork: number | null | undefined
    if (index + 1 === starts.length) fork = running ? undefined : null
    else {
      const next = rows[starts[index + 1]]
      const nextTurn = next.type === "user" && next.turn != null ? next.turn : null
      if (nextTurn != null && nextTurn > Math.max(turn, 0)) fork = nextTurn - 1
    }
    turns.push({ start, end, fork, live: running && end === rows.length })
  }
  return turns
}

// Display grouping for rows[start..end): rows between prompts form one turn,
// with activity folded into a single trace group and reply once at its end.
export function turnItems(rows: Row[], start: number, end: number, live: boolean): { items: Item[]; reply: number } {
  const items: Item[] = []
  let reply = -1
  while (start < end) {
    const user = rows[start]
    if (user.type === "user") {
      start++
      items.push(user)
    }
    let stop = start
    let lastAction = -1
    let lastText = -1
    while (stop < end && rows[stop].type !== "user") {
      const row = rows[stop]
      if (row.type === "thinking" || row.type === "tools") lastAction = stop
      if (row.type === "text") lastText = stop
      stop++
    }
    // Work after the last text means that text was not the turn's reply.
    if (lastAction > lastText) reply = -1
    // Standalone command output and terminal notices (e.g. cancellation)
    // stay visible, as do warnings and pending decisions anywhere in the turn.
    let trace: Trace | undefined
    const finished = live && stop === end
    const artifacts: Row[] = []
    for (let i = start; i < stop; i++) {
      const item = rows[i]
      // A published artifact belongs to the turn that produced it and stays
      // at the bottom of that turn, after its final reply.
      if (item.type === "artifact.published") {
        artifacts.push(item)
        continue
      }
      const activity = item.type === "thinking" || item.type === "tools" ||
        (item.type === "text" && i < lastAction) ||
        (item.type === "note" && i < Math.max(lastAction, lastText))
      if (!activity) {
        if (i === lastText) reply = items.length
        items.push(item)
        continue
      }
      if (!trace) {
        trace = { type: "trace", key: item.key, rows: [], live: finished }
        items.push(trace)
      }
      trace.rows.push(item)
    }
    items.push(...artifacts)
    start = stop
  }
  return { items, reply }
}

// Group only for display. A saved session has user boundaries but no "done"
// events, and the last reply can span several consecutive text blocks.
export function conversationRows(rows: Row[], running: boolean) {
  const items: Item[] = []
  for (const turn of turns(rows, running)) {
    const grouped = turnItems(rows, turn.start, turn.end, turn.live)
    for (let index = 0; index < grouped.items.length; index++) {
      const item = grouped.items[index]
      items.push(index === grouped.reply && turn.fork !== undefined ? { ...(item as Row), forkTurn: turn.fork } : item)
    }
  }
  return items
}

// Do not let the next turn's running state restart an abandoned spinner.
function finish(state: Transcript): Transcript {
  const rows = state.rows.map(row => {
    if (row.type !== "tools" || !row.steps.some(step => step.output === undefined && !step.interrupted)) return row
    return { ...row, steps: row.steps.map(step => step.output === undefined ? { ...step, interrupted: true } : step) }
  })
  return { ...state, rows, streaming: false }
}

// Keep keys stable across approval removal, parallel results and stream replay.
// Consecutive tools share one row. A message or live decision always has its own place.
function closeThinking(state: Transcript, elapsed?: number): Transcript {
  const last = state.rows.at(-1)
  if (last?.type !== "thinking" || !last.streaming) return state
  const seconds = elapsed ?? Math.max(0, (Date.now() - last.startedAt) / 1000)
  return { ...state, rows: state.rows.with(-1, { ...last, streaming: false, elapsed: seconds }) }
}

export function append(state: Transcript, event: TaskEvent): Transcript {
  // A reset starts a new key generation so React never reuses rows from the discarded transcript.
  if (event.type === "reset") return { rows: [], streaming: false, next: 0, generation: state.generation + 1 }
  if (event.type === "thinking") {
    if (!event.text) return state
    const { rows, next } = state
    const last = rows.at(-1)
    if (!event.complete && last?.type === "thinking" && last.streaming) {
      return { ...state, rows: rows.with(-1, { ...last, text: last.text + event.text }) }
    }
    if (event.complete && last?.type === "thinking" && !last.streaming) {
      return { ...state, rows: rows.with(-1, { ...last, text: last.text + "\n\n" + event.text }) }
    }
    return {
      ...state,
      rows: [...rows, { type: "thinking", text: event.text, streaming: !event.complete, startedAt: Date.now(), key: rowKey(state.generation, next) }],
      streaming: false, next: next + 1,
    }
  }
  if (event.type === "thinking_end") return closeThinking(state, event.elapsed_seconds)
  // A reply, tool call or turn end finishes whatever reasoning was streaming.
  if (["text", "text_end", "tool_call", "note", "permission", "user_question", "user", "hook", "error", "cancelled", "compact", "retry", "turn_changes", "artifact.published", "done"].includes(event.type)
    && (event.type !== "text" || !!event.text)) {
    state = closeThinking(state)
  }
  const { rows, next } = state
  const last = rows.at(-1)
  const add = (row: Content): Transcript => ({
    ...state, rows: [...rows, { ...row, key: rowKey(state.generation, next) }], streaming: row.type === "text", next: next + 1,
  })
  switch (event.type) {
    case "text": {
      if (!event.text) return state
      if (state.streaming && last?.type === "text") {
        return { ...state, rows: rows.with(-1, { ...last, text: last.text + event.text }) }
      }
      return add(event)
    }
    case "user": {
      const result = add(event as Extract<TaskEvent, { type: "user" }>)
      for (const text of event.warnings || []) result.rows.push({ type: "error", text, key: rowKey(result.generation, result.next++) })
      return result
    }
    case "turn_changes": case "artifact.published": case "note": case "permission": case "user_question": return add(event)
    case "text_end": {
      if (!state.streaming) return state
      return { ...state, streaming: false, rows: event.at != null && last?.type === "text" ? rows.with(-1, { ...last, at: event.at }) : rows }
    }
    case "done": return finish(state)
    case "tool_call": {
      // A question, progress message, artifact or even user steering may
      // intervene between a script and its calls. Keep the whole operation
      // on the original row, including old code_N events without a parent.
      const legacy = !event.parent && /^code_\d+$/.test(event.id ?? "") && event.name !== "code"
      let owner: Step | undefined
      let rowIndex = rows.length - 1
      if (event.parent || legacy) {
        for (let i = rowIndex; i >= 0; i--) {
          const row = rows[i]
          if (row.type !== "tools") continue
          owner = row.steps.findLast(step => !step.parent && step.output === undefined && !step.interrupted &&
            (event.parent ? step.id === event.parent : step.name === "code"))
          if (owner) { rowIndex = i; break }
        }
      }
      const row = rows[rowIndex]
      const parent = owner?.id || event.parent || undefined
      const step: Step = { id: event.id || undefined, parent, parentKey: owner?.key, name: event.name, input: event.input, round: event.round }
      if (row?.type !== "tools") return add({ type: "tools", steps: [step] })
      if (step.id) {
        const reused = row.steps.findLast(existing => existing.id === step.id)
        if (reused && reused.name === step.name && reused.parent === parent && reused.output === undefined &&
          !reused.interrupted && reused.round === step.round) return state
        if (reused) step.key = step.id + "#" + row.steps.length
      }
      return { ...state, rows: rows.with(rowIndex, { ...row, steps: [...row.steps, step] }) }
    }
    case "tool_result": {
      // Named ids match the active occurrence. Without an id the original
      // invocation order wins, even across multiple tools rows.
      const id = event.id || undefined
      for (let n = 0; n < rows.length; n++) {
        const i = id ? rows.length - 1 - n : n
        const row = rows[i]
        if (row.type !== "tools") continue
        const index = row.steps.findIndex(step => step.name === event.name && step.output === undefined && !step.interrupted &&
          (!id || step.id === id) && (!event.parent || step.parent === event.parent) &&
          (event.round == null || step.round == null || step.round === event.round))
        if (index < 0) continue
        const steps = row.steps.with(index, {
          ...row.steps[index], output: event.content, failed: event.is_error, images: event.images, durationMs: event.duration_ms,
        })
        return { ...state, rows: rows.with(i, { ...row, steps }) }
      }
      return state
    }
    case "user_question_answered": case "permission_answered": {
      const type = event.type === "permission_answered" ? "permission" : "user_question"
      return { ...state, rows: rows.filter(row => !(row.type === type && row.id === event.id)) }
    }
    case "hook": return add({ type: "error", text: event.message })
    case "error": return finish(add({ type: "error", text: event.message ?? "" }))
    case "cancelled": return finish(add({ type: "note", text: "已停止" }))
    case "compact": {
      const num = (value: unknown) => typeof value === "number" && Number.isFinite(value) ? value : 0
      const before = num(event.before), after = num(event.after)
      const parts = [`上下文已压缩，${before.toLocaleString()} → ${after.toLocaleString()} tokens`]
      if (event.usage) {
        const input = num(event.usage.input_tokens), cached = num(event.usage.cache_read_tokens), output = num(event.usage.output_tokens)
        parts.push(`摘要输入 ${input.toLocaleString()}，缓存命中 ${cached.toLocaleString()}` +
          (input > 0 ? `（${(100 * cached / input).toFixed(1)}%）` : "") + `，输出 ${output.toLocaleString()}`)
      }
      if (event.duration_ms != null) parts.push(`${(event.duration_ms / 1000).toFixed(1)} 秒`)
      if (event.overflow_retries) parts.push(`超长重试 ${event.overflow_retries} 次`)
      return add({ type: "note", text: parts.join(" · ") })
    }
    case "retry": {
      // What streamed before the retry is void: drop the unfinished reply so
      // the next attempt does not append to it, and close any reasoning.
      const closed = closeThinking(state)
      const rows2 = closed.rows.at(-1)?.type === "text" && closed.streaming ? closed.rows.slice(0, -1) : closed.rows
      const base = { ...closed, rows: rows2, streaming: false }
      return { ...base, rows: [...base.rows, { type: "note", text: `模型请求暂未完成，将在 ${event.wait} 秒后重试（${event.attempt}/${event.max}）。${event.message}`, key: rowKey(base.generation, base.next) }], next: base.next + 1 }
    }
    // Subagents progress in the sidebar; the main transcript stays theirs only
    // while a decision or a tool call needs the user.
    case "subagent_status": return state
    default: return state
  }
}

export function reduceEvents(state: Transcript, events: TaskEvent[]) {
  return events.reduce(append, state)
}
