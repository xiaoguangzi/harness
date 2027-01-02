import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { existsSync, readFileSync } from "node:fs"
import { join } from "node:path"
import test from "node:test"

const ROOT = process.cwd()
const P5 = join(ROOT, "tests/fixtures/office-p5")
const MANIFEST = join(ROOT, "docs/office-p5/generated/release-manifest.json")
const sha256 = path => createHash("sha256").update(readFileSync(path)).digest("hex")

// NOTE: written for P5 but NOT run in this task (user asked to stop running
// tests). Only compile checks (cargo check / tsc / release-check script) ran.

test("P5 release manifest lists three channels, NOTICE/offline flags and sample pool >= 10 per format", () => {
  assert.ok(existsSync(MANIFEST), "release manifest exists")
  const manifest = JSON.parse(readFileSync(MANIFEST, "utf8"))
  assert.equal(manifest.schema, "harness-office-p5-release-manifest/1")
  assert.equal(manifest.offline.runtime_npm_fetch, false)
  assert.equal(manifest.offline.runtime_private_registry, false)
  for (const format of ["pptx", "xlsx", "docx"]) {
    const channel = manifest.channels[format]
    assert.ok(channel, `${format} channel present`)
    assert.equal(channel.build_entry, `tools/${format}/build.mjs`)
    for (const bundle of channel.bundles) {
      assert.equal(bundle.exists, true, `${format} bundle ${bundle.name} exists`)
      assert.ok(bundle.sha256, `${format} bundle ${bundle.name} digest`)
    }
    for (const notice of channel.notices) assert.equal(notice.exists, true, `${format} notice ${notice.name}`)
    assert.ok((manifest.sample_pool.by_format[format]?.total ?? 0) >= 10, `${format} sample pool >= 10`)
  }
  assert.equal(manifest.preflight.real_office_verified, false)
  assert.match(manifest.preflight.real_office_status, /未验证/)
})

test("P5 release-check script regenerates without touching P0 (offline, --no-write)", () => {
  const out = execFileSync(process.execPath, [join(ROOT, "scripts/office-p5/release-check.mjs"), "--no-write"], {
    cwd: ROOT, encoding: "utf8",
  })
  assert.match(out, /release-check passed/)
  assert.match(out, /真实 Office 未验证/)
})

test("P5 supplemental fixtures match their manifest digests and P0 baseline stays untouched", () => {
  const manifest = JSON.parse(readFileSync(join(P5, "manifest.json"), "utf8"))
  assert.equal(manifest.schema, "harness-office-p5-fixtures/1")
  for (const entry of manifest.files) {
    const full = join(P5, entry.path)
    assert.ok(existsSync(full), entry.path)
    assert.equal(sha256(full), entry.sha256, entry.path)
  }
  const p0 = JSON.parse(readFileSync(join(ROOT, "tests/fixtures/office-p0/manifest.json"), "utf8"))
  assert.equal(p0.counts.total, 28, "P0 fixture count unchanged")
})

test("P5 switches example documents every capability state", () => {
  const example = JSON.parse(readFileSync(join(ROOT, "docs/office-p5/switches.example.json"), "utf8"))
  for (const format of ["pptx", "xlsx", "docx"]) {
    for (const capability of ["read", "preview", "edit", "writeback", "audit", "create"]) {
      assert.ok(["enabled", "disabled", "trial"].includes(example[format][capability]), `${format}.${capability}`)
    }
    assert.equal(example[format].writeback, "trial", "writeback defaults to safe internal trial")
  }
})
