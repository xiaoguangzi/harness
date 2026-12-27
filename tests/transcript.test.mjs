import assert from "node:assert/strict"
import { test } from "node:test"
import { conversationRows, empty, reduceEvents, rowKey, toolTree, traceCounts } from "../apps/web/src/transcript.ts"

test("Initial empty transcript and key generation", () => {
  assert.deepEqual(empty, { rows: [], streaming: false, next: 0, generation: 0 })
  const state = reduceEvents(empty, [
    { type: "user", text: "/help" },
    { type: "note", text: "帮助" },
  ])
  assert.equal(state.rows.length, 2)
  assert.equal(state.rows[0].key, rowKey(0, 0))
  assert.equal(state.rows[1].key, rowKey(0, 1))
  assert.deepEqual(conversationRows(state.rows, false).map(item => item.type), ["user", "note"])
})

test("Reset bumps generation so replayed rows never reuse old React keys", () => {
  const before = reduceEvents(empty, [
    { type: "user", text: "旧问题" },
    { type: "thinking", text: "旧思考", complete: true },
    { type: "tool_call", id: "t1", name: "read", input: { path: "a" } },
    { type: "text", text: "旧回答" },
  ])
  const reset = reduceEvents(before, [{ type: "reset" }])
  assert.deepEqual(reset, { rows: [], streaming: false, next: 0, generation: 1 })
  const after = reduceEvents(reset, [
    { type: "user", text: "重放" },
    { type: "text", text: "新回答" },
  ])
  assert.equal(after.generation, 1)
  assert.equal(after.rows[0].key, rowKey(1, 0))
  const oldKeys = new Set(before.rows.map(row => row.key))
  assert.ok(after.rows.every(row => !oldKeys.has(row.key)))
  // Replaying another reset keeps advancing, so a second reconnect cannot collide either.
  const second = reduceEvents(after, [{ type: "reset" }])
  assert.equal(second.generation, 2)
  assert.deepEqual(reduceEvents(second, [{ type: "note", text: "x" }]).rows[0].key, rowKey(2, 0))
})

test("Tool results without ids pair with the oldest unfinished same-name call", () => {
  const state = reduceEvents(empty, [
    { type: "tool_call", name: "read", input: { path: "a" } },
    { type: "tool_call", name: "read", input: { path: "b" } },
    { type: "tool_result", name: "read", content: "first", is_error: false },
    { type: "tool_result", name: "read", content: "second", is_error: false },
  ])
  assert.deepEqual(state.rows[0].steps.map(step => step.output), ["first", "second"])
  assert.deepEqual(state.rows[0].steps.map(step => step.input.path), ["a", "b"])
})

test("Tool results keep exact id pairing when present and fall back to queue order when absent", () => {
  const state = reduceEvents(empty, [
    { type: "tool_call", name: "read", input: { path: "a" } },
    { type: "tool_call", id: "b", name: "read", input: { path: "b" } },
    { type: "tool_result", id: "b", name: "read", content: "by-id", is_error: false },
    { type: "tool_result", name: "read", content: "unnamed", is_error: false },
    { type: "tool_result", id: "missing", name: "read", content: "ignored", is_error: false },
  ])
  assert.deepEqual(state.rows[0].steps.map(step => step.output), ["unnamed", "by-id"])
})

test("Missing-id results only match unfinished same-name calls", () => {
  const state = reduceEvents(empty, [
    { type: "tool_call", id: "a", name: "read", input: { path: "a" } },
    { type: "tool_result", name: "write", content: "wrong-name", is_error: false },
    { type: "tool_result", name: "read", content: "ok", is_error: false },
    { type: "tool_result", name: "read", content: "duplicate", is_error: false },
  ])
  assert.deepEqual(state.rows[0].steps.map(step => step.output), ["ok"])
})

