import assert from "node:assert/strict"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond } from "./support/desktop.mjs"
import { batch, call, server } from "./support/runtime.mjs"

const gate = "while [ ! -f release ]; do sleep 0.04; done"
const full = async () => ({ code_mode: false, desktop: { subagents: true } })
const results = body => body.messages.flatMap(m => Array.isArray(m.content) ? m.content.filter(b => b.type === "tool_result") : [])

export async function replay(events, path, until, headers = {}) {
  const abort = new AbortController()
  const stream = await events(path, AbortSignal.any([abort.signal, AbortSignal.timeout(6000)]), headers)
  assert.equal(stream.status, 200)
  const log = []
  let partial = ""
  try {
    for await (const chunk of stream.body.pipeThrough(new TextDecoderStream())) {
      const frames = (partial + chunk).split(/\r?\n\r?\n/)
      partial = frames.pop()
      for (const frame of frames) {
        const data = frame.match(/^data: *(.*)$/m)
        if (!data) continue
        const event = JSON.parse(data[1])
        assert.equal(event.v, 1)
        assert.equal(event.seq, Number(frame.match(/^id: *(\d+)$/m)[1]))
        assert.equal(typeof event.at, "number")
        assert.ok(event.session_id)
        if (event.task) {
          assert.match(event.task.id, /^t_[a-f0-9]{32}$/)
          assert.equal(event.task.seq, event.seq)
          assert.equal(event.task.session_id, event.session_id)
        }
        log.push(event)
        if (until(event, log)) return log
      }
    }
  } finally { abort.abort() }
  assert.fail("runtime stream ended before the requested cursor")
}

test("one stable ID across handoff, legacy views and resource ownership, replay and wait boundaries", { timeout: 20000 }, async t => {
  const secret = "sensitive-argument-test"
  const { api, until, cwd, exists, requests, events } = await server(t, [
    res => call(res, "move", "bash", { command: "echo " + secret + " >> runs; " + gate + "; echo ok" }),
    res => call(res, "hold", "wait_tasks", { task_ids: ["shell_1"] }),
    res => respond(res, "received"),
  ], full)
  const task = await api("tasks", { prompt: "exercise handoff" })
  const base = "tasks/" + task.id
  const path = base + "/runtime"
  await until("writer", () => exists("runs"))
  const first = await api(path)
  const start = first.tasks.find(t => t.call_id === "move")
  assert.equal(start.state, "running")
  assert.equal(start.cancel, "cooperate")
  assert.equal(start.kind, "process")
  assert.equal(start.access, "workspace")
  assert.match(start.input_digest, /^[a-f0-9]{64}$/)
  const legacy = (await api(base)).runtime.calls.find(c => c.call_id === start.call_id)
  assert.equal(legacy.phase, start.phase)
  const message = await api(base + "/messages", { prompt: "withdraw me", delivery: "steer" })
  await api(base + "/messages/" + message.queued[0].id + "/withdraw", {})
  await api(base + "/messages", { prompt: "carry along", delivery: "queue" })
  await delay(400)
  assert.equal(requests.length, 1)
  await api(base + "/messages", { prompt: "handoff now", delivery: "steer" })
  const handoff = await until("handoff", async () => (await api(path)).tasks.find(t => t.handle === "shell_1"))
  assert.equal(handoff.id, start.id)
  assert.equal(handoff.state, "background")
  assert.equal((await api(base)).runtime.processes[0].runtime_task, start.id)
  const owner = (await api("runtime/resources")).entries.find(e => e.background === "shell_1")
  assert.equal(owner.runtime_task, start.id)
  const waiting = await until("wait", async () => (await api(path)).tasks.find(t => t.state === "waiting" && t.call_id === "hold"))
  assert.deepEqual(waiting.wait.tasks, ["shell_1"])
  const timed = await api(path + "/wait", { task_ids: [start.id], timeout_ms: 60 })
  assert.equal(timed.reason, "timeout")
  assert.equal(timed.tasks[0].state, "background")
  const pending = api(path + "/wait", { task_ids: [waiting.id, start.id], mode: "all", timeout_ms: 5000 })
  await writeFile(join(cwd, "release"), "")
  const done = await pending
  assert.equal(done.reason, "completed")
  assert.deepEqual(done.tasks.map(t => t.state), ["completed", "completed"])
  assert.equal(done.tasks[1].exit_code, 0)
  assert.equal(await readFile(join(cwd, "runs"), "utf8"), secret + "\n")
  await until("idle", async () => (await api(base)).status === "idle")
  const last = await api(path)
  const log = await replay(events, path + "/events", e => e.seq === last.seq)
  assert.deepEqual(log.map(e => e.seq), Array.from({length: last.seq}, (_, i) => i + 1))
  assert.equal(log.filter(e => e.type === "task.handed_off").length, 1)
  assert.equal(log.filter(e => e.type === "task.completed").length, 2)
  assert.ok(log.some(e => e.type === "queue.changed"))
  const tail = await replay(events, path + "/events?after=0", e => e.seq === last.seq, { "Last-Event-ID": String(first.seq) })
  assert.deepEqual(tail, log.slice(first.seq))
  const [reset] = await replay(events, path + "/events?after=999999", () => true)
  assert.equal(reset.type, "runtime.reset")
  assert.deepEqual(reset.snapshot.tasks, last.tasks)
  const { metrics } = await api(path + "/metrics")
  assert.ok(metrics.handoff_ms.last >= 300, JSON.stringify(metrics))
  assert.equal(metrics.steer_boundary_ms.count, 1)
  assert.equal(metrics.message_response_ms.count, 1)
  assert.ok(metrics.message_response_ms.last >= metrics.steer_boundary_ms.last)
  assert.equal(metrics.background_slots_in_use, 0)
  assert.equal(metrics.tool_exec_ms.count, 2)
  assert.doesNotMatch(JSON.stringify([last, log, metrics]), /sensitive-argument-test|withdraw me|handoff now/)
})

