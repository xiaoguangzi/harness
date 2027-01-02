#!/usr/bin/env node
// Repeatable local performance baseline for Harness.
//
// Every iteration runs in a fresh temporary HOME/workspace against a loopback
// scripted model server, so no real provider is contacted and no user data is
// read or written. Two scenarios cover the P0 measurement surface:
//
//   server-multiagent  disk writes, SQLite transactions/page writes, subagent
//                      snapshot processing volume, server CPU and memory
//   streaming-ui       Electron Renderer/GPU/Browser CPU, memory footprint,
//                      animation objects, DOM nodes, layout/style/script time
//
// Usage:
//   node scripts/perf/baseline.mjs [--scenario all|server-multiagent|streaming-ui]
//     [--iterations 5] [--out path] [--label name] [--keep] [--idle-ms 3000]
//
// The default output path is docs/performance/baselines/<UTC timestamp>.json.
// The record contains raw per-iteration samples plus median/P95/peak summaries.
import { spawn } from "node:child_process"
import { execFile, execFileSync } from "node:child_process"
import { createRequire } from "node:module"
import { makeTempDir } from "../temp-dir.mjs"
import { mkdir, readFile, rm, stat, writeFile } from "node:fs/promises"
import { existsSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import { promisify } from "node:util"
import { performance } from "node:perf_hooks"
import { setTimeout as delay } from "node:timers/promises"
import { DatabaseSync } from "node:sqlite"
import { _electron } from "playwright"
import { WalWatcher } from "./wal.mjs"
import { processUsage, diffUsage } from "./rusage.mjs"
import { percentile, summarize } from "./stats.mjs"
import {
  MULTIAGENT,
  STREAMING,
  markdownChunks,
  multiagentHandler,
  sharedFixture,
  startGateway,
  streamingHandler,
} from "./workloads.mjs"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const BIN = process.env.HARNESS_BIN || join(ROOT, "target/debug/harness")
const ELECTRON = createRequire(import.meta.url)("../../apps/desktop/node_modules/electron")
const exec = promisify(execFile)

function parseArgs(argv) {
  const options = {
    scenario: "all",
    iterations: 5,
    out: null,
    label: null,
    keep: false,
    idleMs: STREAMING.idleMs,
    serverIterations: null,
    uiIterations: null,
  }
  const value = (index, name) => {
    if (index + 1 >= argv.length) throw new Error(`missing value for ${name}`)
    return argv[index + 1]
  }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (arg === "--scenario") { options.scenario = value(i, arg); i++ }
    else if (arg === "--iterations") { options.iterations = Number(value(i, arg)); i++ }
    else if (arg === "--server-iterations") { options.serverIterations = Number(value(i, arg)); i++ }
    else if (arg === "--ui-iterations") { options.uiIterations = Number(value(i, arg)); i++ }
    else if (arg === "--out") { options.out = value(i, arg); i++ }
    else if (arg === "--label") { options.label = value(i, arg); i++ }
    else if (arg === "--idle-ms") { options.idleMs = Number(value(i, arg)); i++ }
    else if (arg === "--keep") options.keep = true
    else if (arg === "--help" || arg === "-h") {
      console.log("Usage: node scripts/perf/baseline.mjs [--scenario all|server-multiagent|streaming-ui] [--iterations 5] [--out path] [--label name] [--keep] [--idle-ms 3000]")
      process.exit(0)
    } else {
      throw new Error("unknown argument: " + arg)
    }
  }
  if (!["all", "server-multiagent", "streaming-ui"].includes(options.scenario)) {
    throw new Error("unknown scenario: " + options.scenario)
  }
  if (!Number.isFinite(options.iterations) || options.iterations < 1) throw new Error("--iterations must be >= 1")
  options.serverIterations = options.serverIterations ?? options.iterations
  options.uiIterations = options.uiIterations ?? options.iterations
  return options
}

function gitInfo() {
  try {
    const commit = execFileSync("git", ["rev-parse", "HEAD"], { cwd: ROOT, encoding: "utf8" }).trim()
    const branch = execFileSync("git", ["rev-parse", "--abbrev-ref", "HEAD"], { cwd: ROOT, encoding: "utf8" }).trim()
    const status = execFileSync("git", ["status", "--porcelain"], { cwd: ROOT, encoding: "utf8" })
    return { commit, branch, dirty: status.trim().length > 0, dirty_files: status.trim().split("\n").length }
  } catch {
    return null
  }
}

function median(values) {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b)
  if (!sorted.length) return null
  return sorted[Math.floor((sorted.length - 1) / 2)]
}

async function fileSize(path) {
  try { return (await stat(path)).size } catch { return 0 }
}

function openReadOnly(path) {
  const db = new DatabaseSync(path, { readOnly: true })
  try { db.exec("PRAGMA busy_timeout=2000") } catch { /* read-only pragma */ }
  return db
}

function spawnBackend(home, cwd) {
  const env = {
    HOME: home,
    PATH: process.env.PATH || "",
    SHELL: "/bin/bash",
    LANG: "en_US.UTF-8",
    TMPDIR: process.env.TMPDIR || tmpdir(),
  }
  // Never inherit desktop/live-model hooks from a developer shell.
  delete process.env.HARNESS_DESKTOP_PARENT_PID
  delete env.HARNESS_DESKTOP_PARENT_PID
  delete env.HARNESS_SETTINGS
  delete env.HARNESS_WORKSPACE
  delete env.HARNESS_TEST_LIVE_MODEL
  const child = spawn(BIN, ["--desktop"], { cwd, env, stdio: ["ignore", "pipe", "pipe"] })
  let stderr = ""
  child.stderr.on("data", chunk => { stderr += chunk.toString() })
  const exited = new Promise(resolveExit => child.once("exit", code => resolveExit(code)))
  let stdout = ""
  const ready = new Promise((accept, reject) => {
    const timer = setTimeout(() => reject(new Error("harness --desktop handshake timeout\n" + stderr.slice(-1500))), 20000)
    child.once("exit", code => {
      clearTimeout(timer)
      reject(new Error(`harness --desktop exited early (${code})\n${stderr.slice(-1500)}`))
    })
    child.stdout.on("data", chunk => {
      stdout += chunk.toString()
      const line = stdout.split("\n").find(item => item.trim().startsWith("{"))
      if (!line) return
      try {
        const handshake = JSON.parse(line)
        clearTimeout(timer)
        accept(handshake)
      } catch { /* wait for the complete line */ }
    })
  })
  return { child, exited, ready, stderr: () => stderr }
}

function backendApi(handshake) {
  const headers = {
    Origin: "app://harness",
    Authorization: "Bearer " + handshake.token,
    "Content-Type": "application/json",
    "X-Harness": "1",
  }
  const call = async (path, body, timeout = 60000) => {
    const response = await fetch(handshake.url + "/api/" + path, {
      method: body === undefined ? "GET" : "POST",
      body: body === undefined ? undefined : JSON.stringify(body),
      headers,
      signal: AbortSignal.timeout(timeout),
    })
    const text = await response.text()
    let data = text
    try { data = JSON.parse(text) } catch { /* keep text */ }
    return { status: response.status, body: data }
  }
  const api = async (path, body, timeout) => {
    const { status, body: data } = await call(path, body, timeout)
    if (status !== 200) throw new Error(`API ${path} failed (${status}): ${typeof data === "string" ? data : JSON.stringify(data)}`)
    return data
  }
  return { api, call }
}

