// Crash-recovery fault-injection matrix.
//
// Each point kills a real `harness --desktop` process with SIGKILL against an
// isolated temporary HOME/workspace and temporary SQLite database, then
// restarts and checks recovery invariants. Repeats default to 20 and
// concurrency cycles through 2, 3 and 5; override with
// HARNESS_RECOVERY_REPEATS / HARNESS_RECOVERY_PARALLEL for quick runs.
import assert from "node:assert/strict"
import { execFileSync, spawn } from "node:child_process"
import { once } from "node:events"
import { closeSync, mkdirSync, openSync, rmSync, writeSync } from "node:fs"
import { mkdir, readFile, realpath, writeFile } from "node:fs/promises"
import { join, resolve } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond, serve } from "./support/desktop.mjs"
import { backend, batch, call, server } from "./support/runtime.mjs"
import { makeTempDir, removeTempDir } from "./support/temp.mjs"

const REPEATS = Math.max(1, Number(process.env.HARNESS_RECOVERY_REPEATS || 20))
const PARALLEL = (process.env.HARNESS_RECOVERY_PARALLEL || "2,3,5")
  .split(",")
  .map(Number)
  .filter(value => Number.isInteger(value) && value >= 2)
const CONCURRENCY = PARALLEL.length ? PARALLEL : [2, 3, 5]
const DISK_REPEATS = Math.max(1, Number(process.env.HARNESS_RECOVERY_DISK_REPEATS || Math.min(REPEATS, 5)))
const MISSING = "Harness stopped before recording this result"
const TIMEOUT = 30000

const results = request => request.messages.flatMap(message =>
  Array.isArray(message.content) ? message.content.filter(block => block.type === "tool_result") : [])
const toolUses = request => request.messages.flatMap(message =>
  Array.isArray(message.content) ? message.content.filter(block => block.type === "tool_use") : [])
const texts = message => message.content.filter(block => block.type === "text").map(block => block.text)

async function crash(host) {
  if (host.child.exitCode !== null || host.child.signalCode !== null) return
  host.child.kill("SIGKILL")
  const [code, signal] = await host.exited
  assert.equal(signal, "SIGKILL")
  assert.equal(code, null)
}

async function restart(t, host) {
  await crash(host)
  return backend(t, host.home, host.cwd, { cleanup: false })
}

function dbPath(host) {
  return join(host.home, ".harness", "data.db")
}

function inspect(host, sql, ...args) {
  const db = new DatabaseSync(dbPath(host), { readOnly: true })
  try {
    return db.prepare(sql).all(...args)
  } finally {
    db.close()
  }
}

function inspectOne(host, sql, ...args) {
  return inspect(host, sql, ...args)[0]
}

function quickCheck(host) {
  const db = new DatabaseSync(dbPath(host), { readOnly: true })
  try {
    const row = db.prepare("PRAGMA quick_check").get()
    return Object.values(row)[0]
  } finally {
    db.close()
  }
}

async function readLog(host, name) {
  try {
    return (await readFile(join(host.cwd, name), "utf8")).split("\n").filter(Boolean)
  } catch {
    return []
  }
}

function countLine(lines, token) {
  return lines.filter(line => line === token).length
}

function holdUntilClose(res, ms = 8000) {
  return new Promise(resolveClose => {
    const timer = setTimeout(resolveClose, ms)
    res.once("close", () => { clearTimeout(timer); resolveClose() })
  })
}

async function within(promise, ms, label) {
  let timer
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("timed out: " + label)), ms) }),
    ])
  } finally {
    clearTimeout(timer)
  }
}

async function waitTight(what, ready, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    const value = await ready()
    if (value) return value
    await delay(1)
  }
  assert.fail("timed out waiting for " + what)
}

function parseSavedMessages(host, session) {
  return inspect(host, "SELECT body FROM messages WHERE session_id=? ORDER BY position", session)
    .map(row => JSON.parse(row.body))
}

function blocksOf(messages) {
  const blocks = []
  for (const message of messages) {
    if (Array.isArray(message.content)) blocks.push(...message.content)
  }
  return blocks
}

function assertToolPairing(messages, label = "messages") {
  const blocks = blocksOf(messages)
  const uses = blocks.filter(block => block.type === "tool_use").map(block => block.id)
  const results = blocks.filter(block => block.type === "tool_result").map(block => block.tool_use_id)
  assert.equal(new Set(uses).size, uses.length, label + ": duplicate tool_use ids")
  assert.equal(new Set(results).size, results.length, label + ": duplicate tool_result ids")
  for (const id of uses) assert.ok(results.includes(id), `${label}: missing result for ${id}`)
  for (const id of results) assert.ok(uses.includes(id), `${label}: result without call ${id}`)
}

function parseSubagentSnapshots(host, session) {
  const legacy = inspect(host, "SELECT position, body FROM subagent_messages WHERE session_id=? ORDER BY position", session)
  if (legacy.length) {
    return legacy.map(row => ({ position: Number(row.position), messages: JSON.parse(row.body) }))
  }
  const states = inspect(host, "SELECT position, messages FROM subagent_message_state WHERE session_id=? AND version=2 ORDER BY position", session)
  return states.map(state => {
    const position = Number(state.position)
    const items = inspect(host, "SELECT message_position, body FROM subagent_message_items WHERE session_id=? AND subagent_position=? ORDER BY message_position", session, position)
    assert.equal(items.length, Number(state.messages), "subagent item count matches state")
    items.forEach((item, index) => {
      assert.equal(Number(item.message_position), index, "subagent item positions are contiguous")
    })
    return { position, messages: items.map(item => JSON.parse(item.body)) }
  })
}

function assertSavedSnapshot(host, session) {
  const messages = parseSavedMessages(host, session)
  assertToolPairing(messages, "saved messages")
  for (const message of messages) {
    assert.ok(["user", "assistant"].includes(message.role), "bad saved message role")
    assert.ok(Array.isArray(message.content), "bad saved message content")
  }
  const meta = inspectOne(host, "SELECT messages FROM sessions WHERE id=?", session)
  assert.equal(Number(meta.messages), messages.length, "session meta.messages disagrees with rows")
}

function waitCommand(log, token, release) {
  return `echo ${token}-start >> ${log}; n=0; while [ $n -lt 120 ] && [ ! -e ${release} ]; do n=$((n+1)); sleep 0.05; done; echo ${token}-end >> ${log}; printf ${token}-OUTPUT`
}

const FULL = async () => ({
  code_mode: false,
  desktop: { full_access: true },
})

