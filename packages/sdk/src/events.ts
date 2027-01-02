// Canonical wire events for the task stream (SSE /api/tasks/:id/events) and
// the one-shot stream-json output. Rust mirrors these in
// crates/core/src/protocol.rs; keep the two in step when adding event types.

import type { Artifact, TurnFile } from "./workspace"
import type { RuntimeSnapshot, RuntimeWait } from "./client"

export type ContextUsage = { used_tokens: number; context_window_size: number; used_percentage: number }
/** Token totals across every model a task and its subagents used. */
export type TokenUsage = {
  requests: number
  input_tokens: number; output_tokens: number
  cache_read_tokens: number; cache_write_tokens: number
  /** Images sent (user uploads + tool previews), media Base64 bytes and cumulative transfer. */
  images?: number; user_images?: number; tool_images?: number
  media_bytes?: number; wire_bytes?: number
}
export type Question = { question: string; options: { label: string; description: string }[] }
export type MediaBlock = {
  type: "image" | "document"; title?: string
  source?: { type: string; media_type?: string; data?: string }
}

export type TaskEvent =
  | { type: "reset" }
  | { type: "rewind"; turn: number; prompt: string }
  | { type: "resumed" }
  | { type: "user"; text: string; attachments?: string[]; warnings?: string[]; images?: MediaBlock[]; turn?: number; at?: number }
  | { type: "queue"; waiting: number }
  | { type: "text"; text: string }
  | { type: "text_end"; at?: number }
  | { type: "note"; text: string }
  | { type: "thinking"; text: string; complete?: boolean }
  | { type: "thinking_end"; elapsed_seconds: number }
  | { type: "tool_call"; name: string; id?: string; parent?: string; input: unknown; at?: number; round?: number; step?: number }
  | { type: "tool_result"; name: string; id?: string; parent?: string; content: string; is_error: boolean; images?: MediaBlock[]; at?: number; duration_ms?: number; round?: number; step?: number }
  | { type: "hook"; message: string }
  | { type: "error" | "cancelled" | "done"; message?: string; elapsed_seconds?: number }
  | { type: "status"; status: "idle" | "running" | "waiting" | "error" | "cancelled"; model: string; active?: boolean; started?: number; elapsed?: number; wait?: RuntimeWait | null; runtime?: RuntimeSnapshot }
  | { type: "runtime"; runtime: RuntimeSnapshot; wait?: RuntimeWait | null }
  | ({ type: "context" } & ContextUsage)
  | { type: "compact_start" }
  | { type: "compact_skipped"; round?: number }
  | {
      type: "compact"; before: number; after: number; trigger?: "manual" | "auto"
      duration_ms?: number; overflow_retries?: number
      usage?: { input_tokens: number; cache_read_tokens: number; cache_write_tokens: number; output_tokens: number } | null
    }
  | { type: "retry"; message: string; attempt: number; max: number; wait?: number; wait_ms?: number }
  | { type: "permission"; id: number; tool: string; input: unknown; reason: string; suggestion?: string; agent?: string | null }
  | { type: "permission_answered"; id: number; answer?: string }
  | { type: "user_question"; id: number; request: Question; agent?: string | null }
  | { type: "user_question_answered"; id: number; status?: string; answer?: string | null }
  | { type: "subagent_status"; report?: string; is_error?: boolean; [key: string]: unknown }
  | { type: "subagent"; id: string; label: string; tool: string; input: unknown }
  | { type: "request_progress"; phase: string; received_bytes: number; at: number }
  | { type: "request"; request: number; model: string; at: number; duration_ms: number; ttft_ms?: number; ok: boolean; error?: string; [key: string]: unknown }
  | { type: "waiting" | "waiting_tasks" | "wake"; pending_tasks?: number; task_ids?: string[] }
  | { type: "model" | "effort" | "subagent_model" | "browser_mode" | "permission_mode"; [key: string]: unknown }
  | { type: "advisor"; model: string }
  | { type: "advisor_result"; status?: string; advice?: string; summary?: string; ok?: boolean }
  | { type: "advisor_refused"; message: string }
  | { type: "turn_changes"; turn: string; files: TurnFile[] }
  | { type: "browser.activity"; action: "handoff" }
  | { type: "browser.activity"; action: "open" | "focus"; tab: string; visible: boolean }
  | { type: "artifact.published"; artifact: Artifact }
