import assert from "node:assert/strict"
import { mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { conversationRows, empty, reduceEvents } from "../apps/web/src/transcript.ts"
import { byCreation } from "../apps/web/src/sessions.ts"
import { desktop, serve, configure, respondToTitle } from "./support/desktop.mjs"

test("Subagent progress stays out of the main transcript; the sidebar shows it", () => {
  const done = reduceEvents(empty, [
    { type: "user", text: "检查一下" },
    { type: "thinking", text: "先看看", complete: true },
    { type: "tool_call", id: "t1", name: "read", input: { path: "a" } },
    { type: "subagent", id: "agent-1", label: "explore: 探索代码", tool: "agent", input: { subagent_type: "explore" } },
    { type: "subagent_status", id: "agent-1", agent_type: "explore", label: "探索代码", model: "m", status: "running", background: false, tool_calls: 1, last_call: "read: a", seconds: 2 },
    { type: "subagent_status", id: "agent-1", agent_type: "explore", label: "探索代码", model: "m", status: "completed", background: false, tool_calls: 4, last_call: "read: a", seconds: 12, report: "大段报告\n第二行" },
  ])
  assert.deepEqual(done.rows.map(row => row.type), ["user", "thinking", "tools"])
  const items = conversationRows(done.rows, false)
  assert.deepEqual(items.map(item => item.type), ["user", "trace"])
})

test("Conversations keep the order they were created in however their saves change", () => {
  const listed = [
    { key: "20261224-010000-aaaa", created: 10 },
    { key: "20261224-030000-cccc", created: 30 },
    { key: "20261224-020000-bbbb", created: 20 },
    { key: "20261224-020000-0000", created: 20 },
  ]
  assert.deepEqual(byCreation(listed).map(entry => entry.key), [
    "20261224-030000-cccc", "20261224-020000-bbbb", "20261224-020000-0000", "20261224-010000-aaaa",
  ])
})

test("Compaction reports actual summary usage separately from context estimates", () => {
  const event = { type: "compact", before: 632000, after: 18000 }
  const usage = { input_tokens: 633746, cache_read_tokens: 2048, cache_write_tokens: 0, output_tokens: 7650 }
  const { rows } = reduceEvents(empty, [event, { ...event, usage, duration_ms: 53600, overflow_retries: 1 },
    { ...event, usage: { ...usage, input_tokens: 0, cache_read_tokens: 0 } }])
  assert.doesNotMatch(rows[0].text, /缓存/)
  assert.match(rows[1].text, /摘要输入 .*缓存命中 .*0.3%.*输出 .*53.6 秒.*超长重试 1 次/)
  assert.doesNotMatch(rows[2].text, /NaN|Infinity/)
})

test("Transcript keeps invocation order, resolves out-of-order results and closes interrupted steps", () => {
  const call = id => ({ type: "tool_call", id, name: "read", input: { path: id } })
  const result = (id, content, is_error = false) => ({ type: "tool_result", id, name: "read", content, is_error })
  const first = reduceEvents(empty, [
    { type: "user", text: "比较文件" },
    { type: "text", text: "开始" }, { type: "text", text: "检查。" }, { type: "text_end" },
    call("a"), call("b"), call("c"), result("c", "third"), result("b", "missing", true),
    { type: "permission", id: 7, tool: "read", input: { path: "a" } },
  ])
  assert.equal(first.rows[1].text, "开始检查。")
  const next = reduceEvents(first, [
    { type: "permission_answered", id: 7 }, result("a", "first"), result("a", "duplicate"),
    call("d"), { type: "cancelled" },
    { type: "user", text: "继续" }, call("d"), result("d", "new"), { type: "done" },
  ])
  assert.deepEqual(next.rows.map(row => row.type), ["user", "text", "tools", "note", "user", "tools"])
  assert.equal(next.rows[2].key, first.rows[2].key)
  assert.deepEqual(next.rows[2].steps.map(step => step.output), ["first", "missing", "third", undefined])
  assert.equal(next.rows[2].steps[1].failed, true)
  assert.equal(next.rows[2].steps[3].interrupted, true)
  assert.equal(next.rows.at(-1).steps[0].output, "new")
  assert.equal(first.rows[2].steps[0].output, undefined)
  const reset = reduceEvents(next, [{ type: "reset" }])
  assert.deepEqual(reset, { rows: [], streaming: false, next: 0, generation: 1 })
  const replayed = reduceEvents(reset, [{ type: "user", text: "重放" }, { type: "text", text: "新回答" }])
  assert.notEqual(replayed.rows[0].key, next.rows[0].key)
  assert.notEqual(replayed.rows[0].key, next.rows[1].key)
  assert.equal(replayed.generation, 1)
})

test("Tool results without ids pair with the oldest unfinished same-name call", () => {
  const state = reduceEvents(empty, [
    { type: "tool_call", name: "read", input: { path: "a" } },
    { type: "tool_call", name: "read", input: { path: "b" } },
    { type: "tool_result", name: "read", content: "first", is_error: false },
    { type: "tool_result", name: "read", content: "second", is_error: false },
  ])
  assert.deepEqual(state.rows[0].steps.map(step => step.output), ["first", "second"])
  const mixed = reduceEvents(empty, [
    { type: "tool_call", name: "read", input: { path: "a" } },
    { type: "tool_call", id: "b", name: "read", input: { path: "b" } },
    { type: "tool_result", id: "b", name: "read", content: "by-id", is_error: false },
    { type: "tool_result", name: "read", content: "unnamed", is_error: false },
  ])
  assert.deepEqual(mixed.rows[0].steps.map(step => step.output), ["unnamed", "by-id"])
})

test("Transcript keeps reasoning in one row, records its duration and replays history", () => {
  const live = reduceEvents(empty, [
    { type: "user", text: "你好" },
    { type: "thinking", text: "先确认" }, { type: "thinking", text: "一下" },
    { type: "thinking_end", elapsed_seconds: 2.6 },
    { type: "text", text: "好的" }, { type: "text_end" },
  ])
  assert.deepEqual(live.rows.map(row => row.type), ["user", "thinking", "text"])
  assert.equal(live.rows[1].text, "先确认一下")
  assert.equal(live.rows[1].streaming, false)
  assert.equal(live.rows[1].elapsed, 2.6)
  const open = reduceEvents(empty, [
    { type: "thinking", text: "还在想" }, { type: "thinking", text: "…" }, { type: "text", text: "答" },
  ])
  assert.equal(open.rows[0].text, "还在想…")
  assert.equal(open.rows[0].streaming, false)
  assert.ok(open.rows[0].elapsed >= 0)
  const replay = reduceEvents(empty, [
    { type: "thinking", text: "旧想法", complete: true }, { type: "thinking", text: "续", complete: true },
    { type: "text", text: "答" },
  ])
  assert.equal(replay.rows[0].text, "旧想法\n\n续")
  assert.equal(replay.rows[0].streaming, false)
  assert.equal(replay.rows[0].elapsed, undefined)
})

test("Each turn folds its activity together and keeps the entire final reply and decisions visible", () => {
  const think = { type: "thinking", text: "分析", complete: true }
  const call = { type: "tool_call", name: "read", input: { path: "a" } }
  const { rows } = reduceEvents(empty, [
    { type: "user", text: "第一轮" }, think, call, { type: "text", text: "进度" }, think, call,
    { type: "text", text: "正文" }, { type: "text_end" }, { type: "text", text: "附录" },
    { type: "user", text: "第二轮" }, { type: "text", text: "直接回答" },
    { type: "user", text: "/help" }, { type: "note", text: "帮助" },
    { type: "user", text: "第三轮", warnings: ["附件不可用"] }, think, call,
    { type: "permission", id: 1 }, { type: "user_question", id: 2 },
  ])
  const items = conversationRows(rows, true)
  assert.deepEqual(items.map(item => item.type), [
    "user", "trace", "text", "text", "user", "text", "user", "note",
    "user", "error", "trace", "permission", "user_question",
  ])
  assert.deepEqual(items[1].rows, rows.slice(1, 6))
  assert.equal(items[1].live, false)
  assert.equal(items[10].live, true)
  assert.equal(conversationRows(rows, false)[10].live, false)
  for (const type of ["cancelled", "error"]) {
    const stopped = reduceEvents(empty, [think, call, { type, message: "出错" }])
    assert.deepEqual(conversationRows(stopped.rows, false).map(item => item.type), ["trace", type === "error" ? "error" : "note"])
  }
})

test("Published artifacts stay at the bottom of the turn that produced them", () => {
  const artifact = id => ({ id, path: id + ".pdf", title: id, version: 1, size: 10, session_id: "s", workspace_id: "w", created_at: 1, run_id: "r", mime_type: "application/pdf" })
  const { rows } = reduceEvents(empty, [
    { type: "user", text: "第一轮" },
    { type: "tool_call", id: "t1", name: "artifact_publish", input: { path: "one.pdf" } },
    { type: "artifact.published", artifact: artifact("one") },
    { type: "tool_result", id: "t1", name: "artifact_publish", content: "Published one", is_error: false },
    { type: "text", text: "第一轮回复" }, { type: "text_end" },
    { type: "user", text: "第二轮" },
    { type: "text", text: "第二轮回复" }, { type: "text_end" },
    { type: "artifact.published", artifact: artifact("two") },
  ])
  const items = conversationRows(rows, false)
  assert.deepEqual(items.map(item => item.type), [
    "user", "trace", "text", "artifact.published", "user", "text", "artifact.published",
  ])
  assert.equal(items[3].artifact.id, "one")
  assert.equal(items[6].artifact.id, "two")
})

test("Streaming → parallel tools, Markdown, scroll position and replay", { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, "stream")
  const cwd = join(home, "harness")
  await mkdir(cwd)
  const files = ["main.tsx", "transcript.ts", "style.css", "tsconfig.json"]
  for (const path of files) await writeFile(join(cwd, path), "// " + path + "\n")
  const gates = Array.from({ length: 4 }, () => Promise.withResolvers())
  const thinkingGate = Promise.withResolvers()
  const errors = []
  let calls = 0
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    if (respondToTitle(res, JSON.parse(body))) return
    const round = calls++
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    let textIndex = 0
    let toolIndex = 1
    if (round === 0 || round >= 3) {
      emit({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } })
      emit({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "先确认文件结构，" } })
      await thinkingGate.promise
      emit({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "再并行读取。" } })
      emit({ type: "content_block_stop", index: 0 })
      textIndex = 1
      toolIndex = 2
    }
    emit({ type: "content_block_start", index: textIndex, content_block: { type: "text", text: "" } })
    const send = text => emit({ type: "content_block_delta", index: textIndex, delta: { type: "text_delta", text } })
    const tools = []
    if (round === 0) {
      send("我先检查消息流和渲染逻辑，确认正文、工具调用和审批在界面中的显示顺序。")
      for (const path of files) tools.push(["read", { path }])
      tools.push(["glob", { pattern: "*.ts" }])
    } else if (round === 1) {
      send("我看过这几个文件了。\n\n连续到达的文本可以按帧合并。工具结果需要按调用 ID 配对，这样即使并行读取的文件先后顺序不同，结果也能显示在正确的位置。")
      tools.push(["write", { path: "notes.md", content: "# 流式输出\n\n保留消息顺序和阅读位置。\n" }])
    } else if (round >= 3) {
      const path = files[round - 3]
      if (path) {
        send("正在核对 " + path)
        tools.push(["read", { path }])
      } else send("已核对全部四个文件。")
    } else {
      send("已整理到 `notes.md`。")
      await gates[0].promise
      send(" 接下来验证 **分段")
      await gates[1].promise
      send("渲染** 和滚动位置。\n\n")
      for (let i = 1; i <= 50; i++) {
        send("第 " + i + " 行记录")
        send("已正确合并。\n\n")
      }
      await gates[2].promise
      send("继续接收后续内容。\n\n```ts\nconst result = true\n```\n\n")
      await gates[3].promise
      send("全部完成。")
    }
    emit({ type: "content_block_stop", index: textIndex })
    for (const [i, [name, input]] of tools.entries()) {
      const index = toolIndex + i
      emit({ type: "content_block_start", index, content_block: { type: "tool_use", name, id: "tool_" + round + "_" + index, input: {} } })
      emit({ type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
      emit({ type: "content_block_stop", index })
    }
    emit({ type: "message_delta", delta: { stop_reason: tools.length ? "tool_use" : "end_turn" }, usage: { input_tokens: 5400, output_tokens: 600 } })
    emit({ type: "message_stop" })
    res.end()
  })
  t.after(() => {
    thinkingGate.resolve()
    for (const gate of gates) gate.resolve()
  })
  const { app, page } = await start(cwd, "zh_CN.UTF-8")
  page.on("pageerror", error => errors.push(error.message))
  const btn = name => page.getByRole("button", { name, exact: true })
  await page.waitForURL("app://harness/")
  await configure(page, gateway, { welcome: true, key: "fixture" })

  const prompt = "检查流式输出和工具"
  const log = page.locator(".log")
  const chat = page.locator(".composer textarea")
  await chat.fill(prompt)
  await chat.press("Enter")
  try {
    const trace = log.locator(".trace-toggle")
    await trace.getByText("正在思考").waitFor()
    assert.equal(await trace.getAttribute("aria-expanded"), "false")
    await trace.click()
    const thinking = log.locator(".thinking")
    await thinking.locator(".thinking-preview").waitFor()
    assert.match(await thinking.locator(".thinking-preview").innerText(), /先确认文件结构，/)
    assert.equal(await thinking.locator(".thinking-title").innerText(), "正在思考")
    assert.equal(await thinking.locator(".thinking-body").count(), 0)
    thinkingGate.resolve()
    await btn("允许一次").waitFor()
    await log.getByText("允许写入这个文件吗？").waitFor()
    await trace.click()
    assert.equal(await log.locator(".answer, .thinking, .tool").count(), 0)
    assert.ok(await btn("允许一次").isVisible())
    await trace.click()
    assert.match(await thinking.locator(".thinking-title").innerText(), /^思考了.*秒$/)
    await thinking.locator(".thinking-toggle").click()
    await thinking.locator(".thinking-body").getByText("先确认文件结构，再并行读取。").waitFor()
    await thinking.locator(".thinking-toggle").click()
    assert.equal(await thinking.locator(".thinking-body").count(), 0)
    assert.equal(await log.locator(".thinking").count(), 1)
    const group = log.getByText(/已读取 4 个文件/)
    await group.click()
    assert.deepEqual(await log.locator(".activity-rail .activity-file").allTextContents(), files)
    await log.locator(".activity-rail .activity-step").nth(1).getByText("已读取").click()
    assert.match(await log.locator(".call-detail pre").last().innerText(), /\/\/ transcript.ts/)
    await log.locator(".activity-rail .activity-step").nth(1).getByText("已读取").click()
    await page.getByTitle("定位待确认的操作").click()
    assert.ok(await log.locator(".decision").evaluate(el => el.getBoundingClientRect().bottom <= el.closest(".log").getBoundingClientRect().bottom + 1))
    await btn("允许一次").click()
    await log.getByText("已整理到", { exact: false }).waitFor()
    await page.locator(".run-status time").waitFor()
    await page.getByText("处理中", { exact: true }).waitFor()
    await page.locator(".diff-stats").getByText("+3", { exact: true }).waitFor()
    if (process.env.STREAM_SCREENSHOT) await page.screenshot({ path: process.env.STREAM_SCREENSHOT })
    const answer = log.locator(".answer").last()
    await answer.evaluate(el => { el.dataset.testIdentity = "stable" })
    gates[0].resolve()
    await answer.getByText(/分段/).waitFor()
    gates[1].resolve()
    await answer.getByText("第 50 行记录已正确合并。", { exact: true }).waitFor()
    assert.equal(await answer.getAttribute("data-test-identity"), "stable")
    assert.equal(await answer.locator('[data-streamdown="strong"]').innerText(), "分段渲染")
    assert.equal(await log.locator(".answer").count(), 3)
    await page.waitForFunction(() => {
      const el = document.querySelector(".log")
      return el.scrollHeight > el.clientHeight && el.scrollHeight - el.clientHeight - el.scrollTop < 3
    })
    await log.evaluate(el => el.scrollTop = 0)
    await btn("回到最新消息").waitFor()
    gates[2].resolve()
    await answer.locator("pre").getByText(/const result/).first().waitFor()
    await page.getByText("有新消息").waitFor()
    assert.equal(await log.evaluate(el => el.scrollTop), 0)
    await btn("回到最新消息").click()
    gates[3].resolve()
    await answer.getByText("全部完成。").waitFor()
    await btn("发送").waitFor()
    assert.equal(await trace.getAttribute("aria-expanded"), "false")
    assert.equal(await log.locator(".answer").count(), 1)
    assert.equal(await answer.getAttribute("data-test-identity"), "stable")
    assert.equal(await log.locator(".thinking, .tool").count(), 0)
    await trace.click()
    assert.equal(await log.locator(".answer").count(), 3)
    assert.equal(await page.locator(".run-status").count(), 0)
    assert.equal(await page.locator(".decision").count(), 0)
    await page.reload()
    await page.locator(".session-list").getByText(prompt).click()
    await log.getByText("全部完成。").waitFor()
    assert.equal(await trace.getAttribute("aria-expanded"), "false")
    assert.equal(await log.locator(".answer").count(), 1)
    await trace.click()
    assert.equal(await log.locator(".answer").count(), 3)
    assert.equal(await log.locator(".thinking").count(), 1)
    assert.match(await log.locator(".thinking-title").innerText(), /^(思考了|已思考)/)
    await log.locator(".thinking-toggle").click()
    await log.locator(".thinking-body").getByText("先确认文件结构，再并行读取。").waitFor()
    await log.locator(".thinking-toggle").click()
    assert.equal(await group.count(), 1)
    assert.equal(await log.getByText("第 50 行记录已正确合并。").count(), 1)
    // Expanding the group also works after the event log was rebuilt.
    await group.click()
    await log.getByRole("button", { name: "main.tsx", exact: true }).click()
    await page.locator(".preview-body").getByText("// main.tsx").first().waitFor()
    await page.getByTitle("关闭面板").click()
    await trace.click()
    await chat.fill("再核对一遍这四个文件")
    await chat.press("Enter")
    await log.getByText("已核对全部四个文件。").waitFor()
    await btn("发送").waitFor()
    assert.equal(await trace.count(), 2)
    assert.equal(await log.locator(".turn-changes").count(), 1, "read-only follow-up has no change card")
    assert.equal(await log.locator(".trace-body").count(), 0)
    assert.equal(await log.locator(".answer").count(), 2)
    await trace.last().click()
    assert.equal(await trace.first().getAttribute("aria-expanded"), "false")
    assert.equal(await log.locator(".thinking").count(), 5)
    assert.equal(await log.locator(".tool").count(), 4)
    await trace.last().click()
    assert.equal(await log.locator(".answer").count(), 2)
    const modifier = process.platform === "darwin" ? "Meta" : "Control"
    await chat.focus()
    await page.keyboard.press(modifier + "+k")
    const search = page.getByLabel("搜索历史")
    await search.fill("不匹配")
    await page.getByText("没有匹配的会话").waitFor()
    await search.fill("流式")
    await page.locator(".session-list").getByText(prompt).waitFor()
    await search.press("Escape")
    await search.waitFor({ state: "hidden" })
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].setContentSize(760, 540))
    await page.locator("aside").waitFor({ state: "hidden" })
    await btn("切换侧栏").click()
    await page.locator("aside.drawer").waitFor()
    assert.equal(await btn("切换侧栏").count(), 1)
    await page.keyboard.press("Escape")
    await page.locator("aside").waitFor({ state: "hidden" })
    await btn("工作空间").click()
    await page.getByRole("button", { name: /上下文占用/ }).click()
    await page.locator(".compact-control").waitFor()
    assert.ok(await page.locator(".meter-menu .popover").evaluate(el => {
      const box = el.getBoundingClientRect()
      return box.left >= 0 && box.right <= document.querySelector(".chat").getBoundingClientRect().right && box.top > 40
    }))
    await page.keyboard.press("Escape")
    assert.equal(calls, 3 + files.length + 1)
    assert.deepEqual(errors, [])
  } catch (error) {
    console.error(errors, (await page.locator("body").innerText()).slice(-2600))
    throw error
  }
})