function matrix(name, body, repeats = REPEATS) {
  test(name, { timeout: Math.max(60000, repeats * TIMEOUT + 30000) }, async t => {
    for (let iteration = 0; iteration < repeats; iteration++) {
      await t.test(`${name} #${iteration + 1}`, { timeout: TIMEOUT }, async t2 => {
        try {
          await body(t2, iteration)
        } catch (error) {
          error.message = `${name} [iteration ${iteration + 1}/${repeats}]: ${error.message}`
          throw error
        }
      })
    }
  })
}

// ---------------------------------------------------------------------------
// 1. Crashes around the pre-execution checkpoint.
// ---------------------------------------------------------------------------

matrix("fault matrix: crash before the tool checkpoint commits runs nothing", async t => {
  let held = false
  const started = Promise.withResolvers()
  const host = await server(t, async (res, message) => {
    if (held) return respond(res, "recovered")
    held = true
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "late", name: "bash", input: {} } })
    emit({
      type: "content_block_delta", index: 0,
      delta: { type: "input_json_delta", partial_json: JSON.stringify({ command: "echo late >> late.log; touch late-ran" }) },
    })
    emit({ type: "content_block_stop", index: 0 })
    started.resolve()
    await holdUntilClose(res)
  }, FULL)
  const task = await host.api("tasks", { prompt: "crash before tool checkpoint" })
  await within(started.promise, 8000, "held response")
  await delay(40)
  const session = task.session_id
  await crash(host)
  assert.equal(await host.exists("late-ran"), false)
  assert.equal(inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=?", session).n, 0)
  const saved = inspect(host, "SELECT body FROM messages WHERE session_id=?", session).map(row => row.body).join("\n")
  assert.doesNotMatch(saved, new RegExp(MISSING))
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  assert.equal(resumed.interrupted, true)
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("recovered model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  assert.equal(results(request).length, 0)
  assert.doesNotMatch(JSON.stringify(request.messages), /late-ran/)
  assert.equal(await next.exists("late-ran"), false)
})

matrix("fault matrix: crash after the tool checkpoint commits and before execution recovers the call and placeholder", async t => {
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return call(res, "guarded", "bash", { command: "echo guarded >> guarded.log; touch guarded-ran" })
    }
    respond(res, "recovered")
  }, async () => ({ code_mode: false, desktop: { full_access: false } }))
  const task = await host.api("tasks", { prompt: "pause at approval" })
  const snapshot = await host.until("approval wait", async () => {
    const current = await host.api("tasks/" + task.id + "/runtime")
    return current.tasks.some(item => item.wait?.reason === "approval") && current
  })
  const session = snapshot.session_id
  await host.until("checkpoint placeholder saved", () =>
    inspect(host, "SELECT body FROM messages WHERE session_id=?", session).some(row => row.body.includes(MISSING)))
  assert.equal(await host.exists("guarded-ran"), false)
  assert.equal(await host.exists("guarded.log"), false)
  assert.equal(inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=?", session).n, 0)
  await crash(host)
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  assert.equal(resumed.interrupted, true)
  assert.equal(resumed.pending_permissions, 0)
  const restored = await next.api("tasks/" + resumed.id + "/runtime")
  const waiting = restored.tasks.find(item => item.call_id === "guarded")
  assert.equal(waiting.state, "interrupted")
  assert.equal(waiting.recovery, "dropped")
  assert.equal(await next.exists("guarded-ran"), false)
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  const outcome = results(request).find(item => item.tool_use_id === "guarded")
  assert.ok(outcome, "placeholder result sent to the model")
  assert.equal(outcome.is_error, true)
  assert.match(JSON.stringify(outcome.content), new RegExp(MISSING))
  assert.equal(await next.exists("guarded-ran"), false)
  assert.equal(await next.exists("guarded.log"), false)
})

// ---------------------------------------------------------------------------
// Side-effect tools: write, rename, append, command execution, background start.
// ---------------------------------------------------------------------------

matrix("fault matrix: recovered side-effect tools are never executed twice", async t => {
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return batch(res, [
        ["side-write", "write", { path: "written.txt", content: "created once\n" }],
        ["side-rename", "bash", {
          command: "mv rename-src.txt rename-dst.txt; echo rename >> side-effects.log",
          resource: "side-rename",
        }],
        ["side-append", "bash", {
          command: "echo append >> side-effects.log; printf APPEND-OUT",
          resource: "side-append",
        }],
        ["side-command", "bash", {
          command: "echo command >> side-effects.log; printf COMMAND-OUT",
          resource: "side-command",
        }],
        ["side-bg", "bash", {
          command: "echo bg-start >> bg.log",
          run_in_background: true,
          resource: "side-bg",
        }],
        ["side-slow", "bash", {
          command: waitCommand("side-effects.log", "slow", "release-side"),
          resource: "side-slow",
        }],
      ])
    }
    respond(res, "recovered")
  }, FULL)
  await writeFile(join(host.cwd, "rename-src.txt"), "rename me\n")
  const task = await host.api("tasks", { prompt: "side effects once" })
  const session = task.session_id
  await host.until("side-effect results saved", () => {
    const rows = inspect(host, "SELECT call_id FROM pending_tool_results WHERE session_id=?", session)
    const ids = new Set(rows.map(row => row.call_id))
    return ["side-write", "side-rename", "side-append", "side-command", "side-bg"].every(id => ids.has(id))
  })
  await host.until("background start observed", async () => (await readLog(host, "bg.log")).includes("bg-start"))
  await crash(host)
  await writeFile(join(host.cwd, "release-side"), "ok").catch(() => {})
  const beforeLogs = {
    effects: await readLog(host, "side-effects.log"),
    bg: await readLog(host, "bg.log"),
  }
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  for (const id of ["side-write", "side-rename", "side-append", "side-command", "side-bg"]) {
    const block = results(request).find(item => item.tool_use_id === id)
    assert.ok(block, "missing recovered result for " + id)
    assert.equal(block.is_error, false, id + " should have succeeded before the crash")
  }
  const slow = results(request).find(item => item.tool_use_id === "side-slow")
  assert.equal(slow.is_error, true)
  assert.match(JSON.stringify(slow.content), new RegExp(MISSING))
  await next.until("idle", async () => (await next.api("tasks/" + resumed.id)).status === "idle", 10000)
  const afterLogs = {
    effects: await readLog(host, "side-effects.log"),
    bg: await readLog(host, "bg.log"),
  }
  for (const token of ["rename", "append", "command"]) {
    assert.equal(countLine(afterLogs.effects, token), 1, token + " ran more than once")
    assert.equal(countLine(beforeLogs.effects, token), 1)
  }
  assert.equal(countLine(afterLogs.bg, "bg-start"), 1)
  assert.equal(countLine(beforeLogs.bg, "bg-start"), 1)
  assert.equal(countLine(afterLogs.effects, "slow-start"), countLine(beforeLogs.effects, "slow-start"))
  assert.equal(await readFile(join(host.cwd, "written.txt"), "utf8"), "created once\n")
  assert.equal(await host.exists("rename-src.txt"), false)
  assert.equal(await readFile(join(host.cwd, "rename-dst.txt"), "utf8"), "rename me\n")
  assertSavedSnapshot(next, session)
})

