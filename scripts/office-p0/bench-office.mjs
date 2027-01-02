#!/usr/bin/env node
// Office P0 targeted baseline benchmark.
//
// Starts the local desktop API (`target/debug/harness --desktop`) against a
// temporary HOME and temporary project copy, then measures only the Office
// document endpoints: open, first paint (slides JSON / PDF / text), one edit
// op, save and reopen. It never runs the full test suite or the Electron app.
//
//   node scripts/office-p0/bench-office.mjs [--iterations 3] [--out path]
//
// Default output: docs/office-p0/generated/performance-baseline.json

import { spawn } from "node:child_process"
import { createHash } from "node:crypto"
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { basename, dirname, extname, join, relative, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const FIXTURES = join(ROOT, "tests/fixtures/office-p0")
const BIN = process.env.HARNESS_BIN || join(ROOT, "target/debug/harness")
const DEFAULT_OUT = join(ROOT, "docs/office-p0/generated/performance-baseline.json")

const args = process.argv.slice(2)
const argValue = (name, fallback) => {
  const at = args.indexOf(name)
  return at >= 0 && args[at + 1] ? args[at + 1] : fallback
}
const ITERATIONS = Math.max(1, Number(argValue("--iterations", "3")))
const OUT = resolve(argValue("--out", DEFAULT_OUT))

const H = token => ({
  Origin: "app://harness",
  Authorization: "Bearer " + token,
  "X-Harness": "1",
  "Content-Type": "application/json",
})

const now = () => performance.now()
const round = ms => Math.round(ms * 10) / 10

function stats(values) {
  const clean = values.filter(v => typeof v === "number" && Number.isFinite(v))
  if (!clean.length) return null
  const sorted = [...clean].sort((a, b) => a - b)
  const pick = p => sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1))]
  const med = sorted.length % 2 ? sorted[(sorted.length - 1) / 2] : (sorted[sorted.length / 2 - 1] + sorted[sorted.length / 2]) / 2
  return {
    n: sorted.length, min: round(sorted[0]), median: round(med), p95: round(pick(0.95)), max: round(sorted.at(-1)),
    samples: sorted.map(round),
  }
}

function startHarness(workdir, home) {
  return new Promise((resolveStart, reject) => {
    // A desktop-launched shell exports HARNESS_DESKTOP_PARENT_PID; the server
    // exits as soon as getppid() differs from it (crates/server/src/web/mod.rs:62),
    // so an inherited value would make this standalone --desktop exit immediately.
    const env = { ...process.env, HOME: home, PATH: process.env.PATH || "", SHELL: "/bin/bash" }
    delete env.HARNESS_DESKTOP_PARENT_PID
    delete env.HARNESS_SETTINGS
    delete env.HARNESS_WORKSPACE
    const child = spawn(BIN, ["--desktop"], { cwd: workdir, env, stdio: ["ignore", "pipe", "pipe"] })
    let out = "", err = ""
    const timer = setTimeout(() => { child.kill("SIGKILL"); reject(new Error("harness --desktop handshake timeout: " + err.slice(-400))) }, 20000)
    child.stdout.on("data", chunk => {
      out += chunk
      const line = out.split("\n").find(l => l.trim().startsWith("{"))
      if (line) {
        try {
          const hs = JSON.parse(line)
          clearTimeout(timer)
          resolveStart({ child, handshake: hs })
        } catch { /* wait for more */ }
      }
    })
    child.stderr.on("data", chunk => { err += chunk })
    child.on("exit", code => { clearTimeout(timer); reject(new Error(`harness --desktop exited early (${code}): ${err.slice(-400)}`)) })
  })
}

async function api(base, token, path, init) {
  const t0 = now()
  const response = await fetch(base + path, { ...init, headers: { ...H(token), ...(init?.headers || {}) } })
  const bytes = new Uint8Array(await response.arrayBuffer())
  const ms = now() - t0
  let json = null
  try { json = JSON.parse(new TextDecoder().decode(bytes)) } catch { /* binary */ }
  return {
    ms, status: response.status, len: bytes.length, mime: response.headers.get("content-type") || "",
    officeMode: response.headers.get("x-office-mode"), fileType: response.headers.get("x-file-type"), json, bytes,
  }
}

