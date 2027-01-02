// Desktop runtime acceptance: Electron renderer, desktop main-process proxy,
// the real Rust server and real Bash process groups. Only the model is scripted.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { once } from "node:events"
import { access, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { describe, test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { api, desktop, request, respond, serve } from "./support/desktop.mjs"
import { callStatus, waitReason } from "../apps/web/src/runtime.ts"

const exists = file => access(file).then(() => true, () => false)

async function until(condition, label, seconds = 10) {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await delay(50)) {
    if (await condition()) return
  }
  assert.fail("Timed out waiting for " + label)
}

function toolCalls(res, calls) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  calls.forEach(([id, name, input], index) => {
    emit({ type: "content_block_start", index, content_block: { type: "tool_use", id, name, input: {} } })
    emit({ type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
    emit({ type: "content_block_stop", index })
  })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 10, output_tokens: 1 } })
  emit({ type: "message_stop" })
  res.end()
}

async function writeSettings(home, base_url) {
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/test", code_mode: false,
    providers: { local: { protocol: "anthropic", base_url, api_key: "fixture-only", models: { test: {} } } },
    shell: { snapshot: false },
    desktop: { full_access: true, subagents: true },
  }))
}

// One scripted model step per agent request; title requests are answered apart.
async function gateway(t, steps) {
  const requests = []
  const url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const body = JSON.parse(raw)
    if (!body.tools?.length) return respond(res, "运行时测试")
    requests.push(body)
    const step = steps[requests.length - 1]
    if (!step) return respond(res, "多余的请求")
    await step(res, body)
  })
  return { url, requests }
}

// Same-window workspaces are WebContentsViews; find the visible one.
async function findActivePage(app, windowId) {
  const handle = await app.evaluateHandle(({ BrowserWindow }, id) => BrowserWindow.fromId(id), windowId)
  for (const candidate of app.windows()) {
    if (candidate.isClosed() || candidate.url() !== "app://harness/") continue
    const marker = await candidate.evaluate(() => {
      document.documentElement.dataset.runtimeTestPage ??= crypto.randomUUID()
      return document.documentElement.dataset.runtimeTestPage
    }).catch(() => undefined)
    if (!marker) continue
    const selected = await handle.evaluate(async window => {
      const view = [...window.contentView.children].reverse().find(view => view.getVisible() && view.webContents?.getURL() === "app://harness/")
      return (view?.webContents || window.webContents).executeJavaScript("document.documentElement.dataset.runtimeTestPage").catch(() => undefined)
    })
    if (marker === selected) return candidate
  }
}

async function ready(page, path) {
  page.setDefaultTimeout(8000)
  await page.waitForURL("app://harness/")
  await page.locator(".current-project").getByText(path.split("/").pop(), { exact: true }).waitFor()
  return page
}

async function switchTo(app, from, path) {
  const owner = await app.browserWindow(from)
  const id = await owner.evaluate(window => window.id)
  const response = await request(from, "/desktop/open-project", { path })
  assert.equal(response.status, 200, JSON.stringify(response.body))
  assert.equal(response.body.opened, "here")
  let active
  await until(async () => {
    active = await findActivePage(app, id)
    return !!active
  }, "active page for " + path)
  return ready(active, path)
}

async function report(page) {
  if (page.isClosed()) return
  console.error((await page.locator("body").innerText()).slice(0, 6000))
}

