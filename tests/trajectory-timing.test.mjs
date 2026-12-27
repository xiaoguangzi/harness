import assert from "node:assert/strict"
import { mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { desktop, request, respond, serve } from "./support/desktop.mjs"

test("desktop persists attempts, tool timings and phase totals before the next response", { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, "timing")
  const release = Promise.withResolvers()
  t.after(() => release.resolve())
  let calls = 0
  const sizes = []
  const url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    if (!JSON.parse(raw).tools?.length) return respond(res, "Title")
    sizes.push(Buffer.byteLength(raw))
    if (++calls === 1) {
      res.writeHead(429, { "retry-after": "1" })
      return res.end("busy")
    }
    res.writeHead(200, { "content-type": "text/event-stream" })
    res.write(": keepalive\n\n")
    await delay(80)
    if (calls === 2) {
      for (const event of [
        { type: "message_start", message: { content: [] } },
        { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "r1", name: "read", input: {} } },
        { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: '{"path":"fixture.txt"}' } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 75, cache_read_input_tokens: 25, output_tokens: 10 } },
        { type: "message_stop" },
      ]) res.write("data: " + JSON.stringify(event) + "\n\n")
      return res.end()
    }
    await release.promise
    respond(res, "timing complete")
  })
  const dir = join(home, ".harness")
  await mkdir(dir, { recursive: true })
  await writeFile(join(home, "fixture.txt"), "fixture")
  await writeFile(join(dir, "settings.json"), JSON.stringify({
    model: "local/test", code_mode: false, desktop: { tool_mode: "full" },
    providers: { local: { protocol: "anthropic", base_url: url, api_key: "fixture-only", models: { test: {} } } },
  }))
  const { page } = await start(home)
  await page.locator(".composer textarea").fill("read fixture.txt")
  await page.getByLabel("发送", { exact: true }).click()
  for (let i = 0; i < 200 && calls < 3; i++) await delay(50)
  assert.equal(calls, 3)
  const db = new DatabaseSync(join(dir, "data.db"), { readOnly: true })
  t.after(() => db.close())
  const rows = () => db.prepare("select session_id,body from trajectory order by position").all()
  const events = rows().map(row => JSON.parse(row.body))
  const r = events.find(e => e.type === "request")
  assert.ok(r, JSON.stringify(events.map(e => e.type)))
  assert.deepEqual(r.attempts.map(a => a.status), [429, 200])
  assert.deepEqual(r.attempts.map(a => a.wire_bytes), sizes.slice(0, 2))
  assert.equal(r.attempts[0].planned_backoff_ms, 1000)
  assert.ok(r.backoff_ms >= 990 && r.ttft_ms >= r.backoff_ms)
  assert.ok(r.first_output_ms >= r.ttft_ms + 50 && r.duration_ms >= r.first_output_ms)
  assert.ok(r.attempts.every(a => a.provider_inflight >= 1))
  assert.equal(r.cache_hit_ratio, 0.25)
  assert.ok(r.tool_schema_bytes > 0 && r.system_bytes > 0 && r.history_messages > 0)
  assert.ok(r.stream_ms >= 50)
  assert.equal(r.attempts[0].error_kind, "http")
  assert.equal(events.find(e => e.type === "retry").wait_ms, 1000)
  assert.ok(events.some(e => e.type === "tool_result" && !e.is_error && e.duration_ms >= 0))
  assert.ok(events.some(e => e.type === "round_tools" && e.round_elapsed_ms >= r.duration_ms))
  release.resolve()
  await page.locator(".answer").getByText("timing complete").first().waitFor()
  const saved = await request(page, "/api/sessions/" + rows()[0].session_id + "/trajectory")
  assert.equal(saved.status, 200, JSON.stringify(saved.body).slice(0, 300))
  assert.equal(saved.body.events.filter(e => e.type === "request").length, 2)
  const exported = await page.evaluate(async id => {
    const res = await fetch("/api/sessions/" + id + "/trajectory/export?format=jsonl", { headers: { "X-Harness": "1" } })
    return (await res.text()).trim().split("\n").map(line => JSON.parse(line))
  }, rows()[0].session_id)
  assert.equal(exported.find(e => e.type === "request").attempts[0].status, 429)
  await page.getByLabel("查看轨迹", { exact: true }).click()
  await page.locator(".traj-row.kind-request button").first().click()
  await page.getByText(/HTTP 429/).first().waitFor()
  if (process.env.TRAJECTORY_PREVIEW) await page.locator(".trajectory").screenshot({ path: process.env.TRAJECTORY_PREVIEW })
  await page.getByLabel("搜索轨迹").fill("fixture.txt")
  await page.locator(".traj-row.kind-tool").first().waitFor()
  await page.getByLabel("返回对话", { exact: true }).click()
  await page.locator(".composer textarea").waitFor()
  await page.getByLabel("查看轨迹", { exact: true }).click()
  await page.locator(".traj-map").waitFor()
  await page.keyboard.press("Escape")
  await page.locator(".composer textarea").waitFor()
})

test("Responses HTTP rejection is persisted even without a stream", { timeout: 30000 }, async t => {
  const { home, start } = await desktop(t, "timing-error")
  const url = await serve(t, async (req, res) => {
    for await (const chunk of req) { /* consume */ }
    res.writeHead(401)
    res.end("fixture rejection")
  })
  const dir = join(home, ".harness")
  await mkdir(dir, { recursive: true })
  await writeFile(join(dir, "settings.json"), JSON.stringify({
    model: "local/test",
    providers: { local: { protocol: "openai-responses", base_url: url, api_key: "fixture-only", models: { test: {} } } },
  }))
  const { page } = await start(home)
  await page.locator(".composer textarea").fill("probe")
  await page.getByLabel("发送", { exact: true }).click()
  const db = new DatabaseSync(join(dir, "data.db"), { readOnly: true })
  t.after(() => db.close())
  const query = db.prepare("select body from trajectory where json_extract(body, '$.type') = 'request'")
  for (let i = 0; i < 100 && !query.get(); i++) await delay(50)
  await page.getByText(/fixture rejection/).first().waitFor()
  assert.equal(db.prepare("select messages from sessions").get().messages, 0)
  const r = JSON.parse(query.get().body)
  assert.equal(r.ok, false)
  assert.equal(r.http_status, 401)
  assert.equal(r.attempts.length, 1)
  assert.equal(r.attempts[0].error_kind, "http")
  assert.equal(r.ttft_ms, undefined)
  assert.equal(r.first_output_ms, null)
  assert.equal(r.backoff_ms, 0)
})
