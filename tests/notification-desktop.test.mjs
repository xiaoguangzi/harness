import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { desktop, serve, respond, request, configure, respondToTitle } from "./support/desktop.mjs"

async function until(condition, label = "") {
  for (let attempt = 0; attempt < 160; attempt++) {
    if (await condition()) return
    await delay(50)
  }
  assert.fail("Timed out waiting for " + label)
}

test("Desktop notifications report background turns, navigate on click and persist the switch", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "notifications")
  const project = join(home, "project")
  await mkdir(project)
  let release = Promise.withResolvers()
  let started = Promise.withResolvers()
  const gateway = await serve(t, async (req, res) => {
    let text = ""
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    if (respondToTitle(res, body)) return
    started.resolve()
    await release.promise
    respond(res, "完成通知测试\n第二行")
  })
  const { app, page } = await start(project, "zh_CN.UTF-8")
  try {
    await page.getByText("今天想完成什么？").waitFor()
    await configure(page, gateway)
    const supported = await app.evaluate(({ Notification }) => {
      globalThis.__notifications = []
      Notification.prototype.show = function() { globalThis.__notifications.push(this) }
      Notification.prototype.close = function() {}
      return Notification.isSupported()
    })
    if (!supported) return t.skip("desktop notifications are not supported on this system")
    const notifications = () => app.evaluate(() => globalThis.__notifications.map(item => ({
      id: item.id, title: item.title, body: item.body, groupId: item.groupId,
    })))
    const chat = page.locator(".composer textarea")
    await chat.fill("后台完成测试")
    await page.getByLabel("发送", { exact: true }).click()
    await started.promise
    // Leave the running conversation and hide the window so the turn finishes in the background.
    await page.getByLabel("新建任务", { exact: true }).click()
    const window = await app.browserWindow(page)
    await window.evaluate(win => win.close())
    await until(() => window.evaluate(win => !win.isVisible() || win.isMinimized()), "window hidden")
    release.resolve()
    await until(async () => (await notifications()).length === 1, "one completion notification")
    assert.deepEqual((await notifications())[0], {
      id: (await notifications())[0].id,
      title: "后台完成测试 · project",
      body: "完成通知测试",
      groupId: "harness-project",
    })
    assert.match((await notifications())[0].id, /^harness-/)
    // The same turn does not notify twice.
    await delay(400)
    assert.equal((await notifications()).length, 1)
    // Clicking the notification restores the window and opens that conversation.
    await app.evaluate(() => { globalThis.__notifications.at(-1).emit("click") })
    await until(() => window.evaluate(win => win.isVisible() && !win.isMinimized()), "window restored")
    await page.locator(".answer").getByText("完成通知测试").first().waitFor()

    // Focused and viewing the same session: a finishing turn does not notify.
    await app.evaluate(({ app }) => app.focus({ steal: true }))
    await window.evaluate(win => { win.show(); win.focus() })
    let focused = false
    for (let attempt = 0; attempt < 40 && !focused; attempt++) {
      focused = await window.evaluate(win => win.isFocused())
      if (!focused) await delay(50)
    }
    if (focused) {
      release = Promise.withResolvers()
      started = Promise.withResolvers()
      await chat.fill("聚焦查看中的任务")
      await page.getByLabel("发送", { exact: true }).click()
      await started.promise
      release.resolve()
      await until(async () => (await request(page, "/api/tasks")).body.every(task => task.status !== "running"), "focused turn finished")
      await delay(300)
      assert.equal((await notifications()).length, 1, "focused view suppresses notifications")
    }

    // The settings switch persists and suppresses later notifications.
    assert.deepEqual((await request(page, "/desktop/notifications")).body, {
      enabled: true, supported: true, permission: (await request(page, "/desktop/notifications")).body.permission,
    })
    await page.getByRole("button", { name: "设置", exact: true }).click()
    await page.getByRole("searchbox", { name: "搜索设置" }).fill("通知")
    await page.getByRole("button", { name: "桌面通知", exact: true }).click()
    await page.getByRole("checkbox", { name: "桌面通知" }).uncheck()
    await until(async () => (await request(page, "/desktop/notifications")).body.enabled === false, "notifications disabled")
    assert.equal(JSON.parse(await readFile(join(home, "app", "notifications.json"), "utf8")).enabled, false)
    await page.getByLabel("关闭设置").click()

    release = Promise.withResolvers()
    started = Promise.withResolvers()
    await chat.fill("关闭通知后的任务")
    await page.getByLabel("发送", { exact: true }).click()
    await started.promise
    await page.getByLabel("新建任务", { exact: true }).click()
    release.resolve()
    await until(async () => (await request(page, "/api/tasks")).body.every(task => task.status !== "running"), "second turn finished")
    await delay(300)
    assert.equal((await notifications()).length, 1)
  } catch (error) {
    if (page && !page.isClosed()) console.error(await page.locator("body").innerText())
    throw error
  }
})

