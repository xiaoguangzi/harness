import assert from "node:assert/strict"
import {
  existsSync, mkdirSync, readdirSync, statSync, symlinkSync, utimesSync, writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { sweepTarget, sweepTemp, TEST_TEMP_ROOT_NAME } from "../scripts/temp-gc.mjs"
import { makeTempDir, makeTempDirSync, removeTempDir, removeTempDirSync } from "./support/temp.mjs"

const HOUR = 3600_000
const NOW = Date.now()

function ageTree(path, ms) {
  const time = new Date(NOW - ms)
  utimesSync(path, time, time)
  if (!statSync(path).isDirectory()) return
  for (const name of readdirSync(path)) {
    const child = join(path, name)
    try {
      if (statSync(child).isDirectory()) ageTree(child, ms)
      else utimesSync(child, time, time)
    } catch { /* ignore */ }
  }
}

function makeDir(root, name, ageMs) {
  const path = join(root, name)
  mkdirSync(path, { recursive: true })
  writeFileSync(join(path, "data.db"), "sqlite-copy")
  if (ageMs !== undefined) ageTree(path, ageMs)
  return path
}

test("sweepTemp removes only stale allowed entries, keeps active/backups/user data", (t) => {
  const root = makeTempDirSync(t, "gc-selftest-")
  t.after(() => removeTempDirSync(root))
  const outside = makeDir(root, "outside-precious", 48 * HOUR)
  const oldTest = makeDir(root, "harness-artifact-old", 48 * HOUR)
  const newTest = makeDir(root, "harness-artifact-new", 5 * 60_000)
  const legacy = makeDir(root, "harness-steering-legacy", 48 * HOUR)
  const backup = makeDir(root, "harness-runtime.eJpgES4b", 48 * HOUR)
  const runtime = makeDir(root, "harness-501", 48 * HOUR)
  const generic = makeDir(root, ".tmpABCDEF", 48 * HOUR)
  const unknown = makeDir(root, "harness-user-data", 48 * HOUR)
  const fakeHome = join(root, "fake-home")
  mkdirSync(join(fakeHome, ".harness"), { recursive: true })
  writeFileSync(join(fakeHome, ".harness", "data.db"), "real-user-db")
  ageTree(fakeHome, 48 * HOUR)

  const container = join(root, TEST_TEMP_ROOT_NAME)
  const oldRun = makeDir(container, "old-run", 48 * HOUR)
  const activeRun = makeDir(container, "active-run", 48 * HOUR)
  mkdirSync(join(container, ".owners"), { recursive: true })
  writeFileSync(join(container, ".owners", "active-run.json"),
    JSON.stringify({ pid: process.pid, created_at: NOW - 48 * HOUR }))

  const log = join(root, "harness-mcp-old.log")
  writeFileSync(log, "log")
  utimesSync(log, new Date(NOW - 48 * HOUR), new Date(NOW - 48 * HOUR))

  const link = join(root, "harness-artifact-link")
  symlinkSync(outside, link)

  // Dry run reports candidates but deletes nothing.
  const dry = sweepTemp({ root, ttlHours: 24, dryRun: true, quiet: true, now: NOW })
  assert.ok(dry.removed.some(item => item.path === oldTest))
  assert.ok(existsSync(oldTest) && existsSync(oldRun) && existsSync(log))

  const result = sweepTemp({ root, ttlHours: 24, quiet: true, now: NOW })
  const removed = result.removed.map(item => item.path)
  assert.ok(removed.includes(oldTest), "old allowed dir removed")
  assert.ok(removed.includes(oldRun), "old harness-test child removed")
  assert.ok(removed.includes(log), "old log removed")
  assert.ok(!existsSync(oldTest) && !existsSync(oldRun) && !existsSync(log))
  for (const kept of [newTest, legacy, backup, runtime, generic, unknown, fakeHome, activeRun, outside]) {
    assert.ok(existsSync(kept), "must keep " + kept)
  }
  assert.equal(existsSync(join(fakeHome, ".harness", "data.db")), true)
  assert.equal(existsSync(join(activeRun, "data.db")), true)
  assert.equal(result.skippedActive.some(item => item.path === activeRun), true)
})

test("sweepTemp honors count cap by pruning only entries older than the grace age", (t) => {
  const root = makeTempDirSync(t, "gc-cap-")
  t.after(() => removeTempDirSync(root))
  const a = makeDir(root, "harness-artifact-a", 4 * HOUR)
  const b = makeDir(root, "harness-artifact-b", 3 * HOUR)
  const c = makeDir(root, "harness-artifact-c", 2 * HOUR)
  const fresh = makeDir(root, "harness-artifact-fresh", 60_000)
  const result = sweepTemp({
    root, ttlHours: 48, maxCount: 1, minAgeMs: HOUR, quiet: true, now: NOW,
  })
  assert.equal(result.removed.length, 3)
  assert.ok(!existsSync(a) && !existsSync(b) && !existsSync(c))
  assert.ok(existsSync(fresh), "fresh entry younger than grace must stay")
})

test("sweepTarget prunes only scratch dirs and incremental caches only when asked", (t) => {
  const repo = makeTempDirSync(t, "gc-repo-")
  t.after(() => removeTempDirSync(repo))
  const target = join(repo, "target")
  const oldStage = makeDir(target, ".build-app-old", 10 * 24 * HOUR)
  const newStage = makeDir(target, ".build-app-new", 60_000)
  const runtimeStage = makeDir(join(target, "desktop-runtime", "1.0", "arm64"), "build-old", 10 * 24 * HOUR)
  const incremental = makeDir(join(target, "debug", "incremental"), "crate-abc", 10 * 24 * HOUR)
  const releaseApp = makeDir(join(target, "release"), "Harness.app", 10 * 24 * HOUR)
  const backups = makeDir(join(target, "backups"), "old", 10 * 24 * HOUR)

  const first = sweepTarget({ repoRoot: repo, ttlHours: 168, quiet: true, now: NOW })
  const removed = first.removed.map(item => item.path)
  assert.ok(removed.includes(oldStage))
  assert.ok(removed.includes(runtimeStage))
  assert.ok(!removed.includes(incremental), "incremental only with opt-in flag")
  for (const kept of [newStage, incremental, releaseApp, backups]) assert.ok(existsSync(kept))
  assert.ok(!existsSync(oldStage) && !existsSync(runtimeStage))

  const second = sweepTarget({ repoRoot: repo, ttlHours: 168, incremental: true, quiet: true, now: NOW })
  assert.ok(second.removed.some(item => item.path === incremental))
  assert.ok(!existsSync(incremental))
  assert.ok(existsSync(releaseApp) && existsSync(backups))
})

test("makeTempDir places dirs in harness-test namespace with an owner marker", async (t) => {
  const dir = await makeTempDir(t, "probe-")
  assert.ok(dir.startsWith(join(tmpdir(), TEST_TEMP_ROOT_NAME)))
  const marker = join(dir, "..", ".owners", dir.split("/").pop() + ".json")
  assert.ok(existsSync(marker))
  writeFileSync(join(dir, "data.db"), "copy")
  assert.ok(existsSync(join(dir, "data.db")))
  await removeTempDir(dir)
  assert.equal(existsSync(dir), false)
  assert.equal(existsSync(marker), false)
})
