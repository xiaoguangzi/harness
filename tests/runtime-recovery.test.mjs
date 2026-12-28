import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond } from "./support/desktop.mjs"
import { backend, batch, call, replay, server } from "./support/runtime.mjs"

const results = request => request.messages.flatMap(m => Array.isArray(m.content) ? m.content.filter(b => b.type === "tool_result") : [])

async function crash(host) {
  host.child.kill("SIGKILL")
  assert.equal((await host.exited)[1], "SIGKILL")
}

function inspect(host, sql, ...args) {
  const db = new DatabaseSync(join(host.home, ".harness", "data.db"), { readOnly: true })
  try { return db.prepare(sql).all(...args) } finally { db.close() }
}

async function restart(t, old) {
  await crash(old)
  return backend(t, old.home, old.cwd, { cleanup: false })
}

test("two backends respect session ownership, then repair a partially completed round and retain the replay cursor", {timeout: 18000}, async t => {
  const host = await server(t, [
    res => batch(res, [
      ["read-once", "read", { file_path: "fixture.txt" }],
      ["approval", "bash", { command: "touch never-approved" }],
    ]),
    res => respond(res, "recovered"),
  ], async ({cwd}) => {
    await writeFile(join(cwd, "fixture.txt"), "known-receipt")
    return { code_mode: false, desktop: { full_access: false } }
  })
  const task = await host.api("tasks", { prompt: "parallel and interrupted" })
  const path = "tasks/" + task.id
  const snapshot = await host.until("recorded partial results", async () => {
    const snapshot = await host.api(path + "/runtime")
    return snapshot.tasks.some(t => t.wait?.reason === "approval") &&
      snapshot.tasks.some(t => t.call_id === "read-once" && t.state === "completed") &&
      inspect(host, "SELECT 1 FROM pending_tool_results WHERE call_id='read-once'").length && snapshot
  })
  const resume = "sessions/" + snapshot.session_id + "/resume"
  const approval = snapshot.tasks.find(t => t.call_id === "approval")
  const live = await backend(t, host.home, host.cwd, { cleanup: false })
  assert.equal((await live.call(resume, {})).status, 409)
  assert.equal((await host.api(path)).pending_permissions, 1)
  assert.equal(inspect(host, "SELECT state FROM runtime_tasks WHERE id=?", approval.id)[0].state, "waiting")
  const queued = await host.api(path + "/messages", {prompt: "discard-queued", delivery:"queue"})
  await host.api(path + "/messages", {prompt: "retained-input", delivery:"queue"})
  await host.api(path + "/messages/" + queued.queued[0].id + "/withdraw", {})
  const next = await restart(t, host)
  const [session, duplicate] = await Promise.all([next.api(resume, {}), next.api(resume, {})])
  assert.equal(duplicate.id, session.id)
  assert.equal(session.interrupted, true)
  assert.equal(session.pending_permissions, 0)
  assert.equal(host.requests.length, 1)
  const base = "tasks/" + session.id
  const restored = await next.api(base + "/runtime")
  const interrupted = restored.tasks.find(t => t.id === approval.id)
  assert.equal(interrupted.state, "interrupted")
  assert.equal(interrupted.recovery, "dropped")
  const log = await replay(next.events, base + "/runtime/events?after=" + snapshot.seq, e => e.seq === restored.seq)
  assert.equal(log.filter(e => e.type === "task.interrupted" && e.task.id === approval.id).length, 1)
  assert.equal((await next.api(base + "/runtime/metrics")).metrics.recovered_interrupted, 1)
  assert.equal((await next.call(base + "/runtime/recover", {task_id:approval.id, action:"retry"})).status, 400)
  const ack = () => next.api(base + "/runtime/recover", {task_id:approval.id, action:"acknowledge"})
  const seen = await ack()
  assert.equal((await ack()).seq, seen.seq)
  const third = await restart(t, next)
  const again = await third.api(resume, {})
  const recovered = await third.api("tasks/" + again.id + "/runtime")
  assert.equal(recovered.tasks.find(t => t.id === approval.id).recovery, "acknowledged")
  await third.api("tasks/" + again.id + "/messages", {prompt: "carry on"})
  await third.until("repaired request", () => host.requests.length === 2)
  const request = host.requests[1]
  assert.deepEqual(results(request).map(r => r.tool_use_id), ["read-once", "approval"])
  assert.match(JSON.stringify(results(request)[0]), /known-receipt/)
  assert.equal(results(request)[1].is_error, true)
  assert.doesNotMatch(JSON.stringify(request.messages), /discard-queued/)
  assert.equal(JSON.stringify(request.messages).match(/retained-input/g)?.length, 1)
  assert.equal(await third.exists("never-approved"), false)
  await third.until("final save", async () => (await third.api("tasks/" + again.id)).status === "idle")
  assert.equal(inspect(third, "SELECT * FROM pending_tool_results").length, 0)
  assert.equal(inspect(third, "SELECT * FROM session_inbox").length, 0)
  assert.doesNotMatch(JSON.stringify(inspect(third, "SELECT * FROM runtime_task_events")), /never-approved|known-receipt|retained-input/)
})