async function stopChild(child, exited) {
  if (child.exitCode !== null || child.signalCode !== null) return
  child.kill("SIGINT")
  const timer = setTimeout(() => { if (child.exitCode === null) child.kill("SIGKILL") }, 3000)
  try { await exited } finally { clearTimeout(timer) }
}

async function waitIdle(api, id, timeoutMs = 90000) {
  const deadline = Date.now() + timeoutMs
  let last = null
  while (Date.now() < deadline) {
    last = await api(`tasks/${id}`)
    if (["idle", "error", "cancelled"].includes(last.status)) return last
    await delay(40)
  }
  throw new Error("task timed out waiting for a terminal status: " + JSON.stringify(last)?.slice(0, 800))
}

function dbCounts(dbPath, sessionId) {
  if (!sessionId || !existsSync(dbPath)) return {}
  const db = openReadOnly(dbPath)
  try {
    const row = db.prepare(`
      SELECT
        (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM messages WHERE session_id=?) AS messages_bytes,
        (SELECT COUNT(*) FROM messages WHERE session_id=?) AS messages_rows,
        (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM subagent_messages WHERE session_id=?) AS subagent_messages_bytes,
        (SELECT COUNT(*) FROM subagent_messages WHERE session_id=?) AS subagent_messages_rows,
        (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM subagents WHERE session_id=?) AS subagents_bytes,
        (SELECT COUNT(*) FROM subagents WHERE session_id=?) AS subagents_rows,
        (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM trajectory WHERE session_id=?) AS trajectory_bytes,
        (SELECT COUNT(*) FROM trajectory WHERE session_id=?) AS trajectory_rows,
        (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM pending_tool_results WHERE session_id=?) AS pending_result_bytes,
        (SELECT COUNT(*) FROM pending_tool_results WHERE session_id=?) AS pending_result_rows
    `).get(sessionId, sessionId, sessionId, sessionId, sessionId, sessionId, sessionId, sessionId, sessionId, sessionId)
    return Object.fromEntries(Object.entries(row).map(([k, v]) => [k, Number(v)]))
  } finally {
    db.close()
  }
}

function findSession(dbPath) {
  if (!existsSync(dbPath)) return null
  const db = openReadOnly(dbPath)
  try {
    const row = db.prepare("SELECT id FROM sessions ORDER BY created DESC, updated DESC LIMIT 1").get()
    return row?.id ?? null
  } catch {
    return null
  } finally {
    db.close()
  }
}

function optionalAll(db, sql, ...args) {
  try { return db.prepare(sql).all(...args) } catch { return [] }
}

function optionalGet(db, sql, ...args) {
  try { return db.prepare(sql).get(...args) } catch { return undefined }
}

function findSubagentPosition(db, sessionId, child, cache) {
  let position = cache.get(child)
  if (position !== undefined) return position
  const legacy = db.prepare(
    "SELECT position FROM subagent_messages WHERE session_id=? AND body LIKE ? LIMIT 1",
  ).get(sessionId, `%[PERF-CHILD-${child}]%`)
  if (legacy) {
    position = Number(legacy.position)
    cache.set(child, position)
    return position
  }
  const item = optionalGet(db,
    "SELECT subagent_position FROM subagent_message_items WHERE session_id=? AND body LIKE ? ORDER BY subagent_position LIMIT 1",
    sessionId, `%[PERF-CHILD-${child}]%`)
  if (!item) return undefined
  position = Number(item.subagent_position)
  cache.set(child, position)
  return position
}

function readSubagentSnapshot(db, sessionId, position) {
  const legacy = db.prepare(
    "SELECT LENGTH(body) AS len FROM subagent_messages WHERE session_id=? AND position=?",
  ).get(sessionId, position)
  const record = db.prepare(
    "SELECT LENGTH(body) AS len FROM subagents WHERE session_id=? AND position=?",
  ).get(sessionId, position)
  if (!record) return null
  if (legacy) {
    return {
      schema: "legacy",
      messages_bytes: Number(legacy.len),
      record_bytes: Number(record.len),
      items: null,
    }
  }
  const state = optionalGet(db,
    "SELECT messages FROM subagent_message_state WHERE session_id=? AND position=? AND version=2",
    sessionId, position)
  if (!state) return null
  const items = optionalAll(db,
    "SELECT message_position, body FROM subagent_message_items WHERE session_id=? AND subagent_position=? ORDER BY message_position",
    sessionId, position)
  return {
    schema: "items",
    messages_bytes: items.reduce((sum, item) => sum + Buffer.byteLength(item.body), 0),
    record_bytes: Number(record.len),
    items: items.map(item => [Number(item.message_position), item.body]),
  }
}

// Volume proxy for subagent message writes. Legacy rows are rewritten whole
// on every save, so the whole row is written volume. With per-message items
// only new/changed item bodies are counted between observations.
function subagentSnapshot(dbPath, sessionId, child, cache, state) {
  if (!sessionId) return null
  const db = openReadOnly(dbPath)
  try {
    const position = findSubagentPosition(db, sessionId, child, cache)
    if (position === undefined) return null
    const snap = readSubagentSnapshot(db, sessionId, position)
    if (!snap) return null
    let written
    if (snap.schema === "legacy") {
      written = snap.messages_bytes
      state.delete(position)
    } else {
      const previous = state.get(position) || new Map()
      const next = new Map()
      let total = 0
      for (const [index, body] of snap.items) {
        next.set(index, body)
        if (previous.get(index) !== body) total += Buffer.byteLength(body)
      }
      state.set(position, next)
      written = total
    }
    return {
      position,
      schema: snap.schema,
      messages_written_bytes: written,
      record_bytes: snap.record_bytes,
    }
  } finally {
    db.close()
  }
}

function finalSubagentSnapshots(dbPath, sessionId, state) {
  const db = openReadOnly(dbPath)
  try {
    const positions = new Set()
    for (const row of db.prepare("SELECT position FROM subagent_messages WHERE session_id=?").all(sessionId)) {
      positions.add(Number(row.position))
    }
    for (const row of optionalAll(db, "SELECT position FROM subagent_message_state WHERE session_id=? AND version=2", sessionId)) {
      positions.add(Number(row.position))
    }
    for (const row of optionalAll(db, "SELECT DISTINCT subagent_position AS position FROM subagent_message_items WHERE session_id=?", sessionId)) {
      positions.add(Number(row.position))
    }
    const rows = []
    for (const position of [...positions].sort((a, b) => a - b)) {
      const snap = readSubagentSnapshot(db, sessionId, position)
      if (!snap) continue
      let written
      if (snap.schema === "legacy") {
        written = snap.messages_bytes
      } else {
        const previous = state.get(position) || new Map()
        written = snap.items.reduce((total, [index, body]) =>
          total + (previous.get(index) === body ? 0 : Buffer.byteLength(body)), 0)
      }
      rows.push({
        position,
        messages_bytes: snap.messages_bytes,
        messages_written_bytes: written,
        record_bytes: snap.record_bytes,
      })
    }
    return rows
  } finally {
    db.close()
  }
}

