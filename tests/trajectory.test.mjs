import assert from "node:assert/strict"
import { test } from "node:test"
import {
  readingRows, buildTrajectory, filterTrajectory, formatDuration, formatTokens, groupItems, kindOf,
  mergeUsage, normalizeUsage, pairTools, summarizeInput,
} from "../apps/web/src/trajectoryModel.ts"

test("kindOf recognizes known event types and falls back to other", () => {
  assert.equal(kindOf({ type: "user" }), "user")
  assert.equal(kindOf({ type: "tool_call" }), "tool")
  assert.equal(kindOf({ type: "tool_result" }), "tool")
  assert.equal(kindOf({ type: "model_request" }), "request")
  assert.equal(kindOf({ type: "request" }), "request")
  assert.equal(kindOf({ type: "thinking" }), "thinking")
  assert.equal(kindOf({ type: "retry" }), "retry")
  assert.equal(kindOf({ type: "compact" }), "compact")
  assert.equal(kindOf({ type: "subagent_status" }), "subagent")
  assert.equal(kindOf({ type: "something_new" }), "other")
})

test("request events expose model, duration, ttft and usage", () => {
  const { items, summary } = buildTrajectory([
    { type: "user", text: "hi" },
    {
      type: "request", request: 1, model: "claude-sonnet", at: 1_700_000_000,
      duration_ms: 1250, ttft_ms: 220, ok: true,
      usage: { input_tokens: 120, output_tokens: 30, cache_read_tokens: 50 },
    },
    { type: "request", request: 2, model: "claude-sonnet", at: 1_700_000_002, duration_ms: 5, ok: false, error: "rate limit" },
  ])
  const ok = items.find(item => item.type === "request" && item.raw.request === 1)
  const failed = items.find(item => item.type === "request" && item.raw.request === 2)
  assert.equal(ok.kind, "request")
  assert.equal(ok.model, "claude-sonnet")
  assert.equal(ok.durationMs, 1250)
  assert.equal(ok.ttftMs, 220)
  assert.equal(ok.usage.input, 120)
  assert.equal(ok.usage.output, 30)
  assert.equal(ok.usage.cacheRead, 50)
  assert.equal(failed.isError, true)
  assert.equal(failed.text, "rate limit")
  assert.equal(summary.requests, 2)
  assert.equal(summary.errors, 1)
})

test("usage normalization accepts snake_case and camelCase and sums cleanly", () => {
  assert.deepEqual(normalizeUsage({ input_tokens: 10, output_tokens: 5 }), { input: 10, output: 5, cacheRead: undefined, cacheWrite: undefined })
  assert.deepEqual(normalizeUsage({ inputTokens: 3, cache_read_tokens: 7 }), { input: 3, output: undefined, cacheRead: 7, cacheWrite: undefined })
  assert.equal(normalizeUsage({ unrelated: 1 }), undefined)
  assert.equal(mergeUsage(undefined, undefined), undefined)
  assert.deepEqual(mergeUsage({ input: 10, cacheRead: 2 }, { output: 5 }), { input: 10, output: 5, cacheRead: 2, cacheWrite: undefined })
  assert.deepEqual(mergeUsage({ input: 1, output: 2 }, { input: 3, cacheWrite: 4 }), { input: 4, output: 2, cacheRead: undefined, cacheWrite: 4 })
})

test("buildTrajectory groups by turn and step, merging tool results into calls", () => {
  const { items, groups, summary } = buildTrajectory([
    { type: "user", text: "hello" },
    { type: "model_request", model: "claude", usage: { input_tokens: 100, output_tokens: 20 }, duration_ms: 500, ttft_ms: 120 },
    { type: "thinking", text: "hmm" },
    { type: "tool_call", id: "c1", name: "read", input: { path: "a.ts" } },
    { type: "tool_result", id: "c1", name: "read", content: "file body", is_error: false },
    { type: "model_request", model: "claude", usage: { input_tokens: 110, output_tokens: 30 } },
    { type: "text", text: "done" },
    { type: "user", text: "next" },
    { type: "retry", attempt: 1, max: 3, wait_ms: 2000, message: "rate limited" },
    { type: "compact", trigger: "auto", summary: "kept plan" },
    { type: "subagent_status", id: "s1", label: "explore", status: "running" },
  ])
  assert.equal(items.length, 10)
  assert.equal(items.filter(item => item.kind === "tool").length, 1)
  const tool = items.find(item => item.kind === "tool")
  assert.equal(tool.toolName, "read")
  assert.equal(tool.output, "file body")
  assert.equal(tool.input.path, "a.ts")
  assert.equal(groups.length, 4)
  assert.deepEqual(groups.map(group => [group.turn, group.step]), [[1, 0], [1, 1], [1, 2], [2, 0]])
  assert.equal(summary.requests, 2)
  assert.equal(summary.toolCalls, 1)
  assert.equal(summary.retries, 1)
  assert.equal(summary.compactions, 1)
  assert.equal(summary.subagents, 1)
  assert.equal(summary.usage.input, 210)
  assert.equal(summary.usage.output, 50)
})