// ---------------------------------------------------------------------------
// 2. A completed tool result saved in pending_tool_results before the round save.
// ---------------------------------------------------------------------------

matrix("fault matrix: a completed tool result survives a crash before the round save", async t => {
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return batch(res, [
        ["fast", "bash", { command: "echo fast >> events.log; printf FAST-OUTPUT", resource: "fast" }],
        ["slow", "bash", { command: waitCommand("events.log", "slow", "release-single"), resource: "slow" }],
      ])
    }
    respond(res, "recovered")
  }, FULL)
  const task = await host.api("tasks", { prompt: "single result saved" })
  const session = task.session_id
  await host.until("fast result in pending_tool_results", () =>
    inspect(host, "SELECT call_id FROM pending_tool_results WHERE session_id=? AND call_id='fast'", session).length === 1)
  assert.equal(inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=? AND call_id='slow'", session).n, 0)
  const savedFast = blocksOf(parseSavedMessages(host, session))
    .find(block => block.type === "tool_result" && block.tool_use_id === "fast")
  assert.ok(savedFast, "checkpoint placeholder for fast exists")
  assert.match(JSON.stringify(savedFast.content), new RegExp(MISSING))
  await crash(host)
  await writeFile(join(host.cwd, "release-single"), "ok")
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  const fast = results(request).find(item => item.tool_use_id === "fast")
  const slow = results(request).find(item => item.tool_use_id === "slow")
  assert.ok(fast && slow, "both results are paired")
  assert.equal(fast.is_error, false)
  assert.match(JSON.stringify(fast.content), /FAST-OUTPUT/)
  assert.equal(slow.is_error, true)
  assert.match(JSON.stringify(slow.content), new RegExp(MISSING))
  const log = await readLog(host, "events.log")
  assert.equal(countLine(log, "fast"), 1, "completed side effect is not re-executed")
  assert.ok(countLine(log, "slow-start") <= 1)
  assertSavedSnapshot(await host, session)
})

// ---------------------------------------------------------------------------
// 3. Parallel tools: k completed out of N must restore only those k results.
// ---------------------------------------------------------------------------

matrix("fault matrix: crash after 2 of N parallel tools restores exactly the completed ones", async (t, iteration) => {
  const n = CONCURRENCY[iteration % CONCURRENCY.length]
  const completed = Math.min(2, n - 1)
  const calls = []
  for (let index = 0; index < n; index++) {
    const id = index < completed ? `fast-${index}` : `slow-${index}`
    const token = index < completed ? `fast${index}` : `slow${index}`
    calls.push([
      id,
      "bash",
      index < completed
        ? { command: `echo ${token} >> events.log; printf OUT-${index}`, resource: `r-${token}` }
        : { command: waitCommand("events.log", token, `release-${token}`), resource: `r-${token}` },
    ])
  }
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return batch(res, calls)
    }
    respond(res, "recovered")
  }, FULL)
  const task = await host.api("tasks", { prompt: `parallel ${completed}/${n}` })
  const session = task.session_id
  await host.until(`${completed} pending results`, () => {
    const rows = inspect(host, "SELECT call_id FROM pending_tool_results WHERE session_id=?", session)
    const ids = rows.map(row => row.call_id).sort()
    const expected = Array.from({ length: completed }, (_, index) => `fast-${index}`).sort()
    return JSON.stringify(ids) === JSON.stringify(expected)
  })
  await crash(host)
  for (let index = completed; index < n; index++) {
    await writeFile(join(host.cwd, `release-slow${index}`), "ok").catch(() => {})
  }
  const logAfterCrash = await readLog(host, "events.log")
  const countsAfterCrash = new Map()
  for (const token of ["fast", "slow"].flatMap(prefix =>
    Array.from({ length: n }, (_, index) => `${prefix}${index}`))) {
    countsAfterCrash.set(token + "-start", countLine(logAfterCrash, token + "-start"))
    countsAfterCrash.set(token, countLine(logAfterCrash, token))
  }
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  const blocks = results(request)
  assert.equal(blocks.length, n, "one result per call")
  assert.equal(new Set(blocks.map(block => block.tool_use_id)).size, n)
  assertToolPairing(request.messages, "parallel results")
  for (let index = 0; index < n; index++) {
    const expectedId = index < completed ? `fast-${index}` : `slow-${index}`
    const block = blocks.find(item => item.tool_use_id === expectedId)
    assert.ok(block, "missing result for " + expectedId)
    if (index < completed) {
      assert.equal(block.is_error, false)
      assert.match(JSON.stringify(block.content), new RegExp(`OUT-${index}`))
    } else {
      assert.equal(block.is_error, true)
      assert.match(JSON.stringify(block.content), new RegExp(MISSING))
    }
  }
  const logAfter = await readLog(host, "events.log")
  for (let index = 0; index < n; index++) {
    assert.equal(countLine(logAfter, `fast${index}`), countsAfterCrash.get(`fast${index}`), "fast side effect re-executed")
    assert.ok(countLine(logAfter, `fast${index}`) <= 1)
    assert.equal(countLine(logAfter, `slow${index}-start`), countsAfterCrash.get(`slow${index}-start`), "slow side effect re-executed")
    assert.ok(countLine(logAfter, `slow${index}-start`) <= 1)
  }
  assertSavedSnapshot(next, session)
})

// ---------------------------------------------------------------------------
// 4. Crash across the pending_tool_results merge/final save boundary.
// ---------------------------------------------------------------------------

