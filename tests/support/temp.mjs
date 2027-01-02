// Shared temporary-directory helper for Node tests.
//
// Directory creation lives in scripts/temp-dir.mjs so tests and development
// scripts share the `$TMPDIR/harness-test/` namespace, owner markers and exit
// cleanup. Importing this module also starts one best-effort background sweep
// per process.
import { sweepTemp } from "../../scripts/temp-gc.mjs"
import {
  makeTempDir as createTempDir, makeTempDirSync as createTempDirSync, removeTempDir, removeTempDirSync,
  TEMP_ROOT,
} from "../../scripts/temp-dir.mjs"

export const TEST_TEMP_ROOT = TEMP_ROOT
export { removeTempDir, removeTempDirSync }

let sweeping = null
export function sweepInBackground() {
  if (process.env.HARNESS_TEMP_GC === "0" || process.env.HARNESS_TEMP_GC === "false") return Promise.resolve()
  if (!sweeping) sweeping = Promise.resolve().then(() => sweepTemp({ quiet: true })).catch(() => {})
  return sweeping
}
void sweepInBackground()

/** Create a temp directory under our namespace; removed on process exit. */
export async function makeTempDir(_t, prefix, options) {
  return createTempDir(prefix, options)
}

/** Synchronous variant for tests that use spawnSync/try/finally. */
export function makeTempDirSync(_t, prefix, options) {
  return createTempDirSync(prefix, options)
}
