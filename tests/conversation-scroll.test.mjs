import assert from "node:assert/strict"
import { test } from "node:test"
import { desktop, serve, configure, respondToTitle } from "./support/desktop.mjs"

// The conversation auto-scroll scheduler coalesces content and container growth
// into one frame pass. These checks cover the interactions that depend on it:
// following while streaming, a reader scrolling away before a queued pass runs,
// returning to the live edge, manual disclosures, and switching sessions.
test("Conversation auto-scroll follows, yields to the reader and survives session switches", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "scroll")
  const errors = []
  const materialized = Promise.withResolvers()
  const finished = Promise.withResolvers()
  t.after(() => {
    materialized.resolve()
    finished.resolve()
  })
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    const latest = message.messages.at(-1)?.content
    const text = Array.isArray(latest) ? latest.map(part => part.text || "").join("") : String(latest || "")
    const emitBlock = blocks => {
      res.writeHead(200, { "content-type": "text/event-stream" })
      const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
      emit({ type: "message_start", message: { content: [] } })
      for (const [index, block] of blocks.entries()) {
        emit({ type: "content_block_start", index, content_block: { type: block.type === "thinking" ? "thinking" : "text", [block.type === "thinking" ? "thinking" : "text"]: "" } })
        emit({ type: "content_block_delta", index, delta: { type: block.type === "thinking" ? "thinking_delta" : "text_delta", [block.type === "thinking" ? "thinking" : "text"]: block.text } })
        emit({ type: "content_block_stop", index })
      }
      emit({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 100, output_tokens: 10 } })
      emit({ type: "message_stop" })
      res.end()
    }
    if (text.includes("滚动测试会话二")) {
      emitBlock([{ type: "text", text: "第二个会话的回复。" }])
      return
    }
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    const thinking = "先核对上下文。" + "逐条检查流式渲染和自动滚动位置。".repeat(16)
    emit({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } })
    emit({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking } })
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "content_block_start", index: 1, content_block: { type: "text", text: "" } })
    const send = text => emit({ type: "content_block_delta", index: 1, delta: { type: "text_delta", text } })
    send("第一段内容。\n\n")
    await materialized.promise
    for (let i = 1; i <= 60; i++) send("第 " + i + " 行内容用于撑开滚动区域。\n\n")
    await finished.promise
    send("结束。")
    emit({ type: "content_block_stop", index: 1 })
    emit({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 100, output_tokens: 10 } })
    emit({ type: "message_stop" })
    res.end()
  })
  const { page } = await start(home)
  page.on("pageerror", error => errors.push(error.message))
  await page.waitForURL("app://harness/")
  await configure(page, gateway, { welcome: true, key: "fixture" })

  const log = page.locator(".log")
  const input = page.locator(".composer textarea")
  const atBottom = () => log.evaluate(el =>
    el.scrollHeight > el.clientHeight && el.scrollHeight - el.clientHeight - el.scrollTop < 3)
  const waitBottom = () => page.waitForFunction(() => {
    const el = document.querySelector(".log")
    return el && el.scrollHeight > el.clientHeight && el.scrollHeight - el.clientHeight - el.scrollTop < 3
  })

  await input.fill("滚动测试会话一")
  await input.press("Enter")
  await log.getByText("第一段内容。").waitFor()
  materialized.resolve()
  await log.getByText("第 60 行内容用于撑开滚动区域。", { exact: true }).waitFor()
  await waitBottom()

  // Grow the content (queues one scroll pass), then scroll up on the frame in
  // which that pass is due. The pass must recheck follow and leave the reader.
  const race = await page.evaluate(async () => {
    const el = document.querySelector(".log")
    const column = el.querySelector(".column")
    const spacer = document.createElement("div")
    spacer.style.height = "900px"
    column.appendChild(spacer)
    const frame = () => new Promise(resolve => requestAnimationFrame(resolve))
    await frame()
    await frame()
    el.scrollTop = 0
    el.dispatchEvent(new Event("scroll"))
    await frame()
    await frame()
    return { top: el.scrollTop, height: el.scrollHeight, client: el.clientHeight, jump: !!document.querySelector(".jump") }
  })
  assert.ok(race.height > race.client)
  assert.equal(race.top, 0, "a queued scroll pass must not pull the reader back after they scroll up")
  assert.ok(race.jump, "scrolling away from the live edge shows the jump button")
  await page.waitForTimeout(120)
  assert.equal(await log.evaluate(el => el.scrollTop), 0)

  // Returning to the live edge clears the jump button and resumes following.
  await page.getByRole("button", { name: "回到最新消息" }).click()
  await waitBottom()
  assert.equal(await log.locator(".jump").count(), 0)
  await page.evaluate(() => {
    const column = document.querySelector(".log .column")
    const spacer = document.createElement("div")
    spacer.style.height = "520px"
    column.appendChild(spacer)
  })
  await waitBottom()

  finished.resolve()
  await log.getByText("结束。", { exact: true }).waitFor()
  await page.getByRole("button", { name: "发送", exact: true }).waitFor()
  assert.ok(await atBottom(), "the reply ends at the live edge while following")
  await page.waitForTimeout(200)
  assert.ok(await atBottom(), "the live edge holds after layout settles")

  // Expanding a disclosure keeps the reading position even at the live edge.
  const beforeExpand = await log.evaluate(el => el.scrollTop)
  await log.locator(".trace-toggle").evaluate(el => el.click())
  await log.locator(".thinking-toggle").waitFor()
  await page.waitForTimeout(150)
  const afterTrace = await log.evaluate(el => el.scrollTop)
  assert.ok(Math.abs(afterTrace - beforeExpand) <= 1, `trace disclosure shifted the reader from ${beforeExpand} to ${afterTrace}`)
  await page.getByRole("button", { name: "回到最新消息" }).waitFor()
  await log.locator(".thinking-toggle").evaluate(el => el.click())
  await log.locator(".thinking-body").waitFor()
  assert.match(await log.locator(".thinking-body").innerText(), /逐条检查流式渲染/)
  await page.waitForTimeout(150)
  const afterThinking = await log.evaluate(el => el.scrollTop)
  assert.ok(Math.abs(afterThinking - beforeExpand) <= 1, `thinking disclosure shifted the reader from ${beforeExpand} to ${afterThinking}`)
  await page.getByRole("button", { name: "回到最新消息" }).click()
  await waitBottom()

  // A second session lets us check switching away while a scroll pass is queued.
  await page.getByRole("button", { name: "新建任务", exact: true }).click()
  await page.getByText("今天想完成什么？").waitFor()
  await input.fill("滚动测试会话二")
  await input.press("Enter")
  await log.getByText("第二个会话的回复。", { exact: true }).waitFor()
  await page.getByRole("button", { name: "发送", exact: true }).waitFor()
  await page.locator(".session-list").getByText("滚动测试会话一").click()
  await log.getByText("结束。", { exact: true }).waitFor()
  await waitBottom()
  await page.evaluate(async () => {
    const el = document.querySelector(".log")
    const column = el.querySelector(".column")
    const spacer = document.createElement("div")
    spacer.style.height = "700px"
    column.appendChild(spacer)
    await new Promise(resolve => requestAnimationFrame(() => setTimeout(resolve, 0)))
    const button = [...document.querySelectorAll(".session-list button.session")]
      .find(item => item.textContent.includes("滚动测试会话二"))
    button?.click()
  })
  await log.getByText("第二个会话的回复。", { exact: true }).waitFor()
  await page.waitForTimeout(100)
  assert.equal(await log.evaluate(el => el.scrollTop), 0)
  assert.deepEqual(errors, [])
})
