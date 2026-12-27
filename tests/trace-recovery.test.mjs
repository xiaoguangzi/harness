import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { once } from "node:events"
import { mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { api, desktop, respond, respondToTitle, serve } from "./support/desktop.mjs"

// Enough deltas to exceed both the hot SSE log and the old 20k-row
// trajectory limit. Keep a tool waiting so we can reopen mid-round.
const deltas = 20_050
const prompt = "长任务恢复"
const scripts = [
  ["并行检查", 'await Promise.all([tools.read("alpha.txt"), tools.read("beta.txt")])'],
  ["读取缺失文件", 'await tools.read("missing.txt")'],
  ["等待写入", 'await tools.write({path:"pending.txt",content:"waiting"})'],
]

function runScript(res, round) {
  const [description, code] = scripts[round]
  res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } })
  const think = t => ({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: t } })
  emit(think("第" + (round + 1) + "步"))
  if (round === 1) res.write(("data: " + JSON.stringify(think("甲")) + "\n\n").repeat(deltas))
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "content_block_start", index: 1, content_block: { type: "tool_use", id: "script_" + round, name: "code", input: {} } })
  emit({ type: "content_block_delta", index: 1, delta: { type: "input_json_delta", partial_json: JSON.stringify({ description, code }) } })
  emit({ type: "content_block_stop", index: 1 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 500, output_tokens: 100 } })
  emit({ type: "message_stop" })
  res.end()
}

async function assertTrace(page, active) {
  const trace = page.locator(".log .trace").first()
  const header = trace.locator(".trace-toggle")
  await header.getByText(active ? "4 次工具调用 · 1 次进行中" : "4 次工具调用 · 1 次未完成").waitFor()
  if (await header.getAttribute("aria-expanded") !== "true") await header.click()
  assert.equal(await trace.locator(".script").count(), 3)
  assert.equal(await trace.locator(".subcalls").count(), 0)
  const first = trace.locator(".script").first()
  await first.locator(".disclose").first().click()
  assert.deepEqual(await first.locator(".activity-file").allTextContents(), ["alpha.txt", "beta.txt"])
  await first.locator(".subcalls .disclose").last().click()
  assert.match(await first.locator(".subcalls .call-detail pre").last().innerText(), /beta-result/)
  await first.locator(".disclose").first().click()
  await trace.getByTitle("只看失败的调用").click()
  assert.equal(await trace.locator(".script").count(), 1)
  await trace.getByText("读取失败 · missing.txt").click()
  await trace.locator(".subcalls .disclose").click()
  assert.match(await trace.locator(".subcalls .call-detail pre").last().innerText(), /missing.txt/)
  await trace.locator(".thinking-toggle").click()
  assert.equal(await trace.locator(".thinking-body").innerText(), "第2步" + "甲".repeat(deltas))
  await trace.getByTitle("显示全部调用").click()
  assert.equal(await trace.locator(".script").count(), 3)
  assert.equal(await page.locator(".decision").count(), active ? 1 : 0)
  if (!active) {
    assert.equal(await trace.locator(".spinner, .thinking-icon").count(), 0)
    await trace.getByText(/已中断/).first().waitFor()
  }
}

// Fetch an arbitrary cursor via the real Electron proxy. Return only the
// identifiers, not all the deltas, through Playwright.
async function subscribe(page, id, after, until, thinking) {
  return page.evaluate(async ({ id, after, until, thinking }) => {
    const url = "/api/tasks/" + id + "/events" + (after == null ? "" : "?after=" + after)
    const r = await fetch(url, { headers: { "X-Harness-Thinking": thinking ? "1" : "0" }, signal: AbortSignal.timeout(10000) })
    const events = []
    let cursor = after ?? -1, contiguous = true, fragments = 0, buffer = ""
    for await (const chunk of r.body.pipeThrough(new TextDecoderStream())) {
      buffer += chunk
      const frames = buffer.split(/\r?\n\r?\n/)
      buffer = frames.pop()
      for (const frame of frames) {
        const seq = Number(/^id: *(\d+)/m.exec(frame)?.[1])
        const data = /^data: *(.*)$/m.exec(frame)?.[1]
        if (!data) continue
        const event = JSON.parse(data)
        contiguous &&= seq === cursor + 1
        cursor = seq
        if (event.type === "thinking") fragments++
        if (["user", "reset", "tool_call", "tool_result", "permission"].includes(event.type))
          events.push([seq, event.type, event.id])
        if (cursor >= until) return { events, contiguous, fragments }
      }
    }
    throw Error("truncated event stream")
  }, { id, after, until, thinking })
}