function workspaceSettings(baseUrl) {
  return JSON.stringify({
    model: "local/test",
    code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: baseUrl, api_key: "fixture-only", models: { test: {} } } },
    shell: { snapshot: false },
    desktop: { full_access: true, subagents: true },
  })
}

async function prepareIsolated(prefix, { cleanup = true } = {}) {
  const dir = await makeTempDir(prefix, { cleanup })
  const home = join(dir, "home")
  const cwd = join(dir, "workspace")
  await mkdir(home, { recursive: true })
  await mkdir(cwd, { recursive: true })
  await mkdir(join(home, ".harness"), { recursive: true })
  return { dir, home, cwd }
}

async function measureServerIteration({ iteration, keep }) {
  const { dir, home, cwd } = await prepareIsolated("perf-server-", { cleanup: !keep })
  const cleanup = []
  const state = {}
  const cache = new Map()
  const observations = []
  const snapshotState = new Map()
  let gateway = null
  let backend = null
  let db = null
  let wal = null
  const dbPath = join(home, ".harness", "data.db")
  try {
    await writeFile(join(cwd, "shared.txt"), sharedFixture())
    gateway = await startGateway(multiagentHandler(state, {
      onChildRequest: async ({ child, round }) => {
        if (round < 1) return
        const sessionId = findSession(dbPath)
        if (!sessionId) return
        const snap = subagentSnapshot(dbPath, sessionId, child, cache, snapshotState)
        if (!snap) return
        const key = `${child}:${round}`
        if (observations.some(item => item.key === key)) return
        observations.push({
          key,
          child,
          round,
          bytes: snap.messages_written_bytes,
          record_bytes: snap.record_bytes,
        })
      },
    }))
    cleanup.push(() => gateway.close())
    await writeFile(join(home, ".harness", "settings.json"), workspaceSettings(gateway.url))
    backend = spawnBackend(home, cwd)
    const handshake = await backend.ready
    const { api } = backendApi(handshake)
    wal = new WalWatcher(dbPath, { intervalMs: 10 })
    wal.start()
    const before = await processUsage(backend.child.pid)
    const started = performance.now()
    const task = await api("tasks", { prompt: "Run the fixed multi-agent performance workload." })
    const sessionId = task.session_id
    const finished = await waitIdle(api, task.id)
    if (finished.status !== "idle") {
      throw new Error("multi-agent workload did not finish cleanly: " + JSON.stringify(finished).slice(0, 1000))
    }
    const wallMs = performance.now() - started
    const after = await processUsage(backend.child.pid)
    const walStats = wal.stop()
    const diff = diffUsage(before, after, backend.child.pid)
    const counts = dbCounts(dbPath, sessionId)
    const finals = finalSubagentSnapshots(dbPath, sessionId, snapshotState)
    const finalMessagesBytes = finals.reduce((sum, item) => sum + item.messages_bytes, 0)
    const finalRecordBytes = finals.reduce((sum, item) => sum + item.record_bytes, 0)
    const observedMessageWrites = observations.reduce((sum, item) => sum + item.bytes, 0)
    const observedRecordWrites = observations.reduce((sum, item) => sum + item.record_bytes, 0)
    const finalMessageWrites = finals.reduce((sum, item) => sum + item.messages_written_bytes, 0)
    const snapshotCumulative = observedMessageWrites + finalMessageWrites
    const recordCumulative = observedRecordWrites + finalRecordBytes
    const finalUsage = after.get(backend.child.pid)
    const result = {
      iteration,
      wall_ms: Number(wallMs.toFixed(1)),
      task_status: finished.status,
      total_disk_written_bytes: diff?.disk_written_bytes_cumulative ?? null,
      workload_disk_written_bytes: diff?.disk_written_bytes ?? null,
      workload_disk_read_bytes: diff?.disk_read_bytes ?? null,
      workload_logical_written_bytes: diff?.logical_writes ?? null,
      server_cpu_percent_workload: diff && wallMs > 0 ? Number(((diff.cpu_ns / (wallMs * 1e6)) * 100).toFixed(3)) : null,
      server_cpu_ms_workload: diff ? Number((diff.cpu_ns / 1e6).toFixed(1)) : null,
      server_phys_footprint_bytes: finalUsage?.phys_footprint ?? null,
      server_lifetime_max_phys_footprint_bytes: finalUsage?.lifetime_max_phys_footprint ?? null,
      sqlite_transactions: walStats.transactions,
      sqlite_page_writes: walStats.page_writes,
      sqlite_wal_logical_bytes: walStats.wal_logical_bytes,
      sqlite_wal_resets: walStats.wal_resets,
      sqlite_wal_polls: walStats.polls,
      sqlite_wal_read_errors: walStats.read_errors,
      subagent_snapshot_cumulative_bytes: snapshotCumulative,
      subagent_snapshot_observed_rounds: observations.length,
      subagent_snapshot_final_bytes: finalMessagesBytes,
      subagent_snapshot_ratio: finalMessagesBytes > 0 ? Number((snapshotCumulative / finalMessagesBytes).toFixed(3)) : null,
      subagent_record_cumulative_bytes: recordCumulative,
      subagent_record_final_bytes: finalRecordBytes,
      subagent_record_ratio: finalRecordBytes > 0 ? Number((recordCumulative / finalRecordBytes).toFixed(3)) : null,
      subagent_total_snapshot_cumulative_bytes: snapshotCumulative + recordCumulative,
      subagent_total_snapshot_final_bytes: finalMessagesBytes + finalRecordBytes,
      subagent_total_snapshot_ratio: finalMessagesBytes + finalRecordBytes > 0
        ? Number(((snapshotCumulative + recordCumulative) / (finalMessagesBytes + finalRecordBytes)).toFixed(3))
        : null,
      subagent_requests: state.childRequests || 0,
      parent_requests: state.parentRequests || 0,
      db_file_bytes: await fileSize(dbPath),
      wal_file_bytes: await fileSize(dbPath + "-wal"),
      messages_rows: counts.messages_rows ?? null,
      messages_bytes: counts.messages_bytes ?? null,
      trajectory_rows: counts.trajectory_rows ?? null,
      trajectory_bytes: counts.trajectory_bytes ?? null,
      pending_result_rows: counts.pending_result_rows ?? null,
    }
    return result
  } finally {
    try { wal?.stop() } catch { /* ignore */ }
    try { if (db) db.close() } catch { /* ignore */ }
    if (backend) await stopChild(backend.child, backend.exited).catch(() => {})
    if (gateway) await gateway.close().catch(() => {})
    if (keep) console.error("[perf] kept server iteration dir:", dir)
    else await rm(dir, { recursive: true, force: true }).catch(() => {})
  }
}

