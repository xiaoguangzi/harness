import assert from "node:assert/strict"
import { readFile, writeFile, stat } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { respond } from "./support/desktop.mjs"
import { backend, call, server } from "./support/runtime.mjs"

test("plain init creates, corrects and keeps valid guidance unchanged", async t => {
  const original = "Keep manual constraints. Search requires old-search."
  const revised = original.replace("old-search", "rg")
  const { api, cwd, requests, until } = await server(t, [
    res => call(res, "create", "write", { path: "AGENTS.md", content: original }),
    res => respond(res, "已创建。"),
    res => call(res, "read", "read", { path: "AGENTS.md" }),
    res => call(res, "correct", "edit", { path: "AGENTS.md", old_string: "old-search", new_string: "rg" }),
    res => respond(res, "已更新。"),
    res => respond(res, "无需修改。"),
  ], async () => ({ code_mode: false }))
  const task = await api("tasks", { prompt: "/init" })
  const endpoint = "tasks/" + task.id
  const file = join(cwd, "AGENTS.md")
  const idle = () => until("init", async () => (await api(endpoint)).status === "idle")
  await idle()
  const prompt = JSON.stringify(requests[0].messages)
  assert.match(prompt, /文件缺失时直接创建/)
  assert.match(prompt, /没有其他语言线索时用中文/)
  assert.equal(await readFile(file, "utf8"), original)
  await api(endpoint + "/messages", { prompt: "/init" })
  await idle()
  assert.match(JSON.stringify(requests[2].system), /old-search/)
  assert.equal(await readFile(file, "utf8"), revised)
  const modified = (await stat(file)).mtimeMs
  await api(endpoint + "/messages", { prompt: "/init" })
  await idle()
  assert.match(JSON.stringify(requests.at(-1).system), /Search requires rg/)
  assert.doesNotMatch(JSON.stringify(requests.at(-1).system), /old-search/)
  assert.equal((await stat(file)).mtimeMs, modified)
})

test("desktop restores the session with current global and project rules", async t => {
  const host = await server(t, res => respond(res, "ok"), async ({ cwd, home }) => {
    await writeFile(join(home, ".harness", "AGENTS.md"), "global sentinel")
    await writeFile(join(cwd, "CLAUDE.md"), "fallback sentinel")
    return {}
  })
  const task = await host.api("tasks", { prompt: "first" })
  await host.until("initial turn", async () => (await host.api("tasks/" + task.id)).status === "idle")
  assert.match(JSON.stringify(host.requests[0].system), /global sentinel.*fallback sentinel/s)
  host.child.kill("SIGINT")
  await host.exited
  await writeFile(join(host.cwd, "AGENTS.md"), "new rule sentinel")
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const restored = await next.api("sessions/" + task.session_id + "/resume", {})
  const path = "tasks/" + restored.id
  await next.api(path + "/messages", { prompt: "second" })
  await next.until("resumed turn", async () => (await next.api(path)).status === "idle")
  const actual = JSON.stringify(host.requests.at(-1).system)
  assert.match(actual, /global sentinel.*new rule sentinel/s)
  assert.doesNotMatch(actual, /fallback sentinel/)
})
