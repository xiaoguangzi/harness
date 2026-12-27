import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, respond, api as request, configure } from "./support/desktop.mjs"

test("DeepSeek desktop compaction reuses the request prefix across task unload", { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, "compact-prefix")
  const bodies = []
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const body = JSON.parse(raw)
    if (body.tools?.length) bodies.push(body)
    const text = "saved work"
    const output = [{ type: "message", role: "assistant", content: [{ type: "output_text", text }] }]
    const usage = { input_tokens: 1000, input_tokens_details: { cached_tokens: 900 }, output_tokens: 12 }
    res.writeHead(200, { "content-type": "text/event-stream" })
    res.end("data: " + JSON.stringify({ type: "response.completed", response: { output, usage } }) + "\n\n")
  })
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/deepseek-v4.1-flash",
    providers: { local: { protocol: "openai-responses", base_url, api_key: "fixture",
      context_window: 1000000, prompt_cache: true, models: { "deepseek-v4.1-flash": {} } } },
  }))
  const { page } = await start(home)
  await page.getByText("今天想完成什么？").waitFor()
  const project_id = "compact-project"
  const remember = async name => {
    const memory = { scope: "project", type: "project", name, description: "about " + name, body: "fixture" }
    assert.equal((await request(page, "memory", "PUT", { memory })).status, 200)
  }
  await remember("first note")
  const task = (await request(page, "tasks", "POST", { project_id, title: "prefix", prompt: "first" })).body
  const path = "tasks/" + task.id
  async function finish(prompt) {
    if (prompt) assert.equal((await request(page, path + "/messages", "POST", { prompt })).status, 200)
    for (let n = 0; n < 200; n++) {
      const { status } = (await request(page, path)).body
      if (status === "idle") return
      assert.notEqual(status, "error")
      await page.waitForTimeout(40)
    }
    assert.fail("task did not finish")
  }
  await finish()
  await finish("/compact keep decisions")
  const [main, summary] = bodies
  assert.match(main.instructions, /first note: about first note/)
  assert.equal(main.max_output_tokens, 32768)
  assert.ok(main.prompt_cache_key)
  const { input, ...head } = main
  const { input: compactInput, ...compactHead } = summary
  assert.deepEqual(compactHead, head)
  assert.deepEqual(compactInput.slice(0, input.length), input)
  assert.match(JSON.stringify(compactInput.at(-1)), /keep decisions/)
  await finish("continue")
  const { events } = (await request(page, "sessions/" + task.session_id + "/trajectory")).body
  const requests = events.filter(event => event.type === "request")
  assert.equal(requests[1].purpose, "compact")
  assert.deepEqual(requests[1].compared_to_main, { system_matches: true, tools_match: true, settings_match: true })
  assert.equal(requests[2].after_compaction, true)
  assert.equal(bodies.at(-1).instructions, main.instructions)

  // What is saved meanwhile must not cost the conversation its cache.
  await finish("teach")
  const taught = bodies.at(-1)
  await remember("second note")
  const count = bodies.length
  await finish("/compact")
  assert.equal(bodies.length, count + 1)
  assert.equal(bodies.at(-1).instructions, taught.instructions)
  assert.deepEqual(bodies.at(-1).input.slice(0, taught.input.length), taught.input)
  // Nothing new came: no second summary of the summary.
  await finish("/compact")
  assert.equal(bodies.length, count + 1)
  await finish("go on")
  assert.equal(bodies.at(-1).instructions, taught.instructions)
  const next = (await request(page, "tasks", "POST", { title: "next", prompt: "hello" })).body
  for (let n = 0; n < 200 && (await request(page, "tasks/" + next.id)).body.status !== "idle"; n++) await page.waitForTimeout(40)
  assert.match(bodies.at(-1).instructions, /second note/)
})

test("DeepSeek settings saves and clears the web tools key", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "deepseek")
  const project = join(home, "project")
  await mkdir(project)
  const gateway = await serve(t, async (req, res) => {
    for await (const chunk of req) { /* consume */ }
    respond(res, "ok")
  })
  const { page } = await start(project)
  await page.getByText("今天想完成什么？").waitFor()
  await configure(page, gateway)

  await page.getByRole("button", { name: "设置", exact: true }).click()
  await page.getByRole("button", { name: "DeepSeek", exact: true }).click()
  await page.getByText("未配置", { exact: true }).waitFor()
  const input = page.getByLabel("API 密钥")
  await input.fill("sk-fixture-secret-123456")
  await page.getByRole("button", { name: "保存密钥" }).click()
  await page.getByText("已保存 DeepSeek 密钥").waitFor()
  const saved = await request(page, "info")
  assert.equal(saved.body.config.deepseek.source, "settings")
  assert.doesNotMatch(saved.body.config.deepseek.api_key, /secret/)
  const file = JSON.parse(await readFile(join(home, ".harness", "settings.json"), "utf8"))
  assert.equal(file.deepseek.api_key, "sk-fixture-secret-123456")

  await page.getByRole("button", { name: "清除密钥" }).click()
  await page.getByText("已清除 DeepSeek 密钥").waitFor()
  assert.equal((await request(page, "info")).body.config.deepseek, null)
  const cleared = JSON.parse(await readFile(join(home, ".harness", "settings.json"), "utf8"))
  assert.equal(cleared.deepseek, undefined)
})