const SERVER_METRICS = {
  wall_ms: { extract: item => item.wall_ms, unit: "ms", digits: 1 },
  total_disk_written_bytes: { extract: item => item.total_disk_written_bytes, unit: "bytes", digits: 0 },
  workload_disk_written_bytes: { extract: item => item.workload_disk_written_bytes, unit: "bytes", digits: 0 },
  workload_logical_written_bytes: { extract: item => item.workload_logical_written_bytes, unit: "bytes", digits: 0 },
  sqlite_transactions: { extract: item => item.sqlite_transactions, unit: "transactions", digits: 0 },
  sqlite_page_writes: { extract: item => item.sqlite_page_writes, unit: "pages", digits: 0 },
  sqlite_wal_logical_bytes: { extract: item => item.sqlite_wal_logical_bytes, unit: "bytes", digits: 0 },
  sqlite_wal_resets: { extract: item => item.sqlite_wal_resets, unit: "resets", digits: 0 },
  subagent_snapshot_cumulative_bytes: { extract: item => item.subagent_snapshot_cumulative_bytes, unit: "bytes", digits: 0 },
  subagent_snapshot_final_bytes: { extract: item => item.subagent_snapshot_final_bytes, unit: "bytes", digits: 0 },
  subagent_snapshot_ratio: { extract: item => item.subagent_snapshot_ratio, unit: "ratio", digits: 3 },
  subagent_record_cumulative_bytes: { extract: item => item.subagent_record_cumulative_bytes, unit: "bytes", digits: 0 },
  subagent_record_final_bytes: { extract: item => item.subagent_record_final_bytes, unit: "bytes", digits: 0 },
  subagent_record_ratio: { extract: item => item.subagent_record_ratio, unit: "ratio", digits: 3 },
  subagent_total_snapshot_ratio: { extract: item => item.subagent_total_snapshot_ratio, unit: "ratio", digits: 3 },
  server_cpu_percent_workload: { extract: item => item.server_cpu_percent_workload, unit: "%", digits: 3 },
  server_phys_footprint_bytes: { extract: item => item.server_phys_footprint_bytes, unit: "bytes", digits: 0 },
  server_lifetime_max_phys_footprint_bytes: { extract: item => item.server_lifetime_max_phys_footprint_bytes, unit: "bytes", digits: 0 },
  db_file_bytes: { extract: item => item.db_file_bytes, unit: "bytes", digits: 0 },
  trajectory_bytes: { extract: item => item.trajectory_bytes, unit: "bytes", digits: 0 },
}

async function cdpMetrics(cdp) {
  try {
    const { metrics } = await cdp.send("Performance.getMetrics")
    const map = {}
    for (const item of metrics) map[item.name] = item.value
    return map
  } catch {
    return {}
  }
}

function diffMetrics(before, after) {
  const out = {}
  for (const [key, value] of Object.entries(after)) {
    if (typeof value !== "number") continue
    const base = before[key] ?? 0
    out[key] = value - base
  }
  return out
}

// Installs a 200ms app.getAppMetrics sampler inside the Electron main process.
// Doing it there avoids a Playwright IPC roundtrip every sample (which would
// otherwise add work to the Browser process and show up in its CPU metric).
async function installMainSampler(app) {
  await app.evaluate(({ app }) => {
    globalThis.__perfCpuSamples = []
    if (globalThis.__perfCpuTimer) clearInterval(globalThis.__perfCpuTimer)
    globalThis.__perfCpuTimer = setInterval(() => {
      try {
        globalThis.__perfCpuSamples.push(app.getAppMetrics().map(metric => ({
          pid: metric.pid,
          type: metric.type,
          cpu: metric.cpu?.percentCPUUsage,
          memory: metric.memory?.workingSetSize,
          peakMemory: metric.memory?.peakWorkingSetSize,
        })))
      } catch { /* app closing */ }
    }, 200)
  })
}

async function resetMainSamples(app) {
  await app.evaluate(() => { globalThis.__perfCpuSamples = [] })
}

async function collectCpuSeries(app, pids, cpuCount) {
  const samples = await app.evaluate(() => globalThis.__perfCpuSamples || [])
  const series = { renderer: [], gpu: [], browser: [], memory: [] }
  for (const frame of samples) {
    for (const metric of frame) {
      const cpu = metric.cpu
      if (typeof cpu !== "number") continue
      // Electron reports percentCPUUsage normalized over the whole machine;
      // multiply by the logical CPU count to match the one-core scale used by
      // proc_pid_rusage (100% = one fully busy core).
      const oneCore = cpu * cpuCount
      if (metric.pid === pids.renderer) {
        series.renderer.push(oneCore)
        if (metric.memory) series.memory.push(metric.memory * 1024)
      } else if (metric.pid === pids.gpu) series.gpu.push(oneCore)
      else if (metric.pid === pids.browser) series.browser.push(oneCore)
    }
  }
  return series
}