function probeFixtures() {
  return [
    { id: "baseline-pptx", path: "baseline/青禾图书馆延时开放试点.pptx", kind: "pptx", edit: "pptx" },
    { id: "baseline-xlsx", path: "baseline/青禾试点.xlsx", kind: "xlsx", edit: "xlsx" },
    { id: "baseline-docx", path: "baseline/青禾试点.docx", kind: "docx", edit: "docx" },
    { id: "blank-pptx", path: "blank/pptx/blank.pptx", kind: "pptx", edit: null },
    { id: "blank-xlsx", path: "blank/xlsx/blank.xlsx", kind: "xlsx", edit: null },
    { id: "blank-docx", path: "blank/docx/blank.docx", kind: "docx", edit: null },
    { id: "edge-pptx-complex", path: "edge/pptx/complex-text.pptx", kind: "pptx", edit: null },
    { id: "edge-xlsx-protected", path: "edge/xlsx/unicode-protected-formulas.xlsx", kind: "xlsx", edit: null },
    { id: "edge-docx-hyperlink", path: "edge/docx/hyperlink-and-breaks.docx", kind: "docx", edit: null },
  ]
}

// Pick a representative edit for the first benchmark iteration from blocks.
function buildOp(spec, snapshot, seq) {
  const blocks = snapshot.blocks || []
  const editable = blocks.filter(b => b.editable)
  if (spec.edit === "pptx") {
    const block = editable.find(b => b.shape_id != null && b.slide != null)
    if (!block) return null
    return {
      op_id: `p0-${spec.id}-${seq}`, base_revision: snapshot.view_revision, kind: "set_shape_text",
      slide: block.slide, shape_id: block.shape_id, text: (block.text || "") + "（P0 基准）",
      expect: { kind: "set_shape_text", shape_id: block.shape_id, text: (block.text || "") + "（P0 基准）" },
    }
  }
  if (spec.edit === "xlsx") {
    const block = editable.find(b => b.cell && b.sheet && !b.formula && !b.sheet_protected && b.text !== "")
      || editable.find(b => b.cell && b.sheet_index != null && !b.formula)
    if (!block) return null
    const sheet = block.sheet ?? block.sheet_index
    const value = typeof block.text === "string" && block.text !== "" ? block.text + " P0" : 42
    const cell = block.cell
    return {
      op_id: `p0-${spec.id}-${seq}`, base_revision: snapshot.view_revision, kind: "set_cell",
      sheet, cell, value,
      expect: { kind: "set_cell", cell, value, sheet },
    }
  }
  if (spec.edit === "docx") {
    const block = editable.find(b => b.block_id && !b.table_ref)
      || editable.find(b => b.block_id)
    if (!block) return null
    const text = `P0 性能基准段落 ${seq}`
    return {
      op_id: `p0-${spec.id}-${seq}`, base_revision: snapshot.view_revision, kind: "insert_paragraph",
      after_block_id: block.block_id, text,
      expect: { kind: "insert_paragraph", text },
    }
  }
  return null
}