matrix("fault matrix: temp result merge is atomic and loses or duplicates nothing", async (t, iteration) => {
  const files = []
  for (let index = 0; index < 3; index++) {
    const text = `MERGE-${index}-HEADER\n` + `line ${index} ` + "x".repeat(60) + "\n"
    files.push({ name: `merge-${index}.txt`, text: text.repeat(1200) })
  }
  let first = true
  const host = await server(t, async (res, message) => {
    const input = await (async () => {
      if (first) {
        first = false
        return batch(res, files.map((file, index) => [
          `merge-${index}`, "read", { file_path: file.name },
        ]))
      }
      respond(res, "recovered")
      return null
    })()
    return input
  }, FULL)
  for (const file of files) await writeFile(join(host.cwd, file.name), file.text)
  const task = await host.api("tasks", { prompt: "temp merge boundary" })
  const session = task.session_id
  let observed = null
  await waitTight("merge boundary observation", () => {
    const pending = inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=?", session).n
    if (pending === 3) {
      observed = "pending"
      return true
    }
    const saved = inspect(host, "SELECT body FROM messages WHERE session_id=?", session).map(row => row.body).join("\n")
    const merged = [0, 1, 2].filter(index => saved.includes(`MERGE-${index}-HEADER`)).length
    if (merged === 3) {
      observed = "merged"
      return true
    }
    return false
  })
  if (iteration % 2 === 1) await delay(iteration % 3)
  await crash(host)
  assert.equal(quickCheck(host), "ok")
  const pendingAfterCrash = inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=?", session).n
  const savedAfterCrash = inspect(host, "SELECT body FROM messages WHERE session_id=?", session).map(row => row.body).join("\n")
  const mergedAfterCrash = [0, 1, 2].filter(index => savedAfterCrash.includes(`MERGE-${index}-HEADER`)).length
  assert.ok([0, 3].includes(pendingAfterCrash), `half-committed pending rows: ${pendingAfterCrash} (observed ${observed})`)
  if (pendingAfterCrash === 0) {
    assert.equal(mergedAfterCrash, 3, "pending rows cleared without merged messages")
  } else {
    assert.equal(mergedAfterCrash, 0, "merged messages without clearing pending rows")
  }
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  const blocks = results(request)
  assert.equal(blocks.length, 3)
  for (const index of [0, 1, 2]) {
    const block = blocks.find(item => item.tool_use_id === `merge-${index}`)
    assert.ok(block, "missing merged result " + index)
    assert.equal(block.is_error, false)
    assert.match(JSON.stringify(block.content), new RegExp(`MERGE-${index}-HEADER`))
  }
  assertToolPairing(request.messages, "merged results")
  await next.until("task idle", async () => (await next.api("tasks/" + resumed.id)).status === "idle")
  assert.equal(inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results WHERE session_id=?", session).n, 0)
  assertSavedSnapshot(host, session)
})

// ---------------------------------------------------------------------------
// 5. Crash during user cancellation.
// ---------------------------------------------------------------------------

matrix("fault matrix: crash while cancelling leaves no running state and no re-execution", async (t, iteration) => {
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return call(res, "cancel-me", "bash", {
        command: waitCommand("cancel.log", "cancel", "release-cancel"),
        resource: "cancel-job",
      })
    }
    respond(res, "recovered")
  }, FULL)
  const task = await host.api("tasks", { prompt: "cancel fault" })
  const session = task.session_id
  await host.until("tool running", async () => {
    if (!(await host.exists("cancel.log"))) return false
    const snapshot = await host.api("tasks/" + task.id + "/runtime")
    return snapshot.tasks.some(item => item.call_id === "cancel-me" && !item.terminal && item.state === "running")
  })
  const cancel = host.call("tasks/" + task.id + "/cancel", {}).catch(() => null)
  await delay(iteration % 25)
  await crash(host)
  await within(cancel, 1000, "cancel request").catch(() => {})
  await writeFile(join(host.cwd, "release-cancel"), "ok").catch(() => {})
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  assert.ok(["idle", "cancelled", "error"].includes(resumed.status), "unexpected resumed status " + resumed.status)
  await next.until("recovered terminal runtime state", () =>
    inspectOne(host, "SELECT COUNT(*) n FROM runtime_tasks WHERE session_id=? AND terminal=0", session).n === 0, 10000)
  const snapshot = await next.api("tasks/" + resumed.id + "/runtime")
  assert.equal(snapshot.processes.length, 0)
  for (const item of snapshot.tasks) {
    assert.ok(["completed", "failed", "cancelled", "interrupted"].includes(item.state),
      "unexpected recovered task state " + item.state)
  }
  const beforeLog = await readLog(host, "cancel.log")
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("next model request", () => host.requests.length >= 2)
  const request = host.requests.at(-1)
  const paired = results(request).filter(item => item.tool_use_id === "cancel-me")
  assert.equal(paired.length, 1, "cancelled call gets exactly one result")
  assert.match(JSON.stringify(paired[0].content), new RegExp(`${MISSING}|Interrupted by the user`))
  await next.until("clean idle", async () => (await next.api("tasks/" + resumed.id)).status === "idle", 10000)
  const afterLog = await readLog(host, "cancel.log")
  assert.equal(countLine(afterLog, "cancel-start"), countLine(beforeLog, "cancel-start"))
  assert.ok(countLine(afterLog, "cancel-start") <= 1, "cancelled tool re-executed")
  assertSavedSnapshot(host, session)
})

// ---------------------------------------------------------------------------
// 6. Two windows (two backend processes) saving concurrently.
// ---------------------------------------------------------------------------