async function measureUiIteration({ iteration, keep, idleMs }) {
  const { dir, home, cwd } = await prepareIsolated("perf-ui-", { cleanup: !keep })
  const state = {}
  let gateway = null
  let app = null
  let cdp = null
  try {
    gateway = await startGateway(streamingHandler(state, {
      onChunk(index) {
        // Epoch milliseconds, same clock as performance.timeOrigin + performance.now() in the page.
        if (index === 0) state.firstChunkAt = performance.timeOrigin + performance.now()
      },
    }))
    await writeFile(join(home, ".harness", "settings.json"), workspaceSettings(gateway.url))
    app = await _electron.launch({
      executablePath: ELECTRON,
      args: [join(ROOT, "apps/desktop"), "--user-data-dir=" + join(home, "app")],
      env: {
        HOME: home,
        PATH: process.env.PATH || "",
        SHELL: "/bin/bash",
        LANG: "en_US.UTF-8",
        TMPDIR: process.env.TMPDIR || tmpdir(),
      },
      timeout: 20000,
    })
    const page = await app.firstWindow({ timeout: 15000 })
    page.setDefaultTimeout(15000)
    page.on("pageerror", error => console.error("[perf] pageerror:", error))
    await page.getByText("今天想完成什么？").waitFor({ timeout: 12000 })

    const info = await app.evaluate(({ app, BrowserWindow, webContents }) => ({
      metrics: app.getAppMetrics(),
      targets: webContents.getAllWebContents().map(item => ({
        id: item.id, type: item.getType(), pid: item.getOSProcessId(), url: item.getURL(),
      })),
      windows: BrowserWindow.getAllWindows().map(window => ({
        id: window.id, pid: window.webContents.getOSProcessId(), url: window.webContents.getURL(),
      })),
    }))
    const rendererPid = info.windows.find(window => window.pid)?.pid
      || info.targets.find(target => target.type === "window")?.pid
    const gpuPid = info.metrics.find(metric => metric.type === "GPU")?.pid
    const browserPid = app.process().pid
    const pids = { renderer: rendererPid, gpu: gpuPid, browser: browserPid }
    if (!rendererPid || !gpuPid) throw new Error("could not identify Electron renderer/GPU pids: " + JSON.stringify(info))

    try {
      cdp = await app.context().newCDPSession(page)
      await cdp.send("Performance.enable")
      await cdp.send("Animation.enable")
    } catch {
      cdp = null
    }
    let animationsStarted = 0
    let animationsCreated = 0
    if (cdp) {
      cdp.on("Animation.animationStarted", () => { animationsStarted += 1 })
      cdp.on("Animation.animationCreated", () => { animationsCreated += 1 })
    }

    const resetSampler = () => page.evaluate(() => {
      const s = window.__perfSampler = window.__perfSampler || { ticks: 0 }
      Object.assign(s, {
        samples: 0, animSamples: 0, ticks: 0,
        sumActive: 0, sumRunning: 0, sumAnimated: 0, sumDom: 0,
        peakActive: 0, peakRunning: 0, peakAnimated: 0, peakDom: 0,
      })
      if (!s.timer) {
        s.timer = setInterval(() => {
          s.ticks += 1
          const animated = document.querySelectorAll(".log [data-sd-animate]").length
          const dom = document.querySelectorAll("*").length
          s.samples += 1
          s.sumAnimated += animated; s.sumDom += dom
          s.peakAnimated = Math.max(s.peakAnimated, animated)
          s.peakDom = Math.max(s.peakDom, dom)
          // document.getAnimations() allocates one object per animation and
          // is expensive with thousands of replies, so sample it less often.
          if (s.ticks % 2 === 1) {
            const animations = document.getAnimations()
            let reply = 0
            let running = 0
            for (const animation of animations) {
              const target = animation.effect?.target
              if (target instanceof Element && target.closest(".log")) {
                reply += 1
                if (animation.playState === "running") running += 1
              }
            }
            s.animSamples += 1
            s.sumActive += reply; s.sumRunning += running
            s.peakActive = Math.max(s.peakActive, reply)
            s.peakRunning = Math.max(s.peakRunning, running)
          }
        }, 200)
      }
    })
    const readSampler = () => page.evaluate(() => {
      const s = window.__perfSampler || {}
      const avg = (key, count) => count ? s[key] / count : 0
      return {
        samples: s.samples || 0,
        avg_active_animations: avg("sumActive", s.animSamples || 0),
        avg_running_animations: avg("sumRunning", s.animSamples || 0),
        avg_animated_spans: avg("sumAnimated", s.samples || 0),
        avg_dom_nodes: avg("sumDom", s.samples || 0),
        peak_active_animations: s.peakActive || 0,
        peak_running_animations: s.peakRunning || 0,
        peak_animated_spans: s.peakAnimated || 0,
        peak_dom_nodes: s.peakDom || 0,
      }
    })
    const stopTimer = () => page.evaluate(() => {
      const s = window.__perfSampler
      if (s?.timer) { clearInterval(s.timer); s.timer = null }
    })
    // Per-frame probe for the 13.2 experience metrics: when the first assistant
    // text appears (first-token latency from the mock's first chunk) and when
    // the last answer's text grows (frame-quantized visual update times).
    // Read-only: it observes the DOM and never changes rendering.
    const resetVisualProbe = () => page.evaluate(() => {
      const probe = window.__perfVisual = {
        firstTextAt: null, updates: [], lastChars: 0, running: true, raf: 0,
      }
      const tick = () => {
        if (!probe.running) return
        const answers = document.querySelectorAll(".log .answer")
        const root = answers[answers.length - 1]
        const chars = root ? (root.textContent || "").length : 0
        if (chars > probe.lastChars) {
          const at = performance.timeOrigin + performance.now()
          if (probe.firstTextAt === null) probe.firstTextAt = at
          probe.updates.push(at)
          probe.lastChars = chars
        }
        probe.raf = requestAnimationFrame(tick)
      }
      probe.raf = requestAnimationFrame(tick)
    })
    const readVisualProbe = () => page.evaluate(() => {
      const probe = window.__perfVisual
      if (!probe) return { firstTextAt: null, updates: [] }
      probe.running = false
      if (probe.raf) cancelAnimationFrame(probe.raf)
      return { firstTextAt: probe.firstTextAt, updates: probe.updates }
    })

    const cpuCount = (await import("node:os")).cpus().length
    await installMainSampler(app)

    // ----- streaming window -----
    await resetSampler()
    await resetVisualProbe()
    await resetMainSamples(app)
    const usageBefore = await processUsage(rendererPid, gpuPid, browserPid)
    const perfBefore = cdp ? await cdpMetrics(cdp) : {}
    animationsStarted = 0
    animationsCreated = 0
    const started = performance.now()
    await page.locator(".composer textarea").fill(`流式渲染性能基线 #${iteration + 1}`)
    await page.getByLabel("发送", { exact: true }).click()
    await page.waitForFunction(() => document.body.innerText.includes("PERF-END-MARKER"), null, { timeout: 90000 })
    const streamWallMs = performance.now() - started
    const visual = await readVisualProbe()
    const series = await collectCpuSeries(app, pids, cpuCount)
    const ui = await readSampler()
    await stopTimer()
    const usageAfter = await processUsage(rendererPid, gpuPid, browserPid)
    const perfAfter = cdp ? await cdpMetrics(cdp) : {}
    const perf = diffMetrics(perfBefore, perfAfter)
    await delay(STREAMING.settleMs)
    const settleState = await page.evaluate(({ sections }) => {
      // textContent, not innerText: settled code blocks/table wrappers use
      // content-visibility: auto, so offscreen blocks are absent from innerText
      // while still fully present in the DOM.
      const answerText = [...document.querySelectorAll(".log .answer")].at(-1)?.textContent || ""
      let sectionsPresent = 0
      const missing = []
      for (let index = 0; index < sections; index++) {
        const kind = index % 9
        const token = kind === 0 ? `第 ${index} 节`
          : kind === 1 || kind === 4 ? `列表项 ${index}.1`
            : kind === 2 ? `section ${index}`
              : kind === 3 ? `第 ${index} 次`
                : kind === 5 ? `引用段落 ${index}`
                  : kind === 6 ? `有序步骤 ${index}`
                    : `普通段落 ${index}`
        if (answerText.includes(token)) sectionsPresent += 1
        else missing.push(token)
      }
      return {
        active_animations_after_settle: document.getAnimations().filter(animation => {
          const target = animation.effect?.target
          return target instanceof Element && target.closest(".log")
        }).length,
        running_animations_after_settle: document.getAnimations().filter(animation => {
          const target = animation.effect?.target
          return target instanceof Element && target.closest(".log") && animation.playState === "running"
        }).length,
        animated_spans_after_settle: document.querySelectorAll(".log [data-sd-animate]").length,
        dom_nodes_after_settle: document.querySelectorAll("*").length,
        answer_chars: document.querySelector(".log")?.innerText.length || 0,
        answer_sections_present: sectionsPresent,
        answer_sections_missing: missing,
        answer_marker_present: answerText.includes("PERF-END-MARKER"),
      }
    }, { sections: STREAMING.sections })

    const rendererDiff = diffUsage(usageBefore, usageAfter, rendererPid)
    const gpuDiff = diffUsage(usageBefore, usageAfter, gpuPid)
    const browserDiff = diffUsage(usageBefore, usageAfter, browserPid)
    const cpuPercent = (diff, ms) => diff && ms > 0 ? Number(((diff.cpu_ns / (ms * 1e6)) * 100).toFixed(3)) : null

    // ----- idle window (after the trailing animations settle) -----
    await delay(300)
    const idleState = () => page.evaluate(() => {
      const animations = document.getAnimations()
      let active = 0
      let running = 0
      for (const animation of animations) {
        const target = animation.effect?.target
        if (target instanceof Element && target.closest(".log")) {
          active += 1
          if (animation.playState === "running") running += 1
        }
      }
      return {
        active, running,
        animated_spans: document.querySelectorAll(".log [data-sd-animate]").length,
        dom_nodes: document.querySelectorAll("*").length,
      }
    })
    const idleStartState = await idleState()
    await resetMainSamples(app)
    const idleBefore = await processUsage(rendererPid, gpuPid, browserPid)
    const idlePerfBefore = cdp ? await cdpMetrics(cdp) : {}
    const idleStarted = performance.now()
    await delay(idleMs)
    const idleWallMs = performance.now() - idleStarted
    const idleSeries = await collectCpuSeries(app, pids, cpuCount)
    const idle = await readSampler()
    const idleEndState = await idleState()
    await stopTimer()
    const idleAfter = await processUsage(rendererPid, gpuPid, browserPid)
    const idlePerfAfter = cdp ? await cdpMetrics(cdp) : {}
    const idlePerf = diffMetrics(idlePerfBefore, idlePerfAfter)
    const idleRendererDiff = diffUsage(idleBefore, idleAfter, rendererPid)
    const idleGpuDiff = diffUsage(idleBefore, idleAfter, gpuPid)
    const idleBrowserDiff = diffUsage(idleBefore, idleAfter, browserPid)
    const usageEnd = usageAfter

    const rendererEnd = usageEnd.get(rendererPid)
    const gpuEnd = usageEnd.get(gpuPid)
    const browserEnd = usageEnd.get(browserPid)
    const peak = values => values.length ? Number(Math.max(...values).toFixed(3)) : null
    const average = values => values.length ? Number((values.reduce((a, b) => a + b, 0) / values.length).toFixed(3)) : null
    // Visual update cadence: gaps between consecutive frames in which the
    // answer's text grew. The per-frame probe quantizes this to the display
    // frame (~16.7ms), so intervals ending on the same frame are merged.
    const updateTimes = visual.updates || []
    const updateIntervals = []
    for (let index = 1; index < updateTimes.length; index++) {
      updateIntervals.push(updateTimes[index] - updateTimes[index - 1])
    }
    const round1 = value => value == null || !Number.isFinite(value) ? null : Number(value.toFixed(1))
    const firstTextLatencyMs = state.firstChunkAt != null && visual.firstTextAt != null
      ? visual.firstTextAt - state.firstChunkAt
      : null

    return {
      iteration,
      stream_wall_ms: Number(streamWallMs.toFixed(1)),
      stream_chunks: state.chunksSent || 0,
      first_text_latency_ms: round1(firstTextLatencyMs),
      visual_update_count: updateTimes.length,
      visual_update_interval_median_ms: round1(updateIntervals.length ? percentile(updateIntervals, 0.5) : null),
      visual_update_interval_p95_ms: round1(updateIntervals.length ? percentile(updateIntervals, 0.95) : null),
      visual_update_interval_max_ms: round1(updateIntervals.length ? Math.max(...updateIntervals) : null),
      renderer_cpu_percent_avg: cpuPercent(rendererDiff, streamWallMs),
      renderer_cpu_percent_peak: peak(series.renderer),
      gpu_cpu_percent_avg: cpuPercent(gpuDiff, streamWallMs),
      gpu_cpu_percent_peak: peak(series.gpu),
      browser_cpu_percent_avg: cpuPercent(browserDiff, streamWallMs),
      browser_cpu_percent_peak: peak(series.browser),
      renderer_cpu_seconds: rendererDiff ? Number((rendererDiff.cpu_ns / 1e9).toFixed(4)) : null,
      gpu_cpu_seconds: gpuDiff ? Number((gpuDiff.cpu_ns / 1e9).toFixed(4)) : null,
      renderer_phys_footprint_bytes: rendererEnd?.phys_footprint ?? null,
      renderer_lifetime_max_footprint_bytes: rendererEnd?.lifetime_max_phys_footprint ?? null,
      gpu_phys_footprint_bytes: gpuEnd?.phys_footprint ?? null,
      browser_phys_footprint_bytes: browserEnd?.phys_footprint ?? null,
      renderer_working_set_peak_bytes: peak(series.memory),
      animations_created_cdp: cdp ? animationsCreated : null,
      animations_started_cdp: cdp ? animationsStarted : null,
      animated_spans_peak: ui.peak_animated_spans,
      animated_spans_avg: Number(ui.avg_animated_spans.toFixed(1)),
      active_animations_peak: ui.peak_active_animations,
      active_animations_avg: Number(ui.avg_active_animations.toFixed(1)),
      running_animations_peak: ui.peak_running_animations,
      dom_nodes_peak: ui.peak_dom_nodes,
      dom_nodes_avg: Number(ui.avg_dom_nodes.toFixed(1)),
      sampler_samples: ui.samples,
      ...settleState,
      layout_ms: perf.LayoutDuration != null ? Number((perf.LayoutDuration * 1000).toFixed(2)) : null,
      recalc_style_ms: perf.RecalcStyleDuration != null ? Number((perf.RecalcStyleDuration * 1000).toFixed(2)) : null,
      script_ms: perf.ScriptDuration != null ? Number((perf.ScriptDuration * 1000).toFixed(2)) : null,
      task_ms: perf.TaskDuration != null ? Number((perf.TaskDuration * 1000).toFixed(2)) : null,
      layout_count: perf.LayoutCount ?? null,
      recalc_style_count: perf.RecalcStyleCount ?? null,
      idle_renderer_cpu_percent_avg: cpuPercent(idleRendererDiff, idleWallMs),
      idle_gpu_cpu_percent_avg: cpuPercent(idleGpuDiff, idleWallMs),
      idle_browser_cpu_percent_avg: cpuPercent(idleBrowserDiff, idleWallMs),
      idle_renderer_cpu_percent_peak: peak(idleSeries.renderer),
      idle_gpu_cpu_percent_peak: peak(idleSeries.gpu),
      idle_browser_cpu_percent_peak: peak(idleSeries.browser),
      idle_active_animations: idleStartState.active,
      idle_running_animations_start: idleStartState.running,
      idle_running_animations_end: idleEndState.running,
      idle_animated_spans_start: idleStartState.animated_spans,
      idle_dom_nodes: idleStartState.dom_nodes,
      idle_layout_ms: idlePerf.LayoutDuration != null ? Number((idlePerf.LayoutDuration * 1000).toFixed(2)) : null,
      idle_script_ms: idlePerf.ScriptDuration != null ? Number((idlePerf.ScriptDuration * 1000).toFixed(2)) : null,
      renderer_cpu_percent_avg_all_samples: average(series.renderer),
      gpu_cpu_percent_avg_all_samples: average(series.gpu),
      browser_cpu_percent_avg_all_samples: average(series.browser),
    }
  } finally {
    try { if (cdp) await cdp.detach().catch(() => {}) } catch { /* ignore */ }
    if (app) await app.close().catch(() => {})
    if (gateway) await gateway.close().catch(() => {})
    if (keep) console.error("[perf] kept UI iteration dir:", dir)
    else await rm(dir, { recursive: true, force: true }).catch(() => {})
  }
}

