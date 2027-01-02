// Deterministic local workloads for the performance baseline. No network
// calls leave the machine: a loopback HTTP server speaks the Anthropic SSE
// protocol that Harness already uses for scripted tests.
import { createServer } from "node:http"
import { setTimeout as delay } from "node:timers/promises"

export const MULTIAGENT = {
  subagents: 6,
  rounds: 16,
  writeBytes: 12_000,
  sharedBytes: 16_000,
  reportBytes: 14_000,
  parentChunks: 120,
}

export const STREAMING = {
  sections: 56,
  chunkTarget: 78,
  chunkDelayMs: 35,
  settleMs: 500,
  idleMs: 3000,
}

export function startGateway(handler) {
  const sockets = new Set()
  const server = createServer(async (req, res) => {
    res.on("error", () => {})
    req.on("error", () => {})
    try {
      let raw = ""
      for await (const chunk of req) raw += chunk
      const message = JSON.parse(raw)
      await handler(message, res)
    } catch (error) {
      if (!res.headersSent) {
        try { res.writeHead(500, { "content-type": "text/plain" }); res.end(String(error?.stack || error)) } catch { /* closed */ }
      } else if (!res.destroyed) {
        try { res.end() } catch { /* closed */ }
      }
    }
  })
  server.on("connection", socket => {
    sockets.add(socket)
    socket.on("close", () => sockets.delete(socket))
  })
  return new Promise((accept, reject) => {
    server.once("error", reject)
    server.listen(0, "127.0.0.1", () => {
      const url = "http://127.0.0.1:" + server.address().port
      accept({
        url,
        async close() {
          server.closeAllConnections?.()
          for (const socket of sockets) socket.destroy()
          await new Promise(resolve => server.close(resolve))
        },
      })
    })
  })
}

export function sse(res) {
  if (!res.headersSent) {
    res.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
      connection: "keep-alive",
    })
  }
  return event => {
    if (res.destroyed || res.writableEnded) return false
    try {
      res.write("data: " + JSON.stringify(event) + "\n\n")
      return true
    } catch {
      return false
    }
  }
}

function startMessage(emit) {
  emit({ type: "message_start", message: { content: [] } })
}

function finishMessage(emit, res, { stopReason = "end_turn", input = 100, output = 10 } = {}) {
  emit({ type: "message_delta", delta: { stop_reason: stopReason }, usage: { input_tokens: input, output_tokens: output } })
  emit({ type: "message_stop" })
  if (!res.writableEnded) res.end()
}

export function respondText(res, text, usage = {}) {
  const emit = sse(res)
  startMessage(emit)
  emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } })
  emit({ type: "content_block_stop", index: 0 })
  finishMessage(emit, res, usage)
}

export function respondCalls(res, calls, usage = {}) {
  const emit = sse(res)
  startMessage(emit)
  for (const [index, [id, name, input]] of calls.entries()) {
    emit({ type: "content_block_start", index, content_block: { type: "tool_use", id, name, input: {} } })
    emit({ type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
    emit({ type: "content_block_stop", index })
  }
  finishMessage(emit, res, { stopReason: "tool_use", ...usage })
}

export async function streamText(res, chunks, { delayMs = 0, onChunk } = {}) {
  const emit = sse(res)
  startMessage(emit)
  emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
  for (let i = 0; i < chunks.length; i++) {
    if (res.destroyed || res.writableEnded) return false
    emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: chunks[i] } })
    onChunk?.(i)
    if (delayMs > 0 && i + 1 < chunks.length) await delay(delayMs)
  }
  if (res.destroyed || res.writableEnded) return false
  emit({ type: "content_block_stop", index: 0 })
  finishMessage(emit, res, { input: 1200, output: chunks.length * 8 })
  return true
}

export function requestText(message) {
  const blocks = []
  for (const item of message.messages || []) {
    if (typeof item.content === "string") blocks.push(item.content)
    else if (Array.isArray(item.content)) {
      for (const block of item.content) {
        if (block.type === "text") blocks.push(block.text)
      }
    }
  }
  return blocks.join("\n")
}

export function firstUserText(message) {
  const first = (message.messages || []).find(item => item.role === "user")
  if (!first) return ""
  if (typeof first.content === "string") return first.content
  return (first.content || []).filter(block => block.type === "text").map(block => block.text).join("\n")
}

export function hasTool(message, name) {
  return (message.tools || []).some(tool => tool.name === name)
}

export function repeatText(label, bytes) {
  const unit = label + " — deterministic payload line with numbers 0123456789 and 中文内容。\n"
  const times = Math.max(1, Math.ceil(bytes / Buffer.byteLength(unit)))
  return unit.repeat(times).slice(0, bytes)
}

export function sharedFixture() {
  return repeatText("shared fixture", MULTIAGENT.sharedBytes)
}