test("A background permission prompt notifies once and opens the waiting conversation", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "notification-permission")
  const project = join(home, "project")
  await mkdir(project)
  await writeFile(join(home, "sample.sh"), "echo fixture\n")
  const release = Promise.withResolvers()
  const started = Promise.withResolvers()
  const gateway = await serve(t, async (req, res) => {
    let text = ""
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    if (respondToTitle(res, body)) return
    started.resolve()
    await release.promise
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_1", name: "bash", input: {} } })
    emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify({ command: "bash sample.sh" }) } })
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 10, output_tokens: 5 } })
    emit({ type: "message_stop" })
    res.end()
  })
  const { app, page } = await start(project, "zh_CN.UTF-8")
  try {
    await page.getByText("今天想完成什么？").waitFor()
    await configure(page, gateway)
    const supported = await app.evaluate(({ Notification }) => {
      globalThis.__notifications = []
      Notification.prototype.show = function() { globalThis.__notifications.push(this) }
      Notification.prototype.close = function() {}
      return Notification.isSupported()
    })
    if (!supported) return t.skip("desktop notifications are not supported on this system")
    const notifications = () => app.evaluate(() => globalThis.__notifications.map(item => ({ title: item.title, body: item.body })))
    await page.locator(".composer textarea").fill("需要确认的任务")
    await page.getByLabel("发送", { exact: true }).click()
    await started.promise
    await page.getByLabel("新建任务", { exact: true }).click()
    release.resolve()
    await until(async () => (await notifications()).length === 1, "permission notification")
    const [notice] = await notifications()
    assert.match(notice.title, /需要确认的任务 · project$/)
    assert.match(notice.body, /^等待确认：bash/)
    await delay(300)
    assert.equal((await notifications()).length, 1)
    await app.evaluate(() => { globalThis.__notifications.at(-1).emit("click") })
    await page.getByText("允许一次", { exact: true }).waitFor()
  } catch (error) {
    if (page && !page.isClosed()) console.error(await page.locator("body").innerText())
    throw error
  }
})

test("Signed macOS runtime delivers the settings test to Notification Center", {
  skip: process.platform !== "darwin" || process.env.HARNESS_TEST_NATIVE_NOTIFICATIONS !== "1",
}, async t => {
  const { default: runtime } = await import("../apps/desktop/runtime.cjs")
  const { home, start } = await desktop(t, "native-notification")
  const project = join(home, "project")
  await mkdir(project)
  const { app, page } = await start(project, "zh_CN.UTF-8", runtime)
  const id = "harness-desktop-notification-test"
  await app.evaluate(({ Notification }, id) => Notification.remove(id), id)
  await page.getByRole("button", { name: "设置", exact: true }).click()
  await page.getByRole("searchbox", { name: "搜索设置" }).fill("通知")
  await page.getByRole("button", { name: "桌面通知", exact: true }).click()
  await page.getByRole("button", { name: "发送测试通知" }).click()
  await page.getByText(/系统已接收测试通知/).waitFor()
  await until(() => app.evaluate(async ({ Notification }, id) =>
    (await Notification.getHistory()).some(item => item.id === id), id), "native notification history")
})