test("cancellation is scoped and idempotent, approval is revoked and tool results pair once", { timeout: 12000 }, async t => {
  const { api, call: http, until, exists, requests, events } = await server(t, [
    res => call(res, "confirm", "bash", { command: "touch not-approved" }),
    res => respond(res, "skipped"),
  ], async () => ({ desktop: { full_access: false } }))
  const first = await api("tasks", { prompt: "test approval" })
  const path = "tasks/" + first.id + "/runtime"
  const approval = await until("permission", async () => (await api(path)).tasks.find(t => t.wait?.reason === "approval"))
  assert.equal(approval.state, "waiting")
  await delay(130)
  const other = await api("tasks", { prompt: "not the owner" })
  assert.equal((await http("tasks/" + other.id + "/runtime/" + approval.id + "/cancel", {})).status, 404)
  assert.equal((await http(path + "/wait", { task_ids: [] })).status, 400)
  const stop = () => api(path + "/" + approval.id + "/cancel", {})
  await Promise.all([stop(), stop()])
  const done = await api(path + "/wait", { task_ids: [approval.id], timeout_ms: 2000 })
  assert.equal(done.tasks[0].state, "cancelled")
  assert.equal((await stop()).state, "cancelled")
  assert.equal((await api("tasks/" + first.id)).pending_permissions, 0)
  await until("paired response", () => requests.some(r => results(r).length))
  assert.deepEqual(requests.flatMap(results).map(b => b.tool_use_id), ["confirm"])
  assert.equal(await exists("not-approved"), false)
  const log = await replay(events, path + "/events", e => e.seq === (done.seq))
  assert.equal(log.filter(e => e.type === "task.cancelled").length, 1)
  assert.ok(done.tasks[0].timing.permission_ms >= 120)
})

test("cancelling a queued write preserves its predecessor fence and isolates siblings", { timeout: 16000 }, async t => {
  const { api, until, cwd, exists, requests } = await server(t, [
    res => batch(res, [
      ["leader", "bash", { command: "touch started; " + gate }],
      ["first", "write", { path: "same", content: "first" }],
      ["drop", "edit", { path: "same", old_string: "first", new_string: "bad" }],
      ["last", "edit", { path: "same", old_string: "first", new_string: "last" }],
    ]),
    res => respond(res, "done"),
  ], full)
  const task = await api("tasks", { prompt: "ordered" })
  const path = "tasks/" + task.id + "/runtime"
  await until("leader", () => exists("started"))
  const middle = await until("dependencies", async () => (await api(path)).tasks.find(t => t.call_id === "drop" && t.state === "waiting"))
  await api(path + "/" + middle.id + "/cancel", {})
  const stopped = await api(path + "/wait", { task_ids: [middle.id], timeout_ms: 1000 })
  assert.equal(stopped.tasks[0].state, "cancelled")
  const running = (await api(path)).tasks
  assert.equal(running.find(t => t.call_id === "last").wait.reason, "parent")
  assert.equal(running.find(t => t.call_id === "first").wait.owner_task, running.find(t => t.call_id === "leader").id)
  await delay(120)
  await writeFile(join(cwd, "release"), "")
  await until("finished", () => requests.length >= 2)
  assert.equal(await readFile(join(cwd, "same"), "utf8"), "last")
  assert.deepEqual(results(requests[1]).map(t => t.tool_use_id), ["leader", "first", "drop", "last"])
  const { metrics } = await api(path + "/metrics")
  assert.ok(metrics.resource_contention_count > 0)
  assert.ok(metrics.resource_wait_ms.max >= 100)
})