// A long, ordinary Markdown reply split into small streaming deltas. The
// section mix mirrors a real assistant reply: prose, lists, fenced code,
// tables and inline formatting. The final marker is used to detect the end.
export function markdownChunks(options = {}) {
  const { sections = STREAMING.sections, chunkTarget = STREAMING.chunkTarget } = options
  const parts = []
  for (let i = 0; i < sections; i++) {
    const kind = i % 9
    if (kind === 0) {
      parts.push(`## 第 ${i} 节 · Streaming baseline section ${i}\n\n`)
      parts.push(`这一段用于测量流式 Markdown 渲染的 **加粗文本**、*斜体*、\`inline-code-${i}\` 以及中文排版与自动换行的开销。The quick brown fox jumps over the lazy dog, repeated for stable layout width and paint cost (${i}).\n\n`)
    } else if (kind === 1 || kind === 4) {
      parts.push(`- 列表项 ${i}.1：检查 **渲染器 CPU**、GPU 进程与布局耗时。\n- 列表项 ${i}.2：观察 \`Streamdown\` 动画对象数量与 DOM 节点增长。\n- 列表项 ${i}.3：保持内容确定性，便于重复运行比较中位数与 P95。\n\n`)
    } else if (kind === 2) {
      parts.push("```ts\n")
      parts.push(`// section ${i}\nexport function measure${i}(values: number[]) {\n  return values.reduce((sum, value) => sum + value, 0) / Math.max(1, values.length)\n}\n`)
      parts.push("```\n\n")
    } else if (kind === 3) {
      parts.push(`| 指标 | 第 ${i} 次 | 说明 |\n|---|---:|---|\n| Renderer CPU | ${12 + (i % 17)}% | 流式输出期间的平均占用 |\n| GPU CPU | ${2 + (i % 7)}% | 合成与动画 |\n| DOM nodes | ${400 + i * 3} | 长回复增长 |\n\n`)
    } else if (kind === 5) {
      parts.push(`> 引用段落 ${i}：性能基线需要固定负载、隔离环境与可重复的采样口径。\n\n`)
    } else if (kind === 6) {
      parts.push(`1. 有序步骤 ${i}: 准备隔离临时目录和本地回放服务。\n2. 有序步骤 ${i}: 记录 Renderer / GPU CPU、动画对象与 DOM。\n3. 有序步骤 ${i}: 比较 5 次运行的中位数、P95 和峰值。\n\n`)
    } else {
      parts.push(`普通段落 ${i}：流式输出期间页面反复解析 Markdown、更新 React 树并执行布局与绘制。This paragraph deliberately varies in length ${"x".repeat(i % 23)} so the sampled DOM shape is deterministic. 结果写入基线记录文件，方便后续阶段对比。\n\n`)
    }
  }
  parts.push("\nPERF-END-MARKER\n")
  const text = parts.join("")
  const chunks = []
  let index = 0
  while (index < text.length) {
    // Keep chunks in deterministic lengths with slight variation so the
    // streaming cadence is not a single uniform block size.
    const size = chunkTarget + (chunks.length % 5) * 3
    chunks.push(text.slice(index, index + size))
    index += size
  }
  return { text, chunks }
}

export function multiagentHandler(state, { onChildRequest } = {}) {
  let parentRequests = 0
  const childRounds = new Map()
  const result = async (message, res) => {
    if (!message.tools?.length) return respondText(res, "性能基线标题")
    if (!hasTool(message, "agent")) {
      const text = firstUserText(message)
      const match = /\[PERF-CHILD-(\d+)\]/.exec(text)
      const child = match ? Number(match[1]) : 0
      const round = message.messages.filter(item => item.role === "assistant").length
      childRounds.set(child, Math.max(childRounds.get(child) || 0, round + 1))
      state.childRequests = (state.childRequests || 0) + 1
      await onChildRequest?.({ child, round, message })
      if (round < MULTIAGENT.rounds) {
        const writePath = `agent-${child}-round-${round}.txt`
        const content = repeatText(`child ${child} round ${round}`, MULTIAGENT.writeBytes)
        return respondCalls(res, [
          [`c${child}-w-${round}`, "write", { path: writePath, content }],
          [`c${child}-r-${round}`, "read", { file_path: "shared.txt" }],
        ])
      }
      const report = repeatText(`child ${child} final report`, MULTIAGENT.reportBytes)
      return respondText(res, report)
    }
    parentRequests += 1
    state.parentRequests = parentRequests
    if (parentRequests === 1) {
      const calls = []
      for (let i = 0; i < MULTIAGENT.subagents; i++) {
        calls.push([
          `agent-${i}`,
          "agent",
          {
            agent_type: "general-purpose",
            description: `perf worker ${i}`,
            prompt: `[PERF-CHILD-${i}] Run the fixed performance workload.`,
          },
        ])
      }
      return respondCalls(res, calls)
    }
    if (parentRequests === 2) {
      return respondCalls(res, [
        ["parent-read", "read", { file_path: "shared.txt" }],
        ["parent-write", "write", { path: "parent-result.txt", content: repeatText("parent result", MULTIAGENT.writeBytes) }],
      ])
    }
    const chunks = Array.from({ length: MULTIAGENT.parentChunks }, (_, i) => `parent final chunk ${i}: 固定负载完成。\n`)
    return streamText(res, chunks, { delayMs: 0 })
  }
  return result
}

export function streamingHandler(state, { onChunk } = {}) {
  const { chunks } = markdownChunks()
  let agentRequests = 0
  return async (message, res) => {
    if (!message.tools?.length) return respondText(res, "流式性能基线")
    agentRequests += 1
    state.agentRequests = agentRequests
    if (agentRequests === 1) {
      return streamText(res, chunks, {
        delayMs: STREAMING.chunkDelayMs,
        onChunk(index) {
          state.chunksSent = index + 1
          onChunk?.(index)
        },
      })
    }
    return respondText(res, "已完成")
  }
}