const UI_METRICS = {
  stream_wall_ms: { extract: item => item.stream_wall_ms, unit: "ms", digits: 1 },
  stream_chunks: { extract: item => item.stream_chunks, unit: "chunks", digits: 0 },
  first_text_latency_ms: { extract: item => item.first_text_latency_ms, unit: "ms", digits: 1 },
  visual_update_count: { extract: item => item.visual_update_count, unit: "count", digits: 0 },
  visual_update_interval_median_ms: { extract: item => item.visual_update_interval_median_ms, unit: "ms", digits: 1 },
  visual_update_interval_p95_ms: { extract: item => item.visual_update_interval_p95_ms, unit: "ms", digits: 1 },
  visual_update_interval_max_ms: { extract: item => item.visual_update_interval_max_ms, unit: "ms", digits: 1 },
  answer_sections_present: { extract: item => item.answer_sections_present, unit: "sections", digits: 0 },
  answer_marker_present: { extract: item => item.answer_marker_present ? 1 : 0, unit: "bool", digits: 0 },
  renderer_cpu_percent_avg: { extract: item => item.renderer_cpu_percent_avg, unit: "%", digits: 3 },
  renderer_cpu_percent_peak: { extract: item => item.renderer_cpu_percent_peak, unit: "%", digits: 3 },
  gpu_cpu_percent_avg: { extract: item => item.gpu_cpu_percent_avg, unit: "%", digits: 3 },
  gpu_cpu_percent_peak: { extract: item => item.gpu_cpu_percent_peak, unit: "%", digits: 3 },
  browser_cpu_percent_avg: { extract: item => item.browser_cpu_percent_avg, unit: "%", digits: 3 },
  browser_cpu_percent_peak: { extract: item => item.browser_cpu_percent_peak, unit: "%", digits: 3 },
  renderer_cpu_seconds: { extract: item => item.renderer_cpu_seconds, unit: "s", digits: 4 },
  gpu_cpu_seconds: { extract: item => item.gpu_cpu_seconds, unit: "s", digits: 4 },
  renderer_phys_footprint_bytes: { extract: item => item.renderer_phys_footprint_bytes, unit: "bytes", digits: 0 },
  renderer_lifetime_max_footprint_bytes: { extract: item => item.renderer_lifetime_max_footprint_bytes, unit: "bytes", digits: 0 },
  gpu_phys_footprint_bytes: { extract: item => item.gpu_phys_footprint_bytes, unit: "bytes", digits: 0 },
  browser_phys_footprint_bytes: { extract: item => item.browser_phys_footprint_bytes, unit: "bytes", digits: 0 },
  animations_created_cdp: { extract: item => item.animations_created_cdp, unit: "objects", digits: 0 },
  animations_started_cdp: { extract: item => item.animations_started_cdp, unit: "objects", digits: 0 },
  animated_spans_peak: { extract: item => item.animated_spans_peak, unit: "nodes", digits: 0 },
  active_animations_peak: { extract: item => item.active_animations_peak, unit: "objects", digits: 0 },
  running_animations_peak: { extract: item => item.running_animations_peak, unit: "objects", digits: 0 },
  active_animations_after_settle: { extract: item => item.active_animations_after_settle, unit: "objects", digits: 0 },
  animated_spans_after_settle: { extract: item => item.animated_spans_after_settle, unit: "nodes", digits: 0 },
  dom_nodes_peak: { extract: item => item.dom_nodes_peak, unit: "nodes", digits: 0 },
  dom_nodes_after_settle: { extract: item => item.dom_nodes_after_settle, unit: "nodes", digits: 0 },
  layout_ms: { extract: item => item.layout_ms, unit: "ms", digits: 2 },
  // Layout cost per pass. A renderer that runs slower merges frames and shows
  // a lower layout_count/layout_ms while actually doing more work per commit,
  // so track the per-layout cost beside the totals.
  layout_ms_per_layout: {
    extract: item => item.layout_count > 0 && item.layout_ms != null ? item.layout_ms / item.layout_count : null,
    unit: "ms/layout", digits: 3,
  },
  recalc_style_ms: { extract: item => item.recalc_style_ms, unit: "ms", digits: 2 },
  script_ms: { extract: item => item.script_ms, unit: "ms", digits: 2 },
  task_ms: { extract: item => item.task_ms, unit: "ms", digits: 2 },
  layout_count: { extract: item => item.layout_count, unit: "count", digits: 0 },
  recalc_style_count: { extract: item => item.recalc_style_count, unit: "count", digits: 0 },
  idle_renderer_cpu_percent_avg: { extract: item => item.idle_renderer_cpu_percent_avg, unit: "%", digits: 3 },
  idle_renderer_cpu_percent_peak: { extract: item => item.idle_renderer_cpu_percent_peak, unit: "%", digits: 3 },
  idle_gpu_cpu_percent_avg: { extract: item => item.idle_gpu_cpu_percent_avg, unit: "%", digits: 3 },
  idle_browser_cpu_percent_avg: { extract: item => item.idle_browser_cpu_percent_avg, unit: "%", digits: 3 },
  idle_running_animations_start: { extract: item => item.idle_running_animations_start, unit: "objects", digits: 0 },
  idle_active_animations: { extract: item => item.idle_active_animations, unit: "objects", digits: 0 },
}

