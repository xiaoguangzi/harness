import assert from "node:assert/strict"
import { test } from "node:test"
import { enqueue } from "../apps/web/src/streamQueue.ts"

function run(events) {
  const pending = []
  const delta = { kind: "" }
  const results = events.map(event => enqueue(pending, event, delta))
  return { pending, results }
}

test("Adjacent text and thinking deltas merge; anything between them keeps order", () => {
  const { pending, results } = run([
    { type: "text", text: "第一段" },
    { type: "text", text: "继续" },
    { type: "tool_call", id: "a", name: "read", input: {} },
    { type: "text", text: "结果" },
    { type: "text", text: "说明" },
  ])
  assert.deepEqual(pending, [
    { type: "text", text: "第一段继续" },
    { type: "tool_call", id: "a", name: "read", input: {} },
    { type: "text", text: "结果说明" },
  ])
  // The first delta of a run shows at once, later ones follow the visual update.
  assert.deepEqual(results, ["now", "later", "now", "now", "later"])

  const thinking = run([
    { type: "thinking", text: "先想" },
    { type: "thinking", text: "一下" },
    { type: "thinking", text: "结论", complete: true },
    { type: "thinking", text: "再想", complete: true },
  ])
  assert.deepEqual(thinking.pending, [
    { type: "thinking", text: "先想一下" },
    { type: "thinking", text: "结论", complete: true },
    { type: "thinking", text: "再想", complete: true },
  ])
  assert.deepEqual(thinking.results, ["now", "later", "later", "later"])
})

test("Decisions, tools and endings flush at once; runtime progress never enters the transcript", () => {
  const { pending, results } = run([
    { type: "runtime", runtime: { v: 1 } },
    { type: "request_progress", phase: "streaming", received_bytes: 10, at: 1 },
    { type: "context", used_tokens: 1, context_window_size: 10, used_percentage: 10 },
    { type: "status", status: "running", model: "m" },
    { type: "queue", waiting: 0 },
    { type: "permission", id: 1, tool: "write", input: {}, reason: "ask" },
    { type: "user_question", id: 2, request: { question: "?", options: [] } },
    { type: "user", text: "继续" },
    { type: "cancelled" },
    { type: "done" },
  ])
  assert.deepEqual(pending.map(item => item.type), ["permission", "user_question", "user", "cancelled", "done"])
  assert.deepEqual(results, ["skip", "skip", "skip", "skip", "skip", "now", "now", "now", "now", "now"])
})

test("A delta after text_end starts a new run instead of extending the old one", () => {
  const { pending, results } = run([
    { type: "text", text: "答" },
    { type: "text", text: "案" },
    { type: "text_end" },
    { type: "text", text: "附录" },
  ])
  assert.deepEqual(pending, [{ type: "text", text: "答案" }, { type: "text_end" }, { type: "text", text: "附录" }])
  assert.deepEqual(results, ["now", "later", "now", "now"])
})
