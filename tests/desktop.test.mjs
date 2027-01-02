import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { desktop, serve, configure, request, respond, respondToTitle } from "./support/desktop.mjs"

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

test("Provider deletion clears only its selections and switches the next turn to a valid model", { timeout: 35000 }, async t => {
  const { home, start } = await desktop(t, "remove-provider")
  const requests = []
  const pending = Promise.withResolvers()
  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (respondToTitle(res, message)) return
    requests.push([req.headers["x-api-key"], message.model])
    if (requests.length === 1) pending.resolve(res)
    else respond(res, "第二次完成")
  })
  const settings = join(home, ".harness/settings.json")
  const read = async () => JSON.parse(await readFile(settings, "utf8"))
  const kept = { protocol: "anthropic", base_url: gateway, api_key: "keep", models: { "org/shared": { max_tokens: 555 } } }
  await mkdir(join(home, ".harness"))
  await writeFile(settings, JSON.stringify({
    providers: { relay: { ...kept, api_key: "remove" }, "relay-2": kept },
    model: "relay/org/shared", subagent_model: "relay/other", advisor_model: "relay/advisor", title_model: "relay-2/org/shared",
  }))
  const { page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  await page.locator("textarea").fill("第一次")
  await button("发送").click()
  const first = await pending.promise
  await button("设置").click()
  await button("模型与服务").click()
  await button("删除服务 relay").click()
  await button("取消").click()
  assert.equal((await read()).model, "relay/org/shared")
  await button("删除服务 relay").click()
  await button("确认删除服务").click()
  await page.getByText("已删除服务 relay。").waitFor()
  const saved = await read()
  assert.deepEqual(saved.providers, { "relay-2": kept })
  for (const key of ["model", "subagent_model", "advisor_model"]) assert.ok(!(key in saved))
  assert.equal(saved.title_model, "relay-2/org/shared")
  assert.equal((await request(page, "/api/providers", { provider: "relay" }, "DELETE")).status, 400)
  assert.deepEqual(await read(), saved)
  await button("关闭设置").click()
  respond(first, "第一次完成")
  await page.getByText("第一次完成", { exact: true }).waitFor()
  await page.locator("textarea").fill("第二次")
  await button("发送").click()
  await page.getByText("第二次完成", { exact: true }).waitFor()
  assert.deepEqual(requests, [["remove", "org/shared"], ["keep", "org/shared"]])
})

