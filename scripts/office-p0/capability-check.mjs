#!/usr/bin/env node
// Validate docs/office-p0/capabilities.json against the working tree:
//  - schema shape (formats x operations, status legend, required keys)
//  - every ui_copy entry names a real file that contains the quoted label.
//    The recorded `line` is where it was found at review time; P1 is editing
//    some of those files concurrently, so a moved line is a warning (or an
//    error with --strict-lines), a missing label is always an error.
//  - every `ref` file:line points inside an existing file.
//
//   node scripts/office-p0/capability-check.mjs [--file path] [--strict-lines]

import { existsSync, readFileSync } from "node:fs"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
const args = process.argv.slice(2)
const at = args.indexOf("--file")
const FILE = resolve(at >= 0 && args[at + 1] ? args[at + 1] : join(ROOT, "docs/office-p0/capabilities.json"))
const STRICT_LINES = args.includes("--strict-lines")

export const REQUIRED_OPS = ["inspect", "read", "preview", "edit", "writeback", "audit"]
export const REQUIRED_FORMATS = ["pptx", "xlsx", "docx"]

export function checkCapabilities(file = FILE, { strictLines = STRICT_LINES } = {}) {
  const errors = []
  const warnings = []
  const caps = JSON.parse(readFileSync(file, "utf8"))
  if (caps.schema !== "harness-office-p0-capabilities/1") errors.push(`unexpected schema: ${caps.schema}`)
  const legend = new Set(Object.keys(caps.status_legend || {}))
  for (const format of REQUIRED_FORMATS) {
    const entry = caps.formats?.[format]
    if (!entry) { errors.push(`missing format ${format}`); continue }
    for (const op of REQUIRED_OPS) {
      const cell = entry.operations?.[op]
      if (!cell) { errors.push(`${format}.${op} missing`); continue }
      if (!legend.has(cell.status)) errors.push(`${format}.${op} has unknown status ${cell.status}`)
      if (!cell.backend) errors.push(`${format}.${op} missing backend`)
      if (!cell.entry) errors.push(`${format}.${op} missing entry`)
    }
    if (!Array.isArray(entry.unsupported) || !entry.unsupported.length) errors.push(`${format}.unsupported missing entries`)
    if (!Array.isArray(entry.read_only_reasons)) errors.push(`${format}.read_only_reasons missing`)
    if (!Array.isArray(entry.ui_copy) || !entry.ui_copy.length) errors.push(`${format}.ui_copy missing`)
  }
  let copyChecked = 0, moved = 0
  for (const [format, entry] of Object.entries(caps.formats || {})) {
    for (const item of entry.ui_copy || []) {
      copyChecked++
      const full = join(ROOT, item.file)
      if (!existsSync(full)) { errors.push(`${format} ui_copy file missing: ${item.file}`); continue }
      const lines = readFileSync(full, "utf8").split("\n")
      if (typeof item.line === "number" && lines[item.line - 1]?.includes(item.text)) continue // still where recorded
      // Short labels such as "只读" appear many times; pick the nearest match to the recorded line.
      const matches = lines.map((line, index) => line.includes(item.text) ? index + 1 : 0).filter(Boolean)
      if (!matches.length) { errors.push(`${format} ui_copy text not found in ${item.file}: "${item.text}"`); continue }
      const found = matches.reduce((best, n) => Math.abs(n - item.line) < Math.abs(best - item.line) ? n : best, matches[0])
      moved++
      const message = `${format} ui_copy moved: "${item.text}" recorded at ${item.file}:${item.line}, now ${found}`
      if (strictLines) errors.push(message); else warnings.push(message)
      item.line = found // keep the returned object aligned with the tree
    }
  }
  const refPattern = /((?:crates|apps|tools|packages|skills|tests)\/[\w./-]+):(\d+)(?:-(\d+))?/g
  let refsChecked = 0
  for (const match of readFileSync(file, "utf8").matchAll(refPattern)) {
    refsChecked++
    const full = join(ROOT, match[1])
    if (!existsSync(full)) { errors.push(`ref file missing: ${match[1]}`); continue }
    const count = readFileSync(full, "utf8").split("\n").length
    for (const n of [match[2], match[3]].filter(Boolean)) {
      if (Number(n) < 1) errors.push(`ref out of range: ${match[1]}:${n}`)
      else if (Number(n) > count) warnings.push(`ref line drifted past EOF: ${match[1]}:${n} (file has ${count} lines)`)
    }
  }
  return { errors, warnings, copyChecked, refsChecked, moved, caps }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { errors, warnings, copyChecked, refsChecked, moved, caps } = checkCapabilities()
  for (const w of warnings) console.warn("capability-check warning: " + w)
  if (errors.length) {
    for (const e of errors) console.error("capability-check: " + e)
    process.exit(1)
  }
  console.log(`capabilities ok: formats=${Object.keys(caps.formats).join(",")} ui_copy=${copyChecked} refs=${refsChecked} moved_lines=${moved}`)
}