describe("desktop runtime labels", () => {
  test("wait reasons follow the runtime snapshot", () => {
    const base = { id: 1, call_id: "call", tool: "bash", parent: null, elapsed_ms: 10 }
    assert.equal(callStatus({ ...base, phase: "preparing" }), "正在准备工具")
    assert.equal(callStatus({ ...base, phase: "permission" }), "等待权限确认")
    assert.equal(callStatus({ ...base, phase: "running" }), "运行中")
    assert.equal(callStatus({ ...base, phase: "finishing" }), "收到追加指令，等待当前操作安全结束")
    assert.equal(callStatus({ ...base, phase: "capacity" }), "后台已满，等待空位")
    assert.equal(callStatus({ ...base, phase: "post_hook" }), "等待执行后钩子")
    assert.equal(callStatus({ ...base, phase: "waiting", tasks: ["bash #1", "edit #2"] }), "等待 bash #1、edit #2")
    assert.equal(callStatus({ ...base, phase: "resource", resource: "the workspace", owner: "bash #1", background: null, queued: false }),
      "等待工作区 · bash #1 占用中")
    assert.equal(callStatus({ ...base, phase: "resource", resource: "resource `ssh:local`", owner: "bash #2", background: "shell_1", queued: true }),
      "等待资源 ssh:local · bash #2 · shell_1 排队中")
    assert.equal(callStatus({ ...base, phase: "resource", resource: "resource `file:/repo/src/a.ts`", owner: "edit #3", background: null, queued: false }),
      "等待文件 a.ts · edit #3 占用中")

    const running = { ...base, phase: "running" }
    const waiting = { ...base, id: 2, phase: "resource", resource: "the workspace", owner: "bash #1", background: null, queued: false }
    assert.equal(waitReason({ calls: [running, waiting], processes: [] }), "等待工作区 · bash #1 占用中")
    assert.equal(waitReason({ calls: [running], processes: [] }), undefined)
    assert.equal(waitReason({
      calls: [],
      processes: [
        { id: "shell_1", command: "sleep 10", service: false, elapsed_ms: 100 },
        { id: "shell_2", command: "serve", service: true, elapsed_ms: 100 },
      ],
    }), "后台运行中 · shell_1")
    assert.equal(waitReason(undefined), undefined)
  })
})

test("Desktop runtime: queue, withdraw, steer, background panel process stop and hard stop", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "runtime-ui")
  const project = join(home, "project")
  await mkdir(project)
  const { url, requests } = await gateway(t, [
    res => toolCalls(res, [["first", "bash", { command: "touch started; while [ ! -f release ]; do sleep 0.05; done; echo first-finished" }]]),
    res => toolCalls(res, [["second", "bash", { command: "touch second; while [ ! -f release-second ]; do sleep 0.05; done; touch finished" }]]),
    res => respond(res, "已收到追加指令"),
    res => respond(res, "后台命令已停止"),
    res => toolCalls(res, [["stop", "bash", { command: "touch stop-start; (sleep 1.5; touch stop-orphan) & wait" }]]),
    res => respond(res, "已恢复"),
  ])
  await writeSettings(home, url)
  const { page } = await start(project)
  try {
    const chat = page.locator(".composer textarea")
    await chat.waitFor()
    await chat.fill("运行长命令")
    await page.getByLabel("发送", { exact: true }).click()
    await until(() => exists(join(project, "started")), "first command")
    await page.getByLabel("停止任务", { exact: true }).waitFor()
    const [task] = (await api(page, "tasks")).body
    const state = async () => (await api(page, "tasks/" + task.id)).body

    // Queue: waits above the composer until the running tool reaches its boundary.
    await chat.fill("排队消息")
    await page.getByLabel("排队发送", { exact: true }).click()
    const queued = page.locator(".composer-queue li").filter({ hasText: "排队消息" })
    await queued.getByText("已排队", { exact: true }).waitFor()
    assert.equal((await state()).queued[0].delivery, "queue")
    await delay(400)
    assert.equal(requests.length, 1, "a queued message must not interrupt the running tool")
    await queued.getByLabel("撤回并编辑").click()
    await queued.waitFor({ state: "detached" })
    assert.equal(await chat.inputValue(), "排队消息")
    assert.deepEqual((await state()).queued, [])

    await page.getByLabel("排队发送", { exact: true }).click()
    await queued.waitFor()
    await writeFile(join(project, "release"), "")
    await until(() => requests.length >= 2, "queued message read at the tool boundary")
    assert.match(JSON.stringify(requests[1].messages), /排队消息/)
    assert.match(JSON.stringify(requests[1].messages), /first-finished/)
    await queued.waitFor({ state: "detached" })
    await until(() => exists(join(project, "second")), "second command")

    // Steer: the running command yields to the background and the message is read now.
    await chat.fill("追加消息")
    await page.getByLabel("追加指令", { exact: true }).click()
    await until(() => requests.length >= 3, "steered message")
    const steered = JSON.stringify(requests[2].messages)
    assert.match(steered, /追加消息/)
    assert.match(steered, /moved to the background as shell_1/)
    await page.locator(".answer").getByText("已收到追加指令", { exact: true }).waitFor()
    await page.locator(".user").getByText("追加消息", { exact: true }).waitFor()

    // The run status names the live background process; the sidebar background panel stops it.
    await page.locator(".run-status").getByText("后台运行中 · shell_1", { exact: true }).waitFor()
    const item = page.locator(".summary-background .runtime-item").filter({ hasText: "shell_1" })
    await item.getByText(/后台命令/).waitFor()
    await item.getByText(/release-second/).waitFor()
    await item.getByLabel("停止 shell_1", { exact: true }).click()
    await until(async () => (await state()).runtime.processes.length === 0, "stopped background process")
    await page.locator(".summary-background").waitFor({ state: "detached" })
    assert.equal(await page.getByLabel("后台命令", { exact: true }).count(), 0)
    await writeFile(join(project, "release-second"), "")
    await delay(250)
    assert.equal(await exists(join(project, "finished")), false, "a stopped background command must not continue")
    await until(() => requests.length >= 4, "stopped process notification")
    assert.match(JSON.stringify(requests[3].messages), /user stopped background command shell_1/)
    await page.locator(".answer").getByText("后台命令已停止", { exact: true }).waitFor()
    await page.getByLabel("发送", { exact: true }).waitFor()

    // Stop: cancels the turn, kills the foreground process group and keeps queued input.
    await chat.fill("停止测试")
    await page.getByLabel("发送", { exact: true }).click()
    await until(() => exists(join(project, "stop-start")), "stop test command")
    await page.getByLabel("停止任务", { exact: true }).waitFor()
    await chat.fill("停止时的追加")
    await page.getByLabel("排队发送", { exact: true }).click()
    const stopping = page.locator(".composer-queue li").filter({ hasText: "停止时的追加" })
    await stopping.getByText("已排队", { exact: true }).waitFor()
    await page.getByLabel("停止任务", { exact: true }).click()
    await page.locator(".note").getByText("已停止", { exact: true }).waitFor()
    await stopping.waitFor({ state: "detached" })
    await page.locator(".user").getByText("停止时的追加", { exact: true }).waitFor()
    await page.getByLabel("发送", { exact: true }).waitFor()
    await until(async () => {
      const next = await state()
      return next.runtime.calls.length === 0 && next.runtime.processes.length === 0
    }, "cleared runtime after stop")
    await delay(1700)
    assert.equal(await exists(join(project, "stop-orphan")), false, "a cancelled command must not leave descendants")

    // The same conversation keeps working after a hard stop.
    await chat.fill("恢复运行")
    await page.getByLabel("发送", { exact: true }).click()
    await page.locator(".answer").getByText("已恢复", { exact: true }).waitFor()
    await page.getByLabel("发送", { exact: true }).waitFor()
  } catch (error) {
    await report(page)
    throw error
  }
})

