// Real desktop server, workspace, commands and tool protocols. Only the model
import { execFileSync } from "node:child_process"
// is scripted. File gates avoid inferring concurrent execution from sleeps.
import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { describe, test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond } from "./support/desktop.mjs"
import { batch, call, result, server, texts } from "./support/runtime.mjs"

const send = (api, task, prompt, delivery = "steer") => api(`tasks/${task.id}/messages`, { prompt, delivery })
const tools = request => request.messages.at(-1).content.filter(b => b.type === "tool_result")
const gate = "while [ ! -f release ]; do sleep 0.05; done"
const release = cwd => writeFile(join(cwd, "release"), "")
const edit = { path: "file.txt", old_string: "original", new_string: "edited" }
const full = { code_mode: false, desktop: { subagents: true } }

describe("runtime", { concurrency: 3, timeout: 40000 }, () => {
  test("a real workspace writer retains exclusion across handoff, then releases it exactly once", async t => {
    const { api, until, requests, cwd, exists } = await server(t, [
      res => call(res, "start", "bash", { command: `echo start >> runs; ${gate}; echo done >> runs` }),
      res => batch(res, [
        ["edit", "edit", edit],
        ["bash", "bash", { command: "touch should-not-run" }],
        ["independent", "read", { path: "file.txt" }],
      ]),
      res => call(res, "wait", "wait_tasks", { task_ids: ["shell_1"] }),
      res => call(res, "retry", "edit", edit),
      res => respond(res, "修改已完成"),
    ], async () => full)
    await writeFile(join(cwd, "file.txt"), "original\n")
    const task = await api("tasks", { prompt: "启动写入" })
    await until("the writer", () => exists("runs"))
    const start = Date.now()
    await send(api, task, "检查进度")
    await until("handoff", () => requests.length >= 2, 2)
    t.diagnostic(`command → steer delivered in ${Date.now() - start} ms`)
    assert.match(result(requests[1].messages.at(-1)), /moved to the background as shell_1/)
    const waiting = await until("conflict owner", async () => {
      const { runtime } = await api(`tasks/${task.id}`)
      return runtime.calls.find(c => c.phase === "resource" && c.background === "shell_1")
    })
    assert.match(waiting.owner, /^bash #/)
    await until("both conflicts", () => requests.length >= 3, 3)
    const answers = tools(requests[2])
    assert.deepEqual(answers.map(a => a.tool_use_id), ["edit", "bash", "independent"])
    for (const answer of answers.slice(0, 2)) {
      assert.equal(answer.is_error, true)
      assert.match(answer.content, /workspace is held by background command shell_1/)
    }
    assert.match(answers[2].content, /original/)
    assert.equal(await exists("should-not-run"), false)
    assert.equal(await readFile(join(cwd, "file.txt"), "utf8"), "original\n")
    await until("explicit wait", async () => (await api(`tasks/${task.id}`)).runtime.calls.some(c => c.phase === "waiting"))
    await release(cwd)
    await until("successful edit", async () => (await api(`tasks/${task.id}`)).status === "idle")
    assert.equal(requests.length, 5)
    assert.match(result(requests[3].messages.at(-1)), /completed/)
    assert.doesNotMatch(JSON.stringify(requests[4].messages), /shell-notification/)
    assert.equal(await readFile(join(cwd, "file.txt"), "utf8"), "edited\n")
    assert.equal(await readFile(join(cwd, "runs"), "utf8"), "start\ndone\n")
  })

  test("steer revokes queued writes in a parallel batch and preserves all tool results in order", async t => {
    const { api, requests, until, exists, cwd } = await server(t, [
      res => batch(res, [
        ["a", "bash", { command: `touch started; ${gate}; touch finished` }],
        ["b", "bash", { command: "touch dropped" }],
        ["c", "write", { path: "unsafe", content: "must not run" }],
      ]),
      res => respond(res, "已让出"),
      res => respond(res, "已结束"),
    ], async () => full)
    const task = await api("tasks", { prompt: "并发操作" })
    await until("two waiting calls", async () => (await exists("started")) &&
      (await api(`tasks/${task.id}`)).runtime.calls.filter(c => c.phase === "resource").length === 2)
    await send(api, task, "稍后再处理", "queue")
    await delay(650)
    assert.equal(requests.length, 1)
    assert.equal((await api(`tasks/${task.id}`)).runtime.processes.length, 0)
    await send(api, task, "改方向")
    await until("all tool results", () => requests.length >= 2, 2)
    const answers = tools(requests[1])
    assert.deepEqual(answers.map(a => a.tool_use_id), ["a", "b", "c"])
    assert.match(answers[0].content, /background as shell_1/)
    for (const answer of answers.slice(1)) assert.match(answer.content, /Not run.*new instruction/)
    assert.deepEqual(texts(requests[1].messages.at(-1)).slice(-2), ["稍后再处理", "改方向"])
    await release(cwd)
    await until("one completion", async () => (await api(`tasks/${task.id}`)).status === "idle")
    assert.equal(requests.length, 3)
    assert.equal(await exists("finished"), true)
    for (const path of ["unsafe", "dropped"]) assert.equal(await exists(path), false)
  })

  test("explicit process yield retains the original timeout and kills descendants", async t => {
    const { api, requests, until, exists } = await server(t, [
      res => call(res, "a", "bash", { command: "echo ready; (sleep 2; touch orphan) & wait", timeout_ms: 950, yield_time_ms: 150 }),
      res => call(res, "b", "wait_tasks", { task_ids: ["shell_1"] }),
      res => call(res, "c", "bash", { command: "touch after" }),
      res => respond(res, "已完成"),
    ], async () => full)
    const task = await api("tasks", { prompt: "设置超时" })
    await until("timeout and next command", async () => (await api(`tasks/${task.id}`)).status === "idle", 6)
    assert.match(tools(requests[1])[0].content, /shell_1.*ready/s)
    assert.match(tools(requests[2])[0].content, /timed_out/)
    assert.equal(await exists("after"), true)
    await delay(1250)
    assert.equal(await exists("orphan"), false)
  })

  test("full process table wakes on release, revokes withdrawn reservations and never exceeds eight", async t => {
    const { api, requests, until, exists } = await server(t, [
      res => batch(res, Array.from({ length: 8 }, (_, i) => ["svc" + i, "bash", {
        command: "sleep 30", resource: "service:" + i, run_in_background: true, background_kind: "service",
      }])),
      res => call(res, "foreground", "bash", { command: "touch started; sleep 30" }),
      res => respond(res, "接收完成"),
    ], async () => full)
    const task = await api("tasks", { prompt: "并发服务" })
    const state = () => api(`tasks/${task.id}`)
    const stop = id => api(`tasks/${task.id}/processes/${id}/stop`, {})
    await until("foreground process", () => exists("started"))
    const sent = await send(api, task, "撤回此条")
    await until("reservation", async () => (await state()).runtime.calls.some(c => c.phase === "capacity"))
    await api(`tasks/${task.id}/messages/${sent.queued[0].id}/withdraw`, {})
    await until("withdrawn reservation", async () => (await state()).runtime.calls.some(c => c.phase === "running"))
    await send(api, task, "立即调整")
    await until("second reservation", async () => (await state()).runtime.calls.some(c => c.phase === "capacity"))
    assert.equal((await state()).runtime.processes.length, 8)
    await stop("shell_1")
    await until("handoff after release", () => requests.length === 3, 2)
    assert.match(tools(requests[2])[0].content, /background as shell_9/)
    assert.doesNotMatch(JSON.stringify(requests[2].messages), /撤回此条/)
    assert.equal((await state()).runtime.processes.length, 8)
    await until("waiting for background work", async () => !(await state()).active)
    await api(`tasks/${task.id}/cancel`, {})
    assert.equal((await state()).runtime.processes.length, 8, "ending the wait preserves background work")
    for (let i = 2; i <= 9; i++) await stop("shell_" + i)
    assert.deepEqual((await state()).runtime.processes, [])
  })
})

describe("runtime boundaries", { concurrency: 3, timeout: 30000 }, () => {
  test("queue preserves an outstanding permission; steer withdraws it without granting execution", async t => {
    const { api, until, requests, exists } = await server(t, [
      res => call(res, "permission", "bash", { command: "touch not-approved" }),
      res => respond(res, "未执行"),
    ], async () => ({ desktop: { full_access: false } }))
    const task = await api("tasks", { prompt: "待审批" })
    const state = () => api(`tasks/${task.id}`)
    await until("approval", async () => (await state()).pending_permissions)
    await send(api, task, "保留审批", "queue")
    await delay(450)
    assert.equal((await state()).pending_permissions, 1)
    await send(api, task, "不用执行")
    await until("decision withdrawn", () => requests.length === 2, 2)
    assert.equal((await state()).pending_permissions, 0)
    assert.match(tools(requests[1])[0].content, /Not run/)
    assert.equal(await exists("not-approved"), false)
  })

  test("Code Mode stops a pure JS timer before a follow-up side effect", async t => {
    const { api, until, requests, exists } = await server(t, [
      res => call(res, "script", "code", { code: "await bash('touch timer'); await new Promise(r => setTimeout(r, 15000)); await bash('touch late')" }),
      res => respond(res, "已停止脚本"),
    ])
    const task = await api("tasks", { prompt: "启动脚本" })
    await until("timer started", () => exists("timer"), 4)
    await delay(100)
    await send(api, task, "先停一下")
    await until("interrupted timer", () => requests.length >= 2, 2)
    assert.match(tools(requests[1])[0].content, /new instruction/)
    assert.equal(await exists("late"), false)
  })

  test("SSH transport handoff retains its named resource and executes exactly once", async t => {
    const { api, until, cwd, exists, requests } = await server(t, [
      res => call(res, "remote", "ssh", { target: "local", command: "echo ignored" }),
      res => batch(res, [
        ["ssh2", "ssh", { target: "local", command: "echo also-ignored" }],
        ["local", "bash", { command: "touch local" }],
      ]),
      res => call(res, "collect", "wait_tasks", { task_ids: ["shell_1"] }),
      res => respond(res, "完成"),
    ], async ({ home }) => {
      await mkdir(join(home, "bin"))
      // An actual child process with a fake SSH transport. No remote host or keys.
      await writeFile(join(home, "bin", "ssh"), `#!/bin/sh\necho start >> ssh-started\necho connected\n${gate}\necho remote-finished\n`, { mode: 0o755 })
      return { ...full, ssh: { targets: { local: { host: "fixture.invalid", directory: "/tmp" } } } }
    })
    const task = await api("tasks", { prompt: "远程任务" })
    await until("ssh connected", () => exists("ssh-started"), 4)
    await send(api, task, "汇报进度")
    await until("ssh conflict", () => requests.length >= 3, 3)
    assert.match(tools(requests[1])[0].content, /shell_1.*connected/s)
    assert.match(tools(requests[2])[0].content, /ssh:local.*background command shell_1/)
    assert.equal(await exists("local"), true)
    await release(cwd)
    await until("remote output", () => requests.length >= 4)
    assert.match(tools(requests[3])[0].content, /remote-finished/)
    assert.equal(await readFile(join(cwd, "ssh-started"), "utf8"), "start\n")
  })

  test("parent steers a child running default Bash, child stays live for its process and reports once", async t => {
    const child = [], parent = []
    let childId
    const { api, until, exists, cwd } = await server(t, (res, request) => {
      if (!request.tools.some(t => t.name === "agent")) {
        child.push(request)
        if (child.length === 1) return call(res, "work", "bash", { command: `touch child-start; ${gate}; touch child-done` })
        if (child.length === 2) return call(res, "change", "edit", edit)
        return respond(res, child.length === 3 ? "后台工作仍在继续" : "子任务全部完成")
      }
      parent.push(request)
      if (parent.length === 1) return call(res, "child", "agent", { agent_type: "general-purpose", description: "运行命令", prompt: "执行长任务" })
      if (parent.length === 2) return call(res, "steer", "message_agent", { agent_id: childId, message: "检查文件", run_in_background: true })
      if (parent.length === 3) return call(res, "parent-op", "bash", { command: "touch unsafe" })
      return respond(res, parent.length === 4 ? "已通知子任务" : "收到报告")
    }, async () => full)
    await writeFile(join(cwd, "file.txt"), "original\n")
    const task = await api("tasks", { prompt: "交给子任务" })
    const agents = () => api(`tasks/${task.id}/subagents`)
    await until("child process", () => exists("child-start"), 5)
    childId = (await agents())[0].id
    const start = Date.now()
    await send(api, task, "请转告子任务检查文件")
    await until("parent resumed and child steered", () => parent.length >= 3 && child.length >= 2, 3)
    t.diagnostic(`user → parent → message_agent → child delivered in ${Date.now() - start} ms`)
    assert.match(tools(parent[1])[0].content, /goes on in the background/)
    assert.match(tools(child[1])[0].content, /background as shell_1/)
    assert.match(texts(child[1].messages.at(-1)).at(-1), /检查文件$/)
    await until("both conflicts", () => parent.length >= 4 && child.length >= 3, 3)
    for (const request of [parent[3], child[2]]) assert.match(tools(request)[0].content, /background command shell_1/)
    assert.equal(await exists("unsafe"), false)
    assert.equal((await agents())[0].status, "running")
    await release(cwd)
    await until("one child report", async () => (await api(`tasks/${task.id}`)).status === "idle", 5)
    assert.equal(await exists("child-done"), true)
    assert.equal(child.length, 4)
    assert.equal(parent.length, 5)
    assert.match(JSON.stringify(parent[4].messages.at(-1)), /子任务全部完成/)
  })
})

test("MCP read can yield, an admitted MCP write finishes exactly once before steering", { timeout: 20000 }, async t => {
  const { api, requests, until, cwd, exists } = await server(t, [
    res => call(res, "r", "mcp__fixture__fetch", {}),
    res => call(res, "w", "mcp__fixture__save", {}),
    res => respond(res, "已保存"),
  ], async ({ home, cwd }) => {
    const script = join(home, "fixture.cjs")
    await writeFile(script, `
      const fs = require("node:fs")
      require("node:readline").createInterface({input: process.stdin}).on("line", line => {
        const {id, method, params} = JSON.parse(line)
        if (id === undefined) return
        const send = result => console.log(JSON.stringify({jsonrpc:"2.0", id, result}))
        if (method === "initialize") return send({protocolVersion:params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:"fixture",version:"1"}})
        if (method === "tools/list") return send({tools:["fetch", "save"].map(name => ({
          name, inputSchema: {type:"object", properties:{}}, annotations:{readOnlyHint:name === "fetch"}
        }))})
        if (method === "tools/call") {
          fs.appendFileSync(params.name, "called\\n")
          if (params.name === "save") {
            const timer = setInterval(() => {
              if (!fs.existsSync("release")) return
              clearInterval(timer)
              fs.writeFileSync("saved", "yes")
              send({content:[{type:"text", text:"write-receipt"}]})
            }, 30)
          }
        }
      })
    `)
    return { ...full, desktop: { mcp: true }, mcpServers: { fixture: {
      command: process.execPath, args: [script], cwd, alwaysLoad: true, default_tools_approval_mode: "approve",
    } } }
  })
  const task = await api("tasks", { prompt: "MCP 任务" })
  const state = () => api(`tasks/${task.id}`)
  await until("MCP read started", () => exists("fetch"), 6)
  await send(api, task, "改为保存")
  await until("MCP write started", () => exists("save"), 3)
  assert.match(tools(requests[1])[0].content, /Stopped waiting/)
  await send(api, task, "汇报进度")
  await until("safe write boundary", async () => (await state()).runtime.calls.some(c => c.phase === "finishing"), 2)
  assert.equal(requests.length, 2)
  await release(cwd)
  await until("result and message", async () => (await state()).status === "idle", 3)
  assert.equal(requests.length, 3)
  assert.match(tools(requests[2])[0].content, /write-receipt/)
  assert.equal(texts(requests[2].messages.at(-1)).at(-1), "汇报进度")
  for (const name of ["fetch", "save"]) assert.equal(await readFile(join(cwd, name), "utf8"), "called\n")
})

test("independent sessions share workspace exclusion, never their steering inbox", { timeout: 15000 }, async t => {
  const { api, until, requests, exists, cwd } = await server(t, (res, request) => {
    if (request.messages.some(m => m.role === "assistant")) return respond(res, "完成")
    if (JSON.stringify(request.messages.at(-1)).includes("第一个")) {
      return call(res, "one", "bash", { command: `touch running; ${gate}; touch finished` })
    }
    return call(res, "two", "bash", { command: "touch cancelled" })
  }, async () => full)
  const first = await api("tasks", { prompt: "第一个任务" })
  await until("first writer", () => exists("running"))
  const second = await api("tasks", { prompt: "第二个任务" })
  await until("workspace wait", async () => (await api(`tasks/${second.id}`)).runtime.calls.some(c => c.phase === "resource"))
  const started = Date.now()
  await send(api, second, "取消排队调用")
  await until("only second session resumed", () => requests.length >= 3, 1)
  t.diagnostic(`blocked session resumed in ${Date.now() - started} ms`)
  assert.match(tools(requests[2])[0].content, /Not run/)
  assert.equal((await api(`tasks/${first.id}`)).runtime.calls[0].phase, "running")
  await release(cwd)
  await until("first ended", async () => (await api(`tasks/${first.id}`)).status === "idle")
  assert.equal(await exists("cancelled"), false)
  assert.equal(await exists("finished"), true)
  assert.doesNotMatch(JSON.stringify(requests[3].messages), /取消排队调用/)
})

test("a background reader coexists with reads and file edits but blocks unknown writers", { timeout: 15000 }, async t => {
  const { api, until, requests, exists, cwd } = await server(t, [
    res => call(res, "reader", "bash", { command: "cat fifo", yield_time_ms: 100 }),
    res => batch(res, [
      ["inspect", "bash", { command: "echo parallel" }],
      ["edit", "edit", edit],
      ["writer", "bash", { command: "touch blocked" }],
    ]),
    res => call(res, "stop", "kill_shell", { shell_id: "shell_1" }),
    res => call(res, "after", "bash", { command: "touch allowed" }),
    res => respond(res, "完成"),
  ], async () => full)
  execFileSync("mkfifo", [join(cwd, "fifo")])
  await writeFile(join(cwd, "file.txt"), "original\n")
  const task = await api("tasks", { prompt: "后台只读" })
  await until("reader released", async () => (await api(`tasks/${task.id}`)).status === "idle", 6)
  const answers = tools(requests[2])
  assert.match(answers[0].content, /parallel/)
  assert.equal(await readFile(join(cwd, "file.txt"), "utf8"), "edited\n")
  assert.match(answers[2].content, /background command shell_1/)
  assert.equal(await exists("blocked"), false)
  assert.equal(await exists("allowed"), true)
})

test("hard stop drops a foreground process group and pending mutations, then the same session can write", { timeout: 15000 }, async t => {
  const { api, until, requests, exists, cwd } = await server(t, [
    res => batch(res, [
      ["active", "bash", { command: `touch started; (${gate}; touch orphan) & wait` }],
      ["waiting", "bash", { command: "touch never" }],
    ]),
    res => call(res, "after", "bash", { command: "touch allowed" }),
    res => respond(res, "完成"),
  ], async () => full)
  const task = await api("tasks", { prompt: "开始运行" })
  const state = () => api(`tasks/${task.id}`)
  await until("one writer waiting", async () => (await exists("started")) &&
    (await state()).runtime.calls.some(c => c.phase === "resource"))
  await api(`tasks/${task.id}/cancel`, {})
  await send(api, task, "重新执行")
  await until("same workspace available", async () => (await state()).status === "idle", 4)
  await release(cwd)
  await delay(250)
  assert.equal(await exists("allowed"), true)
  assert.equal(await exists("never"), false)
  assert.equal(await exists("orphan"), false)
  assert.deepEqual((await state()).runtime, { calls: [], processes: [], tasks: [], agents: [] })
  const results = requests[1].messages.flatMap(m => m.content).filter(b => b.type === "tool_result")
  assert.deepEqual(results.map(b => b.tool_use_id), ["active", "waiting"])
  assert.ok(results.every(b => b.is_error))
})