test("Nested code-script calls fold under their parent, which counts through them", () => {
  const { rows } = reduceEvents(empty, [
    { type: "tool_call", id: "call_code", name: "code", input: { description: "probe" } },
    { type: "tool_call", id: "code_1", parent: "call_code", name: "write", input: { path: "a" } },
    { type: "tool_result", id: "code_1", parent: "call_code", name: "write", content: "ok", is_error: false },
    { type: "tool_call", id: "code_2", parent: "call_code", name: "bash", input: { command: "run" } },
    { type: "tool_result", id: "code_2", parent: "call_code", name: "bash", content: "failed", is_error: true },
    { type: "tool_result", id: "call_code", name: "code", content: "script failed", is_error: true },
  ])
  const steps = rows[0].steps
  // The script failed because of the command: one failure, two calls.
  assert.deepEqual(traceCounts(rows), { calls: 2, failures: 1, pending: 0, interrupted: 0 })
  const { roots, children } = toolTree(steps)
  assert.deepEqual(roots.map(step => step.id), ["call_code"])
  assert.deepEqual(children.get("call_code").map(step => step.id), ["code_1", "code_2"])
  assert.equal(roots[0].failed, true)
  assert.equal(roots[0].output, "script failed")
})

test("Legacy code_N calls without a parent attach to the open code call", () => {
  const { rows } = reduceEvents(empty, [
    { type: "tool_call", id: "call_code", name: "code", input: {} },
    { type: "tool_call", id: "code_7", name: "read", input: { path: "a" } },
    { type: "tool_result", id: "code_7", name: "read", content: "ok", is_error: false },
    { type: "tool_result", id: "call_code", name: "code", content: "done", is_error: false },
  ])
  const { roots, children } = toolTree(rows[0].steps)
  assert.equal(roots.length, 1)
  assert.deepEqual(children.get("call_code").map(step => step.id), ["code_7"])
})

test("Duplicate tool_call ids in one batch are ignored", () => {
  const { rows } = reduceEvents(empty, [
    { type: "tool_call", id: "a", name: "read", input: { path: "a" } },
    { type: "tool_call", id: "a", name: "read", input: { path: "a" } },
    { type: "tool_result", id: "a", name: "read", content: "ok", is_error: false },
  ])
  assert.equal(rows[0].steps.length, 1)
  assert.equal(rows[0].steps[0].output, "ok")
})

test("Retry drops unfinished streamed text before the next attempt", () => {
  const state = reduceEvents(empty, [
    { type: "user", text: "hi" },
    { type: "text", text: "半截回答" },
    { type: "retry", message: "rate limited", attempt: 1, max: 3, wait: 2 },
    { type: "text", text: "完整回答" },
    { type: "text_end" },
  ])
  const text = state.rows.filter(row => row.type === "text").map(row => row.text)
  assert.deepEqual(text, ["完整回答"])
  assert.ok(state.rows.some(row => row.type === "note" && row.text.includes("重试")))
})

test("Counts follow calls from running to finished or cut off, across scripts and direct calls", () => {
  const call = (id, name, parent) => ({ type: "tool_call", id, name, parent, input: {} })
  const result = (id, name, parent, is_error = false) => ({ type: "tool_result", id, name, parent, content: "x", is_error })
  const live = reduceEvents(empty, [
    call("d", "read"), result("d", "read"),
    // A script of its own, one that fails after its calls, one still running.
    call("s1", "code"), result("s1", "code"),
    call("s2", "code"), call("a", "read", "s2"), result("a", "read", "s2"), result("s2", "code", undefined, true),
    { type: "text", text: "progress" },
    call("s3", "code"), call("b", "grep", "s3"), result("b", "grep", "s3", true), call("c", "write", "s3"),
  ])
  assert.deepEqual(traceCounts(live.rows), { calls: 5, failures: 2, pending: 1, interrupted: 0 })
  const stopped = reduceEvents(live, [{ type: "cancelled" }])
  assert.deepEqual(traceCounts(stopped.rows), { calls: 5, failures: 2, pending: 0, interrupted: 1 })
})