test("Empty and disabled services can be deleted, model drafts and discovery stay on their own service", { timeout: 35000 }, async t => {
  const { home, start } = await desktop(t, "provider-models")
  const discovery = Promise.withResolvers()
  const gateway = await serve(t, (_, res) => discovery.resolve(res))
  const { app, page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  await button("连接模型服务").click()
  for (const name of ["anthropic", "other"]) {
    await button("添加服务").click()
    await page.getByLabel("服务名称").fill(name)
    await page.getByLabel("服务地址").fill(gateway)
    await button("保存服务").click()
    await button("为 " + name + " 添加模型").waitFor()
    assert.equal((await request(page, "/api/info")).body.config.active, null)
  }
  await button("为 anthropic 添加模型").click()
  await page.getByLabel("上下文长度").fill("50000")
  await page.getByLabel("支持思考").uncheck()
  await button("获取模型列表").click()
  const response = await discovery.promise
  await button("取消").click()
  await button("为 other 添加模型").click()
  const loaded = page.waitForResponse(res => res.url().endsWith("/api/providers/models"))
  response.end(JSON.stringify({ data: [{ id: "should-not-appear" }] }))
  await loaded
  assert.equal(await page.getByLabel("上下文长度").inputValue(), "")
  assert.equal(await page.getByLabel("支持思考").isChecked(), true)
  assert.equal(await page.locator(".provider-model-discovery select").count(), 0)
  await button("取消").click()
  await page.getByLabel("启用 anthropic 服务").click()
  await page.getByText("已关闭服务 anthropic").waitFor()
  await button("删除服务 anthropic").click()
  await button("确认删除服务").click()
  await page.getByText("已删除服务 anthropic。").waitFor()
  await button("为 other 添加模型").click()
  await page.getByLabel("模型 ID").fill("shared")
  await page.getByLabel("同时设为默认模型").check()
  await button("保存模型").click()
  await page.getByText("已添加模型 shared，并设为默认模型。").waitFor()
  // A second project's live client must also stop offering the deleted service.
  const path = join(home, "second-project")
  await mkdir(path)
  const opened = app.waitForEvent("window")
  assert.equal((await request(page, "/desktop/open-project?window=new", { path })).status, 200)
  const second = await opened
  await second.getByLabel("选择模型", { exact: true }).waitFor()
  await page.bringToFront()
  await button("删除服务 other").click()
  await button("确认删除服务").click()
  await page.getByText("尚无模型服务。添加服务后即可开始新任务。").waitFor()
  await button("关闭设置").click()
  await button("连接模型服务").waitFor()
  const config = (await request(page, "/api/info")).body.config
  assert.equal(config.active, null)
  assert.deepEqual(config.providers, [])
  await second.getByRole("button", { name: "连接模型服务" }).waitFor()
  assert.equal((await request(second, "/api/info")).body.config.active, null)
})

test("Provider editor rotates credentials and routes Chat Completions by conversation", { timeout: 40000 }, async t => {
  const { home, start } = await desktop(t, "provider-edit")
  const calls = []
  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    const title = !message.tools?.length
    calls.push({ url: req.url, headers: req.headers, title })
    res.writeHead(200, { "content-type": "text/event-stream" })
    const delta = { content: title ? "对话标题" : "模型回复" }
    res.end("data: " + JSON.stringify({ choices: [{ delta, finish_reason: "stop" }] }) + "\n\ndata: [DONE]\n\n")
  })
  const { page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  const settings = async () => JSON.parse(await readFile(join(home, ".harness/settings.json"), "utf8"))
  await button("连接模型服务").click()
  await button("添加服务").click()
  const address = page.getByLabel("服务地址")
  const hint = () => page.locator("#provider-endpoint").innerText()
  const awaiting = endpoint => page.waitForFunction(value => document.querySelector("#provider-endpoint")?.textContent.includes(value), endpoint)
  assert.equal(await address.getAttribute("placeholder"), "https://api.anthropic.com")
  assert.match(await hint(), /实际请求：https:\/\/api\.anthropic\.com\/v1\/messages/)
  await page.locator('select[name="protocol"]').selectOption("openai-responses")
  await awaiting("https://api.openai.com/v1/responses")
  assert.equal(await address.getAttribute("placeholder"), "https://api.openai.com/v1")
  await page.locator('select[name="protocol"]').selectOption("openai-chat")
  await awaiting("https://api.openai.com/v1/chat/completions")
  assert.equal(await address.getAttribute("placeholder"), "https://api.openai.com/v1")
  await page.locator('select[name="protocol"]').selectOption("anthropic")
  await page.getByLabel("服务名称").fill("relay")
  await address.fill(gateway)
  await page.getByLabel("API 密钥").fill("original-secret")
  await button("添加请求头").click()
  await page.getByLabel("请求头名称 1").fill("X-Project")
  await page.getByLabel("请求头值 1").fill("project-private")
  await button("保存服务").click()
  await button("为 relay 添加模型").click()
  await page.getByLabel("模型 ID").fill("org/model")
  await page.getByLabel("上下文长度").fill("34567")
  await page.getByLabel("同时设为默认模型").check()
  await button("保存模型").click()
  await page.getByText("已添加模型 org/model，并设为默认模型。").waitFor()
  const original = await settings()
  await button("编辑服务 relay").click()
  assert.equal(await page.getByLabel("API 密钥").inputValue(), "")
  assert.equal(await page.getByLabel("请求头值 1").inputValue(), "")
  assert.doesNotMatch(JSON.stringify((await request(page, "/api/info")).body), /original-secret|project-private/)
  await page.locator('select[name="protocol"]').selectOption("openai-chat")
  await page.getByLabel("服务地址").fill(gateway + "/openai/v1/chat/completions")
  await awaiting(gateway + "/openai/v1/chat/completions")
  assert.match(await hint(), /保存时去掉末尾接口路径/)
  await button("添加请求头").click()
  await page.getByLabel("请求头名称 2").fill("X-OpenCode-Session")
  await page.getByLabel("请求头值 2").fill("{{session_id}}")
  await button("保存更改").click()
  await page.getByText("已更新服务 relay。").waitFor()
  const edited = await settings()
  assert.equal(edited.model, original.model)
  assert.deepEqual(edited.providers.relay.models, original.providers.relay.models)
  assert.equal(edited.providers.relay.api_key, "original-secret")
  assert.equal(edited.providers.relay.base_url, gateway + "/openai/v1")
  assert.equal(edited.providers.relay.headers["X-Project"], "project-private")
  const update = fields => request(page, "/api/providers", { name: "relay", protocol: "openai-chat", ...fields }, "PUT")
  for (const fields of [
    { headers: { "bad name": "invalid" } }, { headers: { "X-Project": "v\r\nInjected: value" } },
    { headers: { "X-Name": "1", "x-name": "2" } }, { base_url: "https://other.example" },
    { base_url: "https://other.example", api_key: "replacement" }, { name: "missing" },
  ]) assert.equal((await update(fields)).status, 400)
  assert.deepEqual(await settings(), edited)
  await button("编辑服务 relay").click()
  await page.getByLabel("API 密钥").fill("replacement")
  await page.getByLabel("请求头值 2").fill("project-updated")
  await button("保存更改").click()
  await page.getByText("已更新服务 relay。").waitFor()
  await button("关闭设置").click()

  const startTask = async prompt => (await request(page, "/api/tasks", { prompt })).body
  async function idle(id) {
    for (let n = 0; n < 150; n++) {
      const task = (await request(page, "/api/tasks/" + id)).body
      if (task.status === "idle") return
      assert.notEqual(task.status, "error", task.error)
      await delay(30)
    }
    assert.fail("chat did not finish")
  }
  const first = await startTask("第一条")
  await idle(first.id)
  await request(page, "/api/tasks/" + first.id + "/messages", { prompt: "同一会话" })
  await idle(first.id)
  const other = await startTask("另一个会话")
  await idle(other.id)
  for (let n = 0; calls.length < 5 && n < 100; n++) await delay(20)
  assert.notEqual(first.session_id, other.session_id)
  assert.deepEqual(calls.filter(c => !c.title).map(c => c.headers["x-opencode-session"]), [first.session_id, first.session_id, other.session_id])
  assert.deepEqual(calls.filter(c => c.title).map(c => c.headers["x-opencode-session"]).sort(), [first.session_id, other.session_id].sort())
  for (const { url, headers } of calls) {
    assert.equal(url, "/openai/v1/chat/completions")
    assert.equal(headers.authorization, "Bearer replacement")
    assert.equal(headers["x-project"], "project-updated")
    assert.match(headers["user-agent"], /^harness\//)
  }
  await button("设置").click()
  await button("模型与服务").click()
  await button("编辑服务 relay").click()
  await page.getByLabel("清除已保存的密钥").check()
  await button("移除请求头 2").click()
  await button("保存更改").click()
  await page.getByText("已更新服务 relay。").waitFor()
  const cleared = (await settings()).providers.relay
  assert.ok(!("api_key" in cleared))
  assert.deepEqual(cleared.headers, { "X-OpenCode-Session": "{{session_id}}" })
})

test("Model settings can be edited and cleared after a model is added", { timeout: 35000 }, async t => {
  const { home, start } = await desktop(t, "model-edit")
  const gateway = await serve(t, (_, res) => res.end())
  const { page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  const settings = async () => JSON.parse(await readFile(join(home, ".harness/settings.json"), "utf8"))
  await button("连接模型服务").click()
  await button("添加服务").click()
  await page.getByLabel("服务名称").fill("relay")
  await page.getByLabel("服务地址").fill(gateway)
  await page.getByLabel("API 密钥").fill("key")
  await button("保存服务").click()
  await button("为 relay 添加模型").click()
  await page.getByLabel("模型 ID").fill("org/model")
  await page.getByLabel("上下文长度").fill("34567")
  await page.getByLabel("最大输出 token").fill("4096")
  await page.getByLabel("思考强度").selectOption("low")
  await page.getByLabel("支持多模态输入").uncheck()
  await page.getByLabel("同时设为默认模型").check()
  await button("保存模型").click()
  await page.getByText("已添加模型 org/model，并设为默认模型。").waitFor()
  assert.deepEqual((await settings()).providers.relay.models["org/model"], {
    context_window: 34567, max_tokens: 4096, effort: "low", thinking: true, multimodal: false,
  })
  await button("编辑模型 relay/org/model").click()
  assert.equal(await page.getByLabel("模型 ID").isEditable(), false)
  assert.equal(await page.getByLabel("上下文长度").inputValue(), "34567")
  assert.equal(await page.getByLabel("最大输出 token").inputValue(), "4096")
  assert.equal(await page.getByLabel("思考强度").inputValue(), "low")
  assert.equal(await page.getByLabel("支持多模态输入").isChecked(), false)
  await page.getByLabel("上下文长度").fill("50000")
  await page.getByLabel("最大输出 token").fill("")
  await page.getByLabel("思考强度").selectOption("")
  await page.getByLabel("支持思考").uncheck()
  await button("保存更改").click()
  await page.getByText("已更新模型 org/model。").waitFor()
  const updated = (await settings()).providers.relay.models["org/model"]
  assert.deepEqual(updated, { context_window: 50000, thinking: false, multimodal: false })
  // Unknown or invalid settings are rejected without touching the saved model.
  const update = body => request(page, "/api/models", { provider: "relay", model: "org/model", ...body }, "PUT")
  for (const body of [
    { settings: { context_window: 0 } }, { settings: { max_tokens: "big" } }, { settings: { effort: "turbo" } },
    { settings: { thinking: "yes" } }, { settings: { price: { input: 1 } } }, { settings: { price: null } },
    { settings: { context_window: 10 }, provider: "missing" },
  ]) assert.equal((await update(body)).status, 400)
  assert.deepEqual((await settings()).providers.relay.models["org/model"], updated)
  // Reopening the editor shows the saved values, including cleared defaults.
  await button("编辑模型 relay/org/model").click()
  assert.equal(await page.getByLabel("上下文长度").inputValue(), "50000")
  assert.equal(await page.getByLabel("最大输出 token").inputValue(), "")
  assert.equal(await page.getByLabel("思考强度").inputValue(), "")
  assert.equal(await page.getByLabel("支持思考").isChecked(), false)
  await page.getByLabel("思考强度").selectOption("xhigh")
  await button("保存更改").click()
  await page.getByText("已更新模型 org/model。").waitFor()
  assert.deepEqual((await settings()).providers.relay.models["org/model"], { ...updated, effort: "xhigh" })
})