test("Desktop runtime: wait reason names resource conflicts without adding a background tab", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "runtime-wait")
  const project = join(home, "project")
  await mkdir(project)
  const { url, requests } = await gateway(t, [
    res => toolCalls(res, [
      ["writer", "bash", { command: "touch first; while [ ! -f release ]; do sleep 0.05; done; touch done" }],
      ["second", "bash", { command: "touch second; while [ ! -f release ]; do sleep 0.05; done; touch second-done" }],
    ]),
    res => respond(res, "两个命令都完成了"),
  ])
  await writeSettings(home, url)
  const { page } = await start(project)
  try {
    const chat = page.locator(".composer textarea")
    await chat.waitFor()
    await chat.fill("并发命令")
    await page.getByLabel("发送", { exact: true }).click()
    await until(() => exists(join(project, "first")) || exists(join(project, "second")), "first workspace writer")
    await page.locator(".run-status").getByText(/等待工作区/).waitFor()
    assert.match(await page.locator(".run-status strong").innerText(), /^等待工作区 · bash #\d+(?: · shell_\d+)? (?:占用中|排队中)$/)
    assert.equal(await page.locator(".summary-background").count(), 0)
    assert.equal(await page.getByLabel("后台命令", { exact: true }).count(), 0)
    await writeFile(join(project, "release"), "")
    await until(() => requests.length >= 2, "both commands")
    const answers = requests[1].messages.at(-1).content.filter(block => block.type === "tool_result")
    assert.equal(answers.length, 2)
    assert.ok(answers.every(block => !block.is_error))
    await page.locator(".answer").getByText("两个命令都完成了", { exact: true }).waitFor()
    assert.equal(await page.getByLabel("后台命令", { exact: true }).count(), 0)
  } catch (error) {
    await report(page)
    throw error
  }
})

