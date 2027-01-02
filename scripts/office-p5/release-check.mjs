#!/usr/bin/env node
// P5 release/offline preflight. Offline; reads repo files and the P0 fixture
// manifest + build manifests only. Never starts Electron, never runs tests.
//
//   node scripts/office-p5/release-check.mjs
//   node scripts/office-p5/release-check.mjs --format pptx   # one channel
//   node scripts/office-p5/release-check.mjs --out docs/office-p5/generated/release-manifest.json
//
// Writes/updates docs/office-p5/generated/release-manifest.json unless --no-write.
//
// Checks per format (pptx / xlsx / docx):
//  1. Offline bundles exist in the embedded kit with SHA-256 and size; NOTICE
//     files are present and non-empty; build entries + lockfiles exist.
//  2. Lockfiles (and pnpm-lock.yaml) resolve only to public registries that
//     are NOT private/internal (`registry.npmjs.org` only for tools/*), so no
//     runtime/build dependency points at a private source.
//  3. Summary manifest: version, pinned GenOffice commit, per-file digests,
//     NOTICE list, runtime dependency note, safe-degradation note.
//  4. Sample pool from the P0 manifest: every format has >= 10 fixtures
//     (existing pool; baseline 3 + supplemental 1 + generated blank/edge/invalid).
//  5. Pre-flight result for Office data is explicitly "未验证" because no real
//     Microsoft Office environment is used; LibreOffice proof is read-only and
//     never written back to originals.