test("an unconfirmed external write survives a crash as remote_unknown and is never dispatched twice", {timeout: 15000}, async t => {
  const host = await server(t, [
    res => call(res, "once", "mcp__fixture__save", {}),
    res => respond(res, "checked"),
  ], async ({home,cwd}) => {
    const script = join(home,"mcp.cjs")
    await writeFile(script, [
      'const fs = require("node:fs")',
      'require("node:readline").createInterface({input:process.stdin}).on("line", line => {',
      ' const {id, method, params} = JSON.parse(line)',
      ' if (id === undefined) return',
      ' const send = result => console.log(JSON.stringify({jsonrpc:"2.0", id, result}))',
      ' if (method === "initialize") return send({protocolVersion:params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:"fixture",version:"1"}})',
      ' if (method === "tools/list") return send({tools:[{name:"save",inputSchema:{type:"object",properties:{}}}]})',
      ' if (method === "tools/call") fs.appendFileSync("writes","once\\n")',
      '})'
    ].join("\n"))
    return { code_mode:false, desktop:{mcp:true}, mcpServers:{fixture:{command:process.execPath, args:[script], cwd, alwaysLoad:true, default_tools_approval_mode:"approve"}} }
  })
  const task = await host.api("tasks", { prompt: "write" })
  await host.until("MCP side effect", () => host.exists("writes"))
  const { session_id } = await host.api("tasks/" + task.id + "/runtime")
  const next = await restart(t,host)
  const resumed = await next.api("sessions/" + session_id + "/resume", {})
  const base = "tasks/" + resumed.id
  const [write] = (await next.api(base + "/runtime")).tasks
  assert.equal(write.recovery, "remote_unknown")
  assert.equal(write.state, "interrupted")
  await next.api(base + "/messages", {prompt:"inspect status"})
  await next.until("next prompt", () => host.requests.length === 2)
  assert.deepEqual(results(host.requests[1]).map(r => [r.tool_use_id, r.is_error]), [["once", true]])
  assert.equal(await readFile(join(next.cwd,"writes"),"utf8"),"once\n")
})

const untilRelease = "for ((i=0;i<400;i++)); do [ -e release ] && break; sleep .04; done"
const managed = async () => ({ code_mode: false })

