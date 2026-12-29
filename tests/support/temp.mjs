// Shared temporary-directory helper for Node tests.
//
// Every test temp dir created here lives under `$TMPDIR/harness-test/` (our
// own namespace), is registered with an owner marker (pid) for the stale
// sweeper, and is removed synchronously on process exit (after every t.after
// hook, including child-process shutdown). Importing this module also starts
// one best-effort background sweep per process.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { basename, join } from "node:path"
import { sweepTemp, TEST_TEMP_ROOT_NAME } from "../../scripts/temp-gc.mjs"

export const TEST_TEMP_ROOT = join(tmpdir(), TEST_TEMP_ROOT_NAME)

let sweeping = null
export function sweepInBackground() {
  if (process.env.HARNESS_TEMP_GC === "0" || process.env.HARNESS_TEMP_GC === "false") return Promise.resolve()
  if (!sweeping) sweeping = Promise.resolve().then(() => sweepTemp({ quiet: true })).catch(() => {})
  return sweeping
}
void sweepInBackground()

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

/** Remove a temp dir immediately (idempotent with exit cleanup). */
export async function removeTempDir(dir) {
  const marker = cleanupQueue.get(dir) ?? null
  cleanupQueue.delete(dir)
  try { await rm(dir, { recursive: true, force: true }) } finally {
    if (marker) await rm(marker, { force: true }).catch(() => {})
  }
}

function markerPath(dir) {
  return join(dir, "..", ".owners", basename(dir) + ".json")
}

async function registerOwnerAsync(dir) {
  const marker = markerPath(dir)
  try {
    await mkdir(join(dir, "..", ".owners"), { recursive: true, mode: 0o700 })
    await writeFile(marker, JSON.stringify({ pid: process.pid, created_at: Date.now() }), { mode: 0o600 })
  } catch { /* best effort */ }
}

function registerOwnerSync(dir) {
  const marker = markerPath(dir)
  try {
    mkdirSync(join(dir, "..", ".owners"), { recursive: true, mode: 0o700 })
    writeFileSync(marker, JSON.stringify({ pid: process.pid, created_at: Date.now() }), { mode: 0o600 })
  } catch { /* best effort */ }
}

/** Create a temp directory under our namespace; removed on process exit. */
export async function makeTempDir(_t, prefix, { root = TEST_TEMP_ROOT, cleanup = true } = {}) {
  await mkdir(root, { recursive: true, mode: 0o700 })
  const dir = await mkdtemp(join(root, prefix))
  const marker = root === TEST_TEMP_ROOT ? markerPath(dir) : null
  if (marker) await registerOwnerAsync(dir)
  if (cleanup) scheduleCleanup(dir, marker)
  return dir
}

/** Synchronous variant for tests that use spawnSync/try/finally. */
export function makeTempDirSync(_t, prefix, { root = TEST_TEMP_ROOT, cleanup = true } = {}) {
  mkdirSync(root, { recursive: true, mode: 0o700 })
  const dir = mkdtempSync(join(root, prefix))
  const marker = root === TEST_TEMP_ROOT ? markerPath(dir) : null
  if (marker) registerOwnerSync(dir)
  if (cleanup) scheduleCleanup(dir, marker)
  return dir
}