function summarizeIterations(iterations, metricMap) {
  const summary = {}
  for (const [name, { extract, unit, digits }] of Object.entries(metricMap)) {
    const values = iterations.map(extract).filter(value => typeof value === "number" && Number.isFinite(value))
    summary[name] = { unit, ...(summarize(values, digits) || { n: 0 }) }
  }
  return summary
}

function printSummary(title, summary) {
  console.log("\n== " + title + " ==")
  const rows = Object.entries(summary).map(([name, item]) => ({
    metric: name,
    unit: item.unit,
    median: item.median ?? "-",
    p95: item.p95 ?? "-",
    peak: item.peak ?? "-",
    n: item.n,
  }))
  const width = Math.max(12, ...rows.map(row => row.metric.length))
  console.log(["metric".padEnd(width), "median".padStart(14), "p95".padStart(14), "peak".padStart(14), "n"].join("  "))
  for (const row of rows) {
    console.log([row.metric.padEnd(width), String(row.median).padStart(14), String(row.p95).padStart(14), String(row.peak).padStart(14), String(row.n)].join("  "))
  }
}

async function main() {
  const options = parseArgs(process.argv.slice(2))
  if (!existsSync(BIN)) throw new Error(`Harness binary not found at ${BIN}; run pnpm build first or set HARNESS_BIN`)
  const stamp = new Date().toISOString().replace(/[-:]/g, "").replace(/\..*/, "Z")
  const out = resolve(options.out || join(ROOT, "docs/performance/baselines", stamp + ".json"))
  const record = {
    schema: 1,
    tool: "scripts/perf/baseline.mjs",
    label: options.label,
    created_at: new Date().toISOString(),
    platform: {
      platform: process.platform,
      arch: process.arch,
      release: execFileSync("uname", ["-r"], { encoding: "utf8" }).trim(),
      cpus: (await import("node:os")).cpus().length,
      total_memory_bytes: (await import("node:os")).totalmem(),
      node: process.version,
    },
    git: gitInfo(),
    binary: {
      path: BIN.startsWith(ROOT) ? BIN.slice(ROOT.length + 1) : BIN,
      mtime: (await stat(BIN)).mtime.toISOString(),
      size: (await stat(BIN)).size,
    },
    ui_build: {
      web_dist_mtime: await (async () => {
        try { return (await stat(join(ROOT, "apps/web/dist/index.html"))).mtime.toISOString() } catch { return null }
      })(),
      desktop_dist_mtime: await (async () => {
        try { return (await stat(join(ROOT, "apps/desktop/dist/main.js"))).mtime.toISOString() } catch { return null }
      })(),
    },
    options: {
      iterations: options.iterations,
      server_iterations: options.serverIterations,
      ui_iterations: options.uiIterations,
      idle_ms: options.idleMs,
    },
    workloads: {
      "server-multiagent": {
        description: "6 parallel general-purpose subagents, each 10 rounds of write (12KB) + read (16KB shared) tool calls, then a 14KB report; parent 2 direct tools and streamed final answer. Loopback Anthropic SSE mock.",
        params: MULTIAGENT,
      },
      "streaming-ui": {
        description: "Electron app with isolated HOME, one streamed Markdown reply (long mixed Markdown, deterministic 78-char chunks every 35ms) rendered by Streamdown; CPU/DOM/animations sampled during stream and after a 500ms settle + 3s idle window.",
        params: { ...STREAMING, idleMs: options.idleMs, markdown: markdownChunks().text.length },
      },
    },
    scenarios: {},
    unmeasured: [
      "chrome_performance_trace",
      "js_cpu_profile",
      "paint_duration",
      "react_commit_count",
      "system_wide_physical_disk_bytes",
    ],
    notes: [
      "process disk_written_bytes comes from macOS proc_pid_rusage(ri_diskio_byteswritten) and includes process startup for total_* metrics; workload_* is the delta after server handshake. workload_logical_written_bytes is the kernel's ri_logical_writes delta (reported by macOS as bytes).",
      "sqlite transactions/page writes are counted by polling the WAL file every 10ms and parsing committed frame headers; a reset between polls can undercount.",
      "subagent snapshot volume is the message write proxy: legacy subagent_messages rows count their whole body at each child model request (rewritten each save), while incremental subagent_message_items count only new or changed item bodies between observations; final bytes are the persisted message bodies. The subagents record is reported separately as subagent_record_* and combined in subagent_total_*.",
      "renderer/GPU/browser CPU averages come from proc_pid_rusage CPU time (mach timebase converted to ns) divided by the measured wall window; 100% is one fully busy CPU core and a process with several busy threads can exceed 100%. Peaks come from Electron app.getAppMetrics percentCPUUsage sampled every ~200ms inside the Electron main process, multiplied by platform.cpus to express the same one-core scale.",
      "streaming-ui CPU/layout windows end when the final reply marker is rendered; trailing settle and idle windows are measured separately.",
      "layout_ms_per_layout = layout_ms / layout_count for each iteration, summarized with the same median/P95. Layout and style costs depend on how many React commits Chromium has to lay out; when slower rendering merges frames, layout_count falls while the per-layout cost stays the same, so read layout_count, layout_ms and layout_ms_per_layout together.",
      "animations_created/started come from the CDP Animation domain when available; active animations are scoped to the .log reply container and sampled every 100ms in the page.",
      "first_text_latency_ms = page time when the last .answer first had text minus the mock gateway's send time of the first streamed text chunk (performance.timeOrigin based clock, both processes); it measures delivery + render pipeline latency, not model/server time.",
      "visual_update_count / visual_update_interval_* come from a per-frame requestAnimationFrame probe that records when the last .answer's text content grows; intervals are frame-quantized (~16.7ms) and describe the visual update cadence of the streamed reply.",
      "answer_sections_present counts how many of the 56 deterministic workload sections are found in the settled answer's innerText; answer_marker_present checks the final PERF-END-MARKER text. Together they check the final reply did not drop text.",
      "The real sample sessions 20270102-003914-5ba7 and 20270102-004305-b1e7 were inspected for workload shape but not replayed verbatim; these workloads are equivalent synthetic scripts and do not contact any provider.",
    ],
  }

  if (options.scenario === "all" || options.scenario === "server-multiagent") {
    console.log(`[perf] server-multiagent x${options.serverIterations}`)
    const iterations = []
    for (let i = 0; i < options.serverIterations; i++) {
      process.stdout.write(`[perf] server iteration ${i + 1}/${options.serverIterations} ... `)
      const result = await measureServerIteration({ iteration: i, keep: options.keep })
      iterations.push(result)
      console.log(`done (${result.wall_ms}ms, disk=${result.workload_disk_written_bytes}B, tx=${result.sqlite_transactions}, pages=${result.sqlite_page_writes}, snapshotRatio=${result.subagent_snapshot_ratio}x)`)
    }
    const summary = summarizeIterations(iterations, SERVER_METRICS)
    record.scenarios["server-multiagent"] = { summary, iterations }
    printSummary("server-multiagent", summary)
  }

  if (options.scenario === "all" || options.scenario === "streaming-ui") {
    if (!existsSync(join(ROOT, "apps/web/dist/index.html"))) {
      throw new Error("apps/web/dist is missing; run pnpm build:ui first")
    }
    if (!existsSync(join(ROOT, "apps/desktop/dist/main.js"))) {
      throw new Error("apps/desktop/dist is missing; run pnpm build:ui first")
    }
    console.log(`[perf] streaming-ui x${options.uiIterations}`)
    const iterations = []
    for (let i = 0; i < options.uiIterations; i++) {
      process.stdout.write(`[perf] ui iteration ${i + 1}/${options.uiIterations} ... `)
      const result = await measureUiIteration({ iteration: i, keep: options.keep, idleMs: options.idleMs })
      iterations.push(result)
      console.log(`done (renderer=${result.renderer_cpu_percent_avg}% peak=${result.renderer_cpu_percent_peak}%, gpu=${result.gpu_cpu_percent_avg}%, anims=${result.active_animations_peak}/${result.animations_created_cdp}, dom=${result.dom_nodes_peak})`)
    }
    const summary = summarizeIterations(iterations, UI_METRICS)
    record.scenarios["streaming-ui"] = { summary, iterations }
    printSummary("streaming-ui", summary)
  }

  await mkdir(dirname(out), { recursive: true })
  await writeFile(out, JSON.stringify(record, null, 2) + "\n")
  console.log("\n[perf] baseline record written to " + out)
}

main().catch(error => {
  console.error(error?.stack || error)
  process.exit(1)
})
