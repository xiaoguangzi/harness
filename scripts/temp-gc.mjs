// Reclaim stale Harness temporary directories and optional Cargo scratch caches.
// Safe by construction:
//   - project tests and scripts keep their scratch directories in the
//     dedicated `harness-test/` namespace, whose children (any name) are
//     reclaimed by TTL and owner pid; at the top level only the product-owned
//     prefixes below and MCP/LSP logs are considered;
//   - `harness-runtime.*` backups, `harness-<uid>` runtime data, `~/.harness`,
//     repositories and arbitrary `.tmp*` dirs are never touched;
//   - entries newer than the TTL, or owned by a live process, are kept;
//   - a cross-process lock serializes concurrent sweeps;
//   - `--dry-run` only reports.
import {
  lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, rmdirSync, statSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { basename, join, resolve } from "node:path"
import { pathToFileURL } from "node:url"

export const TEST_TEMP_ROOT_NAME = "harness-test"
// Product-owned temp names still created directly in the system temp dir.
// Tests and scripts create their scratch dirs inside TEST_TEMP_ROOT_NAME, so
// they need no entry here.
export const PRODUCT_TEMP_PREFIXES = [
  "harness-artifact-",
  "harness-office-render-",
  "harness-office-qa-",
  "harness-office-py-",
  "harness-office-js-",
  "harness-office-converted-",
]
const LOG_PATTERNS = [/^harness-mcp-.*\.log$/, /^harness-lsp-.*\.log$/]
const LOCK_STALE_MS = 10 * 60 * 1000
const DEFAULT_TTL_HOURS = 24
const DEFAULT_TARGET_TTL_HOURS = 7 * 24

export function isKnownTempName(name) {
  return PRODUCT_TEMP_PREFIXES.some(prefix => name.startsWith(prefix)) ||
    LOG_PATTERNS.some(pattern => pattern.test(name))
}

export function defaultTempRoot() {
  return tmpdir()
}

function hoursFrom(value, fallback) {
  const number = Number(value)
  return Number.isFinite(number) && number >= 0 ? number : fallback
}

function ageMs(path, now) {
  let newest = 0
  let budget = 5000
  const visit = path => {
    let meta
    try { meta = lstatSync(path) } catch { return }
    if (meta.isSymbolicLink()) return
    newest = Math.max(newest, meta.mtimeMs)
    if (!meta.isDirectory() || budget <= 0) return
    let entries
    try { entries = readdirSync(path) } catch { return }
    for (const entry of entries) {
      if (budget <= 0) return
      budget--
      visit(join(path, entry))
    }
  }
  visit(path)
  return Math.max(0, now - newest)
}

function sizeOf(path) {
  let meta
  try { meta = lstatSync(path) } catch { return 0 }
  if (meta.isSymbolicLink()) return 0
  if (!meta.isDirectory()) return meta.size
  let total = 0
  let entries
  try { entries = readdirSync(path) } catch { return 0 }
  for (const entry of entries) total += sizeOf(join(path, entry))
  return total
}

function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return error.code === "EPERM"
  }
}

function ownerMarker(root, name) {
  return join(root, ".owners", name + ".json")
}

function ownersDir(root) {
  return join(root, ".owners")
}

function ownerAlive(root, name) {
  try {
    const marker = JSON.parse(readFileSync(ownerMarker(root, name), "utf8"))
    return pidAlive(Number(marker.pid))
  } catch {
    return false
  }
}

function removePath(path) {
  let meta
  try { meta = lstatSync(path) } catch { return 0 }
  if (meta.isSymbolicLink() || !meta.isDirectory()) {
    const size = meta.size
    rmSync(path, { force: true })
    return size
  }
  const bytes = sizeOf(path)
  rmSync(path, { recursive: true, force: true })
  return bytes
}

function dropOwner(root, name) {
  rmSync(ownerMarker(root, name), { force: true })
}

