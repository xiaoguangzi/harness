// Exercise the real backend with externally observable completion fences.
import assert from "node:assert/strict"
import { readFile, unlink, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond } from "./support/desktop.mjs"
import { batch, call, server } from "./support/runtime.mjs"

async function mcpFixture({ home, cwd }) {
  const script = join(home, "fixture.cjs")
  await writeFile(script, `
    const fs = require("node:fs")
    const now = new Date().toISOString()
    const task = { taskId: "remote", createdAt: now, lastUpdatedAt: now, pollIntervalMs: 200, ttlMs: null }
    require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
      const { id, method, params } = JSON.parse(line)
      if (id === undefined) return
      const reply = body => console.log(JSON.stringify({ jsonrpc: "2.0", id, ...body }))
      const send = result => reply({ result })
      if (method === "initialize") return send({ protocolVersion: params.protocolVersion,
        capabilities: { tools: {}, extensions: { "io.modelcontextprotocol/tasks": {} } }, serverInfo: { name: "fixture", version: "1" } })
      if (method === "tools/list") return send({ tools: ["save", "slow"].map(name => ({ name, inputSchema: { type: "object", properties: {} } })) })
      if (method === "tools/call") {
        fs.appendFileSync("writes", params.name + "\\n")
        if (params.name === "save") return send({ ...task, resultType: "task", status: "working" })
        const timer = setInterval(() => {
          if (!fs.existsSync("release")) return
          clearInterval(timer)
          fs.writeFileSync("receipt", "exactly once")
          send({ content: [{ type: "text", text: "receipt-slow-write" }] })
        }, 20)
      }
      if (method === "tasks/cancel") {
        fs.appendFileSync("cancelled", params.taskId + "\\n")
        return send({})
      }
      if (method === "tasks/get") {
        if (fs.existsSync("unreachable")) return reply({ error: { code: -32000, message: "offline" } })
        if (fs.existsSync("release")) {
          if (fs.existsSync("cancelled")) return send({ ...task, status: "cancelled" })
          return send({ ...task, status: "completed", result: { content: [{ type: "text", text: "receipt-task" }] } })
        }
        return send({ ...task, status: "working" })
      }
    })
  `)
  return { code_mode: false, desktop: { mcp: true, subagents: true }, mcpServers: { fixture: {
    command: process.execPath, args: [script], cwd, alwaysLoad: true, default_tools_approval_mode: "approve",
  } } }
}

test("MCP cancellation acknowledgement and transient poll failure never release a remote writer", { timeout: 20000 }, async t => {
  const { api, requests, until, cwd, exists } = await server(t, (res, body) => {
    if (body.messages.some(m => m.role === "assistant")) return respond(res, "ok")
    if (JSON.stringify(body.messages).includes("remote writer")) return call(res, "task", "mcp__fixture__save", {})
    return call(res, "next", "bash", { command: "touch unsafe" })
  }, mcpFixture)
  const task = await api("tasks", { prompt: "remote writer" })
  const state = async () => (await api("tasks/" + task.id)).runtime.tasks[0]
  await until("managed task", async () => (await state())?.id === "mcp_1")
  await api("tasks/" + task.id + "/processes/mcp_1/stop", {})
  await until("remote cancel", () => exists("cancelled"))
  assert.equal((await state())?.status, "cancelling")
  await writeFile(join(cwd, "unreachable"), "")
  await until("unknown remote state", async () => (await state())?.status === "unknown", 4)
  const writer = await api("tasks", { prompt: "conflicting operation" })
  await until("refused conflicting write", async () => (await api("tasks/" + writer.id)).status === "idle", 4)
  assert.equal(await exists("unsafe"), false)
  assert.ok(requests.some(m => JSON.stringify(m.messages.at(-1)).includes("held by background MCP task mcp_1")))
  assert.equal((await api("runtime/resources")).entries.find(e => e.background === "mcp_1")?.running, true)
  await writeFile(join(cwd, "release"), "")
  await unlink(join(cwd, "unreachable"))
  await until("confirmed server cancellation", async () => !(await state()), 6)
  assert.equal((await api("runtime/resources")).entries.some(e => e.background === "mcp_1"), false)
  assert.equal(await readFile(join(cwd, "cancelled"), "utf8"), "remote\n")
  assert.equal(await readFile(join(cwd, "writes"), "utf8"), "save\n")
})

