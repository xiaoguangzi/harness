import assert from "node:assert/strict"
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, respond, api as request } from "./support/desktop.mjs"

function toolUse(res, index, name, input) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "o" + index, name, input: {} } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 100, output_tokens: 10 } })
  emit({ type: "message_stop" })
  res.end()
}

function resultsIn(message) {
  return message.messages
    .flatMap(entry => (Array.isArray(entry.content) ? entry.content : []))
    .filter(block => block.type === "tool_result")
    .map(block => ({ value: block.content, isError: block.is_error === true }))
}

test("A project coordinator is a separate entry that dispatches sessions instead of working itself", { timeout: 90000 }, async t => {
  const homeRoot = await mkdtemp(join(tmpdir(), "harness-orchestrator-config-"))
  t.after(() => rm(homeRoot, { recursive: true, force: true }))
  const gatewayUrl = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    // Auto-naming requests carry no tools; answer them with a plain title.
    if (!message.tools?.length) return respond(res, "项目会话")
    const results = resultsIn(message)
    const first = message.messages[0]?.content?.map?.(block => block.text ?? "").join("") ?? ""
    if (first.includes("项目任务")) {
      if (!results.length) return toolUse(res, 2, "ask_user_question", {
        question: "这次要同时支持 Apple 芯片和 Intel 机型吗？",
        options: [{ label: "两个版本都打包", description: "" }, { label: "仅 Apple 芯片", description: "" }],
      })
      assert.match(String(results[0].value), /两个版本都打包|selected/)
      if (results.length === 1) return toolUse(res, 4, "write", { path: "release.md", content: "Apple and Intel" })
      assert.equal(results[1].isError, false)
      return respond(res, "项目任务完成")
    }
    // The coordinator's wake-up turn after the dispatched session reported
    // back: the notification rides on its inbox as the latest user message,
    // after the earlier session_create tool result.
    const last = JSON.stringify(message.messages.at(-1))
    if (last.includes("再派发一次")) {
      assert.ok(message.tools.some(t => t.name === "session_create"))
      assert.ok(!message.tools.some(t => t.name === "bash"))
      return toolUse(res, 3, "session_create", { prompt: "再次检查", title: "重启后检查" })
    }
    if (first.includes("再次检查")) return respond(res, "项目任务完成")
    if (last.includes("<session-notification>")) {
      assert.match(last, /项目任务完成/, "the notification carries the session's reply: " + last)
      return respond(res, "协调者收到汇报")
    }
    if (!results.length) {
      // The coordinator's tool list: only orchestration and read-only context.
      const names = message.tools.map(tool => tool.name).sort()
      assert.ok(names.includes("session_create"), JSON.stringify(names))
      assert.ok(names.includes("session_list"), JSON.stringify(names))
      assert.ok(!names.includes("bash"), "coordinator must not run commands: " + JSON.stringify(names))
      assert.ok(!names.includes("edit"), "coordinator must not edit files: " + JSON.stringify(names))
      assert.ok(!names.includes("write"), "coordinator must not write files: " + JSON.stringify(names))
      const system = JSON.stringify(message.system)
      assert.match(system, /coordinator/i)
      return toolUse(res, 1, "session_create", { prompt: "项目任务", title: "macOS 安装包" })
    }
    if (results.length === 1) {
      assert.equal(results[0].isError, false, String(results[0].value))
      const created = JSON.parse(results[0].value)
      assert.ok(created.session_id, "session_create must return session_id: " + results[0].value)
      // session_create is non-blocking: the session is still running when the
      // tool result comes back.
      assert.equal(created.background, true, "session_create must return at once: " + results[0].value)
      return respond(res, "已派发任务")
    }
    return respond(res, "完成")
  })
  const settings = {
    model: "local/test",
    code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: gatewayUrl, api_key: "fixture-only", models: { test: {} } } },
    desktop: { tool_mode: "full", subagents: true },
  }
  const { home, start } = await desktop(t, "orchestrator", homeRoot)
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness", "settings.json"), JSON.stringify(settings))
  const { page, app } = await start(home)
  await page.getByText("今天想完成什么？").waitFor()
  // A separate "新建项目" entry, distinct from 新聊天.
  await page.getByRole("button", { name: "新建项目", exact: true }).click()
  const name = "桌面端 1.4 发布准备"
  await page.getByLabel("项目名称").fill(name)
  await page.getByLabel("项目目标").fill("准备好 1.4 桌面版，周五发布。")
  await page.getByRole("button", { name: "创建项目" }).click()
  await page.locator(".answer").getByText("已派发任务", { exact: true }).first().waitFor()
  await page.locator(".thread-question").getByText("两个版本都打包").waitFor()
  await page.locator(".thread-group.attention").getByText("macOS 安装包").waitFor()
  await page.locator(".project-group-title").getByText(name).waitFor()
  assert.equal(await page.locator(".session-list .session").count(), 0)
  await page.locator(".thread-links button").getByText("macOS 安装包").click()
  await page.locator(".decision").getByText("两个版本都打包").waitFor()
  await page.getByLabel("返回项目主对话").click()
  await page.locator(".thread-question").getByText("两个版本都打包").click()
  await page.locator(".project-decision").getByText("查看权限请求").click()
  await page.locator(".decision").getByText("允许一次").click()
  await page.getByLabel("返回项目主对话").click()
  // When the dispatched session finishes, its report wakes the coordinator for
  // another turn without the user sending anything.
  await page.locator(".answer").getByText("协调者收到汇报", { exact: true }).waitFor({ timeout: 30000 })
  await page.getByLabel("发送", { exact: true }).waitFor()

  const tasks = (await request(page, "tasks")).body
  const coordinator = tasks.find(task => task.orchestrator)
  assert.ok(coordinator, "the coordinator task is marked: " + JSON.stringify(tasks))
  assert.ok(coordinator.project_id, "the coordinator owns a project: " + JSON.stringify(coordinator))
  const child = tasks.find(task => task.title === "macOS 安装包")
  assert.ok(child, "the dispatched session exists: " + JSON.stringify(tasks))
  assert.equal(child.project_id, coordinator.project_id, "the session inherits the coordinator's project")

  await page.locator(".thread-group.done").getByText(child.title).waitFor()
  assert.equal(await page.locator(".thread-question").count(), 0)
  const saved = (await request(page, "sessions")).body.find(s => s.id === coordinator.session_id)
  assert.equal(saved.orchestrator, true)
  assert.equal(saved.title, name)
  await page.locator(".project-tabs").getByText("更改").click()
  await page.locator(".project-files").getByText("release.md").click()
  await page.locator(".project-files").getByText(/Apple and Intel/).first().waitFor()
  await page.locator(".project-tabs").getByText("任务").click()
  await app.close()
  const { page: restored } = await start(home)
  await restored.locator(".project-group-title").getByText(name).click()
  await restored.locator(".main-caption").getByText("主对话").waitFor()
  await restored.locator(".thread-group.saved").getByText(child.title).waitFor()
  await restored.getByLabel("消息", { exact: true }).fill("再派发一次")
  await restored.getByLabel("发送", { exact: true }).click()
  await restored.locator(".thread-item").getByText("重启后检查").waitFor()
  const after = (await request(restored, "tasks")).body
  assert.equal(after.find(t => t.title === "重启后检查").project_id, coordinator.project_id)
})