test("File reviews show each turn's own diff after later edits and a desktop restart", { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, "reviews")
  const cwd = join(home, "workspace")
  await mkdir(cwd)
  const files = ["README.md", "src/main.ts", "src/style.css", "tests/start.test.ts"]
  const contents = ["# Harness\n初始说明\n", "export const ready = true\n", "body { margin: 0; }\n", "export {}\n"]
  let calls = 0
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    if (respondToTitle(res, JSON.parse(body))) return
    const round = calls++
    const tools = round === 0 ? files.map((path, i) => ["write", { path, content: contents[i] }]) :
      round === 2 ? [["edit", { path: files[0], old_string: "初始说明", new_string: "启动说明\n运行 pnpm desktop" }]] : []
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    for (const [index, [name, input]] of tools.entries()) {
      emit({ type: "content_block_start", index, content_block: { type: "tool_use", name, id: "tool_" + round + "_" + index, input: {} } })
      emit({ type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
      emit({ type: "content_block_stop", index })
    }
    if (!tools.length) {
      const text = round === 1 ? "已创建项目文件和启动测试。" : "已在 README.md 中补充启动命令。"
      emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
      emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } })
      emit({ type: "content_block_stop", index: 0 })
    }
    emit({ type: "message_delta", delta: { stop_reason: tools.length ? "tool_use" : "end_turn" }, usage: { input_tokens: 500, output_tokens: 100 } })
    emit({ type: "message_stop" })
    res.end()
  })
  let app
  async function launch() {
    const { app: instance, page } = await start(cwd, "zh_CN.UTF-8")
    app = instance
    await page.waitForURL("app://harness/")
    return page
  }
  let page = await launch()
  const btn = name => page.getByRole("button", { name, exact: true })
  const prompt = "创建项目和启动测试"
  const send = async text => {
    await page.locator(".composer textarea").fill(text)
    await btn("发送").click()
  }
  const cards = () => page.locator(".log .turn-changes")
  try {
    await configure(page, gateway, { welcome: true, key: "fixture" })
    await send(prompt)
    for (const path of files) await page.locator(".decision").filter({ hasText: path }).getByText("允许一次").click()
    await cards().first().waitFor()
    assert.equal(await cards().first().locator("strong").textContent(), "已编辑 4 个文件")
    const first = cards().first()
    assert.equal(await first.locator(".change-row").count(), 3)
    assert.equal(await first.locator(".change-summary .diff-stats").innerText(), "+5 −0")
    await first.getByText("再显示 1 个文件").click()
    assert.equal(await first.locator(".change-row").count(), 4)
    await first.getByText("收起文件列表").click()
    await send("在 README.md 里补上启动命令")
    await btn("允许一次").first().click()
    await cards().nth(1).getByText("已编辑 1 个文件").waitFor()
    assert.equal(await cards().nth(1).locator(".change-summary .diff-stats").innerText(), "+2 −1")
    await app.close()
    await writeFile(join(cwd, files[0]), "手工修改\n")
    page = await launch()
    await page.locator(".session-list").getByText(prompt).click()
    await cards().nth(1).waitFor()
    assert.equal(await page.locator(".log .answer + .turn-changes").count(), 2)
    await cards().first().getByTitle(files[0]).click()
    await cards().first().locator(".patch").getByText("+初始说明").waitFor()
    assert.doesNotMatch(await cards().first().innerText(), /手工修改|启动说明/)
    await cards().first().getByTitle(files[0]).click()
    await cards().last().getByText("查看变更").click()
    const picker = page.locator(".panel .changes-filter select")
    await picker.waitFor()
    assert.notEqual(await picker.inputValue(), "")
    assert.match(await picker.locator("option:checked").textContent(), /在 README\.md 里补上启动命令/)
    assert.equal(await page.locator(".panel h4").first().innerText(), "本轮修改")
    const rows = page.locator(".panel .pane-scroll .stack")
    assert.equal(await rows.count(), 1)
    assert.match(await rows.first().innerText(), /README\.md/)
    await rows.first().click()
    const diff = page.locator(".panel .patch")
    await diff.getByText("-初始说明").waitFor()
    assert.match(await diff.innerText(), /\+启动说明/)
    assert.doesNotMatch(await diff.innerText(), /手工修改|\+# Harness/)
    // Choosing all turns returns to the whole task's review, including the first turn.
    await picker.selectOption("")
    assert.equal(await page.locator(".panel h4").first().innerText(), "可审查的修改")
    assert.equal(await page.locator(".panel .pane-scroll .stack").filter({ hasText: "src/main.ts" }).count(), 1)
    if (process.env.REVIEW_SCREENSHOT) {
      await page.getByTitle("关闭面板").click()
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].setContentSize(1090, 1100))
      await page.locator(".log").evaluate(el => { el.scrollTop = el.scrollHeight })
      await page.locator(".jump").waitFor({ state: "hidden" })
      await page.screenshot({ path: process.env.REVIEW_SCREENSHOT, scale: "css" })
    }
    assert.equal(calls, 4)
  } catch (error) {
    if (!page.isClosed()) console.error((await page.locator("body").innerText()).slice(-2000))
    throw error
  }
})