matrix("fault matrix: concurrent sessions in two windows never contaminate each other", async (t, iteration) => {
  const home = await makeTempDir(t, "matrix-multi-")
  const cwd = join(home, "repo")
  await mkdir(cwd, { recursive: true })
  await mkdir(join(home, ".harness"), { recursive: true })
  const children = []
  const requests = []
  try {
    const seen = { A: 0, B: 0 }
    const base_url = await serve(t, async (req, res) => {
      let raw = ""
      for await (const chunk of req) raw += chunk
      const message = JSON.parse(raw)
      if (!message.tools?.length) return respond(res, "标题")
      const body = JSON.stringify(message.messages)
      const marker = body.includes("MATRIX-SESSION-ALPHA") ? "A"
        : body.includes("MATRIX-SESSION-BETA") ? "B" : null
      if (!marker) return respond(res, "其他")
      requests.push({ marker, message })
      seen[marker] += 1
      if (seen[marker] === 1) {
        return batch(res, [
          [`${marker}-fast`, "bash", {
            command: `echo ${marker}-fast >> ${marker}.log; printf ${marker}-FAST-OUT`,
            resource: `${marker}-fast`,
          }],
          [`${marker}-slow`, "bash", {
            command: waitCommand(`${marker}.log`, `${marker}-slow`, `release-${marker}`),
            resource: `${marker}-slow`,
          }],
        ])
      }
      respond(res, `done-${marker}`)
    })
    await writeFile(join(home, ".harness", "settings.json"), JSON.stringify({
      model: "local/test",
      code_mode: false,
      providers: { local: { protocol: "anthropic", base_url, api_key: "fixture" } },
      shell: { snapshot: false },
      desktop: { full_access: true },
    }))
    const launch = async () => {
      const host = await backend(t, home, cwd, { cleanup: false })
      children.push(host)
      return host
    }
    const hostA = await launch()
    const hostB = await launch()
    const taskA = await hostA.api("tasks", { prompt: "MATRIX-SESSION-ALPHA run" })
    const taskB = await hostB.api("tasks", { prompt: "MATRIX-SESSION-BETA run" })
    const sessionA = taskA.session_id
    const sessionB = taskB.session_id
    assert.notEqual(sessionA, sessionB)
    await waitTight("both fast results", () => {
      const rows = inspect(hostA, "SELECT session_id, call_id FROM pending_tool_results WHERE call_id IN ('A-fast','B-fast')")
      return rows.length === 2 && new Set(rows.map(row => row.call_id)).size === 2
    })
    const rows = inspect(hostA, "SELECT session_id, call_id FROM pending_tool_results WHERE call_id IN ('A-fast','B-fast')")
    assert.equal(rows.find(row => row.call_id === "A-fast").session_id, sessionA)
    assert.equal(rows.find(row => row.call_id === "B-fast").session_id, sessionB)
    await crash(hostA)
    await writeFile(join(cwd, "release-A"), "ok")
    await writeFile(join(cwd, "release-B"), "ok")
    const nextA = await launch()
    const resumedA = await nextA.api("sessions/" + sessionA + "/resume", {})
    await Promise.all([
      nextA.api("tasks/" + resumedA.id + "/messages", { prompt: "continue A" }),
      delay(iteration % 5),
    ])
    await waitTight("both second requests", () => seen.A >= 2 && seen.B >= 2, 20000)
    await nextA.until("A idle", async () => (await nextA.api("tasks/" + resumedA.id)).status === "idle", 15000)
    await hostB.until("B idle", async () => (await hostB.api("tasks/" + taskB.id)).status === "idle", 15000)
    const requestA = requests.filter(item => item.marker === "A").at(-1).message
    const requestB = requests.filter(item => item.marker === "B").at(-1).message
    const resultsA = results(requestA)
    const resultsB = results(requestB)
    assert.ok(resultsA.some(item => item.tool_use_id === "A-fast"), "A kept its completed result")
    assert.ok(!resultsA.some(item => item.tool_use_id.startsWith("B-")), "A saw B results")
    assert.ok(resultsB.some(item => item.tool_use_id === "B-fast"), "B kept its completed result")
    assert.ok(!resultsB.some(item => item.tool_use_id.startsWith("A-")), "B saw A results")
    const savedA = inspect(hostA, "SELECT body FROM messages WHERE session_id=?", sessionA).map(row => row.body).join("\n")
    const savedB = inspect(hostA, "SELECT body FROM messages WHERE session_id=?", sessionB).map(row => row.body).join("\n")
    assert.match(savedA, /A-FAST-OUT/)
    assert.doesNotMatch(savedA, /B-FAST-OUT/)
    assert.match(savedB, /B-FAST-OUT/)
    assert.doesNotMatch(savedB, /A-FAST-OUT/)
    assert.equal(inspectOne(hostA, "SELECT COUNT(*) n FROM pending_tool_results").n, 0)
    const logA = await readLog({ cwd }, "A.log")
    const logB = await readLog({ cwd }, "B.log")
    assert.equal(countLine(logA, "A-fast"), 1)
    assert.equal(countLine(logB, "B-fast"), 1)
    assertToolPairing(parseSavedMessages(hostA, sessionA), "session A saved")
    assertToolPairing(parseSavedMessages(hostA, sessionB), "session B saved")
    assertSavedSnapshot(nextA, sessionA)
    assertSavedSnapshot(nextA, sessionB)
    assert.equal(quickCheck(nextA), "ok")
  } finally {
    for (const child of children) if (child.child.exitCode === null) child.child.kill("SIGKILL")
    await Promise.all(children.map(child => child.exited.catch(() => {})))
    await removeTempDir(home).catch(() => {})
  }
})

// ---------------------------------------------------------------------------
// 7. Subagent incremental message saves.
// ---------------------------------------------------------------------------

matrix("fault matrix: subagent messages are consistent after a mid-run crash", async t => {
  let parentCount = 0
  let childCount = 0
  const host = await server(t, async (res, message) => {
    const names = (message.tools || []).map(tool => tool.name)
    if (names.includes("agent")) {
      parentCount += 1
      if (parentCount === 1) {
        return call(res, "agent-run", "agent", {
          agent_type: "general-purpose",
          description: "matrix worker",
          prompt: "[MATRIX-CHILD] do the fixed child work",
        })
      }
      return respond(res, "parent recovered")
    }
    childCount += 1
    const round = message.messages.filter(item => item.role === "assistant").length
    if (round === 0) {
      return call(res, "child-tool", "bash", {
        command: waitCommand("child.log", "child", "release-child"),
        resource: "child-work",
      })
    }
    respond(res, "child report")
  }, async () => ({
    code_mode: false,
    desktop: { full_access: true, subagents: true },
  }))
  const task = await host.api("tasks", { prompt: "subagent fault" })
  const session = task.session_id
  await host.until("child snapshot and running tool", async () => {
    const legacy = inspect(host, "SELECT body FROM subagent_messages WHERE session_id=?", session)
    const items = inspect(host, "SELECT body FROM subagent_message_items WHERE session_id=?", session)
    if (!legacy.length && !items.length) return false
    for (const row of [...legacy, ...items]) JSON.parse(row.body)
    return (await host.exists("child.log"))
  })
  // Sometimes kill immediately after the child request starts, sometimes
  // after the checkpoint save and while its tool runs.
  await delay(5)
  await crash(host)
  await writeFile(join(host.cwd, "release-child"), "ok").catch(() => {})
  assert.equal(quickCheck(host), "ok")
  const subagentRows = inspect(host, "SELECT position, body FROM subagents WHERE session_id=?", session)
  const childSnapshots = parseSubagentSnapshots(host, session)
  assert.ok(subagentRows.length >= 1, "subagent record persisted")
  for (const row of subagentRows) JSON.parse(row.body)
  assert.ok(childSnapshots.length >= 1, "subagent messages persisted")
  for (const snapshot of childSnapshots) {
    assert.ok(Array.isArray(snapshot.messages), "subagent messages are a JSON array")
    assertToolPairing(snapshot.messages, "subagent snapshot")
  }
  const beforeLog = await readLog(host, "child.log")
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  const subagents = await next.api("tasks/" + resumed.id + "/subagents")
  assert.ok(Array.isArray(subagents))
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue parent" })
  await next.until("parent recovered request", () => host.requests.filter(req => (req.tools || []).some(tool => tool.name === "agent")).length >= 2)
  const afterLog = await readLog(host, "child.log")
  assert.equal(countLine(afterLog, "child-start"), countLine(beforeLog, "child-start"))
  assert.ok(countLine(afterLog, "child-start") <= 1)
  assertSavedSnapshot(next, session)
})