test("Desktop workspaces: switching keeps active turns and background processes alive", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "runtime-workspaces")
  const projects = { a: join(home, "project-a"), b: join(home, "project-b"), c: join(home, "project-c") }
  await Promise.all(Object.values(projects).map(path => mkdir(path)))
  const releaseA = Promise.withResolvers()
  const startedA = Promise.withResolvers()
  const counts = {}
  let abortedA = false
  t.after(() => releaseA.resolve())
  const gatewayURL = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const body = JSON.parse(raw)
    if (!body.tools?.length) return respond(res, "工作区测试")
    // Both prompts occur in the same conversation. Prefer the newer one,
    // including the automatically triggered background completion turn.
    const prompt = ["项目 A 后台进程", "项目 A 长任务"].find(text => JSON.stringify(body.messages).includes(text))
    if (!prompt) return respond(res, "多余请求")
    counts[prompt] = (counts[prompt] || 0) + 1
    if (prompt === "项目 A 长任务") {
      startedA.resolve()
      res.on("close", () => { if (!res.writableEnded) abortedA = true })
      await releaseA.promise
      return respond(res, "项目 A 完成")
    }
    if (counts[prompt] === 1) {
      return toolCalls(res, [["bg", "bash", {
        command: "touch bg-start; while [ ! -f bg-release ]; do sleep 0.05; done; touch bg-done", yield_time_ms: 150,
      }]])
    }
    return respond(res, counts[prompt] === 2 ? "后台进程已启动" : "后台进程已完成")
  })
  await writeSettings(home, gatewayURL)
  const { app, page } = await start(projects.a)
  try {
    const chat = page => page.locator(".composer textarea")
    const a = await ready(page, projects.a)
    // Switch away immediately after sending, before the server's activity line
    // or the renderer's retain post can reach the desktop main process.
    await chat(a).fill("项目 A 长任务")
    await a.getByLabel("发送", { exact: true }).click()
    const b = await switchTo(app, a, projects.b)
    await startedA.promise
    const c = await switchTo(app, b, projects.c)
    await delay(150)
    assert.equal(abortedA, false, "switching workspaces must not cancel the running turn")
    assert.equal(counts["项目 A 长任务"], 1)
    const back = await switchTo(app, c, projects.a)
    await back.getByLabel("停止任务", { exact: true }).waitFor()
    releaseA.resolve()
    await back.locator(".answer").getByText("项目 A 完成", { exact: true }).waitFor()
    await back.getByLabel("发送", { exact: true }).waitFor()
    assert.equal(abortedA, false)
    assert.equal(counts["项目 A 长任务"], 1)

    // A background process retains its workspace after the turn has yielded,
    // even once the short activity grace period has expired.
    await chat(back).fill("项目 A 后台进程")
    await back.getByLabel("发送", { exact: true }).click()
    await until(() => exists(join(projects.a, "bg-start")), "background command")
    await back.locator(".answer").getByText("后台进程已启动", { exact: true }).waitFor()
    await back.locator(".run-status").getByText("后台运行中 · shell_1", { exact: true }).waitFor()
    await until(async () => (await api(back, "tasks")).body.some(task =>
      task.runtime?.processes?.some(process => process.id === "shell_1")), "background process in snapshot")
    await delay(150) // let the renderer report retain to the desktop main process
    await delay(5200) // outlast the desktop main process's activity grace period
    const nextB = await switchTo(app, back, projects.b)
    const nextC = await switchTo(app, nextB, projects.c)
    assert.equal((await request(nextC, "/desktop/background")).body.awake, true)
    await writeFile(join(projects.a, "bg-release"), "")
    await until(() => exists(join(projects.a, "bg-done")), "background process finished while hidden", 15)
    await until(() => counts["项目 A 后台进程"] >= 3, "background completion turn")
    const returned = await switchTo(app, nextC, projects.a)
    await returned.locator(".answer").getByText("后台进程已完成", { exact: true }).waitFor()
    await returned.getByLabel("发送", { exact: true }).waitFor()
  } catch (error) {
    for (const page of app.windows()) {
      if (!page.isClosed() && page.url() === "app://harness/") await report(page)
    }
    throw error
  }
})

