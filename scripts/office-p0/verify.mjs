#!/usr/bin/env node
// Office P0 verification. Runs offline, only reads repo files and generated
// JSON; prints a checklist and exits non-zero on any failure.
//
//   node scripts/office-p0/verify.mjs           # verify everything
//   node scripts/office-p0/verify.mjs --quiet   # only summary
//
// Checks:
//  1. tests/fixtures/office-p0/manifest.json covers every fixture file with
//     matching size + sha256, no unlisted office files, baseline sha256 pins
//     unchanged and supplemental present.
//  2. docs/office-p0/capabilities.json passes capability-check (schema,
//     ui_copy at cited lines, refs inside files).
//  3. docs/office-p0/generated/build-and-dependencies.json matches the tree:
//     GenOffice commit/banner/NOTICE/bundle digests, slides/sheets/docs
//     channels, lockfiles resolve only to registry.npmjs.org.
//  4. docs/office-p0/generated/{performance-baseline,fixture-behavior}.json
//     exist, parse, and were produced by the same harness binary.
//  5. Required docs and scripts exist.

import { createHash } from "node:crypto"
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs"
import { dirname, join, relative, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import { checkCapabilities } from "./capability-check.mjs"
import { GENOFFICE_COMMIT } from "./build-manifest.mjs"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const FIXTURES = join(ROOT, "tests/fixtures/office-p0")
const DOCS = join(ROOT, "docs/office-p0")
const GENERATED = join(DOCS, "generated")
const quiet = process.argv.includes("--quiet")

const failures = []
const lines = []
const ok = msg => { lines.push("ok   " + msg) }
const fail = msg => { failures.push(msg); lines.push("FAIL " + msg) }
const check = (condition, msg) => (condition ? ok(msg) : fail(msg))
const readJson = path => JSON.parse(readFileSync(path, "utf8"))
const sha256 = path => createHash("sha256").update(readFileSync(path)).digest("hex")

// 1. fixtures
function verifyFixtures() {
  const manifestPath = join(FIXTURES, "manifest.json")
  if (!existsSync(manifestPath)) return fail("fixtures manifest missing: " + relative(ROOT, manifestPath))
  const manifest = readJson(manifestPath)
  check(manifest.schema === "harness-office-p0-fixtures/1", "fixture manifest schema")
  const listed = new Map(manifest.files.map(f => [f.path, f]))
  const onDisk = []
  const walk = dir => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name)
      if (statSync(full).isDirectory()) walk(full)
      else if (/\.(pptx|xlsx|docx)$/i.test(name)) onDisk.push(relative(FIXTURES, full).replaceAll("\\", "/"))
    }
  }
  walk(FIXTURES)
  const unlisted = onDisk.filter(p => !listed.has(p))
  const missing = [...listed.keys()].filter(p => !onDisk.includes(p))
  check(unlisted.length === 0, `no unlisted fixture files${unlisted.length ? ": " + unlisted.join(", ") : ""}`)
  check(missing.length === 0, `no missing fixture files${missing.length ? ": " + missing.join(", ") : ""}`)
  let hashBad = []
  for (const [rel, entry] of listed) {
    const full = join(FIXTURES, rel)
    if (!existsSync(full)) continue
    const digest = sha256(full)
    if (digest !== entry.sha256 || statSync(full).size !== entry.bytes) hashBad.push(`${rel} (${digest.slice(0, 12)} vs ${entry.sha256.slice(0, 12)})`)
  }
  check(hashBad.length === 0, "all fixture sha256/size match manifest" + (hashBad.length ? ": " + hashBad.join("; ") : ""))
  const baseline = manifest.files.filter(f => f.category === "baseline")
  check(baseline.length === 3, "three baseline fixtures (pptx/xlsx/docx present)")
  check(manifest.files.some(f => f.category === "supplemental"), "supplemental edited-validation pptx present")
  for (const format of ["pptx", "xlsx", "docx"]) {
    for (const category of ["blank", "edge", "invalid"]) {
      const n = manifest.files.filter(f => f.format === format && f.category === category).length
      check(n >= 2, `${format} has >=2 ${category} fixtures (${n})`)
    }
  }
  const pins = manifest.baseline_sha256
  check(pins?.["baseline/青禾图书馆延时开放试点.pptx"] === "db2ed349ce6ffc48b7b1240a140c66a9d81aa4eb82f792714f87506c543c1772", "baseline pptx sha256 pin")
  check(pins?.["baseline/青禾试点.xlsx"] === "eccabe920325178a7992cea8f392e54611d83d1bd6629d1da7b8d93f99dde610", "baseline xlsx sha256 pin")
  check(pins?.["baseline/青禾试点.docx"] === "6f1a1507df79c51f825b6df9cde538f9bc9949a15083d9a358c884562962cfe1", "baseline docx sha256 pin")
  check(manifest.supplemental_sha256?.["supplemental/青禾-编辑验证.pptx"] === "b728e71d1efd18dadedcf4fb0f1871d639967f7364c809d0dc380cc670272377", "supplemental pptx sha256 pin")
}

// 2. capabilities
function verifyCapabilities() {
  const file = join(DOCS, "capabilities.json")
  if (!existsSync(file)) return fail("capabilities.json missing")
  const { errors, warnings, copyChecked, refsChecked } = checkCapabilities(file, { strictLines: false })
  for (const w of warnings) lines.push("warn " + w)
  check(errors.length === 0, "capabilities schema + ui_copy + refs" + (errors.length ? ": " + errors.slice(0, 3).join(" | ") : ` (ui_copy=${copyChecked}, refs=${refsChecked})`))
  const caps = readJson(file)
  for (const format of ["pptx", "xlsx", "docx"]) {
    for (const op of ["inspect", "read", "preview", "edit", "writeback", "audit"]) {
      const cell = caps.formats?.[format]?.operations?.[op]
      if (!cell) fail(`capabilities ${format}.${op} missing`)
    }
  }
  ok("capabilities cover inspect/read/preview/edit/writeback/audit for pptx/xlsx/docx")
}