// Entries we are allowed to consider, as "units" (the harness-test root is
// scanned one level deep and never removed itself).
function listKnown(root) {
  const units = []
  let entries
  try { entries = readdirSync(root) } catch { return units }
  for (const name of entries) {
    if (name === TEST_TEMP_ROOT_NAME) continue
    if (!isKnownTempName(name)) continue
    const path = join(root, name)
    let meta
    try { meta = lstatSync(path) } catch { continue }
    if (meta.isSymbolicLink()) continue
    if (meta.isDirectory() || LOG_PATTERNS.some(pattern => pattern.test(name))) units.push({ name, path, kind: meta.isDirectory() ? "dir" : "file", ownerRoot: root })
  }
  const container = join(root, TEST_TEMP_ROOT_NAME)
  let children = []
  try { children = readdirSync(container) } catch { children = [] }
  for (const name of children) {
    if (name === ".owners" || name === ".gc-lock") continue
    const path = join(container, name)
    let meta
    try { meta = lstatSync(path) } catch { continue }
    if (meta.isSymbolicLink()) continue
    if (!meta.isDirectory() && !meta.isFile()) continue
    units.push({ name, path, kind: meta.isDirectory() ? "dir" : "file", ownerRoot: container })
  }
  return units
}

function acquireLock(root) {
  const dir = join(root, TEST_TEMP_ROOT_NAME)
  try { mkdirSync(dir, { recursive: true, mode: 0o700 }) } catch { return null }
  const lock = join(dir, ".gc-lock")
  const tryOnce = () => {
    try {
      mkdirSync(lock, { mode: 0o700 })
      return true
    } catch (error) {
      if (error.code !== "EEXIST") return false
      try {
        if (Date.now() - statSync(lock).mtimeMs > LOCK_STALE_MS) {
          rmSync(lock, { recursive: true, force: true })
          mkdirSync(lock, { mode: 0o700 })
          return true
        }
      } catch { /* another process won */ }
      return false
    }
  }
  return tryOnce() ? lock : null
}

/**
 * Reclaim stale Harness test temp files/dirs.
 * Options: root, ttlHours, ttlMs, maxCount, maxBytes, dryRun, quiet, now, log.
 */
export function sweepTemp(options = {}) {
  const root = resolve(options.root || defaultTempRoot())
  const now = options.now ?? Date.now()
  const ttlHours = options.ttlMs !== undefined
    ? options.ttlMs / 3600000
    : hoursFrom(options.ttlHours ?? process.env.HARNESS_TEMP_TTL_HOURS, DEFAULT_TTL_HOURS)
  const ttlMs = ttlHours * 3600000
  const dryRun = options.dryRun ?? process.env.HARNESS_TEMP_GC_DRY_RUN === "1"
  const quiet = options.quiet ?? false
  const maxCount = Math.max(0, Number(options.maxCount ?? process.env.HARNESS_TEMP_MAX_COUNT ?? 0) || 0)
  const maxBytes = Math.max(0, Number(options.maxBytes ?? process.env.HARNESS_TEMP_MAX_BYTES ?? 0) || 0)
  const result = { root, ttlMs, dryRun, removed: [], kept: [], skippedActive: [], bytes: 0 }

  let lock = null
  if (!dryRun) {
    lock = acquireLock(root)
    if (!lock) {
      if (!quiet) console.error("temp-gc: another sweep is running; skipping")
      return result
    }
  }
  try {
    const units = listKnown(root)
    const remaining = []
    for (const unit of units) {
      const age = ageMs(unit.path, now)
      const active = unit.kind === "dir" && ownerAlive(unit.ownerRoot, unit.name)
      if (active) {
        result.skippedActive.push({ path: unit.path, ageMs: age })
        remaining.push({ ...unit, age, bytes: sizeOf(unit.path) })
        continue
      }
      if (age <= ttlMs) {
        remaining.push({ ...unit, age, bytes: sizeOf(unit.path) })
        continue
      }
      const bytes = sizeOf(unit.path)
      if (!dryRun) {
        removePath(unit.path)
        if (unit.ownerRoot === root || unit.ownerRoot.endsWith(TEST_TEMP_ROOT_NAME)) dropOwner(unit.ownerRoot, unit.name)
      }
      result.removed.push({ path: unit.path, ageMs: age, bytes })
      result.bytes += bytes
    }

    // Optional size/count caps: prune the oldest remaining entries, but only
    // those older than the TTL (never shrink into active/new directories).
    if (maxCount > 0 || maxBytes > 0) {
      let count = remaining.length
      let totalBytes = remaining.reduce((sum, unit) => sum + unit.bytes, 0)
      const oldestFirst = [...remaining].sort((a, b) => b.age - a.age)
      const graceMs = Math.min(ttlMs, options.minAgeMs ?? 3600000)
      for (const unit of oldestFirst) {
        if ((maxCount === 0 || count <= maxCount) && (maxBytes === 0 || totalBytes <= maxBytes)) break
        if (unit.age <= graceMs) continue
        const active = unit.kind === "dir" && ownerAlive(unit.ownerRoot, unit.name)
        if (active) continue
        if (!dryRun) {
          removePath(unit.path)
          if (unit.ownerRoot === root || unit.ownerRoot.endsWith(TEST_TEMP_ROOT_NAME)) dropOwner(unit.ownerRoot, unit.name)
        }
        result.removed.push({ path: unit.path, ageMs: unit.age, bytes: unit.bytes })
        result.bytes += unit.bytes
        count--
        totalBytes -= unit.bytes
      }
    }
    for (const unit of units) {
      if (!result.removed.some(removed => removed.path === unit.path)) result.kept.push(unit.path)
    }
  } finally {
    if (lock) try { rmdirSync(lock) } catch { /* ignore */ }
  }
  if (!quiet && options.log !== false) {
    for (const item of result.removed) {
      console.error(`${dryRun ? "would remove" : "removed"} ${item.path} (${Math.round(item.ageMs / 3600000)}h, ${item.bytes} bytes)`)
    }
    if (!dryRun && result.removed.length) {
      console.error(`temp-gc: reclaimed ${result.removed.length} item(s), ${result.bytes} bytes from ${root}`)
    }
  }
  return result
}

