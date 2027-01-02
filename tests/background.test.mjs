import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { desktop, configure, request, respond, serve } from "./support/desktop.mjs"

async function until(condition) {
  for (let attempt = 0; attempt < 100; attempt++) {
    if (await condition()) return
    await delay(50)
  }
  assert.fail("Timed out waiting for " + condition)
}

test("Closing the desktop keeps a live task, power assertion and draft until completion", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "background")
  const project = join(home, "project")
  await mkdir(project)
  const release = Promise.withResolvers()
  t.after(() => release.resolve())
  const gateway = await serve(t, async (req, res) => {
    for await (const chunk of req) { /* consume */ }
    res.writeHead(200, { "content-type": "text/event-stream" })
    res.flushHeaders()
    await release.promise
    respond(res, "后台执行完毕")
  })
  const { app, page } = await start(project, "zh_CN.UTF-8")
  await page.getByText("今天想完成什么？").waitFor()
  await configure(page, gateway)
  const state = async () => (await request(page, "/desktop/background")).body
  assert.deepEqual(await state(), { background: true, keepAwake: "tasks", awake: false })
  assert.equal((await request(page, "/desktop/background", { background: true, keepAwake: "bad" })).status, 400)
  const chat = page.locator(".composer textarea")
  await chat.fill("继续执行")
  await page.getByLabel("发送", { exact: true }).click()
  await page.getByLabel("停止任务", { exact: true }).waitFor()
  await chat.fill("未发送草稿")
  await until(async () => (await state()).awake)
  const window = await app.browserWindow(page)
  await window.evaluate(win => win.close())
  await until(() => window.evaluate(win => !win.isVisible() || win.isMinimized()))
  const pid = app.process().pid
  const systemAssertion = () => execFileSync("pmset", ["-g", "assertions"], { encoding: "utf8" })
    .split(/\n(?=\s*pid \d+\()/).some(entry =>
      entry.includes("(caffeinate)") && entry.includes("PreventSystemSleep") &&
      entry.includes("Created for PID: " + pid + "."))
  const assertion = () => execFileSync("pmset", ["-g", "assertions"], { encoding: "utf8" })
    .split("\n").filter(line => line.includes("pid " + pid + "(")).join("\n")
  if (process.platform === "darwin") {
    await until(() => /NoIdleSleepAssertion|PreventUserIdleSystemSleep/.test(assertion()))
    await until(systemAssertion)
    assert.doesNotMatch(assertion(), /PreventUserIdleDisplaySleep/)
  }
  release.resolve()
  await until(async () => !(await state()).awake)
  if (process.platform === "darwin") await until(() => !/NoIdleSleepAssertion|PreventUserIdleSystemSleep/.test(assertion()))
  if (process.platform === "darwin") await until(() => !systemAssertion())
  assert.equal((await request(page, "/api/tasks")).body[0].status, "idle")
  await app.evaluate(({ app }) => app.emit("activate"))
  await until(() => window.evaluate(win => win.isVisible() && !win.isMinimized()))
  await page.locator(".answer").getByText("后台执行完毕", { exact: true }).waitFor()
  assert.equal(await chat.inputValue(), "未发送草稿")
  await page.getByRole("button", { name: "设置", exact: true }).click()
  await page.getByRole("searchbox").fill("熄屏")
  await page.getByRole("button", { name: "后台运行", exact: true }).click()
  await page.getByRole("button", { name: /只要 Harness/ }).click()
  await page.getByText("正在阻止自动睡眠", { exact: true }).waitFor()
  assert.equal((await state()).awake, true)
  await page.getByRole("button", { name: /跟随系统/ }).click()
  await page.getByText("允许自动睡眠", { exact: true }).waitFor()
  await page.getByLabel("关窗后继续运行").uncheck()
  await until(async () => !(await state()).background)
  await app.close()
  const restarted = await start(project)
  await restarted.page.getByText("今天想完成什么？").waitFor()
  assert.deepEqual((await request(restarted.page, "/desktop/background")).body, { background: false, keepAwake: "off", awake: false })
})
