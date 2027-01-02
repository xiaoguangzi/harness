import assert from "node:assert/strict"
import { mkdir, readFile, readdir, realpath, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, respond, api } from "./support/desktop.mjs"

function toolUse(res, id, name, input) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id, name, input: {} } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 100, output_tokens: 10 } })
  emit({ type: "message_stop" })
  res.end()
}

// `turns` maps a prompt to the tool calls the model makes for it.
async function setup(t, name, turns = {}) {
  const { home, start } = await desktop(t, name)
  const requests = []
  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const body = JSON.parse(raw)
    if (!body.tools?.length) return respond(res, "标题")
    requests.push(body)
    const blocks = body.messages.flatMap(m => Array.isArray(m.content) ? m.content : [])
    const prompt = Object.keys(turns).find(key => blocks.some(b => b.text?.includes(key)))
    const done = blocks.filter(b => b.type === "tool_result").length
    const call = turns[prompt]?.[done]
    if (call) return toolUse(res, "call" + done, ...call)
    respond(res, "好的。")
  })
  await mkdir(join(home, ".harness"), { recursive: true })
  await mkdir(join(home, "work", ".git"), { recursive: true })
  await writeFile(join(home, ".harness", "settings.json"), JSON.stringify({
    model: "local/test", code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: gateway, api_key: "fixture-only", models: { test: {} } } },
    desktop: { subagents: true },
  }))
  const { page } = await start(join(home, "work"))
  await page.getByText("今天想完成什么？").waitFor()
  const idle = async task => {
    for (let i = 0; i < 100; i++) {
      if ((await api(page, "tasks/" + task.id)).body.status === "idle") return task
      await page.waitForTimeout(50)
    }
    assert.fail("task did not finish")
  }
  const ask = async (prompt, extra = {}) => idle((await api(page, "tasks", "POST", { prompt, title: prompt, ...extra })).body)
  const results = () => requests.at(-1).messages.flatMap(m => Array.isArray(m.content) ? m.content : [])
    .filter(b => b.type === "tool_result").map(b => ({ text: JSON.stringify(b.content), failed: b.is_error === true }))
  return { home, page, requests, ask, results }
}