test("session_wait yields, and a killed project can resume a steered child and report once to its creator", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "session-recovery")
  let waitingRequest
  let childCalls = 0
  let reports = 0
  let snapshot
  const gatewayUrl = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (!message.tools?.length) return respond(res, "恢复测试")
    const last = JSON.stringify(message.messages.at(-1))
    const all = JSON.stringify(message.messages)
    if (JSON.stringify(message.messages[0]).includes("慢速子任务")) {
      childCalls++
      if (childCalls === 1) {
        waitingRequest = res
        return // Block the first model request, before any tool result.
      }
      assert.match(last, /上次中断处继续/)
      assert.equal(all.split("额外条件421").length, 2)
      return respond(res, "子任务结果421")
    }
    if (last.includes("<session-notification>")) {
      assert.match(last, /子任务结果421/)
      reports++
      return respond(res, "已收到恢复后的汇报")
    }
    if (last.includes("先回答另一个问题")) return respond(res, "追加问题已处理")
    const results = resultsIn(message)
    if (!results.length) return toolUse(res, 1, "session_create", { prompt: "慢速子任务", title: "子任务421" })
    if (results.length === 1) {
      const { session_id } = JSON.parse(results[0].value)
      return toolUse(res, 2, "session_wait", { session_id, timeout_ms: 600000 })
    }
    snapshot = JSON.parse(results[1].value)
    return respond(res, "后台执行中")
  })
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness", "settings.json"), JSON.stringify({
    model: "local/test", code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: gatewayUrl, api_key: "fixture-only", models: { test: {} } } },
    desktop: { tool_mode: "full", subagents: true },
  }))
  const { page, app } = await start(home)
  await page.getByRole("button", { name: "新建项目", exact: true }).click()
  await page.getByLabel("项目名称").fill("恢复测试")
  await page.getByLabel("项目目标").fill("派发一项检查")
  await page.getByRole("button", { name: "创建项目" }).click()
  await page.locator(".answer").getByText("后台执行中").waitFor()
  assert.equal(snapshot.active, true)
  assert.equal(snapshot.timed_out, false)
  await page.getByLabel("消息", { exact: true }).fill("先回答另一个问题")
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".answer").getByText("追加问题已处理").waitFor()
  assert.ok(waitingRequest && !waitingRequest.writableEnded)
  const child = (await request(page, "tasks")).body.find(task => task.title === "子任务421")
  assert.equal((await request(page, "tasks/" + child.id + "/messages", "POST", { prompt: "额外条件421" })).status, 200)
  // Kill both processes. No orderly shutdown, cancellation or final autosave.
  const { execFileSync } = await import("node:child_process")
  const electron = app.process()
  const server = execFileSync("ps", ["-axo", "pid=,ppid=,command="], { encoding: "utf8" })
    .split("\n").map(line => line.trim().split(/\s+/))
    .find(([, ppid, ...cmd]) => Number(ppid) === electron.pid && cmd.at(-1) === "--desktop")
  assert.ok(server)
  const exited = new Promise(resolve => electron.once("exit", resolve))
  electron.kill("SIGKILL")
  process.kill(Number(server[0]), "SIGKILL")
  await exited
  const { page: restored, app: reopened } = await start(home)
  await restored.locator(".project-group-title").getByText("恢复测试").click()
  await restored.locator(".thread-group.interrupted").getByText("子任务421").click()
  assert.equal(childCalls, 1, "opening history must not replay side effects")
  await restored.getByText("额外条件421", { exact: true }).waitFor()
  await restored.getByRole("button", { name: "继续任务" }).click()
  await restored.locator(".answer").getByText("子任务结果421").waitFor()
  await restored.getByLabel("返回项目主对话").click()
  await restored.locator(".answer").getByText("已收到恢复后的汇报").waitFor()
  const tasks = (await request(restored, "tasks")).body
  assert.equal(tasks.length, 2)
  assert.ok(tasks.every(task => !task.interrupted))
  assert.equal(tasks.find(task => task.title === child.title).session_id, child.session_id)
  await reopened.close()
  const { page: again } = await start(home)
  await again.locator(".project-group-title").getByText("恢复测试").click()
  await again.locator(".answer").getByText("已收到恢复后的汇报").waitFor()
  assert.equal(await again.getByRole("button", { name: "继续任务" }).count(), 0)
  assert.equal(reports, 1)
  assert.equal(childCalls, 2)
})
