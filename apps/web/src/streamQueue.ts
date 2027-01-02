import type { TaskEvent } from "@harness/sdk"

// Events the transcript reducer renders. Anything else (runtime statistics,
// request progress, context usage, subagent and browser side channels) is
// applied by the caller and never enters the transcript queue.
const transcript = new Set([
  "reset", "user", "text", "text_end", "thinking", "thinking_end", "tool_call", "tool_result",
  "note", "hook", "permission", "permission_answered", "user_question", "user_question_answered",
  "cancelled", "error", "done", "compact", "retry", "turn_changes", "artifact.published",
])

// Events that must show at once: a prompt or decision (the user is waiting on
// it), the start or end of a tool call, and every ending. They also drain the
// queued text before them, so nothing is reordered.
const immediate = new Set([
  "reset", "user", "permission", "permission_answered", "user_question", "user_question_answered",
  "tool_call", "tool_result", "text_end", "thinking_end", "cancelled", "error", "done",
  "compact", "retry", "note", "hook", "turn_changes", "artifact.published",
])

/** Which kind of incremental delta is currently being received. */
export type Delta = { kind: "" | "text" | "thinking" }

/** How the caller should treat an event once it is queued. */
export type Queued = "skip" | "later" | "now"

/**
 * Append one event to the transcript queue in arrival order.
 *
 * Only semantically equal neighbours merge: adjacent text deltas become one
 * text, and adjacent incomplete thinking deltas become one thinking. Text on
 * either side of a tool call, note or decision is never joined, because the
 * reducer places rows between them.
 *
 * The first delta of a run returns "now" so the first words appear without
 * waiting for the next frame; later deltas of the same run return "later" and
 * follow the visual update cadence. Boundary events return "now" and end the
 * run.
 */
export function enqueue(pending: TaskEvent[], event: TaskEvent, delta: Delta): Queued {
  if (!transcript.has(event.type)) return "skip"
  const tail = pending.at(-1)
  if (event.type === "text" && tail?.type === "text") {
    pending[pending.length - 1] = { ...tail, text: tail.text + event.text }
  } else if (event.type === "thinking" && !event.complete && tail?.type === "thinking" && !tail.complete) {
    pending[pending.length - 1] = { ...tail, text: tail.text + event.text }
  } else {
    pending.push(event)
  }
  const streaming = event.type === "text" || (event.type === "thinking" && !event.complete)
  if (streaming) {
    if (delta.kind === event.type) return "later"
    delta.kind = event.type
    return "now"
  }
  if (immediate.has(event.type)) {
    delta.kind = ""
    return "now"
  }
  return "later"
}
