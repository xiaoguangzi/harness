#!/usr/bin/env node
// Probe how the current Harness build behaves on every P0 Office fixture.
//
// Starts `target/debug/harness --desktop` against a temp HOME/project, then for
// each fixture in tests/fixtures/office-p0/manifest.json records:
//   open (GET /documents?path=)      status, error code, blocks, editable counts
//   text (files/content&mode=text)   status, x-office-mode, bytes, preview
//   slides (mode=slides, pptx only)  status, pages, findings, complex, protected
//   default (files/content)          status, file type, bytes (LibreOffice copy)
//   inspect route (if the binary has it)  status + body preview
//
//   node scripts/office-p0/probe-behavior.mjs [--out path] [--only baseline]
// Output: docs/office-p0/generated/fixture-behavior.json (never modifies fixtures).

import { spawn } from "node:child_process"
import { createHash } from "node:crypto"
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { basename, dirname, join, relative, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const FIXTURES = join(ROOT, "tests/fixtures/office-p0")
const BIN = process.env.HARNESS_BIN || join(ROOT, "target/debug/harness")
const args = process.argv.slice(2)
const arg = (name, fallback) => { const at = args.indexOf(name); return at >= 0 && args[at + 1] ? args[at + 1] : fallback }
const OUT = resolve(arg("--out", join(ROOT, "docs/office-p0/generated/fixture-behavior.json")))
const ONLY = arg("--only", null)

const H = token => ({ Origin: "app://harness", Authorization: "Bearer " + token, "X-Harness": "1", "Content-Type": "application/json" })
const round = ms => Math.round(ms * 10) / 10

function startHarness(workdir, home) {
  return new Promise((resolveStart, reject) => {
    // Drop HARNESS_DESKTOP_PARENT_PID inherited from a desktop-launched shell:
    // the server exits when getppid() no longer matches it (crates/server/src/web/mod.rs:62).
    const env = { ...process.env, HOME: home, PATH: process.env.PATH || "", SHELL: "/bin/bash" }
    delete env.HARNESS_DESKTOP_PARENT_PID; delete env.HARNESS_SETTINGS; delete env.HARNESS_WORKSPACE
    const child = spawn(BIN, ["--desktop"], { cwd: workdir, env, stdio: ["ignore", "pipe", "pipe"] })
    let out = "", err = ""
    const timer = setTimeout(() => { child.kill("SIGKILL"); reject(new Error("harness handshake timeout: " + err.slice(-300))) }, 20000)
    child.stdout.on("data", chunk => {
      out += chunk
      const line = out.split("\n").find(l => l.trim().startsWith("{"))
      if (line) { clearTimeout(timer); resolveStart({ child, handshake: JSON.parse(line) }) }
    })
    child.stderr.on("data", chunk => { err += chunk })
    child.on("exit", code => { clearTimeout(timer); reject(new Error(`harness exited early (${code}): ${err.slice(-300)}`)) })
  })
}

async function request(base, token, path, init) {
  const t0 = performance.now()
  const response = await fetch(base + path, { ...init, headers: { ...H(token), ...(init?.headers || {}) } })
  const bytes = new Uint8Array(await response.arrayBuffer())
  let json = null
  try { json = JSON.parse(new TextDecoder().decode(bytes)) } catch { /* binary or plain text */ }
  return {
    ms: round(performance.now() - t0), status: response.status, len: bytes.length, json,
    mime: (response.headers.get("content-type") || "").split(";")[0],
    officeMode: response.headers.get("x-office-mode"), fileType: response.headers.get("x-file-type"),
    text: json ? null : new TextDecoder().decode(bytes.slice(0, 400)),
  }
}

function summarizeOpen(r) {
  if (!r.json) return { status: r.status, ms: r.ms, error: r.text?.slice(0, 200) || "non-json" }
  if (r.status !== 200) return { status: r.status, ms: r.ms, code: r.json.code, error: r.json.error }
  const blocks = r.json.blocks || []
  const byEditable = { editable: 0, readonly: 0 }
  for (const b of blocks) byEditable[b.editable ? "editable" : "readonly"]++
  const flags = {
    protected_sheets: [...new Set(blocks.filter(b => b.sheet_protected).map(b => b.sheet ?? String(b.sheet_index)))],
    sheets: [...new Set(blocks.map(b => b.sheet ?? String(b.sheet_index)).filter(Boolean))],
    slides: [...new Set(blocks.map(b => b.slide).filter(Boolean))],
    tables: [...new Set(blocks.filter(b => b.table_ref).map(b => b.table_ref.table))],
    formulas: blocks.filter(b => b.formula).length,
  }
  return {
    status: r.status, ms: r.ms, format: r.json.format, doc_id: r.json.doc_id,
    read_only: r.json.read_only, backend: r.json.backend, read_only_reason: r.json.read_only_reason ?? null,
    blocks: blocks.length, ...byEditable, ...flags,
    sample_blocks: blocks.slice(0, 4).map(b => ({ label: b.label, text: (b.text || "").slice(0, 40), editable: b.editable, cell: b.cell, slide: b.slide, shape_id: b.shape_id, block_id: b.block_id })),
  }
}

function summarizeSlides(r) {
  if (r.status !== 200 || !Array.isArray(r.json)) return { status: r.status, ms: r.ms, error: r.json?.error || r.text?.slice(0, 120) }
  const slides = r.json
  const findings = slides.flatMap(s => (s.findings || []).map(f => f.code))
  const nodes = slides.flatMap(s => s.nodes || [])
  return {
    status: r.status, ms: r.ms, pages: slides.length,
    complex_pages: slides.filter(s => s.complex).length,
    findings, nodes: nodes.length,
    protected_text_nodes: nodes.filter(n => n.protectedText).length,
    editable_nodes_with_id: nodes.filter(n => n.id != null).length,
  }
}

async function probeFixture(base, token, workspaceId, root, entry) {
  const targetRel = `probe/${entry.path}`
  const targetAbs = join(root, targetRel)
  mkdirSync(dirname(targetAbs), { recursive: true })
  cpSync(join(FIXTURES, entry.path), targetAbs)
  const q = encodeURIComponent(targetRel)
  const client = "p0-probe"
  const out = { path: entry.path, format: entry.format, category: entry.category }
  const open = await request(base, token, `/api/workspaces/${workspaceId}/documents?path=${q}&client_id=${client}`)
  out.open = summarizeOpen(open)
  const inspectPath = await request(base, token, `/api/workspaces/${workspaceId}/documents/inspect?path=${q}`)
  out.inspect_path = inspectPath.status === 200 && inspectPath.json
    ? { status: 200, keys: Object.keys(inspectPath.json), backend: inspectPath.json.backend, read_only: inspectPath.json.read_only, read_only_reason: inspectPath.json.read_only_reason ?? null, capabilities: inspectPath.json.capabilities ?? null }
    : { status: inspectPath.status, error: inspectPath.json?.error || null }
  if (open.status === 200 && open.json?.doc_id) {
    const inspectDoc = await request(base, token, `/api/workspaces/${workspaceId}/documents/${open.json.doc_id}/inspect`, { method: "POST", body: "{}" })
    out.inspect_doc = inspectDoc.status === 200 && inspectDoc.json ? { status: 200, keys: Object.keys(inspectDoc.json) } : { status: inspectDoc.status, error: inspectDoc.json?.error || null }
  }
  const text = await request(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}&mode=text`)
  out.text = { status: text.status, ms: text.ms, len: text.len, officeMode: text.officeMode, preview: text.json ? null : (text.text || "").slice(0, 200) }
  if (entry.format === "pptx") {
    const slides = await request(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}&mode=slides`)
    out.slides = summarizeSlides(slides)
  }
  const def = await request(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}`)
  out.default_content = {
    status: def.status, ms: def.ms, len: def.len, mime: def.mime, officeMode: def.officeMode, fileType: def.fileType,
    error: def.status !== 200 ? (def.json?.error || def.text?.slice(0, 120)) : null,
  }
  if (open.status === 200 && open.json?.doc_id) {
    await request(base, token, `/api/workspaces/${workspaceId}/documents/${open.json.doc_id}/close`, { method: "POST", body: "{}" })
  }
  return out
}

async function main() {
  if (!existsSync(BIN)) throw new Error(`missing harness binary: ${BIN}`)
  const manifest = JSON.parse(readFileSync(join(FIXTURES, "manifest.json"), "utf8"))
  const selected = manifest.files.filter(f => !ONLY || f.category === ONLY || f.path.startsWith(ONLY + "/"))
  const work = mkdtempSync(join(tmpdir(), "harness-office-p0-probe-"))
  const home = join(work, "home"), project = join(work, "project")
  mkdirSync(home); mkdirSync(project)
  const { child, handshake } = await startHarness(project, home)
  const results = []
  for (const entry of selected) {
    try { results.push(await probeFixture(handshake.url, handshake.token, handshake.workspace_id, project, entry)) }
    catch (error) { results.push({ path: entry.path, error: String(error?.message || error) }) }
  }
  child.kill("SIGTERM")
  await new Promise(r => { const t = setTimeout(r, 2000); child.once("exit", () => { clearTimeout(t); r() }) })
  rmSync(work, { recursive: true, force: true })
  const report = {
    schema: "harness-office-p0-behavior/1",
    generated_by: "node scripts/office-p0/probe-behavior.mjs",
    generated_at: new Date().toISOString(),
    harness_binary: {
      path: relative(ROOT, BIN), bytes: statSync(BIN).size, modified: statSync(BIN).mtime.toISOString(),
      sha256: createHash("sha256").update(readFileSync(BIN)).digest("hex"),
    },
    note: "Live HTTP behavior against the built binary; binary may predate P1 source edits. Times are single cold-ish requests, not benchmark samples (see performance-baseline.json).",
    fixtures: results,
  }
  mkdirSync(dirname(OUT), { recursive: true })
  writeFileSync(OUT, JSON.stringify(report, null, 2) + "\n")
  console.log(`wrote ${relative(ROOT, OUT)} (${results.length} fixtures, binary ${report.harness_binary.sha256.slice(0, 12)})`)
  for (const r of results) {
    const o = r.open || {}
    console.log(`${r.path}: open ${o.status}${o.code ? " " + o.code : ""} blocks=${o.blocks ?? "-"} readonly=${o.read_only ?? "-"} text=${r.text?.status} default=${r.default_content?.status}${r.slides ? ` slides=${r.slides.status}/${r.slides.pages ?? "-"}` : ""}`)
  }
}

main().catch(error => { console.error(error); process.exit(1) })