// 3. build manifest
function verifyBuildManifest() {
  const file = join(GENERATED, "build-and-dependencies.json")
  if (!existsSync(file)) return fail("build-and-dependencies.json missing; run node scripts/office-p0/build-manifest.mjs")
  const build = readJson(file)
  check(build.schema === "harness-office-p0-build/1", "build manifest schema")
  check(build.genoffice?.pinned_commit === GENOFFICE_COMMIT, "GenOffice pinned commit recorded")
  check(build.genoffice?.bundle_commit_matches_pin === true, "genoffice.cjs banner commit matches pin")
  const kitDir = join(ROOT, "crates/core/src/tools/office_author/kit/harness_office")
  for (const [name, entry] of [["genoffice.cjs", build.genoffice.bundle], ["genoffice.NOTICE", build.genoffice.notice]]) {
    const full = join(kitDir, name)
    check(existsSync(full) && entry?.sha256 === sha256(full), `${name} digest matches build manifest`)
  }
  for (const channel of ["slides", "sheets", "docs"]) {
    check(!!build.channels?.[channel]?.status, `channel ${channel} has status`)
  }
  const locks = [
    ["tools/pptx/package-lock.json", build.channels.slides.dependencies.build_lock],
    ["office node lock", build.managed_runtime.node.lock],
  ]
  for (const [label, lock] of locks) {
    check(!!lock?.package_count, `${label} package count recorded (${lock?.package_count})`)
    check(Array.isArray(lock?.private_or_non_npm_sources) && lock.private_or_non_npm_sources.length === 0, `${label} has no private/non-npm sources`)
    const bad = (lock?.packages || []).filter(p => p.resolved && !p.resolved.startsWith("https://registry.npmjs.org/"))
    check(bad.length === 0, `${label} resolves only to registry.npmjs.org`)
  }
  const runtime = build.runtime_kit?.source
  check(Array.isArray(runtime?.python_packages) && runtime.python_packages.length >= 9, "runtime python package list recorded")
  check(Array.isArray(runtime?.node_packages) && runtime.node_packages.length === 3, "runtime node package list recorded")
  const missing = (build.runtime_kit?.files || []).filter(f => !f.exists)
  check(missing.length === 0, "runtime kit files all exist" + (missing.length ? ": " + missing.map(m => m.path).join(", ") : ""))
}

// 4. generated evidence
function verifyGenerated() {
  const behavior = join(GENERATED, "fixture-behavior.json")
  const perf = join(GENERATED, "performance-baseline.json")
  if (!existsSync(behavior) || !existsSync(perf)) {
    fail("generated behavior/performance json missing; run probe-behavior.mjs and bench-office.mjs")
    return
  }
  const b = readJson(behavior), p = readJson(perf)
  check(b.schema === "harness-office-p0-behavior/1", "fixture-behavior schema")
  check(b.fixtures?.length >= 28, `fixture-behavior covers all fixtures (${b.fixtures?.length})`)
  check(p.schema === "harness-office-p0-performance/1", "performance-baseline schema")
  check(Object.keys(p.cases || {}).length >= 3, "performance baseline covers >=3 cases")
  check(b.harness_binary?.sha256 === p.harness_binary?.sha256, "behavior and performance recorded with the same harness binary")
  const binPath = join(ROOT, b.harness_binary?.path || "")
  if (b.harness_binary?.path && existsSync(binPath)) {
    if (sha256(binPath) !== b.harness_binary.sha256) lines.push("warn harness binary changed since generated evidence; re-run bench-office.mjs and probe-behavior.mjs")
    else ok("generated evidence matches current target/debug/harness")
  }
  check(b.fixtures.find(f => f.path.startsWith("baseline/"))?.open?.status === 200, "baseline fixture opens in probe")
}

// 5. required docs/scripts
function verifyFiles() {
  const required = [
    "docs/office-p0/README.md",
    "docs/office-p0/acceptance.md",
    "docs/office-p0/capabilities.zh-CN.md",
    "scripts/office-p0/README.md",
    "scripts/office-p0/generate_fixtures.py",
    "scripts/office-p0/build-manifest.mjs",
    "scripts/office-p0/build-fixtures-manifest.mjs",
    "scripts/office-p0/capability-check.mjs",
    "scripts/office-p0/bench-office.mjs",
    "scripts/office-p0/probe-behavior.mjs",
    "scripts/office-p0/verify.mjs",
    "tests/office-p0.test.mjs",
  ]
  for (const path of required) check(existsSync(join(ROOT, path)), "exists " + path)
  const acceptance = join(DOCS, "acceptance.md")
  if (existsSync(acceptance)) {
    const text = readFileSync(acceptance, "utf8")
    for (const heading of ["样本", "能力矩阵", "未验证", "已知限制", "重跑"]) {
      check(text.includes(heading), `acceptance.md covers ${heading}`)
    }
  }
}

verifyFixtures()
verifyCapabilities()
verifyBuildManifest()
verifyGenerated()
verifyFiles()

if (!quiet) for (const line of lines) console.log(line)
console.log(`office-p0 verify: ${failures.length ? failures.length + " failure(s)" : "all checks passed"} (${lines.filter(l => l.startsWith("ok")).length} ok)`)
if (failures.length) process.exit(1)