test("Desktop runtime: cancel one foreground call from the journal, keep its sibling and inspect metrics", { timeout: 30000 }, async t => {
  const { home, start } = await desktop(t, "runtime-cancel")
  const project = join(home, "project")
  await mkdir(project)
  const { url, requests } = await gateway(t, [
    res => toolCalls(res, [
      ["writer", "bash", { command: "touch ready; sleep 30; touch late" }],
      ["after", "bash", { command: "touch complete" }],
    ]),
    res => respond(res, "仅取消了第一项"),
  ])
  await writeSettings(home, url)
  const { page } = await start(project)
  await page.locator(".composer textarea").fill("停止单个工具")
  await page.getByLabel("发送", { exact: true }).click()
  await until(() => exists(join(project, "ready")), "running command")
  const [cancelledTask] = (await api(page, "tasks")).body
  const journal = (await api(page, "tasks/" + cancelledTask.id + "/runtime")).body
  const writer = journal.tasks.find(item => item.call_id === "writer")
  assert.ok(writer, "running foreground call is in the runtime journal")
  const cancelled = await api(page, "tasks/" + cancelledTask.id + "/runtime/" + encodeURIComponent(writer.id) + "/cancel", "POST", {})
  assert.equal(cancelled.status, 200)
  await page.locator(".answer").getByText("仅取消了第一项", { exact: true }).waitFor()
  const pairs = requests[1].messages.at(-1).content.filter(b => b.type === "tool_result")
  assert.deepEqual(pairs.map(r => r.tool_use_id), ["writer", "after"])
  assert.equal(pairs[0].is_error, true)
  assert.ok(!pairs[1].is_error)
  assert.equal(await exists(join(project, "late")), false)
  assert.equal(await exists(join(project, "complete")), true)
  await page.getByLabel("查看轨迹", { exact: true }).click()
  await page.locator(".traj-runtime summary").click()
  await page.getByText("工具排队", { exact: true }).waitFor()
  await page.getByText("资源等待", { exact: true }).waitFor()
})

test("Electron can inspect and adopt a live process after a backend crash without resubmitting its command", { timeout: 32000 }, async t => {
  const { home, start } = await desktop(t, "runtime-adopt")
  const cwd = join(home,"project")
  await mkdir(cwd)
  const {url, requests} = await gateway(t, [
    res => toolCalls(res, [["build", "bash", {
      command: "echo $$ >> runs; echo before-crash; for ((i=0;i<600;i++)); do [ -e release ] && break; sleep .05; done; echo after-restart",
      run_in_background: true,
    }]]),
    res => respond(res, "后台编译中"),
    res => toolCalls(res, [["read-back", "bash_output", {shell_id:"shell_1"}]]),
    res => respond(res,"已收齐输出"),
  ])
  await writeSettings(home, url)
  const {page,app} = await start(cwd)
  await page.locator(".composer textarea").fill("恢复后台编译")
  await page.getByLabel("发送", {exact:true}).click()
  await page.locator(".answer").getByText("后台编译中").waitFor()
  const original = await readFile(join(cwd,"runs"),"utf8")
  const electron = app.process()
  const service = execFileSync("ps", ["-axo", "pid=,ppid=,command="], {encoding:"utf8"})
    .split("\n").map(row => row.trim().split(/\s+/))
    .find(([,ppid,...args]) => Number(ppid) === electron.pid && args.at(-1) === "--desktop")
  assert.ok(service)
  const closed = once(electron,"exit")
  process.kill(Number(service[0]),"SIGKILL")
  electron.kill("SIGKILL")
  await closed
  const {page: restored} = await start(cwd)
  try {
    await restored.locator(".session-list .session").first().click({timeout:2500}).catch(async () => {
      await restored.locator(".session-list").getByText(/恢复后台编译|运行时测试/).first().click()
    })
    const item = restored.locator(".summary-background .runtime-item").filter({hasText:"shell_1"})
    await item.getByText(/已核验本机进程/).waitFor()
    await item.getByText("查看输出",{exact:true}).click()
    await item.locator("pre").getByText("before-crash").waitFor()
    await item.getByRole("button",{name:"接管进程"}).click()
    await until(async () => (await api(restored,"tasks")).body[0].runtime.processes.length === 1, "adopted process")
    assert.equal(requests.length,2)
    await writeFile(join(cwd,"release"),"")
    await restored.locator(".answer").getByText("已收齐输出").waitFor()
    assert.match(JSON.stringify(requests[3].messages.at(-1)),/before-crash.*after-restart/)
    assert.equal(await readFile(join(cwd,"runs"),"utf8"),original)
  } catch (error) {
    await report(restored)
    throw error
  }
})
