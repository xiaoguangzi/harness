// Project temporary directories under `$TMPDIR/harness-test/`.
//
// Tests and development scripts create their scratch directories here instead
// of `mkdtemp(tmpdir(), ...)`. Everything inside the namespace is project-owned,
// so the sweeper reclaims leftovers by TTL and owner pid without keeping a list
// of name prefixes. Each directory gets an owner marker (pid) so a live run is
// never swept, and is removed on process exit unless `cleanup` is off (e.g. a
// benchmark's `--keep`).
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { basename, join } from "node:path"
import { TEST_TEMP_ROOT_NAME } from "./temp-gc.mjs"

export const TEMP_ROOT_NAME = TEST_TEMP_ROOT_NAME
export const TEMP_ROOT = join(tmpdir(), TEMP_ROOT_NAME)

// path -> marker path (or null). Cleaned on process exit, after test hooks.
const cleanupQueue = new Map()
let exitHookInstalled = false

function scheduleCleanup(dir, marker) {
  cleanupQueue.set(dir, marker)
  if (exitHookInstalled) return
  exitHookInstalled = true
  process.once("exit", () => {
    for (const [path, markerPath] of cleanupQueue) {
      try { rmSync(path, { recursive: true, force: true }) } catch { /* best effort */ }
      if (markerPath) try { rmSync(markerPath, { force: true }) } catch { /* best effort */ }
    }
    cleanupQueue.clear()
  })
}

function markerPath(dir) {
  return join(dir, "..", ".owners", basename(dir) + ".json")
}

async function registerOwnerAsync(dir) {
  try {
    await mkdir(join(dir, "..", ".owners"), { recursive: true, mode: 0o700 })
    await writeFile(markerPath(dir), JSON.stringify({ pid: process.pid, created_at: Date.now() }), { mode: 0o600 })
  } catch { /* best effort */ }
}

function registerOwnerSync(dir) {
  try {
    mkdirSync(join(dir, "..", ".owners"), { recursive: true, mode: 0o700 })
    writeFileSync(markerPath(dir), JSON.stringify({ pid: process.pid, created_at: Date.now() }), { mode: 0o600 })
  } catch { /* best effort */ }
}

/** Remove a temp dir and its owner marker immediately (idempotent with exit cleanup). */
export async function removeTempDir(dir) {
  cleanupQueue.delete(dir)
  try { await rm(dir, { recursive: true, force: true }) } finally {
    await rm(markerPath(dir), { force: true }).catch(() => {})
  }
}

/** Synchronous variant for tests that clean up in a sync `finally`. */
export function removeTempDirSync(dir) {
  cleanupQueue.delete(dir)
  try { rmSync(dir, { recursive: true, force: true }) } finally {
    try { rmSync(markerPath(dir), { force: true }) } catch { /* best effort */ }
  }
}

/** Create a temp dir under our namespace; removed on process exit unless `cleanup` is off. */
export async function makeTempDir(prefix, { root = TEMP_ROOT, cleanup = true } = {}) {
  await mkdir(root, { recursive: true, mode: 0o700 })
  const dir = await mkdtemp(join(root, prefix))
  const marker = root === TEMP_ROOT ? markerPath(dir) : null
  if (marker) await registerOwnerAsync(dir)
  if (cleanup) scheduleCleanup(dir, marker)
  return dir
}

/** Synchronous variant for scripts and tests that cannot await. */
export function makeTempDirSync(prefix, { root = TEMP_ROOT, cleanup = true } = {}) {
  mkdirSync(root, { recursive: true, mode: 0o700 })
  const dir = mkdtempSync(join(root, prefix))
  const marker = root === TEMP_ROOT ? markerPath(dir) : null
  if (marker) registerOwnerSync(dir)
  if (cleanup) scheduleCleanup(dir, marker)
  return dir
}