test("nested Code Mode calls share a journal with their parent and cancel only the selected run", { timeout: 16000 }, async t => {
  const { api, until, exists, requests } = await server(t, [
    res => batch(res, [
      ["script", "code", { code: 'await tools.bash({command:"touch started; sleep 30; touch late"})' }],
      ["sibling", "read", { path: "missing" }],
    ]),
    res => respond(res, "done")
  ])
  const task = await api("tasks", { prompt: "cancel nested" })
  const path = "tasks/" + task.id + "/runtime"
  await until("nested admission", () => exists("started"))
  const active = (await api(path)).tasks
  const parent = active.find(t => t.call_id === "script")
  const nested = active.find(t => t.parent === parent.id)
  assert.equal(nested.kind, "process")
  assert.equal(nested.session_id, parent.session_id)
  await api(path + "/" + parent.id + "/cancel", {})
  const done = await api(path + "/wait", { task_ids: [parent.id, nested.id], timeout_ms: 1800 })
  assert.deepEqual(done.tasks.map(t => t.state), ["cancelled", "cancelled"])
  await until("subsequent request", () => requests.length >= 2, 2)
  assert.equal(await exists("late"), false)
  assert.deepEqual(results(requests[1]).map(t => t.tool_use_id), ["script", "sibling"])
})

test("a script that returns before its calls cannot bypass capacity when draining", { timeout: 30000 }, async t => {
  const { api, until, cwd, requests } = await server(t, [
    res => call(res, "flood", "code", { code: `for (let i = 0; i < 44; ++i) {
      void tools.bash({ command: "touch job-" + i + "; ${gate}", resource: "slot:" + i })
    }` }),
    res => respond(res, "drained"),
  ])
  const task = await api("tasks", { prompt: "bounded script fanout" })
  const path = "tasks/" + task.id + "/runtime"
  const children = async () => (await api(path)).tasks.filter(t => t.parent)
  await until("16 admitted", async () => (await children()).length >= 16)
  await delay(160)
  assert.equal((await children()).length, 16)
  await writeFile(join(cwd, "release"), "")
  await until("drained", () => requests.length >= 2)
  const done = await children()
  assert.equal(done.length, 44)
  assert.ok(done.every(t => t.state === "completed"))
})

test("subagent runs and nested tools retain distinct IDs in a single session timeline", { timeout: 15000 }, async t => {
  let started = false
  const { api, until, exists, events } = await server(t, (res, req) => {
    if (req.tools.some(tool => tool.name === "agent")) {
      if (started) return respond(res, "reported")
      started = true
      return call(res, "launch", "agent", { agent_type: "general-purpose", description: "worker", prompt: "one task", run_in_background: true })
    }
    return call(res, "worker-call", "bash", { command: "touch worker; " + gate })
  }, full)
  const parent = await api("tasks", { prompt: "launch worker" })
  const path = "tasks/" + parent.id + "/runtime"
  await until("worker", () => exists("worker"))
  const snapshot = await api(path)
  const worker = snapshot.tasks.find(t => t.kind === "subagent")
  const tool = snapshot.tasks.find(t => t.call_id === "worker-call")
  assert.equal(tool.parent, worker.id)
  assert.equal(worker.parent, snapshot.tasks.find(t => !t.parent && t.call_id === "launch").id)
  assert.equal(tool.agent_id, worker.handle)
  assert.equal(worker.session_id, snapshot.session_id)
  await api(path + "/" + worker.id + "/cancel", {})
  const stopped = await api(path + "/wait", { task_ids: [worker.id, tool.id], timeout_ms: 3000 })
  assert.equal(stopped.reason, "completed")
  assert.deepEqual(stopped.tasks.map(t => t.state), ["cancelled", "interrupted"])
  const log = await replay(events, path + "/events", e => e.seq === stopped.seq)
  assert.equal(log.filter(e => e.type === "task.cancelled" && e.task.id === worker.id).length, 1)
  assert.equal(new Set(log.map(e => e.session_id)).size, 1)
})