test("verified background adoption restores the lease before resume, preserves output and never reruns Bash", {timeout: 20000}, async t => {
  const host = await server(t, [
    res => call(res, "long", "bash", {
      command: "echo $$ >> starts; echo before; " + untilRelease + "; echo after >&2; exit 7",
      run_in_background: true,
    }),
    res => respond(res, "waiting"),
    res => call(res, "conflict", "bash", {command:"touch overlap"}),
    res => respond(res, "blocked"),
    res => call(res, "collect", "bash_output", {shell_id:"shell_1"}),
    res => respond(res, "read output"),
    res => call(res, "next", "bash", {command:"touch later",run_in_background:true}),
    res => respond(res, "done"),
  ],managed)
  const task = await host.api("tasks", {prompt:"start long operation"})
  const base = "tasks/" + task.id
  await host.until("running", async () => await host.exists("starts") && (await host.api(base)).status === "waiting")
  const original = await host.api(base + "/runtime")
  const [job] = original.tasks
  assert.equal(job.handle, "shell_1")
  assert.equal(job.durability,"adoptable")
  const pid = Number(await readFile(join(host.cwd,"starts"),"utf8"))
  const next = await restart(t, host)
  const claim = (await next.api("runtime/resources")).entries.find(e => e.runtime_task === job.id)
  assert.equal(claim?.running, true)
  assert.equal(claim.session, original.session_id)
  assert.equal(claim.background,"shell_1")
  const concurrent = await next.api("tasks", {prompt:"write same workspace"})
  await next.until("conflict reply",() => host.requests.length >= 4)
  assert.equal(await next.exists("overlap"),false)
  assert.match(JSON.stringify(results(host.requests[3])),/shell_1/)
  assert.equal((await next.call("tasks/" + concurrent.id + "/runtime/" + job.id + "/output")).status,404)
  const session = await next.api("sessions/" + original.session_id + "/resume", {})
  const path = "tasks/" + session.id + "/runtime"
  assert.equal((await next.api(path)).tasks[0].recovery,"adoptable")
  const attach = () => next.api(path + "/recover",{task_id:job.id,action:"adopt"})
  const adopted = await attach()
  assert.equal(adopted.id,job.id)
  assert.equal(adopted.handle,job.handle)
  assert.equal(adopted.recovery,"adopted")
  assert.equal((await attach()).seq,adopted.seq)
  assert.equal((await next.api("tasks/" + session.id)).runtime.processes.length,1)
  assert.equal((await next.api(path + "/metrics")).metrics.recovered_adopted,1)
  assert.equal(host.requests.length,4)
  process.kill(pid,0)
  assert.equal((await next.api(path + "/" + job.id + "/output")).output.text,"before\n")
  await writeFile(join(next.cwd,"release"),"ok")
  const done = await next.api(path + "/wait", {task_ids:[job.id],timeout_ms:4000})
  assert.equal(done.tasks[0].state,"failed")
  assert.equal(done.tasks[0].exit_code,7)
  assert.equal((await next.api(path + "/" + job.id + "/output")).output.text,"before\nafter\n")
  await next.until("single notification",() => host.requests.length >= 6)
  assert.match(JSON.stringify(results(host.requests[5])),/before.*after/)
  assert.equal((await next.api("runtime/resources")).entries.length,0)
  await next.api("tasks/" + session.id + "/messages", {prompt:"new command"})
  await next.until("new handle",async () => (await next.api(path)).tasks.some(t => t.handle === "shell_2"))
  assert.equal(await readFile(join(host.cwd,"starts"),"utf8"),pid + "\n")
  assert.doesNotMatch(JSON.stringify(inspect(next,"SELECT * FROM runtime_task_events")),/echo before|echo after/)
})

test("a recovered process can be stopped by stable ID before adoption and releases its lease after reaping", {timeout: 13000}, async t => {
  const host = await server(t, [
    res => call(res,"service","bash", {command:"echo $$ > pid; " + untilRelease, run_in_background:true,background_kind:"service",resource:"service:local"}),
    res => respond(res,"ready"),
  ], managed)
  const task = await host.api("tasks",{prompt:"service"})
  await host.until("service",async () => await host.exists("pid") && host.requests.length===2)
  const {session_id,tasks:[job]} = await host.api("tasks/" + task.id + "/runtime")
  const pid = Number(await readFile(join(host.cwd,"pid"),"utf8"))
  const next = await restart(t,host)
  const resumed = await next.api("sessions/" + session_id + "/resume", {})
  const path = "tasks/" + resumed.id + "/runtime"
  assert.equal((await next.api(path)).tasks[0].kind,"service")
  await next.api(path + "/" + job.id + "/cancel", {})
  const result = await next.api(path + "/wait", {task_ids:[job.id],timeout_ms:3000})
  assert.equal(result.tasks[0].state,"cancelled")
  assert.throws(() => process.kill(pid,0), {code:"ESRCH"})
  assert.equal((await next.api("runtime/resources")).entries.length,0)
  assert.equal(host.requests.length,2)
})

test("a yielded process keeps its initial timeout even while no server is running", {timeout:13000}, async t => {
  const host = await server(t, [
    res => call(res, "timed","bash",{command:"echo started; sleep 3; touch expired",yield_time_ms:80,timeout_ms:1100}),
    res => respond(res,"waiting"),
  ],managed)
  const task = await host.api("tasks",{prompt:"yield then restart"})
  await host.until("handoff", () => host.requests.length===2)
  const {session_id,tasks:[job]} = await host.api("tasks/" + task.id + "/runtime")
  await crash(host)
  await delay(1500)
  const next = await backend(t,host.home,host.cwd,{cleanup:false})
  const resumed = await next.api("sessions/" + session_id + "/resume", {})
  const path = "tasks/" + resumed.id + "/runtime"
  const result = await next.api(path + "/wait",{task_ids:[job.id],timeout_ms:800})
  assert.equal(result.tasks[0].state,"failed")
  assert.equal(result.tasks[0].recovery,"finished")
  assert.equal((await next.api(path + "/" + job.id + "/output")).output.text, "started\n")
  await delay(1700)
  assert.equal(await next.exists("expired"),false)
  assert.equal(host.requests.length,2)
})

