// Opt in explicitly. Never add a paid model call to test:desktop.
import assert from "node:assert/strict"
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises"
import { homedir, tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { backend } from "./support/runtime.mjs"
import { makeTempDir } from "./support/temp.mjs"

test("live model: a steer pairs the original Bash call exactly once", {
  skip: process.env.HARNESS_TEST_LIVE_MODEL !== "1", timeout: 110000,
}, async t => {
  const config = JSON.parse(await readFile(join(homedir(), ".harness/settings.json"), "utf8"))
  const model = config.model
  const provider = model.split("/")[0]
  const selected = config.providers[provider]
  assert.ok(selected?.api_key && selected.base_url.startsWith("https://"), "requires a configured HTTPS provider")
  const home = await makeTempDir(t, "live-runtime-")
  const cwd = join(home, "empty")
  await mkdir(cwd)
  await mkdir(join(home, ".harness"))
  // This isolated backend receives no user plugins, workspace data or prior history.
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model, code_mode: false, shell: { snapshot: false }, desktop: { full_access: false, tool_mode: "minimal" },
    providers: { [provider]: { protocol: selected.protocol, api_key: selected.api_key, base_url: selected.base_url, max_tokens: 1024 } },
  }), { mode: 0o600 })
  const { api, until, trajectory } = await backend(t, home, cwd, {
    executable: process.env.HARNESS_TEST_BINARY || undefined,
  })
  const command = "sleep 7; echo runtime_probe_done"
  const start = Date.now()
  const task = await api("tasks", { prompt: "这是隔离的运行时测试。只调用一次 bash，前台原样执行 `" + command +
    "`。不要设置后台或 yield，不要调用其他工具。如果中途收到追加消息，按新消息回答，不要再调用工具。", title: "运行时验证", effort: "low" })
  const state = () => api("tasks/" + task.id)
  const log = () => trajectory(task.session_id)
  const permission = await until("one permission request", async () => {
    const current = await state()
    assert.notEqual(current.status, "error", "provider returned an error")
    if (!current.pending_permissions) return false
    return (await log()).find(e => e.type === "permission" && current.pending_permission_ids.includes(e.id))
  }, 40)
  assert.ok(permission.tool === "bash" && permission.input.command === command && !permission.input.run_in_background && !permission.input.yield_time_ms, "declined unexpected command")
  const toolMs = Date.now() - start
  await api(`tasks/${task.id}/permissions/${permission.id}`, { answer: "allow" })
  await until("foreground process", async () => (await state()).runtime.calls.some(c => c.tool === "bash" && c.phase === "running"), 5)
  const sent = Date.now()
  await api(`tasks/${task.id}/messages`, { prompt: "立即只回复 RUNTIME_STEER_OK，后续收到完成通知时仅回复 DONE，不调用工具。" })
  await until("handoff", async () => (await state()).runtime.processes.length > 0, 4)
  const handoffMs = Date.now() - sent
  await until("model response", async () => {
    const current = await state()
    assert.equal(current.pending_permissions, 0, "unexpected second approval")
    assert.notEqual(current.status, "error", "model response failed")
    return (await log()).some(e => e.type === "text" && e.text)
  }, 35)
  const responseMs = Date.now() - sent
  await until("task completion", async () => (await state()).status === "idle", 35)
  const events = await log()
  const calls = events.filter(e => e.type === "tool_call")
  const results = events.filter(e => e.type === "tool_result")
  assert.equal(calls.length, 1)
  assert.deepEqual(results.map(e => e.id), calls.map(e => e.id))
  assert.ok(results[0].content.includes("shell_1"))
  assert.ok(events.filter(e => e.type === "text").map(e => e.text).join("").includes("RUNTIME_STEER_OK"))
  t.diagnostic(JSON.stringify({ model, toolMs, handoffMs, responseMs, totalMs: Date.now() - start, paired: calls.length }))
})