test("stopping a shell reaps its leader, drains its output and releases its lease before completion", { timeout: 15000 }, async t => {
  const { api, until, cwd, requests, exists } = await server(t, [
    res => call(res, "process", "bash", { command: "echo $$ > pid; echo sentinel; (sleep 1; touch orphan) & wait", run_in_background: true }),
    res => respond(res, "started"),
    res => call(res, "read", "bash_output", { shell_id: "shell_1" }),
    res => respond(res, "stopped"),
  ], async () => ({ code_mode: false }))
  const task = await api("tasks", { prompt: "stop test" })
  await until("started", async () => requests.length === 2 && await exists("pid"))
  const pid = Number(await readFile(join(cwd, "pid"), "utf8"))
  const state = await api("tasks/" + task.id + "/processes/shell_1/stop", {})
  assert.equal(state.runtime.processes.length, 0)
  assert.throws(() => process.kill(pid, 0), { code: "ESRCH" })
  assert.equal((await api("runtime/resources")).entries.some(e => e.background === "shell_1"), false)
  await until("drained output", () => requests.length >= 4)
  assert.match(JSON.stringify(requests[3].messages.at(-1)), /sentinel/)
  await delay(1100)
  assert.equal(await exists("orphan"), false)
  assert.equal(requests.length, 4)
})

test("a delayed Code Mode writer precedes a later top-level edit in the same batch", { timeout: 12000 }, async t => {
  const { api, until, cwd, requests } = await server(t, [
    res => batch(res, [
      ["code", "code", { code: 'await sleep(250); await tools.write({ path: "name.txt", content: "initial" })' }],
      ["next", "edit", { path: "name.txt", old_string: "initial", new_string: "updated" }],
    ]),
    res => respond(res, "ok"),
  ])
  const task = await api("tasks", { prompt: "write then edit" })
  await until("batch", async () => (await api("tasks/" + task.id)).status === "idle")
  const results = requests[1].messages.at(-1).content.filter(b => b.type === "tool_result")
  assert.deepEqual(results.map(r => r.tool_use_id), ["code", "next"])
  assert.ok(results.every(r => !r.is_error), JSON.stringify(results))
  assert.equal(await readFile(join(cwd, "name.txt"), "utf8"), "updated")
})

test("a nested MCP write yields a handle without replay, stays guarded, and cannot start later script effects", { timeout: 16000 }, async t => {
  const { api, until, cwd, requests, exists } = await server(t, [
    res => call(res, "script", "code", { code: 'await tools.mcp__fixture__slow({}); await tools.write({path:"unwanted", content:"x"})' }),
    res => respond(res, "new message"),
    res => respond(res, "done"),
  ], async ctx => ({ ...await mcpFixture(ctx), code_mode: true }))
  const task = await api("tasks", { prompt: "slow script" })
  await until("MCP call", () => exists("writes"))
  await api("tasks/" + task.id + "/messages", { prompt: "steer" })
  await until("script yield", () => requests.length >= 2, 3)
  assert.match(JSON.stringify(requests[1].messages.at(-1)), /mcp_1/)
  assert.equal((await api("runtime/resources")).entries.find(e => e.background === "mcp_1")?.running, true)
  await writeFile(join(cwd, "release"), "")
  await until("completion", () => requests.length >= 3)
  assert.match(JSON.stringify(requests[2].messages.at(-1)), /receipt-slow-write/)
  assert.equal(await exists("unwanted"), false)
  assert.equal(await readFile(join(cwd, "writes"), "utf8"), "slow\n")
})