test("long Code Mode turn keeps every step through a live reconnect, a crash and a second restart", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "trace-recovery")
  let requests = 0
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (respondToTitle(res, message)) return
    const round = requests++
    if (round < scripts.length) return runScript(res, round)
    respond(res, "恢复完成")
  })
  const dir = join(home, ".harness")
  await mkdir(dir)
  await writeFile(join(home, "alpha.txt"), "alpha-result")
  await writeFile(join(home, "beta.txt"), "beta-result")
  await writeFile(join(dir, "settings.json"), JSON.stringify({
    model: "local/test", code_mode: true, desktop: { tool_mode: "full" },
    providers: { local: { protocol: "anthropic", base_url, api_key: "fixture", models: { test: {} } } },
  }))
  const { page, app } = await start(home)
  await page.locator(".composer textarea").fill(prompt)
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".decision").getByText("允许写入这个文件吗？").waitFor({ timeout: 18000 })
  await assertTrace(page, true)
  const task = (await api(page, "tasks")).body[0]
  const end = task.event_seq - 1
  const [all, tail, publicView] = await Promise.all([
    subscribe(page, task.id, null, end, true),
    subscribe(page, task.id, 100, end, true),
    subscribe(page, task.id, null, end, false),
  ])
  assert.equal(all.contiguous && tail.contiguous, true)
  assert.equal(all.fragments, deltas + 3)
  assert.equal(publicView.fragments, 0)
  assert.deepEqual(publicView.events, all.events)
  assert.deepEqual(tail.events, all.events.filter(([seq]) => seq > 100))
  assert.equal(all.events.filter(([, kind]) => kind === "tool_call").length, 7)
  assert.equal((await api(page, "tasks/" + task.id)).body.event_seq, end + 1)
  await page.reload()
  await page.locator(".session-list").getByText(prompt).click()
  await page.locator(".decision").getByText("允许写入这个文件吗？").waitFor()
  await assertTrace(page, true)
  const db = new DatabaseSync(join(dir, "data.db"), { readOnly: true })
  const latest = db.prepare("select max(position) pos from trajectory where session_id=?")
  for (let i = 0; i < 80 && latest.get(task.session_id).pos < end; i++) await delay(50)
  assert.equal(latest.get(task.session_id).pos, end)
  db.close()

  const electron = app.process()
  const server = execFileSync("ps", ["-axo", "pid=,ppid=,command="], { encoding: "utf8" })
    .split("\n").map(line => line.trim().split(/\s+/))
    .find(([, ppid, ...cmd]) => Number(ppid) === electron.pid && cmd.at(-1) === "--desktop")
  assert.ok(server)
  const exited = once(electron, "exit")
  process.kill(Number(server[0]), "SIGKILL")
  electron.kill("SIGKILL")
  await exited
  const { page: restored, app: second } = await start(home)
  await restored.locator(".session-list").getByText(prompt).click()
  await assertTrace(restored, false)
  assert.equal(requests, 3, "reopening must not run the pending tool or contact the model")
  const trajectory = (await api(restored, "sessions/" + task.session_id + "/trajectory")).body
  assert.equal(trajectory.events.length, end + 1)
  assert.equal(trajectory.events.filter(e => e.type === "permission").length, 1)
  await restored.getByRole("button", { name: "继续任务" }).click()
  await restored.locator(".answer").getByText("恢复完成").waitFor()
  await second.close()
  const { page: again } = await start(home)
  await again.locator(".session-list").getByText(prompt).click()
  await again.locator(".answer").getByText("恢复完成").waitFor()
  await assertTrace(again, false)
  assert.equal(await again.locator(".log .user").count(), 2)
  assert.equal(requests, 4)
})
