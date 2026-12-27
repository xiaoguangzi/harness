import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, respond, request, configure, respondToTitle } from "./support/desktop.mjs"

test("Projects stay in one window with isolated drafts, live tasks, editors and browser tabs", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "projects")
  const projects = { a: join(home, "project-a"), b: join(home, "project-b"), c: join(home, "project-c") }
  await Promise.all(Object.values(projects).map(path => mkdir(path)))
  await writeFile(join(projects.a, "notes.md"), "# Saved notes")
  const prompts = { a: "项目 A 并发任务", b: "项目 B 并发任务" }
  const replies = { a: "项目 A 已独立完成", b: "项目 B 已独立完成" }
  const started = { a: Promise.withResolvers(), b: Promise.withResolvers() }
  const release = { a: Promise.withResolvers(), b: Promise.withResolvers() }
  const calls = []
  let active = 0
  let maxActive = 0
  const gateway = await serve(t, async (req, res) => {
    let text = ""
    for await (const chunk of req) text += chunk
    const body = JSON.parse(text)
    if (respondToTitle(res, body)) return
    const key = Object.keys(prompts).find(key => JSON.stringify(body.messages).includes(prompts[key]))
    if (!key) { res.writeHead(400); res.end("Unknown project fixture"); return }
    calls.push({ key, body })
    active++
    maxActive = Math.max(maxActive, active)
    res.writeHead(200, { "content-type": "text/event-stream" })
    res.flushHeaders()
    started[key].resolve()
    await release[key].promise
    respond(res, replies[key])
    active--
  })
  t.after(() => { release.a.resolve(); release.b.resolve() })
  const site = await serve(t, (_req, res) => {
    res.setHeader("content-type", "text/html")
    res.end("<title>Retained project browser</title><input id='draft' value='browser draft'>")
  })
  let { app, page } = await start(projects.a)
  await app.evaluate(({ dialog }) => { dialog.showMessageBoxSync = () => 1 })
  const project = (page, path) => page.locator(".project-row").filter({ has: page.getByTitle(path, { exact: true }) })
  const chat = page => page.locator(".composer textarea")
  const windowIds = () => app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows().map(window => window.id).sort())
  async function ready(page, path) {
    page.setDefaultTimeout(8000)
    await page.waitForURL("app://harness/")
    await page.locator(".current-project").getByText(path.split("/").pop(), { exact: true }).waitFor()
    return page
  }
  async function activePage(windowId) {
    const handle = await app.evaluateHandle(({ BrowserWindow }, id) => BrowserWindow.fromId(id), windowId)
    for (const candidate of app.windows()) {
      if (candidate.url() !== "app://harness/") continue
      const marker = await candidate.evaluate(() => {
        document.documentElement.dataset.projectTestPage ??= crypto.randomUUID()
        return document.documentElement.dataset.projectTestPage
      })
      const selected = await handle.evaluate(async window => {
        const view = [...window.contentView.children].reverse().find(view => view.getVisible() && view.webContents?.getURL() === "app://harness/")
        return (view?.webContents || window.webContents).executeJavaScript("document.documentElement.dataset.projectTestPage")
      })
      if (marker === selected) return candidate
    }
    assert.fail("Active project page was not found")
  }
  async function addProject(from, path) {
    const owner = await app.browserWindow(from)
    const id = await owner.evaluate(window => window.id)
    await app.evaluate(({ dialog }, path) => {
      dialog.showOpenDialog = async () => ({ canceled: false, filePaths: [path] })
    }, path)
    const created = app.waitForEvent("window", { timeout: 12000 })
    await from.getByRole("button", { name: "添加工作区", exact: true }).click()
    const result = await created
    await ready(result, path)
    assert.equal(await (await app.browserWindow(result)).evaluate(window => window.id), id)
    return result
  }
  async function switchProject(from, path, expected, session) {
    const owner = await app.browserWindow(from)
    const id = await owner.evaluate(window => window.id)
    const ids = await windowIds()
    if (session) await project(from, path).getByRole("button", { name: session, exact: true }).click()
    else await project(from, path).getByTitle(path, { exact: true }).click()
    await ready(expected, path)
    await expected.waitForFunction(() => document.hasFocus())
    assert.equal(await activePage(id), expected)
    assert.deepEqual(await windowIds(), ids)
    return expected
  }
  try {
    const a = await ready(page, projects.a)
    const [mainId] = await windowIds()
    await configure(a, gateway)
    await chat(a).fill("项目 A 新聊天草稿")
    await a.locator('input[type="file"]').setInputFiles({ name: "draft.txt", mimeType: "text/plain", buffer: Buffer.from("project A attachment") })
    const b = await addProject(a, projects.b)
    assert.deepEqual(await windowIds(), [mainId])
    assert.equal(await chat(b).inputValue(), "")
    assert.equal(await b.locator(".composer-file").count(), 0)
    await chat(b).fill("项目 B 新聊天草稿")
    await switchProject(b, projects.a, a)
    assert.equal(await chat(a).inputValue(), "项目 A 新聊天草稿")
    await a.getByRole("button", { name: "移除 draft.txt", exact: true }).click()
    await chat(a).fill(prompts.a)
    await a.getByLabel("发送", { exact: true }).click()
    await started.a.promise
    await a.getByLabel("停止任务", { exact: true }).waitFor()
    await chat(a).fill("项目 A 当前任务草稿")
    await switchProject(a, projects.b, b)
    assert.equal(await chat(b).inputValue(), "项目 B 新聊天草稿")
    await chat(b).fill(prompts.b)
    await b.getByLabel("发送", { exact: true }).click()
    await started.b.promise
    await b.getByLabel("停止任务", { exact: true }).waitFor()
    await chat(b).fill("项目 B 当前任务草稿")
    assert.equal(maxActive, 2)
    const taskA = (await request(a, "/api/tasks")).body[0]
    const taskB = (await request(b, "/api/tasks")).body[0]
    assert.equal(taskA.id, taskB.id)
    assert.notEqual(taskA.session_id, taskB.session_id)
    for (const key of ["a", "b"]) {
      const messages = JSON.stringify(calls.find(call => call.key === key).body.messages)
      assert(messages.includes(prompts[key]))
      assert(!messages.includes(prompts[key === "a" ? "b" : "a"]))
    }
    await switchProject(b, projects.a, a, prompts.a)
    assert.equal(await chat(a).inputValue(), "项目 A 当前任务草稿")
    release.a.resolve()
    await a.locator(".answer").getByText(replies.a, { exact: true }).waitFor()
    assert.equal((await request(a, "/desktop/background")).body.awake, true)
    await switchProject(a, projects.b, b, prompts.b)
    assert.equal(await chat(b).inputValue(), "项目 B 当前任务草稿")
    release.b.resolve()
    await b.locator(".answer").getByText(replies.b, { exact: true }).waitFor()
    await b.waitForFunction(async () => !(await (await fetch("/desktop/background")).json()).awake)
    assert.equal(calls.length, 2)
    await switchProject(b, projects.a, a, prompts.a)
    await a.getByRole("button", { name: "在 project-b 新聊天", exact: true }).click()
    await b.waitForFunction(() => document.hasFocus())
    assert.equal(await chat(b).inputValue(), "")
    assert.equal(await b.getByText("今天想完成什么？").count(), 1)
    await b.locator(".project-row.current").getByRole("button", { name: prompts.b, exact: true }).click()
    await b.waitForFunction(() => document.querySelector(".composer textarea")?.value === "项目 B 当前任务草稿")
    await switchProject(b, projects.a, a)
    await a.getByRole("button", { name: "工作空间", exact: true }).click()
    await a.locator(".tree").getByText("notes.md", { exact: true }).click()
    await a.getByRole("button", { name: "编辑", exact: true }).click()
    await a.locator(".cm-content").click()
    await a.keyboard.press("ControlOrMeta+a")
    await a.keyboard.insertText("# Unsaved project A edit")
    await a.getByText("预览 *", { exact: true }).waitFor()
    await switchProject(a, projects.b, b)
    await switchProject(b, projects.a, a)
    assert.match(await a.locator(".cm-content").innerText(), /Unsaved project A edit/)
    assert.equal(await readFile(join(projects.a, "notes.md"), "utf8"), "# Saved notes")
    await a.getByRole("button", { name: "保存", exact: true }).click()
    await a.getByText("预览", { exact: true }).waitFor()
    assert.equal(await readFile(join(projects.a, "notes.md"), "utf8"), "# Unsaved project A edit")
    await a.getByRole("button", { name: "更多", exact: true }).click()
    await a.getByRole("complementary", { name: "侧栏" }).getByRole("button", { name: "浏览器", exact: true }).click()
    await a.getByLabel("网址").fill(site)
    await a.getByLabel("网址").press("Enter")
    await a.locator(".browser-tab.selected").getByText("Retained project browser", { exact: true }).waitFor()
    const browserTab = (await request(a, "/desktop/browser", { action: "tabs" })).body.active
    await switchProject(a, projects.b, b)
    assert.equal((await request(b, "/desktop/browser", { action: "tabs" })).body.tabs.length, 0)
    await switchProject(b, projects.a, a)
    assert.equal((await request(a, "/desktop/browser", { action: "tabs" })).body.active, browserTab)
    const visible = await app.evaluate(({ BrowserWindow }, id) => BrowserWindow.fromId(id).contentView.children.filter(view => view.getVisible()).map(view => view.webContents?.getTitle()), mainId)
    assert.equal(visible.at(-1), "Retained project browser")
    const c = await addProject(a, projects.c)
    assert.deepEqual(await windowIds(), [mainId])
    await switchProject(c, projects.b, b)
    assert.deepEqual(await windowIds(), [mainId])
    assert.equal(await chat(b).inputValue(), "项目 B 当前任务草稿")
    await switchProject(b, projects.a, a)
    assert.equal(await activePage(mainId), a)
    assert.equal((await windowIds()).length, 1)
    assert.equal(calls.length, 2)
    await app.close()
    const restarted = await start()
    app = restarted.app
    page = await ready(restarted.page, projects.a)
    await page.locator(".project-row.current").getByRole("button", { name: prompts.a, exact: true }).click()
    await page.locator(".answer").getByText(replies.a, { exact: true }).waitFor()
    assert.equal((await windowIds()).length, 1)
    assert.equal(calls.length, 2)
  } catch (error) {
    console.error(error)
    for (const page of app.windows()) {
      if (!page.isClosed() && page.url() === "app://harness/") console.error((await page.locator("body").innerText()).slice(0, 10000))
    }
    throw error
  }
})