async function runIteration(base, token, workspaceId, spec, iteration, workRoot) {
  const result = { iteration, steps: {}, errors: [] }
  const targetRel = `bench-${spec.id}-${iteration}/${basename(spec.path)}`
  const targetAbs = join(workRoot, targetRel)
  mkdirSync(dirname(targetAbs), { recursive: true })
  cpSync(join(FIXTURES, spec.path), targetAbs)
  const q = encodeURIComponent(targetRel)
  const client = "p0-bench-" + iteration
  const step = async (name, fn) => {
    try { const out = await fn(); result.steps[name] = out; return out }
    catch (error) { result.errors.push({ step: name, error: String(error?.message || error) }); return null }
  }

  // 1. open document session
  const opened = await step("open", async () => {
    const r = await api(base, token, `/api/workspaces/${workspaceId}/documents?path=${q}&client_id=${client}`)
    if (r.status !== 200) throw new Error(`open ${r.status} ${JSON.stringify(r.json).slice(0, 200)}`)
    return { ms: r.ms, status: r.status, doc_id: r.json.doc_id, blocks: r.json.blocks?.length ?? 0, read_only: r.json.read_only, backend: r.json.backend, view_revision: r.json.view_revision }
  })
  if (!opened) return result

  // 2. first paint: slides JSON for pptx (canvas) + pdf/text; PDF for xlsx/docx + text mode
  await step("preview", async () => {
    const out = {}
    const first = spec.kind === "pptx" ? "slides" : "default"
    const r1 = await api(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}${spec.kind === "pptx" ? "&mode=slides" : ""}`)
    out[first === "slides" ? "slides" : "pdf"] = { ms: r1.ms, status: r1.status, len: r1.len, mime: r1.mime.slice(0, 40), officeMode: r1.officeMode, fileType: r1.fileType }
    const r2 = await api(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}&mode=text`)
    out.text = { ms: r2.ms, status: r2.status, len: r2.len, officeMode: r2.officeMode }
    if (spec.kind === "pptx") {
      const r3 = await api(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}&mode=pdf`)
      out.pdf = { ms: r3.ms, status: r3.status, len: r3.len, fileType: r3.fileType }
    }
    return out
  })

  // 3. apply one edit
  let op = null
  if (spec.edit) {
    await step("edit", async () => {
      const snapshot = await api(base, token, `/api/workspaces/${workspaceId}/documents?path=${q}&client_id=${client}`)
      if (snapshot.status !== 200) throw new Error(`snapshot ${snapshot.status}`)
      op = buildOp(spec, snapshot.json, iteration)
      if (!op) throw new Error("no editable target found")
      const { expect, ...wire } = op
      const r = await api(base, token, `/api/workspaces/${workspaceId}/documents/${opened.doc_id}/ops`, {
        method: "POST", body: JSON.stringify({ ops: [wire], client_id: client }),
      })
      if (r.status !== 200) throw new Error(`ops ${r.status} ${JSON.stringify(r.json).slice(0, 240)}`)
      return { ms: r.ms, status: r.status, kind: op.kind, dirty: r.json.dirty, view_revision: r.json.view_revision, target: expect }
    })
  }

  // 4. save
  const saved = await step("save", async () => {
    const r = await api(base, token, `/api/workspaces/${workspaceId}/documents/${opened.doc_id}/save`, {
      method: "POST", body: JSON.stringify({ client_id: client }),
    })
    if (r.status !== 200) throw new Error(`save ${r.status} ${JSON.stringify(r.json).slice(0, 240)}`)
    return { ms: r.ms, status: r.status, disk_revision: r.json.disk_revision, bytes: existsSync(targetAbs) ? statSync(targetAbs).size : null }
  })

  // 5. reopen (close then open) and check the edit persisted
  await step("reopen", async () => {
    await api(base, token, `/api/workspaces/${workspaceId}/documents/${opened.doc_id}/close`, { method: "POST", body: "{}" })
    const r = await api(base, token, `/api/workspaces/${workspaceId}/documents?path=${q}&client_id=${client}-reopen`)
    if (r.status !== 200) throw new Error(`reopen ${r.status} ${JSON.stringify(r.json).slice(0, 200)}`)
    let persisted = null
    if (op) {
      const blocks = r.json.blocks || []
      const expect = op.expect
      if (expect.kind === "set_shape_text")
        persisted = blocks.some(b => b.shape_id === expect.shape_id && b.text === expect.text)
      else if (expect.kind === "insert_paragraph")
        persisted = blocks.some(b => b.text === expect.text)
      else if (expect.kind === "set_cell")
        persisted = blocks.some(b => b.cell === expect.cell && String(b.text) === (typeof expect.value === "string" ? expect.value : String(expect.value)))
    }
    const out = { ms: r.ms, status: r.status, blocks: r.json.blocks?.length ?? 0, persisted }
    await api(base, token, `/api/workspaces/${workspaceId}/documents/${r.json.doc_id}/close`, { method: "POST", body: "{}" })
    return out
  })

  // 6. content after reopen (text readable)
  await step("post_save_text", async () => {
    const r = await api(base, token, `/api/workspaces/${workspaceId}/files/content?path=${q}&mode=text`)
    return { ms: r.ms, status: r.status, len: r.len }
  })
  return result
}

async function main() {
  if (!existsSync(BIN)) throw new Error(`harness binary not found at ${BIN}; run cargo build -p harness first`)
  const workRoot = mkdtempSync(join(tmpdir(), "harness-office-p0-bench-"))
  const home = join(workRoot, "home")
  const project = join(workRoot, "project")
  mkdirSync(home)
  mkdirSync(project)
  const started = await startHarness(project, home)
  const { child, handshake } = started
  const base = handshake.url
  const token = handshake.token
  const workspaceId = handshake.workspace_id
  const report = {
    schema: "harness-office-p0-performance/1",
    generated_by: "node scripts/office-p0/bench-office.mjs",
    generated_at: new Date().toISOString(),
    methodology: "HTTP API against local harness --desktop with temp HOME/project; each iteration copies the fixture fresh, runs open -> preview -> edit -> save -> close -> reopen -> text. Per-iteration latency includes only the measured request, not process startup. Medians are warm; first_iteration.* keeps the cold numbers (LibreOffice/Node first call, temp dir creation). No desktop/Electron UI and no full test suite is run.",
    iterations_per_case: ITERATIONS,
    harness_binary: {
      path: relative(ROOT, BIN),
      bytes: statSync(BIN).size,
      modified: statSync(BIN).mtime.toISOString(),
      sha256: createHash("sha256").update(readFileSync(BIN)).digest("hex"),
    },
    environment: {
      platform: process.platform, arch: process.arch, node: process.version,
      cwd: ROOT, harness_source_note: "binary built from working tree with uncommitted Office code (see git status in acceptance.md)",
    },
    cases: {},
  }
  for (const spec of probeFixtures()) {
    const runs = []
    for (let i = 1; i <= ITERATIONS; i++) runs.push(await runIteration(base, token, workspaceId, spec, i, project))
    const aggregate = { iterations: runs.length, steps: {}, errors: runs.flatMap(r => r.errors.map(e => ({ iteration: r.iteration, ...e }))) }
    const collect = (stepName, field) => stats(runs.flatMap(r => {
      const s = r.steps[stepName]
      if (!s) return []
      if (field) return typeof s[field] === "number" ? [s[field]] : []
      return typeof s.ms === "number" ? [s.ms] : []
    }))
    for (const name of ["open", "save", "reopen", "post_save_text", "edit"]) {
      const aggregateMs = collect(name)
      if (aggregateMs) aggregate.steps[name] = aggregateMs
    }
    const previewRuns = runs.flatMap(r => {
      const p = r.steps.preview
      if (!p) return []
      return [{ slides: p.slides, pdf: p.pdf, text: p.text }]
    })
    const preview = {}
    for (const key of ["slides", "pdf", "text"]) {
      const series = stats(previewRuns.map(p => p[key]?.ms))
      if (series) preview[key] = { ...series, statuses: [...new Set(previewRuns.map(p => p[key]?.status))], bytes: [...new Set(previewRuns.map(p => p[key]?.len))] }
    }
    aggregate.preview = preview
    // First iteration includes cold starts (LibreOffice/Node/temp dirs); medians above are warm.
    const first = runs[0]
    const ms = value => typeof value === "number" ? round(value) : null
    aggregate.first_iteration = {
      open: ms(first?.steps.open?.ms),
      preview: { slides: ms(first?.steps.preview?.slides?.ms), pdf: ms(first?.steps.preview?.pdf?.ms), text: ms(first?.steps.preview?.text?.ms) },
      edit: ms(first?.steps.edit?.ms),
      save: ms(first?.steps.save?.ms),
      reopen: ms(first?.steps.reopen?.ms),
    }
    const persisted = runs.map(r => r.steps.reopen?.persisted ?? null)
    aggregate.edit_persisted_after_reopen = persisted.every(v => v === true) ? true : persisted.every(v => v === null) ? null : persisted
    aggregate.runs = runs
    report.cases[spec.id] = { fixture: spec.path, kind: spec.kind, edit: spec.edit, ...aggregate }
  }
  child.kill("SIGTERM")
  try { await new Promise(r => { const t = setTimeout(r, 3000); child.once("exit", () => { clearTimeout(t); r() }) }) } catch { /* ignore */ }
  rmSync(workRoot, { recursive: true, force: true })
  mkdirSync(dirname(OUT), { recursive: true })
  writeFileSync(OUT, JSON.stringify(report, null, 2) + "\n")
  const summary = Object.fromEntries(Object.entries(report.cases).map(([id, c]) => [id, {
    open: c.steps.open?.median, preview_slides: c.preview?.slides?.median, preview_pdf: c.preview?.pdf?.median,
    edit: c.steps.edit?.median, save: c.steps.save?.median, reopen: c.steps.reopen?.median,
    persisted: c.edit_persisted_after_reopen, errors: c.errors.length,
  }]))
  console.log(JSON.stringify({ out: relative(ROOT, OUT), iterations: ITERATIONS, summary }, null, 2))
}

main().catch(error => { console.error(error); process.exit(1) })
