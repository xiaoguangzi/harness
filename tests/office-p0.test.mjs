import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs"
import { join, relative } from "node:path"
import test from "node:test"
import { execFileSync } from "node:child_process"
import { checkCapabilities } from "../scripts/office-p0/capability-check.mjs"

const ROOT = process.cwd()
const FIXTURES = join(ROOT, "tests/fixtures/office-p0")
const DOCS = join(ROOT, "docs/office-p0")
const sha256 = path => createHash("sha256").update(readFileSync(path)).digest("hex")
const manifest = JSON.parse(readFileSync(join(FIXTURES, "manifest.json"), "utf8"))

test("P0 fixture manifest lists every Office fixture with matching sha256", () => {
  const listed = new Map(manifest.files.map(f => [f.path, f]))
  const onDisk = []
  const walk = dir => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name)
      if (statSync(full).isDirectory()) walk(full)
      else if (/\.(pptx|xlsx|docx)$/i.test(name)) onDisk.push(relative(FIXTURES, full))
    }
  }
  walk(FIXTURES)
  assert.deepEqual([...listed.keys()].sort(), onDisk.sort(), "manifest and fixture directory agree")
  for (const [rel, entry] of listed) {
    const full = join(FIXTURES, rel)
    assert.equal(statSync(full).size, entry.bytes, `${rel} size`)
    assert.equal(sha256(full), entry.sha256, `${rel} sha256`)
  }
})

test("P0 baseline pins are fixed and each format has blank/edge/invalid coverage", () => {
  assert.equal(manifest.baseline_sha256["baseline/青禾图书馆延时开放试点.pptx"], "db2ed349ce6ffc48b7b1240a140c66a9d81aa4eb82f792714f87506c543c1772")
  assert.equal(manifest.baseline_sha256["baseline/青禾试点.xlsx"], "eccabe920325178a7992cea8f392e54611d83d1bd6629d1da7b8d93f99dde610")
  assert.equal(manifest.baseline_sha256["baseline/青禾试点.docx"], "6f1a1507df79c51f825b6df9cde538f9bc9949a15083d9a358c884562962cfe1")
  assert.equal(manifest.supplemental_sha256["supplemental/青禾-编辑验证.pptx"], "b728e71d1efd18dadedcf4fb0f1871d639967f7364c809d0dc380cc670272377")
  for (const format of ["pptx", "xlsx", "docx"]) {
    for (const category of ["blank", "edge", "invalid"]) {
      const count = manifest.files.filter(f => f.format === format && f.category === category).length
      assert.ok(count >= 2, `${format} ${category} fixtures >= 2, got ${count}`)
    }
  }
  assert.ok(manifest.files.filter(f => f.category === "baseline").length === 3)
})

test("P0 capability table validates against the working tree", () => {
  const { errors, copyChecked, refsChecked } = checkCapabilities(join(DOCS, "capabilities.json"))
  assert.deepEqual(errors, [])
  assert.ok(copyChecked >= 10, `ui_copy entries checked: ${copyChecked}`)
  assert.ok(refsChecked >= 20, `refs checked: ${refsChecked}`)
  const caps = JSON.parse(readFileSync(join(DOCS, "capabilities.json"), "utf8"))
  for (const format of ["pptx", "xlsx", "docx"])
    for (const op of ["inspect", "read", "preview", "edit", "writeback", "audit"])
      assert.ok(caps.formats[format].operations[op], `${format}.${op} documented`)
})

test("P0 generated build manifest and evidence files are consistent", () => {
  for (const name of ["build-and-dependencies.json", "performance-baseline.json", "fixture-behavior.json"])
    assert.ok(existsSync(join(DOCS, "generated", name)), `${name} exists`)
  const build = JSON.parse(readFileSync(join(DOCS, "generated/build-and-dependencies.json"), "utf8"))
  assert.equal(build.genoffice.pinned_commit, "690a9710a6edd97536476c8cb89598fdbc6caa80")
  assert.equal(build.genoffice.bundle_commit_matches_pin, true)
  const kit = join(ROOT, "crates/core/src/tools/office_author/kit/harness_office")
  assert.equal(build.genoffice.bundle.sha256, sha256(join(kit, "genoffice.cjs")))
  assert.equal(build.genoffice.notice.sha256, sha256(join(kit, "genoffice.NOTICE")))
  for (const channel of ["slides", "sheets", "docs"]) assert.ok(build.channels[channel].status, `channel ${channel}`)
  assert.deepEqual(build.channels.slides.dependencies.build_lock.private_or_non_npm_sources, [])
  assert.deepEqual(build.managed_runtime.node.lock.private_or_non_npm_sources, [])
  const behavior = JSON.parse(readFileSync(join(DOCS, "generated/fixture-behavior.json"), "utf8"))
  const perf = JSON.parse(readFileSync(join(DOCS, "generated/performance-baseline.json"), "utf8"))
  assert.equal(behavior.harness_binary.sha256, perf.harness_binary.sha256, "same binary for both evidence files")
  assert.equal(behavior.fixtures.length, manifest.counts.total)
  assert.ok(Object.keys(perf.cases).length >= 3)
})

test("P0 verify script passes (offline)", () => {
  const out = execFileSync(process.execPath, [join(ROOT, "scripts/office-p0/verify.mjs")], { cwd: ROOT, encoding: "utf8" })
  assert.match(out, /all checks passed/)
})

test("P0 docs exist and cover the required sections", () => {
  for (const file of ["acceptance.md", "README.md", "capabilities.zh-CN.md", "capabilities.json"]) assert.ok(existsSync(join(DOCS, file)), file)
  const acceptance = readFileSync(join(DOCS, "acceptance.md"), "utf8")
  for (const section of ["样本", "能力矩阵", "未验证", "已知限制", "重跑"]) assert.ok(acceptance.includes(section), `acceptance has ${section}`)
})