function entriesIn(dir) {
  try { return readdirSync(dir) } catch { return [] }
}

function isDir(path) {
  try {
    const meta = lstatSync(path)
    return meta.isDirectory() && !meta.isSymbolicLink()
  } catch { return false }
}

/**
 * Clean only scratch/staging directories under the repository's target/:
 * `target/.build-*`, `target/desktop-runtime/<version>/<arch>/build-*`, and
 * (only when incremental=true) stale `target/<profile>/incremental/*` entries.
 * Never runs `cargo clean` and never touches release artifacts or backups.
 */
export function sweepTarget(options = {}) {
  const repoRoot = resolve(options.repoRoot || resolve(import.meta.dirname, ".."))
  const target = join(repoRoot, "target")
  const now = options.now ?? Date.now()
  const ttlHours = hoursFrom(options.ttlHours ?? process.env.HARNESS_TEMP_TARGET_TTL_HOURS, DEFAULT_TARGET_TTL_HOURS)
  const ttlMs = ttlHours * 3600000
  const dryRun = options.dryRun ?? false
  const incremental = options.incremental ?? process.env.HARNESS_TEMP_PRUNE_INCREMENTAL === "1"
  const quiet = options.quiet ?? false
  const result = { target, ttlMs, dryRun, removed: [], bytes: 0 }

  const consider = path => {
    const age = ageMs(path, now)
    if (age <= ttlMs) return
    const bytes = sizeOf(path)
    if (!dryRun) removePath(path)
    result.removed.push({ path, ageMs: age, bytes })
    result.bytes += bytes
  }

  if (isDir(target)) {
    for (const name of entriesIn(target)) {
      if (name.startsWith(".build-")) {
        const path = join(target, name)
        if (isDir(path)) consider(path)
      }
    }
    const desktopRuntime = join(target, "desktop-runtime")
    if (isDir(desktopRuntime)) {
      for (const version of entriesIn(desktopRuntime)) {
        const versionDir = join(desktopRuntime, version)
        if (!isDir(versionDir)) continue
        for (const arch of entriesIn(versionDir)) {
          const archDir = join(versionDir, arch)
          if (!isDir(archDir)) continue
          for (const name of entriesIn(archDir)) {
            if (!name.startsWith("build-")) continue
            const path = join(archDir, name)
            if (isDir(path)) consider(path)
          }
        }
      }
    }
    if (incremental) {
      for (const profile of ["debug", "release"]) {
        const inc = join(target, profile, "incremental")
        if (!isDir(inc)) continue
        for (const name of entriesIn(inc)) {
          const path = join(inc, name)
          if (isDir(path)) consider(path)
        }
      }
    }
  }
  if (!quiet) {
    for (const item of result.removed) {
      console.error(`${dryRun ? "would remove" : "removed"} ${item.path} (${Math.round(item.ageMs / 3600000)}h, ${item.bytes} bytes)`)
    }
    if (!dryRun && result.removed.length) {
      console.error(`temp-gc: reclaimed ${result.removed.length} target scratch dir(s), ${result.bytes} bytes`)
    }
  }
  return result
}