// ---------------------------------------------------------------------------
// 8. Transcript backfill while streaming.
// ---------------------------------------------------------------------------

matrix("fault matrix: transcript backfill stays ordered with one result per call", async t => {
  let phase = 0
  const started = Promise.withResolvers()
  const host = await server(t, async (res, message) => {
    phase += 1
    if (phase === 1) {
      return call(res, "tx", "bash", { command: "echo tx >> tx.log; printf TX-OUTPUT", resource: "tx" })
    }
    if (phase === 2) {
      res.writeHead(200, { "content-type": "text/event-stream" })
      const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
      emit({ type: "message_start", message: { content: [] } })
      emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
      for (let index = 0; index < 500; index++) {
        if (res.destroyed || res.writableEnded) break
        emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: `delta-${index} ` } })
        if (index === 30) started.resolve()
        await delay(4)
      }
      if (!res.destroyed && !res.writableEnded) {
        emit({ type: "content_block_stop", index: 0 })
        emit({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 1, output_tokens: 1 } })
        emit({ type: "message_stop" })
        res.end()
      }
      return
    }
    respond(res, "after backfill crash")
  }, FULL)
  const task = await host.api("tasks", { prompt: "transcript backfill fault" })
  const session = task.session_id
  await within(started.promise, 10000, "streaming response")
  await crash(host)
  const trajectoryRows = () => inspect(host, "SELECT position, body FROM trajectory WHERE session_id=? ORDER BY position", session)
  const rows = trajectoryRows()
  assert.ok(rows.length > 0)
  for (let index = 0; index < rows.length; index++) {
    assert.equal(Number(rows[index].position), index, "trajectory position gap")
    JSON.parse(rows[index].body)
  }
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("third model request", () => host.requests.length >= 3)
  const request = host.requests.at(-1)
  const uses = toolUses(request)
  const resultBlocks = results(request)
  assert.equal(uses.filter(block => block.id === "tx").length, 1)
  assert.equal(resultBlocks.filter(block => block.tool_use_id === "tx").length, 1)
  assert.match(JSON.stringify(resultBlocks.find(block => block.tool_use_id === "tx").content), /TX-OUTPUT/)
  assert.equal(countLine(await readLog(host, "tx.log"), "tx"), 1)
  await next.until("idle after backfill", async () => (await next.api("tasks/" + resumed.id)).status === "idle")
  const finalRows = trajectoryRows()
  for (let index = 0; index < finalRows.length; index++) {
    assert.equal(Number(finalRows[index].position), index, "final trajectory position gap")
    JSON.parse(finalRows[index].body)
  }
  const events = finalRows.map(row => JSON.parse(row.body))
  const callIds = events.filter(event => event.type === "tool_call" && event.id === "tx").length
  const resultIds = events.filter(event => event.type === "tool_result" && event.id === "tx").length
  assert.equal(callIds, 1, "duplicate tool_call event")
  assert.equal(resultIds, 1, "duplicate tool_result event")
  assertSavedSnapshot(next, session)
})

// ---------------------------------------------------------------------------
// 9. Runtime journal batch commit.
// ---------------------------------------------------------------------------

matrix("fault matrix: runtime journal batch commit preserves a consistent event boundary", async (t, iteration) => {
  const commands = Array.from({ length: 8 }, (_, index) =>
    [`r-${index}`, "bash", {
      command: `printf R-${index}; echo ${index} >> runtime.log`,
      resource: `r-${index}`,
    }])
  let first = true
  const host = await server(t, async (res, message) => {
    if (first) {
      first = false
      return batch(res, commands)
    }
    respond(res, "recovered")
  }, FULL)
  const task = await host.api("tasks", { prompt: "runtime batch fault" })
  const session = task.session_id
  await host.until("runtime events flowing", () =>
    inspectOne(host, "SELECT COUNT(*) n FROM runtime_task_events WHERE session_id=?", session).n >= 6)
  await delay(iteration % 7)
  await crash(host)
  assert.equal(quickCheck(host), "ok")
  const events = inspect(host, "SELECT seq, body FROM runtime_task_events WHERE session_id=? ORDER BY seq", session)
  assert.ok(events.length >= 6)
  let last = 0
  for (const event of events) {
    const seq = Number(event.seq)
    assert.ok(seq > last, "runtime event sequence duplicated or reordered")
    last = seq
    JSON.parse(event.body)
  }
  assert.equal(Number(inspectOne(host, "SELECT seq FROM runtime_metrics WHERE session_id=?", session).seq) >= last, true)
  const logBefore = await readLog(host, "runtime.log")
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  await next.until("runtime recovered terminal", () =>
    inspectOne(host, "SELECT COUNT(*) n FROM runtime_tasks WHERE session_id=? AND terminal=0", session).n === 0, 10000)
  const snapshot = await next.api("tasks/" + resumed.id + "/runtime")
  assert.equal(snapshot.processes.length, 0)
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue" })
  await next.until("recovered request", () => host.requests.length >= 2)
  await next.until("clean idle", async () => (await next.api("tasks/" + resumed.id)).status === "idle", 10000)
  const logAfter = await readLog(host, "runtime.log")
  for (let index = 0; index < 8; index++) {
    const before = countLine(logBefore, String(index))
    const after = countLine(logAfter, String(index))
    assert.equal(after, before, `command ${index} re-executed after recovery`)
    assert.ok(after <= 1, `command ${index} executed twice`)
  }
  assertSavedSnapshot(host, session)
})

// ---------------------------------------------------------------------------
// 10. Compaction in progress / after commit.
// ---------------------------------------------------------------------------