test("two child builds: queue joins both results, steer reaches only its target before completion", { timeout: 40000 }, async t => {
  const requests = { alpha: [], beta: [], parent: [] }
  const ids = {}
  const { api, until, exists, cwd } = await server(t, (res, body) => {
    if (body.tools.some(tool => tool.name === "agent")) {
      requests.parent.push(body)
      if (requests.parent.length === 1) return batch(res, ["alpha", "beta"].map(name =>
        [name, "agent", { agent_type: "general-purpose", description: name, prompt: "build-worker-" + name, run_in_background: true }]))
      const last = JSON.stringify(body.messages.at(-1))
      if (last.includes("forward-to-workers")) return batch(res, [
        ["q", "message_agent", { agent_id: ids.alpha, message: "queued-only-alpha", delivery: "queue", run_in_background: true }],
        ["s", "message_agent", { agent_id: ids.beta, message: "steer-only-beta", delivery: "steer", run_in_background: true }],
      ])
      return respond(res, "parent received")
    }
    const name = JSON.stringify(body.messages).includes("build-worker-alpha") ? "alpha" : "beta"
    requests[name].push(body)
    if (requests[name].length === 1) return batch(res, ["compile", "test"].map(action => {
      const key = name + "-" + action
      const build = action === "compile"
        ? `rustc --crate-type=lib fixture.rs -o lib${name}.rlib`
        : `rustc --test fixture.rs -o ${name}-tests && ./${name}-tests`
      return [key, "bash", { resource: "build:" + key, run_in_background: true,
        command: `set -e; ${build}; touch ${key}-ready; while [ ! -f ${key}-release ]; do sleep 0.05; done; touch ${key}-done` }]
    }))
    return respond(res, name + " report " + requests[name].length)
  }, async ({ cwd }) => {
    await writeFile(join(cwd, "fixture.rs"), "pub fn double(x: u32) -> u32 { x * 2 }\n#[test] fn example() { assert_eq!(double(7), 14) }\n")
    return { code_mode: false, desktop: { subagents: true } }
  })
  const task = await api("tasks", { prompt: "run builds" })
  const state = () => api("tasks/" + task.id)
  const gate = key => writeFile(join(cwd, key + "-release"), "")
  const keys = ["alpha-compile", "alpha-test", "beta-compile", "beta-test"]
  await until("concurrent builds", async () => (await Promise.all(keys.map(k => exists(k + "-ready")))).every(Boolean), 20)
  for (const child of await api("tasks/" + task.id + "/subagents")) ids[child.description] = child.id
  assert.equal(new Set(Object.values(ids)).size, 2)
  assert.equal((await state()).runtime.agents.length, 2)
  const before = Date.now()
  await api("tasks/" + task.id + "/messages", { prompt: "forward-to-workers" })
  await until("only beta got steer", () => requests.beta.length >= 3, 4)
  t.diagnostic("parent → waiting child " + (Date.now() - before) + " ms")
  assert.match(JSON.stringify(requests.beta[2].messages.at(-1)), /steer-only-beta/)
  assert.equal(requests.alpha.length, 2)
  await gate("alpha-compile")
  await until("first command exits", () => exists("alpha-compile-done"))
  await delay(350)
  assert.equal(requests.alpha.length, 2, "one process does not wake a new model turn")
  await gate("alpha-test")
  await until("merged alpha request", () => requests.alpha.length === 3)
  const merged = JSON.stringify(requests.alpha[2].messages.at(-1))
  assert.match(merged, /queued-only-alpha/)
  assert.doesNotMatch(merged, /steer-only-beta/)
  for (const id of ["shell_1", "shell_2"]) assert.equal(merged.split(id + " (").length, 2)
  await Promise.all([gate("beta-compile"), gate("beta-test")])
  await until("both reports delivered", async () => (await state()).status === "idle")
  assert.equal(requests.alpha.length, 3)
  assert.equal(requests.beta.length, 4)
  const history = JSON.stringify(requests.parent.at(-1).messages)
  for (const report of ["alpha report 3", "beta report 4"]) assert.equal(history.split(report).length, 2)
  assert.deepEqual((await state()).runtime.agents, [])
})

test("the stop response includes the final pipe tail even when a writer exits after the group", { timeout: 12000 }, async t => {
  // A short-lived helper outside the group holds stdout. It cannot change
  // workspace data and exits after a bounded wait, even if the test fails.
  const command = `python3 -c '
import os, time
leader=os.getpid()
if os.fork():
    time.sleep(4)
else:
    os.setsid()
    open("listening", "w").close()
    until=time.monotonic()+3
    while os.getppid()==leader and time.monotonic()<until:
        time.sleep(.002)
    time.sleep(.06)
    print("delayed-tail", flush=True)'`
  const { api, until, exists, requests } = await server(t, [
    res => call(res, "start", "bash", { command, run_in_background: true }),
    res => respond(res, "waiting"),
    res => call(res, "output", "bash_output", { shell_id: "shell_1" }),
    res => respond(res, "complete"),
  ], async () => ({ code_mode: false }))
  const task = await api("tasks", { prompt: "delayed drain" })
  await until("pipe listener", async () => requests.length === 2 && await exists("listening"))
  await api("tasks/" + task.id + "/processes/shell_1/stop", {})
  await until("stop notification", () => requests.length >= 4)
  assert.match(requests[3].messages.at(-1).content.find(b => b.type === "tool_result").content, /delayed-tail/)
})

test("hard stop transfers an admitted MCP request, without losing the lease or rerunning it", { timeout: 12000 }, async t => {
  const { api, until, cwd, exists, requests } = await server(t, [
    res => call(res, "save", "mcp__fixture__slow", {}),
    res => respond(res, "continued"),
  ], mcpFixture)
  const task = await api("tasks", { prompt: "write" })
  await until("admitted write", () => exists("writes"))
  await api("tasks/" + task.id + "/cancel", {})
  const held = await api("runtime/resources")
  assert.equal(held.entries.find(e => e.background === "mcp_1")?.running, true)
  await writeFile(join(cwd, "release"), "")
  await until("completion without restart", async () => await exists("receipt") && !(await api("runtime/resources")).entries.length)
  assert.equal(requests.length, 1)
  await api("tasks/" + task.id + "/messages", { prompt: "continue" })
  await until("one result", () => requests.length === 2)
  const messages = requests[1].messages.flatMap(m => m.content)
  assert.equal(messages.filter(b => b.tool_use_id === "save").length, 1)
  assert.equal(JSON.stringify(messages).split("receipt-slow-write").length, 2)
  assert.equal(await readFile(join(cwd, "writes"), "utf8"), "slow\n")
})