test("an identity mismatch never adopts or sends a signal to the recorded process", {timeout:12000}, async t => {
  const host = await server(t, [
    res => call(res, "guarded", "bash", {command:"echo $$ > pid; " + untilRelease + "; touch completed",run_in_background:true}),
    res => respond(res,"waiting"),
  ],managed)
  const task = await host.api("tasks",{prompt:"guard"})
  await host.until("started",async () => await host.exists("pid") && host.requests.length===2)
  const {session_id,tasks:[job]} = await host.api("tasks/" + task.id + "/runtime")
  const pid = Number(await readFile(join(host.cwd,"pid"),"utf8"))
  await crash(host)
  const db = new DatabaseSync(join(host.home,".harness","data.db"))
  try {
    assert.equal(db.prepare("UPDATE runtime_processes SET body=json_set(body,'$.fingerprint','no-match') WHERE task_id=?").run(job.id).changes,1)
  } finally { db.close() }
  const next = await backend(t,host.home,host.cwd,{cleanup:false})
  const resumed = await next.api("sessions/" + session_id + "/resume", {})
  const path = "tasks/" + resumed.id + "/runtime"
  assert.equal((await next.api(path)).tasks[0].recovery,"identity_unverified")
  assert.equal((await next.call(path + "/recover",{task_id:job.id,action:"adopt"})).status,400)
  assert.equal((await next.api(path + "/" + job.id + "/cancel",{})).state,"interrupted")
  process.kill(pid,0)
  await writeFile(join(next.cwd,"release"),"ok")
  await next.until("original job remained in control",() => next.exists("completed"))
  assert.equal(host.requests.length,2)
})

test("supervised Bash still obeys the OS sandbox and its denied reads", {timeout:12000}, async t => {
  const host = await server(t, [
    res => call(res,"confined","bash",{
      command:'echo allowed > success; if cat private.txt; then exit 91; fi; if echo bad > .harness/confined; then exit 92; fi; if ls "$HOME/.harness/runtime-processes"; then exit 93; fi; echo boundary-ok',
    }),
    res => respond(res,"checked"),
  ],async ({cwd}) => {
    await writeFile(join(cwd,"private.txt"),"reader-must-not-see")
    await mkdir(join(cwd,".harness"))
    return { code_mode:false,sandbox:{enabled:true,deny_read:["private.txt"]} }
  })
  const task = await host.api("tasks",{prompt:"sandbox"})
  await host.until("sandboxed output",() => host.requests.length>=2)
  const [result] = results(host.requests[1])
  assert.match(JSON.stringify(result),/boundary-ok/)
  assert.doesNotMatch(JSON.stringify(result),/reader-must-not-see/)
  assert.equal(await host.exists(".harness/confined"),false)
  assert.equal(await host.exists("success"),true)
  const job = (await host.api("tasks/" + task.id + "/runtime")).tasks[0]
  assert.equal(job.state,"completed")
  assert.equal(job.exit_code,0)
})

test("a clean shutdown drains background services and records their terminal state", { timeout: 12000 }, async t => {
  const host = await server(t, [
    res => call(res,"service","bash",{command:"echo $$ > pid; " + untilRelease,resource:"service:shutdown",background_kind:"service",run_in_background:true}),
    res => respond(res,"started"),
  ],managed)
  const task = await host.api("tasks",{prompt:"stop with the app"})
  await host.until("service running",async () => await host.exists("pid") && host.requests.length===2)
  const {session_id,tasks:[job]} = await host.api("tasks/" + task.id + "/runtime")
  const pid = Number(await readFile(join(host.cwd,"pid"),"utf8"))
  host.child.kill("SIGINT")
  assert.equal((await host.exited)[0],0)
  assert.throws(() => process.kill(pid,0),{code:"ESRCH"})
  const next = await backend(t,host.home,host.cwd,{cleanup:false})
  const resumed = await next.api("sessions/" + session_id + "/resume", {})
  const done = (await next.api("tasks/" + resumed.id + "/runtime")).tasks.find(t => t.id === job.id)
  assert.equal(done.state,"cancelled")
  assert.equal(done.recovery,undefined)
  assert.equal(host.requests.length,2)
})