test("the model saves and reads notes on request, and the next conversation lists them", { timeout: 60000 }, async t => {
  const note = { scope: "user", type: "feedback", name: "回答语言", description: "怎样回答这个用户", body: "始终用中文回答。" }
  const { home, page, requests, ask, results } = await setup(t, "memory-tools", {
    "记住语言": [["memory_save", note], ["memory_save", { ...note, body: "用简体中文回答。" }], ["memory_read", { name: "简体" }],
      ["memory_read", { name: "回答语言" }], ["memory_save", { ...note, name: "密钥", body: "api_key=abc123def456" }]],
  })
  await ask("记住语言")
  assert.deepEqual(requests[0].tools.map(t => t.name).filter(n => n.startsWith("memory_")).sort(), ["memory_delete", "memory_read", "memory_save"])
  assert.doesNotMatch(JSON.stringify(requests[0].system), /# Memory/)
  assert.deepEqual(results().map(r => r.failed), [false, false, false, false, true])
  assert.match(results()[1].text, /始终用中文回答/)
  assert.match(results()[2].text, /回答语言: 怎样回答这个用户/)
  assert.match(results()[3].text, /用简体中文回答/)
  const files = await readdir(join(home, ".harness", "memory", "user"))
  assert.deepEqual(files.filter(name => name.endsWith(".md")), ["回答语言.md"])
  // The system prompt of the conversation that saved it stays as it was.
  assert.deepEqual(requests.at(-1).system, requests[0].system)
  await ask("另一个任务")
  assert.match(JSON.stringify(requests.at(-1).system), /回答语言: 怎样回答这个用户/)
  assert.match(JSON.stringify(requests.at(-1).system), /用简体中文回答/)
  await ask("协调", { orchestrator: true, project_id: "p" })
  assert.match(JSON.stringify(requests.at(-1).system), /回答语言: 怎样回答这个用户/)
  assert.ok(requests.at(-1).tools.some(tool => tool.name === "memory_save"))

  assert.equal((await api(page, "memory/enabled", "POST", { enabled: false })).body.enabled, false)
  await ask("关闭之后")
  assert.doesNotMatch(JSON.stringify(requests.at(-1).system), /回答语言/)
  assert.ok(!requests.at(-1).tools.some(tool => /^memory_|history_read|session_search/.test(tool.name)))
  assert.equal(JSON.parse(await readFile(join(home, ".harness", "settings.json"), "utf8")).memory, false)
})

test("memories can be seen, searched, edited, moved and deleted in the settings", { timeout: 60000 }, async t => {
  const { home, page } = await setup(t, "memory-page")
  const button = name => page.getByRole("button", { name, exact: true })
  await page.locator(".composer textarea").fill("/memory")
  await page.getByLabel("发送", { exact: true }).click()
  await page.getByRole("heading", { name: "记忆", exact: true }).waitFor()
  await button("新建").click()
  let form = page.getByRole("form", { name: "新建记忆" })
  await form.getByLabel("名称").fill("发布窗口")
  await form.getByLabel("说明").fill("安排发布前查看")
  await form.getByLabel("正文").fill("只在周二发布。")
  await form.getByText("保存", { exact: true }).click()
  await page.getByText("只在周二发布。", { exact: true }).waitFor()

  const { folders, memories, project } = (await api(page, "memory")).body
  assert.equal(project, await realpath(join(home, "work")))
  assert.match(folders.project, /\/memory\/work-[0-9a-f]{8}$/)
  const file = join(folders.project, "发布窗口.md")
  assert.equal(memories[0].path, file)
  assert.match(await readFile(file, "utf8"), /^---\nname: 发布窗口\ndescription: 安排发布前查看\ntype: project\n---\n\n只在周二发布。\n$/)

  // A file added by hand shows up, and one changed meanwhile is not overwritten.
  await writeFile(join(folders.project, "hand.md"), "# 手写的一条\n\n正文\n")
  await button("刷新记忆").click()
  await page.locator(".memory-entry summary").getByText("手写的一条", { exact: true }).waitFor()
  await page.getByLabel("搜索记忆").fill("周二")
  assert.equal(await page.locator(".memory-entry").count(), 1)
  await button("编辑").click()
  form = page.getByRole("form", { name: "编辑记忆" })
  await form.getByLabel("正文").fill("周二和周四发布。")
  await writeFile(file, "周三")
  await form.getByText("保存", { exact: true }).click()
  await page.getByRole("alert").getByText(/已被更新/).waitFor()
  assert.equal(await readFile(file, "utf8"), "周三")
  await form.getByText("取消", { exact: true }).click()

  await page.getByLabel("搜索记忆").fill("")
  await page.locator(".memory-entry[open]").getByText("编辑", { exact: true }).click()
  await form.getByLabel("说明").fill("安排发布前查看")
  await form.getByLabel("适用范围").selectOption("user")
  await form.getByText("保存", { exact: true }).click()
  await page.getByRole("region", { name: "所有项目" }).getByText("发布窗口", { exact: true }).waitFor()
  assert.ok(!(await readdir(folders.project)).includes("发布窗口.md"))

  page.once("dialog", dialog => dialog.accept())
  await page.locator(".memory-entry[open]").getByText("删除", { exact: true }).click()
  await page.getByRole("region", { name: "所有项目" }).getByText(/还没有记忆/).waitFor()
  assert.deepEqual((await api(page, "memory")).body.memories.map(m => m.name), ["hand"])

  await button("让 Harness 整理").click()
  assert.match(await page.locator(".composer textarea").inputValue(), /^\/memory tidy/)
  assert.equal((await api(page, "memory/enabled", "POST", { enabled: true })).status, 200)
})

test("project conversations can be searched and stay in their project", { timeout: 60000 }, async t => {
  const { page, ask, results } = await setup(t, "history", {
    "查找历史": [["session_search", { query: "单窗口模式" }]],
  })
  const search = async (query, project_id = "p", extra = {}) => (await api(page, "history", "POST", { project_id, query, ...extra })).body
  const task = await ask("固定使用单窗口模式", { project_id: "p" })
  const [hit] = await search("窗口")
  assert.equal(hit.session_id, task.session_id)
  assert.equal((await search("单窗口模式")).length, 1)
  assert.equal((await search(undefined, "p", { session_id: hit.session_id, position: 0 }))[0].role, "user")
  assert.deepEqual(await search("单窗口模式", "elsewhere"), [])
  await ask("查找历史", { project_id: "p" })
  assert.match(results()[0].text, new RegExp(task.session_id))
  const route = "sessions/" + task.session_id
  assert.equal((await api(page, route + "/archive", "POST", { archived: true })).status, 200)
  assert.deepEqual(await search("固定使用"), [])
  assert.equal((await api(page, route + "/archive", "POST", { archived: false })).status, 200)
  assert.equal((await api(page, route + "/project", "POST", { project_id: "elsewhere" })).status, 200)
  assert.deepEqual(await search("固定使用"), [])
  assert.equal((await search("固定使用", "elsewhere")).length, 1)
})
