import assert from "node:assert/strict"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { WalWatcher } from "../scripts/perf/wal.mjs"
import { summarize } from "../scripts/perf/stats.mjs"
import { markdownChunks, MULTIAGENT, STREAMING } from "../scripts/perf/workloads.mjs"

test("WAL watcher counts committed transactions and page writes across a checkpoint reset", () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-wal-"))
  const path = join(dir, "data.db")
  const db = new DatabaseSync(path)
  try {
    db.exec("PRAGMA journal_mode=WAL; CREATE TABLE t(x INTEGER);")
    const watcher = new WalWatcher(path, { intervalMs: 1000 })
    watcher.poll()
    const start = watcher.snapshot()
    for (let i = 0; i < 7; i++) {
      db.exec("BEGIN IMMEDIATE")
      db.prepare("INSERT INTO t VALUES (?)").run(i)
      db.exec("COMMIT")
    }
    watcher.poll()
    const first = watcher.snapshot()
    assert.equal(first.transactions - start.transactions, 7)
    assert.ok(first.page_writes - start.page_writes >= 7, "each insert writes at least one page")
    assert.equal(first.read_errors, 0)
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)")
    watcher.poll()
    for (let i = 0; i < 3; i++) {
      db.exec("BEGIN IMMEDIATE")
      db.prepare("INSERT INTO t VALUES (?)").run(100 + i)
      db.exec("COMMIT")
    }
    watcher.poll()
    const second = watcher.snapshot()
    assert.equal(second.transactions - start.transactions, 10)
    assert.ok(second.wal_resets >= 1)
    assert.equal(second.read_errors, 0)
  } finally {
    db.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test("stats summary reports median, p95 and peak", () => {
  const summary = summarize([5, 1, 3, 2, 4], 0)
  assert.equal(summary.n, 5)
  assert.equal(summary.median, 3)
  assert.equal(summary.p95, 5)
  assert.equal(summary.peak, 5)
  assert.equal(summary.min, 1)
  assert.deepEqual(summary.samples, [1, 2, 3, 4, 5])
})

test("baseline workloads are deterministic and keep their intended shape", () => {
  const a = markdownChunks()
  const b = markdownChunks()
  assert.equal(a.text, b.text)
  assert.deepEqual(a.chunks, b.chunks)
  assert.ok(a.text.endsWith("\nPERF-END-MARKER\n"))
  assert.ok(a.chunks.length > 40)
  assert.equal(a.chunks.join(""), a.text)
  const rebuild = markdownChunks({ ...STREAMING })
  assert.equal(rebuild.text.length, a.text.length)
  assert.equal(MULTIAGENT.subagents, 6)
  assert.ok(MULTIAGENT.rounds >= 10)
})