matrix("fault matrix: compaction crash keeps committed context and archives recoverable", async (t, iteration) => {
  const holdMode = iteration % 2 === 0
  let summaryStarted = false
  let summaryReady = Promise.withResolvers()
  let normal = 0
  const host = await server(t, async (res, message) => {
    const serialized = JSON.stringify(message.messages)
    if (serialized.includes("CONTEXT CHECKPOINT.")) {
      summaryStarted = true
      summaryReady.resolve()
      if (!holdMode) {
        return respond(res, "# Summary\nCompaction summary for recovery test.")
      }
      res.writeHead(200, { "content-type": "text/event-stream" })
      const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
      emit({ type: "message_start", message: { content: [] } })
      emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
      emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "partial summary" } })
      await holdUntilClose(res)
      return
    }
    normal += 1
    if (normal === 1) {
      return call(res, "compact-seed", "bash", {
        command: "echo seed >> compact.log; printf SEED-OUTPUT",
        resource: "compact-seed",
      })
    }
    if (normal === 2) return respond(res, "seed answer")
    respond(res, "after compact recovery")
  }, FULL)
  const task = await host.api("tasks", { prompt: "compact fault seed" })
  const session = task.session_id
  await host.until("first turn done", async () => (await host.api("tasks/" + task.id)).status === "idle")
  const compactSend = host.api("tasks/" + task.id + "/messages", { prompt: "/compact" })
  await within(summaryReady.promise, 10000, "compaction summary request")
  await compactSend
  if (!holdMode) {
    await waitTight("compaction committed", () => {
      const rows = inspect(host, "SELECT body FROM messages WHERE session_id=?", session)
      return rows.some(row => row.body.includes("Compaction summary for recovery test"))
    }, 10000)
  }
  await delay(iteration % 7)
  await crash(host)
  const next = await backend(t, host.home, host.cwd, { cleanup: false })
  const resumed = await next.api("sessions/" + session + "/resume", {})
  assert.equal(quickCheck(host), "ok")
  const seedLog = await readLog(host, "compact.log")
  assert.equal(countLine(seedLog, "seed"), 1)
  await next.api("tasks/" + resumed.id + "/messages", { prompt: "continue after compact" })
  await next.until("post-compact request", () => host.requests.length >= 4, 15000)
  const request = host.requests.at(-1)
  assertToolPairing(request.messages, "post-compact model request")
  const uses = toolUses(request)
  const seedUses = uses.filter(block => block.id === "compact-seed").length
  assert.ok(seedUses <= 1, "duplicate tool_use after compaction recovery")
  const compactedInRequest = JSON.stringify(request.messages).includes("Compaction summary for recovery test")
  const saved = inspect(host, "SELECT body FROM messages WHERE session_id=?", session).map(row => row.body).join("\n")
  if (!compactedInRequest) assert.equal(seedUses, 1, "seed call vanished without a summary")
  if (!holdMode) assert.match(saved, /Compaction summary/, "committed summary lost")
  else assert.doesNotMatch(saved, /partial summary/, "uncommitted summary persisted")
  assert.equal(countLine(await readLog(host, "compact.log"), "seed"), 1)
  await next.until("idle after compact", async () => (await next.api("tasks/" + resumed.id)).status === "idle", 10000)
  assertSavedSnapshot(host, session)
})

// ---------------------------------------------------------------------------
// 11. Schema migration from an older database.
// ---------------------------------------------------------------------------

function legacyDatabase(home, cwd, { partial }) {
  const dir = join(home, ".harness")
  mkdirSync(dir, { recursive: true })
  const db = new DatabaseSync(join(dir, "data.db"))
  try {
    db.exec(`
      PRAGMA journal_mode=WAL;
      PRAGMA user_version=1;
      CREATE TABLE sessions (
        id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
        model TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
        messages INTEGER NOT NULL, elapsed INTEGER NOT NULL,
        browser_mode TEXT, archived INTEGER NOT NULL DEFAULT 0
      );
      CREATE TABLE messages (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        position INTEGER NOT NULL, body TEXT NOT NULL,
        PRIMARY KEY(session_id, position)
      ) WITHOUT ROWID;
    `)
    if (partial) {
      db.exec("ALTER TABLE sessions ADD COLUMN project_id TEXT;")
    }
    db.prepare(`INSERT INTO sessions(id,cwd,title,model,created,updated,messages,elapsed,browser_mode,archived)
      VALUES (?,?,?,?,?,?,?,?,?,?)`)
      .run("legacy-session-id", cwd, "Legacy Session", "local/test", 1700000000, 1700000001, 1, 1, null, 0)
    db.prepare("INSERT INTO messages VALUES (?,?,?)").run(
      "legacy-session-id", 0,
      JSON.stringify({ role: "user", content: [{ type: "text", text: "legacy prompt message" }] }),
    )
  } finally {
    db.close()
  }
}

matrix("fault matrix: opening an older database preserves old data through migration", async (t, iteration) => {
  const home = await makeTempDir(t, "matrix-migrate-")
  await mkdir(join(home, "repo"), { recursive: true })
  const cwd = await realpath(join(home, "repo"))
  await mkdir(join(home, ".harness"), { recursive: true })
  let host = null
  const children = []
  const requests = []
  try {
    const base_url = await serve(t, async (req, res) => {
      let raw = ""
      for await (const chunk of req) raw += chunk
      const message = JSON.parse(raw)
      if (!message.tools?.length) return respond(res, "标题")
      requests.push(message)
      respond(res, "migrated-ok")
    })
    await writeFile(join(home, ".harness", "settings.json"), JSON.stringify({
      model: "local/test",
      code_mode: false,
      providers: { local: { protocol: "anthropic", base_url, api_key: "fixture" } },
      shell: { snapshot: false },
      desktop: { full_access: true },
    }))
    legacyDatabase(home, cwd, { partial: iteration % 2 === 1 })
    if (iteration % 3 === 0) {
      // Kill the server during startup/migration, then open normally.
      const env = { HOME: home, PATH: process.env.PATH || "", SHELL: "/bin/bash", LANG: "en_US.UTF-8" }
      delete env.HARNESS_DESKTOP_PARENT_PID
      delete env.HARNESS_SETTINGS
      delete env.HARNESS_WORKSPACE
      const child = spawn(resolve("target/debug/harness"), ["--desktop"], { cwd, env, stdio: ["ignore", "pipe", "pipe"] })
      const exited = once(child, "exit")
      await delay(2 + (iteration % 12))
      child.kill("SIGKILL")
      await exited
    }
    host = await backend(t, home, cwd, { cleanup: false })
    children.push(host)
    const columns = inspect(host, "PRAGMA table_info(sessions)").map(row => row.name)
    for (const name of ["project_id", "orchestrator", "parent_session_id", "interrupted", "system", "tools", "effort", "worktree"]) {
      assert.ok(columns.includes(name), "missing migrated column " + name)
    }
    const tables = inspect(host, "SELECT name FROM sqlite_master WHERE type='table'").map(row => row.name)
    for (const name of ["runtime_tasks", "runtime_task_events", "pending_tool_results"]) {
      assert.ok(tables.includes(name), "missing migrated table " + name)
    }
    const old = inspect(host, "SELECT * FROM sessions WHERE id='legacy-session-id'")[0]
    assert.equal(old.title, "Legacy Session")
    assert.equal(Number(old.messages), 1)
    const resumed = await host.api("sessions/legacy-session-id/resume", {})
    await host.api("tasks/" + resumed.id + "/messages", { prompt: "after migration" })
    await host.until("migrated model request", () => requests.length >= 1)
    const request = requests.at(-1)
    assert.match(JSON.stringify(request.messages), /legacy prompt message/)
    assert.match(JSON.stringify(request.messages), /after migration/)
    await host.until("migrated idle", async () => (await host.api("tasks/" + resumed.id)).status === "idle")
    assert.equal(quickCheck(host), "ok")
  } finally {
    for (const child of children) if (child.child.exitCode === null) child.child.kill("SIGKILL")
    await Promise.all(children.map(child => child.exited.catch(() => {})))
    await removeTempDir(home).catch(() => {})
  }
})