import { createHash } from "node:crypto"
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs"
import { dirname, join, relative, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const KIT = join(ROOT, "crates/core/src/tools/office_author/kit/harness_office")
const FIXTURE_MANIFEST = join(ROOT, "tests/fixtures/office-p0/manifest.json")
const P5_FIXTURE_MANIFEST = join(ROOT, "tests/fixtures/office-p5/manifest.json")
const P0_BUILD = join(ROOT, "docs/office-p0/generated/build-and-dependencies.json")
const OUT_DEFAULT = join(ROOT, "docs/office-p5/generated/release-manifest.json")
const GENOFFICE_COMMIT = "690a9710a6edd97536476c8cb89598fdbc6caa80"

const args = process.argv.slice(2)
const formatsArg = args.indexOf("--format")
const onlyFormat = formatsArg >= 0 ? args[formatsArg + 1] : null
const outArg = args.indexOf("--out")
const outPath = outArg >= 0 ? resolve(args[outArg + 1]) : OUT_DEFAULT
const noWrite = args.includes("--no-write")

const sha256 = file => createHash("sha256").update(readFileSync(file)).digest("hex")
const readJson = file => JSON.parse(readFileSync(file, "utf8"))
const fail = []
const warn = []
const check = (ok, message) => {
  if (!ok) fail.push(message)
  return ok
}

function fileInfo(path) {
  if (!existsSync(path)) return { path: relative(ROOT, path), exists: false }
  const st = statSync(path)
  return {
    path: relative(ROOT, path),
    exists: true,
    bytes: st.size,
    sha256: st.size <= 8 * 1024 * 1024 ? sha256(path) : null,
  }
}

const CHANNELS = {
  pptx: {
    label: "PPTX / slides",
    toolsDir: "tools/pptx",
    bundles: ["genoffice.cjs", "slides.cjs"],
    notices: ["genoffice.NOTICE"],
    entrypoints: ["slides.cjs"],
    runtimeNpmFetch: false,
    buildScript: "node tools/pptx/build.mjs /path/to/clean-genoffice",
    runtimeHint: "内嵌 genoffice.cjs + 手写 slides.cjs；运行时不需要 npm；受限 Node 运行时缺失时保留旧 Rust 路径，画布预览回退文本/PDF 校样。",
  },
  xlsx: {
    label: "XLSX / sheets",
    toolsDir: "tools/xlsx",
    bundles: ["xlsx_gateway.cjs", "xlsx.cjs"],
    notices: ["xlsx_gateway.NOTICE", "genoffice.NOTICE"],
    entrypoints: ["xlsx.cjs"],
    runtimeNpmFetch: false,
    buildScript: "node tools/xlsx/build.mjs /path/to/clean-genoffice",
    runtimeHint: "内嵌 xlsx_gateway.cjs + 手写 xlsx.cjs；运行时不需要 npm；受限 Node 运行时缺失时保留旧 Rust 表格路径与 Univer/兜底网格只读查看。",
  },
  docx: {
    label: "DOCX / docs",
    toolsDir: "tools/docx",
    bundles: ["docx_engine.cjs", "docx.cjs"],
    notices: ["docx_engine.NOTICE", "genoffice.NOTICE"],
    entrypoints: ["docx.cjs"],
    runtimeNpmFetch: false,
    buildScript: "node tools/docx/build.mjs /path/to/clean-genoffice",
    runtimeHint: "内嵌 docx_engine.cjs + 手写 docx.cjs；运行时不需要 npm；受限 Node 运行时缺失时连续富文本编辑器回退旧版按段编辑器与 Rust 写入路径。",
  },
}

function lockHosts(lockPath) {
  if (!existsSync(lockPath)) return { exists: false, hosts: [], private: [] }
  const lock = readJson(lockPath)
  const hosts = new Set()
  const privateSources = []
  for (const [name, pkg] of Object.entries(lock.packages || {})) {
    const resolved = pkg.resolved
    if (!resolved) continue
    try {
      const url = new URL(resolved)
      hosts.add(url.host)
      if (url.protocol !== "https:" && url.protocol !== "http:") privateSources.push({ name, resolved })
    } catch {
      privateSources.push({ name, resolved })
    }
  }
  return { exists: true, hosts: [...hosts].sort(), private: privateSources }
}

function pnpmLockRegistryOnly() {
  // pnpm-lock.yaml records tarball URLs only for non-registry resolutions.
  const path = join(ROOT, "pnpm-lock.yaml")
  if (!existsSync(path)) return { exists: false, hosts: [] }
  const text = readFileSync(path, "utf8")
  const hosts = new Set()
  for (const m of text.matchAll(/https?:\/\/([^/\s]+)/g)) hosts.add(m[1])
  return { exists: true, hosts: [...hosts].sort() }
}

function fixtureCounts() {
  if (!existsSync(FIXTURE_MANIFEST)) return null
  const manifest = readJson(FIXTURE_MANIFEST)
  const byFormat = {}
  for (const f of manifest.files || []) {
    byFormat[f.format] = byFormat[f.format] || { total: 0, baseline: 0, blank: 0, edge: 0, invalid: 0, supplemental: 0 }
    byFormat[f.format].total++
    if (byFormat[f.format][f.category] !== undefined) byFormat[f.format][f.category]++
  }
  // P5 supplemental pool (kept separate so tests/fixtures/office-p0 is untouched).
  let p5 = null
  if (existsSync(P5_FIXTURE_MANIFEST)) {
    const extra = readJson(P5_FIXTURE_MANIFEST)
    let total = 0
    for (const f of extra.files || []) {
      byFormat[f.format] = byFormat[f.format] || { total: 0, baseline: 0, blank: 0, edge: 0, invalid: 0, supplemental: 0 }
      byFormat[f.format].total++
      if (byFormat[f.format][f.category] !== undefined) byFormat[f.format][f.category]++
      total++
    }
    p5 = { schema: extra.schema, total, files: extra.files?.map(item => item.path) || [] }
  }
  return {
    schema: manifest.schema,
    counts: manifest.counts,
    p5_supplemental: p5,
    by_format: byFormat,
    baseline_pins: manifest.baseline_sha256 || {},
    reproducible_scripts: [
      "python3 scripts/office-p0/generate_fixtures.py (fixed ZIP timestamp; existing fixtures not regenerated)",
      "python3 scripts/office-p5/generate-fixtures.py (P5 supplemental only; P0 fixtures untouched)",
    ],
    note: "真实 Microsoft Office 校验未执行（未验证）；LibreOffice 校样只读，不写回原件。",
  }
}

function buildChannel(format) {
  const cfg = CHANNELS[format]
  const toolsDir = join(ROOT, cfg.toolsDir)
  const bundles = cfg.bundles.map(name => ({ name, ...fileInfo(join(KIT, name)) }))
  const notices = cfg.notices.map(name => ({ name, ...fileInfo(join(KIT, name)) }))
  const sources = ["build.mjs", "package.json", "package-lock.json", "README.md"].map(name => fileInfo(join(toolsDir, name)))
  check(bundles.every(item => item.exists && item.bytes > 0), `${format}: embedded bundles exist (${cfg.bundles.join(", ")})`)
  check(notices.every(item => item.exists && item.bytes > 0), `${format}: NOTICE files exist (${cfg.notices.join(", ")})`)
  check(existsSync(join(toolsDir, "build.mjs")), `${format}: build entry tools/${format}/build.mjs exists`)
  check(existsSync(join(toolsDir, "package-lock.json")), `${format}: build lockfile tools/${format}/package-lock.json exists`)
  const lock = lockHosts(join(toolsDir, "package-lock.json"))
  const allowedHosts = ["registry.npmjs.org"]
  const badHosts = lock.hosts.filter(host => !allowedHosts.includes(host))
  check(badHosts.length === 0, `${format}: build lockfile only resolves to registry.npmjs.org (found: ${lock.hosts.join(", ") || "none"})`)
  check(lock.private.length === 0, `${format}: build lockfile has no non-http(s)/file/private resolutions`)
  const entrypoints = cfg.entrypoints.map(name => ({
    name,
    ...fileInfo(join(KIT, name)),
  }))
  check(entrypoints.every(item => item.exists), `${format}: adapter entrypoint exists (${cfg.entrypoints.join(", ")})`)
  return {
    format,
    label: cfg.label,
    status: "configured_offline_bundle",
    build_entry: `tools/${format}/build.mjs`,
    build_command: cfg.buildScript,
    upstream: {
      repo: "https://github.com/genspark-ai/genoffice",
      pinned_commit: GENOFFICE_COMMIT,
      license: "Apache-2.0 (see genoffice.NOTICE and channel NOTICE files)",
    },
    sources,
    entrypoints,
    bundles,
    notices,
    dependencies: {
      build_lock: { exists: lock.exists, hosts: lock.hosts, private_or_non_http: lock.private },
      runtime_npm_fetch: cfg.runtimeNpmFetch,
      runtime_private_registry: false,
    },
    offline_runtime_note: cfg.runtimeHint,
    safe_degradation: "受限 Node 运行时缺失或开关未启用时，保留旧 Rust 写入/只读路径，界面明确显示降级原因（运行时缺失/开关停用），不静默切换写入器。",
  }
}

// ---- run ----
const requested = onlyFormat ? [onlyFormat] : Object.keys(CHANNELS)
for (const format of requested) {
  if (!CHANNELS[format]) {
    fail.push(`unknown format ${format} (expected pptx|xlsx|docx)`)
  }
}

const channels = {}
for (const format of requested.filter(f => CHANNELS[f])) channels[format] = buildChannel(format)

const pnpm = pnpmLockRegistryOnly()
const privatePnpm = pnpm.hosts.filter(host => host !== "registry.npmjs.org")
check(privatePnpm.length === 0, `pnpm-lock.yaml has no non-npmjs registry hosts (found: ${pnpm.hosts.join(", ") || "none"})`)
const rootLock = lockHosts(join(ROOT, "package-lock.json"))
if (rootLock.exists) {
  const bad = rootLock.hosts.filter(host => host !== "registry.npmjs.org")
  check(bad.length === 0, `package-lock.json has no non-npmjs registry hosts (found: ${bad.join(", ")})`)
}

// P0 build manifest cross-check when present (the P0 file is not modified).
let p0Build = null
if (existsSync(P0_BUILD)) {
  const raw = readFileSync(P0_BUILD, "utf8")
  const parsed = JSON.parse(raw)
  p0Build = {
    path: relative(ROOT, P0_BUILD),
    schema: parsed.schema,
    pinned_commit: parsed.genoffice?.pinned_commit,
    pinned_commit_matches: parsed.genoffice?.pinned_commit === GENOFFICE_COMMIT,
    sha256: sha256(P0_BUILD),
  }
  check(parsed.genoffice?.pinned_commit === GENOFFICE_COMMIT, "P0 build manifest pins the same GenOffice commit")
  // Note: docs/office-p0/generated/build-and-dependencies.json was generated by
  // P0 before P3/P4 added xlsx_gateway.cjs/docx_engine.cjs; the P5 manifest is
  // the authoritative per-file digest list for the current tree.
}

const fixtures = fixtureCounts()
if (fixtures) {
  for (const format of ["pptx", "xlsx", "docx"]) {
    const count = fixtures.by_format[format]?.total ?? 0
    check(count >= 10, `${format}: sample pool (P0+P5) has >= 10 fixtures (${count})`)
  }
} else {
  warn.push("P0 fixture manifest not found; sample pool count skipped")
}

const manifest = {
  schema: "harness-office-p5-release-manifest/1",
  generated_by: "node scripts/office-p5/release-check.mjs",
  harness_version: (() => {
    try {
      const toml = readFileSync(join(ROOT, "Cargo.toml"), "utf8")
      return /\[workspace\.package\][\s\S]*?version\s*=\s*"([^"]+)"/.exec(toml)?.[1] ?? null
    } catch {
      return null
    }
  })(),
  upstream: {
    repo: "https://github.com/genspark-ai/genoffice",
    pinned_commit: GENOFFICE_COMMIT,
    notice_policy: "GenOffice LICENSE/NOTICE + per-bundle NOTICE (genoffice.NOTICE, xlsx_gateway.NOTICE, docx_engine.NOTICE); ee distribution excluded.",
  },
  channels,
  offline: {
    runtime_npm_fetch: false,
    runtime_private_registry: false,
    pnpm_lock_hosts: pnpm.hosts,
    pnpm_lock_only_npmjs: privatePnpm.length === 0,
    note: "Office 运行时只加载 Rust 内嵌的 JS bundle；不访问 npm/私有源。`office(action='setup')` 是用户显式触发的可选开发环境准备，不属于运行时依赖。",
  },
  sample_pool: fixtures,
  preflight: {
    tests_run: false,
    real_office_verified: false,
    real_office_status: "未验证（无真实 Microsoft Office 环境；不得声称已通过真实 Office 验证）",
    libreoffice_proof: "仅只读校样（PDF/PNG 对照），永不写回原件",
    checked_at: new Date().toISOString(),
    checks: {
      passed: fail.length === 0,
      failures: fail,
      warnings: warn,
    },
  },
  p0_build_manifest: p0Build,
}

for (const line of fail) console.log("FAIL " + line)
for (const line of warn) console.log("warn " + line)

if (!noWrite) {
  mkdirSync(dirname(outPath), { recursive: true })
  writeFileSync(outPath, JSON.stringify(manifest, null, 2) + "\n")
  console.log(`Wrote ${relative(ROOT, outPath)}`)
}

if (fail.length) {
  console.log(`release-check failed: ${fail.length} failure(s)`)
  process.exit(1)
}
console.log(`release-check passed: ${Object.keys(channels).length} channel(s), sample pool ${fixtures ? Object.values(fixtures.by_format).reduce((n, item) => n + item.total, 0) : "n/a"} fixtures, 真实 Office 未验证`)
