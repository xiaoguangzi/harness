import assert from "node:assert/strict"
import { writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, configure, respondToTitle } from "./support/desktop.mjs"

test("Electron → Rust → approved Bash → streamed reply → SQLite resume and stop", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "ui")
  const requests = []
  const finish = Promise.withResolvers()
  const pending = Promise.withResolvers()
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    requests.push(message)
    if (requests.length > 2) {
      pending.resolve()
      return // keep the next request open until cancelled
    }
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    const first = requests.length === 1
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: first
      ? { type: "tool_use", id: "call_1", name: "bash", input: {} }
      : { type: "text", text: "" } })
    emit({ type: "content_block_delta", index: 0, delta: first
      ? { type: "input_json_delta", partial_json: JSON.stringify({ command: "bash sample.sh" }) }
      : { type: "text_delta", text: "任务" } })
    if (!first) {
      await finish.promise
      emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "完成" } })
    }
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: first ? "tool_use" : "end_turn" }, usage: { input_tokens: 100, output_tokens: 10 } })
    emit({ type: "message_stop" })
    res.end()
  })
  let app, page
  // The Bash tool permits running programs and delegates file reads to read.
  await writeFile(join(home, "sample.sh"), "echo fixture-8421\n")
  const launch = async () => {
    ;({ app, page } = await start(home))
    await page.getByText("今天想完成什么？").waitFor()
    assert.equal(await page.evaluate(() => typeof window.require), "undefined")
    assert.equal(await page.evaluate(async () => (await fetch("/api/config")).status), 403)
  }
  try {
    await launch()
    assert.equal(await page.getByRole("button", { name: "设置" }).count(), 1)
    await configure(page, gateway, { key: "fixture-secret" })
    assert(!JSON.stringify(await page.evaluate(async () => (await fetch("/api/info")).json())).includes("fixture-secret"))
    await page.locator("textarea").fill("读取样本")
    await page.getByLabel("发送").click()
    await page.getByText("允许一次").waitFor()
    assert.equal(requests.length, 1)
    await page.reload()
    await page.locator("nav").getByText("读取样本").click()
    await page.getByText("允许一次").click()
    await page.locator(".answer").getByText("任务", { exact: true }).waitFor()
    finish.resolve()
    await page.getByText("任务完成", { exact: true }).waitFor()
    assert.match(JSON.stringify(requests[1].messages.at(-1)), /fixture-8421/)
    await page.getByLabel("发送").waitFor()
    await app.close()
    await launch()
    await page.locator("nav").getByText("读取样本").click()
    await page.getByText("任务完成", { exact: true }).waitFor()
    await page.locator("textarea").fill("继续")
    await page.getByLabel("发送").click()
    await pending.promise
    await page.waitForFunction(async () => (await (await fetch("/desktop/background")).json()).awake)
    await page.getByLabel("停止任务").waitFor()
    await page.locator("textarea").fill("补充检查当前工作区里的变更")
    await page.getByLabel("追加指令").click()
    // It waits above the composer until the model reads it, and can be taken back until then.
    const queued = page.locator(".composer-queue").getByText("补充检查当前工作区里的变更", { exact: true })
    await queued.waitFor()
    await page.getByLabel("撤回并编辑").click()
    await queued.waitFor({ state: "detached" })
    assert.equal(await page.locator("textarea").inputValue(), "补充检查当前工作区里的变更")
    await page.getByLabel("追加指令").click()
    await queued.waitFor()
    await page.getByLabel("停止任务").click()
    await page.getByText("已停止").waitFor()
    await page.locator(".user").getByText("补充检查当前工作区里的变更", { exact: true }).waitFor()
    await queued.waitFor({ state: "detached" })
    await page.waitForFunction(async () => !(await (await fetch("/desktop/background")).json()).awake)
    await page.getByLabel("发送").waitFor()
    await app.close()
    await launch()
    await page.locator("nav").getByText("读取样本").click()
    await page.locator(".user").getByText("继续", { exact: true }).waitFor()
    await page.locator(".user").getByText("补充检查当前工作区里的变更", { exact: true }).waitFor()
  } catch (error) {
    if (page && !page.isClosed()) console.error(await page.locator("body").innerText())
    throw error
  }
})

test("Quitting Harness releases the main workspace without a main-process exception", { timeout: 20000 }, async t => {
  const { home, start } = await desktop(t, "quit")
  const { app, page } = await start(home)
  await page.waitForURL("app://**")
  await page.getByText("今天想完成什么？").waitFor()
  assert.equal(await page.evaluate(async () => (await fetch("/desktop/new", { method: "POST", headers: { "X-Harness": "1" } })).status), 200)
  const errors = []
  app.process().stderr.on("data", chunk => errors.push(chunk.toString()))
  await app.evaluate(({ dialog }) => {
    dialog.showErrorBox = (title, message) => console.error("QUIT_ERROR", title, message)
    process.on("uncaughtExceptionMonitor", error => console.error("QUIT_ERROR", error))
  })
  await app.close()
  assert.doesNotMatch(errors.join(""), /QUIT_ERROR|Object has been destroyed/)
})