// ---------------------------------------------------------------------------
// 12. Disk full: explicit failure, no fake save, no tool execution.
// ---------------------------------------------------------------------------

matrix("fault matrix: a full disk reports the save failure instead of faking success", async t => {
  let hdiutil = true
  try {
    execFileSyncSafe("hdiutil", ["help"])
  } catch {
    hdiutil = false
  }
  if (!hdiutil) {
    t.skip("hdiutil is not available in this environment")
    return
  }
  const dir = await makeTempDir(t, "matrix-disk-")
  const image = join(dir, "tiny.dmg")
  const mount = join(dir, "mnt")
  await mkdir(mount, { recursive: true })
  let attached = false
  let host = null
  try {
    execFileSync("hdiutil", ["create", "-size", "3m", "-fs", "APFS", "-volname", "HarnessTiny", "-quiet", image], { stdio: "ignore", timeout: 15000 })
    execFileSync("hdiutil", ["attach", "-nobrowse", "-mountpoint", mount, "-quiet", image], { stdio: "ignore", timeout: 15000 })
    attached = true
    const home = join(mount, "home")
    const cwd = join(dir, "workspace")
    await mkdir(join(home, ".harness"), { recursive: true })
    await mkdir(cwd, { recursive: true })
    const base_url = await serve(t, async (req, res) => {
      let raw = ""
      for await (const chunk of req) raw += chunk
      const message = JSON.parse(raw)
      if (!message.tools?.length) return respond(res, "标题")
      const text = JSON.stringify(message.messages)
      if (text.includes("FULL-DISK-PROMPT")) {
        return call(res, "full-disk-tool", "bash", { command: "echo should-not-run > side-effect.txt" })
      }
      respond(res, "unexpected")
    })
    await writeFile(join(home, ".harness", "settings.json"), JSON.stringify({
      model: "local/test",
      code_mode: false,
      providers: { local: { protocol: "anthropic", base_url, api_key: "fixture" } },
      shell: { snapshot: false },
      desktop: { full_access: true },
    }))
    host = await backend(t, home, cwd, { cleanup: false })
    // Fill the small volume until the filesystem reports ENOSPC.
    const filler = join(mount, "filler.bin")
    const fd = openSync(filler, "w")
    const chunk = Buffer.alloc(64 * 1024, 0x61)
    let filled = 0
    try {
      for (;;) {
        const written = writeSync(fd, chunk)
        if (written <= 0) break
        filled += written
        if (filled > 8 * 1024 * 1024) break
      }
    } catch {
      // ENOSPC is expected.
    } finally {
      try { closeSync(fd) } catch { /* already closed */ }
    }
    let failure = null
    try {
      const task = await host.api("tasks", { prompt: "FULL-DISK-PROMPT write while full" })
      await host.until("explicit failure", async () => {
        const summary = await host.api("tasks/" + task.id)
        if (summary.status !== "error") return false
        const trajectory = await host.api("sessions/" + task.session_id + "/trajectory")
        const events = trajectory.events || []
        const explicit = events.filter(event =>
          ["error", "hook"].includes(event.type)
          && /database or disk is full|Could not checkpoint tool calls|conversation was not saved/i.test(String(event.message || "")))
        if (explicit.length >= 2) {
          assert.ok(events.some(event => event.type === "error" && /Could not checkpoint tool calls/.test(String(event.message))))
          assert.ok(events.some(event => event.type === "hook" && /could not be saved|was not saved|autosave failed/i.test(String(event.message))))
          assert.ok(!events.some(event => event.type === "tool_call" && event.id === "full-disk-tool"))
          failure = { summary, explicit }
          return true
        }
        return false
      }, 15000)
    } catch (error) {
      throw new Error("the server never reported a save failure on a full disk: " + error.message)
    }
    assert.ok(failure, "save failure was reported")
    assert.equal(await host.exists("side-effect.txt"), false, "tool ran without a checkpoint")
    assert.equal(inspectOne(host, "SELECT COUNT(*) n FROM pending_tool_results").n, 0)
    // After freeing space the server can still open/read the database and
    // the failed turn is not falsely recorded as completed.
    rmSync(filler, { force: true })
    assert.equal(quickCheck(host), "ok")
    const saved = inspect(host, "SELECT body FROM messages LIMIT 20")
    assert.ok(!JSON.stringify(saved).includes("should-not-run"))
    assert.ok(!JSON.stringify(saved).includes("FULL-DISK-RESULT"))
  } finally {
    if (host && host.child.exitCode === null) host.child.kill("SIGKILL")
    if (host) await host.exited.catch(() => {})
    if (attached) {
      try { execFileSync("hdiutil", ["detach", mount, "-force", "-quiet"], { stdio: "ignore", timeout: 15000 }) } catch { /* best effort */ }
    }
    await removeTempDir(dir).catch(() => {})
  }
}, DISK_REPEATS)

function execFileSyncSafe(command, args) {
  return execFileSync(command, args, { stdio: "ignore", timeout: 15000 })
}
