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
  emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "s" + index, name, input: {} } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 100, output_tokens: 10 } })
  emit({ type: "message_stop" })
  res.end()
}

// The coordinator's session_* tool results arrive as Anthropic tool_result blocks.
function resultsIn(message) {
  return message.messages
    .flatMap(entry => (Array.isArray(entry.content) ? entry.content : []))
    .filter(block => block.type === "tool_result")
    .map(block => ({ value: block.content, isError: block.is_error === true }))
}

test("A Full-mode task with subagents manages another session through session_create and session_list", { timeout: 90000 }, async t => {
  const homeRoot = await mkdtemp(join(tmpdir(), "harness-session-tools-config-"))
  t.after(() => rm(homeRoot, { recursive: true, force: true }))
  const gatewayUrl = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    // Auto-naming requests carry no tools; answer them with a plain title.
    if (!message.tools?.length) return respond(res, "会话编排")
    const serialized = JSON.stringify(message.messages)
    const results = resultsIn(message)
    const first = message.messages[0]?.content?.map?.(block => block.text ?? "").join("") ?? ""
    // The second task created by session_create runs on the same gateway; its
    // own first user message is the sub-session prompt.
    if (first.includes("子会话任务") && !results.length) {
      return respond(res, "子会话任务完成")
    }
    if (!results.length) {
      // First coordinator request: the desktop must expose all six session tools.
      const names = message.tools.map(tool => tool.name)
      for (const name of ["session_create", "session_list", "session_send", "session_wait", "session_read", "session_stop"]) {
        assert.ok(names.includes(name), `missing ${name} in ${JSON.stringify(names)}`)
      }
      if (serialized.includes("会话编排测试")) {
        return toolUse(res, 1, "session_create", { prompt: "子会话任务", title: "子会话" })
      }
      return toolUse(res, 1, "session_create", { prompt: "子会话任务", title: "子会话" })
    }
    if (results.length === 1) {
      assert.equal(results[0].isError, false, String(results[0].value))
      const created = JSON.parse(results[0].value)
      assert.ok(created.session_id || created.task_id, "session_create must return session_id or task_id: " + results[0].value)
      return toolUse(res, 2, "session_list", {})
    }
    if (results.length === 2) {
      assert.equal(results[1].isError, false, String(results[1].value))
      const tasks = JSON.parse(results[1].value)
      assert.ok(Array.isArray(tasks), "session_list must return an array: " + results[1].value)
      assert.ok(tasks.some(task => task.session_id || task.id), "session_list must include the created session: " + results[1].value)
      assert.ok(tasks.some(task => task.title === "子会话"), "session_list must include the new session title: " + results[1].value)
      return respond(res, "编排完成")
    }
    return respond(res, "编排完成")
  })
  const settings = {
    model: "local/test",
    // Code Mode would route the session_* tools through `code`; this test
    // verifies the direct tool list the coordinator receives in Full mode.
    code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: gatewayUrl, api_key: "fixture-only", models: { test: {} } } },
    desktop: { tool_mode: "full", subagents: true },
  }
  const { home, start } = await desktop(t, "session-tools", homeRoot)
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness", "settings.json"), JSON.stringify(settings))
  const { page } = await start(home)
  await page.getByText("今天想完成什么？").waitFor()
  await page.locator(".composer textarea").fill("会话编排测试")
  await page.getByLabel("发送", { exact: true }).click()
  // The coordinator's session_create/session_list calls run without user approval in Full mode.
  await page.locator(".answer").getByText("编排完成", { exact: true }).first().waitFor({ timeout: 30000 })
  await page.getByLabel("发送", { exact: true }).waitFor()

  const tasks = (await request(page, "tasks")).body
  assert.ok(tasks.some(task => task.title === "子会话"), "GET /api/tasks must show the created sub-session: " + JSON.stringify(tasks))
  const overview = (await request(page, "sessions/overview")).body
  const sessions = overview.flatMap(group => group.sessions)
  assert.ok(sessions.some(session => session.title === "子会话"), "GET /api/sessions/overview must show the created sub-session: " + JSON.stringify(overview))
})
