import assert from "node:assert/strict"
import { test } from "node:test"
import { configure, desktop, respond, respondToTitle, serve } from "./support/desktop.mjs"

// Streamdown fades new text in word by word. Those animations must only live
// while their text is arriving: a finished Markdown block is handed back as
// plain static text, it never animates again when later text arrives, and it
// keeps no animation object once its fade is over.
test("Streamed Markdown animates only the text that is still arriving", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "fade")
  const errors = []
  const middle = Promise.withResolvers()
  const tail = Promise.withResolvers()
  const finish = Promise.withResolvers()
  t.after(() => {
    middle.resolve()
    tail.resolve()
    finish.resolve()
  })
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    const latest = message.messages.at(-1)?.content
    const prompt = Array.isArray(latest) ? latest.map(part => part.text || "").join("") : String(latest || "")
    if (!prompt.includes("长回复")) return respond(res, "简单回复。")
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
    const send = text => emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } })
    send("## 标题\n\n第一段 **加粗** 与 `inline-code` 内容。\n\n")
    for (const block of [
      "- 列表项一\n- 列表项二\n\n",
      "```ts\nconst value = 1\n```\n\n",
      "| 列 | 值 |\n|---|---|\n| A | 1 |\n\n",
      "> 引用段落\n\n",
    ]) {
      await new Promise(resolve => setTimeout(resolve, 40))
      send(block)
    }
    await middle.promise
    send("中间停顿后的新段落。\n\n")
    await tail.promise
    send("结尾。")
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 100, output_tokens: 10 } })
    emit({ type: "message_stop" })
    res.end()
    finish.resolve()
  })
  const { page } = await start(home)
  page.on("pageerror", error => errors.push(error.message))
  await page.getByText("今天想完成什么？").waitFor()
  await configure(page, gateway)
  const input = page.locator(".composer textarea")
  const answer = () => page.locator(".answer").last()

  // A finished reply is plain static Markdown.
  await input.fill("简单回复")
  await input.press("Enter")
  await page.locator(".answer").getByText("简单回复。").waitFor()
  await page.getByRole("button", { name: "发送", exact: true }).waitFor()
  const plain = await page.evaluate(() => ({
    spans: document.querySelectorAll(".answer [data-sd-animate]").length,
    animations: document.getAnimations().filter(item => item.effect?.target?.closest(".answer")).length,
  }))
  assert.deepEqual(plain, { spans: 0, animations: 0 })

  // Watch every block of the streaming reply: once a finished block is static
  // it must stay static, even while later text keeps animating.
  await page.evaluate(() => {
    const state = window.__fade = { samples: [], timer: null }
    state.timer = setInterval(() => {
      const root = [...document.querySelectorAll(".answer")].at(-1)?.firstElementChild
      if (root) state.samples.push([...root.children].map(block => block.querySelectorAll("[data-sd-animate]").length))
    }, 50)
  })
  await input.fill("长回复")
  await input.press("Enter")
  await answer().getByText("第一段").waitFor()
  await answer().getByText("引用段落").waitFor()

  // The reply paused between blocks: every fade is over, so only the block that
  // may still grow keeps its spans and nothing is animating until more arrives.
  await page.waitForFunction(() => {
    const root = [...document.querySelectorAll(".answer")].at(-1)?.firstElementChild
    if (!root) return false
    const blocks = [...root.children]
    return blocks.length > 1 && blocks.slice(0, -1).every(block => block.querySelectorAll("[data-sd-animate]").length === 0)
  }, null, { timeout: 5000 })
  await page.waitForFunction(() => document.getAnimations().every(item => item.playState !== "running" ||
    !item.effect?.target?.closest(".answer")), null, { timeout: 5000 })
  const paused = await page.evaluate(() => {
    const root = [...document.querySelectorAll(".answer")].at(-1)
    const blocks = [...(root?.firstElementChild?.children ?? [])]
    const animations = document.getAnimations().filter(item => item.effect?.target?.closest(".answer"))
    return {
      earlier: blocks.slice(0, -1).reduce((sum, block) => sum + block.querySelectorAll("[data-sd-animate]").length, 0),
      running: animations.filter(item => item.playState === "running").length,
      strong: root.querySelector('[data-streamdown="strong"]')?.textContent,
      code: root.querySelector('[data-streamdown="inline-code"]')?.textContent,
      items: root.querySelectorAll("li").length,
      cells: root.querySelectorAll("td").length,
      quote: root.querySelector("blockquote")?.textContent,
    }
  })
  assert.equal(paused.earlier, 0, "a reply that paused mid-stream keeps its finished blocks static")
  assert.equal(paused.running, 0, "nothing keeps animating while the reply is paused")
  assert.equal(paused.strong, "加粗")
  assert.equal(paused.code, "inline-code")
  assert.equal(paused.items, 2)
  assert.equal(paused.cells, 2)
  assert.match(paused.quote ?? "", /引用段落/)

  // New text fades in again; the blocks before it stay static.
  middle.resolve()
  await answer().getByText("中间停顿后的新段落。").waitFor()
  const during = await page.evaluate(() => {
    const root = [...document.querySelectorAll(".answer")].at(-1)?.firstElementChild
    const blocks = [...(root?.children ?? [])]
    return {
      spans: blocks.map(block => block.querySelectorAll("[data-sd-animate]").length),
      animations: document.getAnimations().filter(item => item.effect?.target?.closest(".answer")).length,
    }
  })
  assert.ok(during.spans.at(-1) > 0, "the paragraph that just arrived fades in")
  assert.ok(during.animations > 0)
  assert.deepEqual(during.spans.slice(0, -1), during.spans.slice(0, -1).map(() => 0), "finished blocks never fade again")

  // Let the stream finish and check the settled reply.
  tail.resolve()
  await answer().getByText("结尾。").waitFor()
  await page.getByRole("button", { name: "发送", exact: true }).waitFor()
  await page.waitForFunction(() => document.getAnimations().filter(item => item.effect?.target?.closest(".answer")).length === 0, null, { timeout: 5000 })
  const done = await page.evaluate(() => {
    clearInterval(window.__fade.timer)
    const root = [...document.querySelectorAll(".answer")].at(-1)
    let replayed = 0
    const settled = new Set()
    for (const sample of window.__fade.samples) {
      for (let index = 0; index < sample.length - 1; index++) {
        if (sample[index] === 0) settled.add(index)
        else if (settled.has(index)) replayed++
      }
    }
    return {
      spans: root.querySelectorAll("[data-sd-animate]").length,
      animations: document.getAnimations().filter(item => item.effect?.target?.closest(".answer")).length,
      replayed,
      text: root.innerText,
    }
  })
  assert.equal(done.spans, 0, "no animated span survives the reply")
  assert.equal(done.animations, 0, "no animation object survives the reply")
  assert.equal(done.replayed, 0, "a finished block must not animate again when later text arrives")
  assert.match(done.text, /第一段/)
  assert.match(done.text, /引用段落/)
  assert.match(done.text, /中间停顿后的新段落。/)
  assert.match(done.text, /结尾。/)
  assert.deepEqual(errors, [])
})
