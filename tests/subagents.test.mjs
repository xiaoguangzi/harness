import assert from "node:assert/strict"
import { mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { api, desktop, respond, serve } from "./support/desktop.mjs"

test("Subagent summary opens a list and an isolated file review", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "agent-pane")
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const { messages, tools } = JSON.parse(raw)
    if (!tools?.length) return respond(res, "主任务")
    const child = !tools.some(tool => tool.name === "agent")
    if (messages.some(m => m.role === "assistant")) return respond(res, child ? "已添加示例文件。\n第二行" : "主任务已完成")
    const name = child ? "write" : "agent"
    const input = child ? { path: "review.txt", content: "one\ntwo\n" }
      : { agent_type: "general-purpose", description: "Visual review", prompt: "测试写入", effort: "high" }
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: name, name, input: {} } })
    emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 100, output_tokens: 10 } })
    emit({ type: "message_stop" })
    res.end()
  })
  await mkdir(join(home, ".harness"))
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/test", code_mode: false,
    providers: { local: { protocol: "anthropic", base_url, api_key: "fixture-only", models: { test: {} } } },
    desktop: { tool_mode: "full", full_access: true, subagents: true },
  }))
  const { page } = await start(home)
  await page.locator(".composer textarea").fill("测试主任务")
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".log").getByText("主任务已完成", { exact: true }).waitFor()
  const [task] = (await api(page, "tasks")).body
  const [agent] = (await api(page, "tasks/" + task.id + "/subagents")).body
  assert.equal(agent.preview, "已添加示例文件。")
  assert.ok(agent.updated_at > 0)
  assert.equal(agent.transcript, undefined)
  if (!await page.locator(".panel.summary").isVisible()) await page.getByTitle("打开摘要").click()
  const panel = page.locator(".panel")
  await panel.getByText("1 完成", { exact: true }).click()
  await panel.getByText("已结束 · 1").waitFor()
  await panel.getByText("已添加示例文件。", { exact: true }).waitFor()
  await panel.getByText("Visual review").click()
  await panel.getByText("local/test · High").waitFor()
  await panel.getByTitle("查看任务信息").click()
  await panel.getByText("测试写入", { exact: true }).waitFor()
  await panel.getByText("查看变更", { exact: true }).click()
  await panel.locator(".patch .added").getByText("+one", { exact: true }).waitFor()
  await panel.getByLabel("返回列表").click()
  await panel.getByText("已结束 · 1").waitFor()
  await panel.getByTitle("关闭面板").click()
  if (!await page.locator("aside").isVisible()) await page.getByLabel("切换侧栏").click()
  assert.equal(await page.locator(".sidebar-scroll .agent-summary").count(), 0)
})