test("pairTools matches by id then by name and turn regardless of order", () => {
  const events = [
    { type: "tool_call", name: "read", input: { path: "a" } },
    { type: "tool_call", id: "b", name: "read", input: { path: "b" } },
    { type: "tool_result", id: "b", name: "read", content: "by-id" },
    { type: "tool_result", name: "read", content: "by-order" },
    { type: "tool_result", id: "missing", name: "read", content: "orphan" },
  ]
  const pairs = pairTools(events, [0, 0, 0, 0, 0])
  assert.equal(pairs.get(0).result, 3)
  assert.equal(pairs.get(3).call, 0)
  assert.equal(pairs.get(1).result, 2)
  assert.equal(pairs.get(2).call, 1)
  assert.equal(pairs.get(4), undefined)
})

test("tool duration falls back to result minus call timestamps", () => {
  const { items } = buildTrajectory([
    { type: "user", text: "go" },
    { type: "tool_call", name: "bash", input: { command: "ls" }, at: 1_700_000_000 },
    { type: "tool_result", name: "bash", content: "ok", at: 1_700_000_001.5 },
  ])
  const tool = items.find(item => item.kind === "tool")
  assert.equal(tool.durationMs, 1500)
})

test("filterTrajectory matches text across fields and by kind", () => {
  const { items } = buildTrajectory([
    { type: "user", text: "Fix login bug" },
    { type: "model_request", model: "claude-sonnet" },
    { type: "tool_call", name: "bash", input: { command: "pnpm test" } },
    { type: "tool_result", name: "bash", content: "all green" },
  ])
  assert.equal(filterTrajectory(items, { query: "pnpm", kinds: [] }).items.length, 1)
  assert.equal(filterTrajectory(items, { query: "claude", kinds: [] }).items.length, 1)
  assert.equal(filterTrajectory(items, { query: "", kinds: ["tool"] }).items.length, 1)
  assert.equal(filterTrajectory(items, { query: "green", kinds: ["tool"] }).items.length, 1)
  assert.equal(filterTrajectory(items, { query: "nope", kinds: [] }).items.length, 0)
})

test("groupItems attaches usage and durations to groups", () => {
  const { items } = buildTrajectory([
    { type: "user", text: "x" },
    { type: "model_request", usage: { input_tokens: 5 }, duration_ms: 100 },
  ])
  const groups = groupItems(items)
  assert.equal(groups.length, 2)
  assert.equal(groups[1].usage.input, 5)
  assert.equal(groups[1].durationMs, 100)
})

test("summarizeInput prefers common fields and clips long values", () => {
  assert.equal(summarizeInput({ path: "src/a.ts", content: "..." }), "src/a.ts")
  assert.equal(summarizeInput({ command: "echo " + "x".repeat(300) }).length, 120)
  assert.equal(summarizeInput("plain"), "plain")
  assert.equal(summarizeInput(undefined), "")
})

test("formatters degrade gracefully on missing values", () => {
  assert.equal(formatTokens(undefined), "")
  assert.equal(formatTokens(999), "999")
  assert.equal(formatTokens(1500), "1.5K")
  assert.equal(formatTokens(2_000_000), "2M")
  assert.equal(formatDuration(undefined), "")
  assert.equal(formatDuration(500), "500 ms")
  assert.equal(formatDuration(1500), "1.5 s")
  assert.equal(formatDuration(65_000), "1 分 5 秒")
})

test("reading view joins stream chunks, hides progress and retains timing details", () => {
  const raw = [
    { type: "user", turn: 0, text: "问题" }, { type: "round_start" },
    { type: "thinking", text: "The chain of thought has been cleared." },
    { type: "text", text: "回" }, { type: "request_progress" }, { type: "text", text: "答" },
    { type: "request", duration_ms: 10 }, { type: "round_tools", tools_ms: 9 },
    { type: "done" }, { type: "status" },
  ]
  const rows = readingRows(raw)
  assert.deepEqual(rows.map(i => i.kind), ["user", "assistant", "request"])
  assert.equal(rows[0].turn, 1)
  assert.equal(rows[1].text, "回答")
  assert.equal(rows[2].raw.round_tools.tools_ms, 9)
  assert.equal(raw[3].text, "回")
})

test("compaction distinguishes failed summaries from a new history without counting usage twice", () => {
  const usage = { input_tokens: 154301, cache_read_tokens: 0, output_tokens: 16384 }
  const request = { type: "request", purpose: "main", model: "local/deepseek", system_bytes: 10844 }
  const summary = { ...request, purpose: "compact", usage }
  const { items, summary: totals } = buildTrajectory([
    request, { type: "compact_start" },
    { ...summary, system_bytes: 7789, stop_reason: "max_tokens", ok: true },
    { type: "compact_skipped" }, request, { type: "compact_start" },
    summary, { type: "compact", before: 250000, after: 8000, usage }, request,
  ])
  assert.equal(items[2].previousSystemBytes, 10844)
  assert.equal(items[2].isError, true)
  assert.equal(items[4].status, undefined)
  assert.equal(items[8].status, "压缩后首轮")
  assert.equal(totals.compactions, 1)
  assert.equal(totals.usage.input, usage.input_tokens * 2)
})
