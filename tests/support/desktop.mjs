import { realpath } from "node:fs/promises"
import { createServer } from "node:http"
import { createRequire } from "node:module"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { _electron } from "playwright"
import { makeTempDir, removeTempDir, TEST_TEMP_ROOT } from "./temp.mjs"

const executablePath = createRequire(import.meta.url)("../../apps/desktop/node_modules/electron")

// Reuse the profile across restarts within a test. Canonical paths matter on macOS.
export async function desktop(t, name, tempRoot = tmpdir()) {
  const root = tempRoot === tmpdir() ? TEST_TEMP_ROOT : tempRoot
  const home = await realpath(await makeTempDir(t, name + "-", { root }))
  let app
  t.after(async () => {
    try { await app?.close() } finally { await removeTempDir(home).catch(() => {}) }
  })
  async function start(workspace, lang = "en_US.UTF-8", runtime = executablePath) {
    const env = { HOME: home, PATH: process.env.PATH, SHELL: "/bin/bash", LANG: lang }
    if (workspace) env.HARNESS_WORKSPACE = workspace
    app = await _electron.launch({
      executablePath: runtime, args: [resolve("apps/desktop"), "--user-data-dir=" + join(home, "app")],
      env, timeout: 15000,
    })
    const page = await app.firstWindow({ timeout: 12000 })
    page.setDefaultTimeout(8000)
    page.on("pageerror", error => console.error(error))
    return { app, page }
  }
  return { home, start }
}

export async function serve(t, handler) {
  const server = createServer(handler)
  await new Promise((accept, reject) => server.once("error", reject).listen(0, "127.0.0.1", accept))
  t.after(() => { server.close(); server.closeAllConnections() })
  return "http://127.0.0.1:" + server.address().port
}

export function respond(res, text, usage = {}) {
  if (!res.headersSent) res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 100, output_tokens: 10, ...usage } })
  emit({ type: "message_stop" })
  res.end()
}

export async function request(page, path, body, method = body === undefined ? "GET" : "POST") {
  return page.evaluate(async ({ path, method, body }) => {
    const response = await fetch(path, {
      method, headers: { "X-Harness": "1", "Content-Type": "application/json" }, body: JSON.stringify(body),
    })
    return { status: response.status, body: await response.json() }
  }, { path, method, body })
}

export function api(page, path, method, body) {
  return request(page, "/api/" + path, body, method)
}

export async function configure(page, gateway, { welcome = false, key = "fixture-only" } = {}) {
  const button = name => page.getByRole("button", { name, exact: true })
  if (welcome) await button("连接模型服务").click()
  else {
    await button("设置").click()
    await button("模型与服务").click()
  }
  await button("添加服务").click()
  for (const [name, value] of Object.entries({ name: "local", base_url: gateway, api_key: key }))
    await page.locator('[name="' + name + '"]').fill(value)
  await button("保存服务").click()
  await page.getByRole("button", { name: "为 local 添加模型", exact: true }).click()
  await page.locator('[name="provider-model"]').fill("test")
  await page.getByLabel("同时设为默认模型").check()
  await button("保存模型").click()
  await page.getByLabel("选择模型", { exact: true }).waitFor()
  await button("关闭设置").click()
}

// Automatic naming is a separate model request, outside the agent turn.
// Keep fixture titles deterministic without counting it as a tool call.
export function respondToTitle(res, message) {
  if (message.tools?.length || !JSON.stringify(message.system).includes("为会话生成一个简短标题")) return false
  const prompt = message.messages[0].content[0].text.split("\n")[1]
  respond(res, prompt || "测试会话")
  return true
}

export async function chat(t, name, usage) {
  const { home, start } = await desktop(t, name)
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    if (respondToTitle(res, JSON.parse(body))) return
    respond(res, "完成", usage)
  })
  const { page } = await start(home)
  await page.getByText("今天想完成什么？").waitFor()
  await configure(page, gateway)
  return page
}