function parseArgs(argv) {
  const options = { pruneTarget: false, incremental: false, json: false, quiet: false, dryRun: false }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    const next = () => argv[++i]
    switch (arg) {
      case "--dry-run": options.dryRun = true; break
      case "--quiet": case "-q": options.quiet = true; break
      case "--json": options.json = true; break
      case "--prune-target": options.pruneTarget = true; break
      case "--prune-incremental": options.incremental = true; options.pruneTarget = true; break
      case "--ttl-hours": options.ttlHours = Number(next()); break
      case "--target-hours": options.targetHours = Number(next()); break
      case "--max-count": options.maxCount = Number(next()); break
      case "--max-bytes": options.maxBytes = Number(next()); break
      case "--root": options.root = next(); break
      case "--repo": options.repoRoot = next(); break
      case "--help": case "-h": options.help = true; break
      default:
        if (arg.startsWith("--ttl-hours=")) options.ttlHours = Number(arg.slice("--ttl-hours=".length))
        else if (arg.startsWith("--target-hours=")) options.targetHours = Number(arg.slice("--target-hours=".length))
        else if (arg.startsWith("--max-count=")) options.maxCount = Number(arg.slice("--max-count=".length))
        else if (arg.startsWith("--max-bytes=")) options.maxBytes = Number(arg.slice("--max-bytes=".length))
        else if (arg.startsWith("--root=")) options.root = arg.slice("--root=".length)
        else if (arg.startsWith("--repo=")) options.repoRoot = arg.slice("--repo=".length)
        else { console.error(`temp-gc: unknown option ${arg}`); options.help = true }
    }
  }
  return options
}

const USAGE = `Usage: node scripts/temp-gc.mjs [options]

Reclaim stale Harness temporary entries under the system temp dir.
Project tests and scripts keep their scratch dirs in the harness-test/
namespace (swept by TTL and owner pid); at the top level only product-owned
prefixes and MCP/LSP logs are considered. Never touches ~/.harness,
harness-runtime.* backups, harness-<uid> runtime files, repositories, or
arbitrary temp directories.

Options:
  --dry-run              Report what would be removed
  --quiet                Only report errors
  --json                 Print machine-readable results
  --ttl-hours N          Retention age (default 24; env HARNESS_TEMP_TTL_HOURS)
  --max-count N          Keep at most N reclaimable entries (env HARNESS_TEMP_MAX_COUNT)
  --max-bytes N          Keep at most N bytes (env HARNESS_TEMP_MAX_BYTES)
  --prune-target         Also remove stale target/.build-* and desktop-runtime stages
  --prune-incremental    With --prune-target, also remove stale target/<profile>/incremental/*
  --target-hours N       Age for target scratch cleanup (default 168; env HARNESS_TEMP_TARGET_TTL_HOURS)
  --root DIR             Temp dir to scan (default: os.tmpdir())
  --repo DIR             Repository root for target cleanup (default: this checkout)
`

export function main(argv = process.argv.slice(2)) {
  const options = parseArgs(argv)
  if (options.help) {
    console.log(USAGE)
    return 0
  }
  const disabled = process.env.HARNESS_TEMP_GC === "0" || process.env.HARNESS_TEMP_GC === "false"
  if (disabled && !options.pruneTarget) return 0
  const dryRun = options.dryRun || process.env.HARNESS_TEMP_GC_DRY_RUN === "1"
  const start = Date.now()
  let temp
  let target = null
  try {
    temp = sweepTemp({
      root: options.root, ttlHours: options.ttlHours, maxCount: options.maxCount, maxBytes: options.maxBytes,
      dryRun, quiet: options.quiet,
    })
    if (options.pruneTarget || process.env.HARNESS_TEMP_PRUNE_TARGET === "1") {
      target = sweepTarget({
        repoRoot: options.repoRoot, ttlHours: options.targetHours, incremental: options.incremental,
        dryRun, quiet: options.quiet,
      })
    }
  } catch (error) {
    console.error("temp-gc failed:", error.message)
    if (options.quiet) return 0
    return 1
  }
  if (options.json) {
    console.log(JSON.stringify({ temp, target, elapsedMs: Date.now() - start }))
  } else if (!options.quiet) {
    console.log(`temp-gc: ${temp.removed.length} temp item(s), ${temp.bytes} bytes` +
      (target ? `; ${target.removed.length} target scratch dir(s), ${target.bytes} bytes` : "") +
      (dryRun ? " (dry run)" : ""))
  }
  return 0
}

if (import.meta.url === pathToFileURL(process.argv[1] || "").href) {
  process.exitCode = main()
}
