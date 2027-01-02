#!/usr/bin/env node
// Build the Office P0 build/dependency manifest (slides / sheets / docs).
//
// Reads only local files: repository sources, locked npm lockfiles, and the
// managed Office runtime under ~/.harness/office. No network access. Re-run:
//   node scripts/office-p0/build-manifest.mjs [--out path]
// Default output: docs/office-p0/generated/build-and-dependencies.json

import { createHash } from "node:crypto"
import { execFileSync } from "node:child_process"
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs"
import { homedir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..")
export const GENOFFICE_COMMIT = "690a9710a6edd97536476c8cb89598fdbc6caa80"
export const DEFAULT_OUT = join(ROOT, "docs/office-p0/generated/build-and-dependencies.json")

const sha256 = path => createHash("sha256").update(readFileSync(path)).digest("hex")
const fileInfo = (path, extra = {}) => {
  if (!existsSync(path)) return { path, exists: false, ...extra }
  return { path, exists: true, bytes: statSync(path).size, sha256: sha256(path), ...extra }
}
export function fileDigest(path) {
  return existsSync(path) ? { bytes: statSync(path).size, sha256: sha256(path) } : null
}

let cachedVersion = new Map()
function commandVersion(cmd, args) {
  const key = cmd + " " + args.join(" ")
  if (cachedVersion.has(key)) return cachedVersion.get(key)
  let version = null
  try {
    const out = execFileSync(cmd, args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], timeout: 15000 })
    version = (out.split("\n").find(l => l.trim()) || "").trim() || null
  } catch { /* unavailable */ }
  cachedVersion.set(key, version)
  return version
}

function readJson(path) {
  try { return JSON.parse(readFileSync(path, "utf8")) } catch { return null }
}

/** Summarize an npm lockfile v3 without contacting the registry. */
export function summarizeNpmLock(path) {
  const lock = readJson(path)
  if (!lock || !lock.packages) return { path, exists: existsSync(path), available: false }
  const licenses = {}
  const sources = new Set()
  const packages = []
  for (const [key, entry] of Object.entries(lock.packages)) {
    if (!key || !entry || entry.link) continue
    const name = key.replace(/^.*node_modules\//, "")
    const license = entry.license || (typeof entry.licenses === "string" ? entry.licenses : null) || "UNKNOWN"
    licenses[license] = (licenses[license] || 0) + 1
    if (entry.resolved) {
      try { const u = new URL(entry.resolved); sources.add(u.origin + "/" + u.pathname.split("/")[1]) } catch { sources.add(entry.resolved) }
    }
    packages.push({ name, version: entry.version || null, license, resolved: entry.resolved || null })
  }
  packages.sort((a, b) => a.name.localeCompare(b.name))
  return {
    path,
    exists: true,
    lockfileVersion: lock.lockfileVersion ?? null,
    package_count: packages.length,
    sources: [...sources].sort(),
    private_or_non_npm_sources: packages.filter(p => p.resolved && !p.resolved.startsWith("https://registry.npmjs.org/")).map(p => `${p.name}@${p.version}`),
    license_summary: Object.fromEntries(Object.entries(licenses).sort()),
    packages,
  }
}

function parseDistMetadata(dir) {
  const meta = {}
  for (const entry of readdirSync(dir)) {
    if (!entry.endsWith(".dist-info")) continue
    try {
      const text = readFileSync(join(dir, entry, "METADATA"), "utf8")
      const name = (text.match(/^Name: (.+)$/m) || [])[1]
      const version = (text.match(/^Version: (.+)$/m) || [])[1]
      if (!name || !version) continue
      const expression = (text.match(/^License-Expression: (.+)$/m) || [])[1]?.trim()
      const rawLicense = (text.match(/^License: (.+)$/m) || [])[1]?.trim() || ""
      const classifiers = [...text.matchAll(/^Classifier: License :: OSI Approved :: (.+)$/gm)].map(m => m[1].trim())
      const license = expression
        || (rawLicense && rawLicense.length <= 80 && !/UNKNOWN/i.test(rawLicense) && !/^license agreement for /i.test(rawLicense) ? rawLicense : null)
        || classifiers.at(-1)
        || (text.includes("License-File:") ? "see METADATA (License-File present)" : "UNKNOWN")
      meta[name.toLowerCase().replace(/[_.]+/g, "-")] = { name: name.toLowerCase(), version, license }
    } catch { /* skip unreadable metadata */ }
  }
  return meta
}

/** Static facts extracted from runtime.rs so the manifest tracks the source. */
function readRuntimeSource() {
  const path = join(ROOT, "crates/core/src/tools/office_author/runtime.rs")
  const source = readFileSync(path, "utf8")
  const list = name => {
    const match = new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`).exec(source)
    return match ? [...match[1].matchAll(/"([^"]+)"/g)].map(m => m[1]) : []
  }
  const array = name => {
    const match = new RegExp(`const ${name}: &\\[\\(&str, &str\\)\\] = &\\[([\\s\\S]*?)\\n\\];`).exec(source)
    if (!match) return []
    return [...match[1].matchAll(/\(\s*"([^"]+)",\s*include_str!\("([^"]+)"\)/g)].map(m => ({ name: m[1], include: m[2] }))
  }
  const line = pattern => (source.match(pattern) || [])[1] || null
  return {
    path: "crates/core/src/tools/office_author/runtime.rs",
    file_sha256: sha256(path),
    kit_files: array("KIT_FILES"),
    python_packages: list("PYTHON_PACKAGES"),
    node_packages: list("NODE_PACKAGES"),
    preview_slides: {
      node_max_old_space_mb: Number(line(/"--max-old-space-size=(\d+)"/)) || null,
      timeout_seconds: Number(line(/Duration::from_secs\((\d+)\), child\.wait_with_output/)) || null,
      concurrency_note: /preview_slides/.test(source) ? "short-lived per-request Node subprocess; see runtime.rs for the semaphore" : null,
    },
    max_runtime_bytes: Number(line(/const MAX_RUNTIME_BYTES: usize = (\d+) \* 1024 \* 1024/)) * 1024 * 1024 || null,
  }
}

export function buildManifest() {
  const kitDir = join(ROOT, "crates/core/src/tools/office_author/kit/harness_office")
  const toolsDir = join(ROOT, "tools/pptx")
  const officeHome = join(homedir(), ".harness/office")
  const venvSite = join(officeHome, "venv/lib")
  const runtime = readRuntimeSource()

  // Resolve the managed Python site-packages across Python minor versions.
  let sitePackages = null
  if (existsSync(venvSite)) {
    for (const version of readdirSync(venvSite).sort().reverse()) {
      const candidate = join(venvSite, version, "site-packages")
      if (existsSync(candidate) && readdirSync(candidate).some(n => n.endsWith(".dist-info"))) { sitePackages = candidate; break }
    }
  }
  const distMeta = sitePackages ? parseDistMetadata(sitePackages) : {}
  const runtimePython = runtime.python_packages.map(pkg => {
    const key = pkg.toLowerCase().replace(/[_.]+/g, "-")
    return { import_name: pkg, ...(distMeta[key] || { version: null, license: null, installed: false }) }
  })

  const officeNodeDir = join(officeHome, "node")
  const officeNodePkgs = runtime.node_packages.map(name => {
    const pkg = readJson(join(officeNodeDir, "node_modules", name, "package.json"))
    return { name, version: pkg?.version ?? null, license: pkg?.license ?? null, installed: !!pkg }
  })

  const bundle = fileInfo(join(kitDir, "genoffice.cjs"))
  const notice = fileInfo(join(kitDir, "genoffice.NOTICE"))
  const slidesAdapter = fileInfo(join(kitDir, "slides.cjs"))
  const bannerMatch = bundle.exists ? readFileSync(join(kitDir, "genoffice.cjs"), "utf8").slice(0, 400).match(/GenOffice ([0-9a-f]{40})/) : null
  const pptxLock = summarizeNpmLock(join(toolsDir, "package-lock.json"))
  const officeNodeLock = summarizeNpmLock(join(officeNodeDir, "package-lock.json"))

  return {
    schema: "harness-office-p0-build/1",
    generated_by: "node scripts/office-p0/build-manifest.mjs",
    generated_at: new Date().toISOString(),
    genoffice: {
      repository: "https://github.com/genspark-ai/genoffice",
      pinned_commit: GENOFFICE_COMMIT,
      bundle_banner_commit: bannerMatch?.[1] ?? null,
      bundle_commit_matches_pin: bannerMatch?.[1] === GENOFFICE_COMMIT,
      bundle,
      notice,
      local_checkout_present: false,
      rebuild: {
        entry: "tools/pptx/build.mjs",
        command: "cd tools/pptx && npm ci --ignore-scripts && npm run build -- /absolute/path/to/genoffice",
        requires: "clean checkout of genspark-ai/genoffice at " + GENOFFICE_COMMIT + " with node_modules installed",
        reproducible_here: false,
        note: "No local GenOffice checkout in this environment; the bundle and NOTICE are recorded by digest only and were not rebuilt during P0.",
      },
      exports: [
        "expandDeckLayout", "parseDeckSpec", "buildDeckPptx", "auditDeck", "auditSlideFindings",
        "openPptx", "savePptx", "runTxn", "buildRenderSlide",
      ],
      excluded_upstream_components: ["electron host", "account/agent service", "full CLI", "auto-update", "ee distribution"],
    },
    channels: {
      slides: {
        status: "bundle_present",
        build_entry: "tools/pptx/build.mjs -> crates/core/src/tools/office_author/kit/harness_office/genoffice.cjs",
        sources: [fileInfo(join(toolsDir, "build.mjs")), fileInfo(join(toolsDir, "package.json")), fileInfo(join(toolsDir, "package-lock.json")), fileInfo(join(toolsDir, "README.md"))],
        artifacts: [bundle, notice, slidesAdapter],
        runtime_imports: ["slides.cjs", "genoffice.cjs"],
        dependencies: {
          build_lock: pptxLock,
          node_runtime_packages: officeNodePkgs.filter(p => p.name === "pptxgenjs"),
        },
        offline_runtime_note: "Bundle is embedded via include_str! in the harness binary; preview_slides writes kit files to a temp dir and runs node locally with no network access.",
      },
      sheets: {
        status: "python_node_kit_no_genoffice_bundle",
        build_entry: null,
        note: "No GenOffice xlsx-gateway build exists in this repository. Sheets authoring/verification uses kit/harness_office/{verify.py,xlsx_helpers.py} plus the managed runtime packages openpyxl, exceljs and LibreOffice.",
        sources: [fileInfo(join(ROOT, "crates/core/src/tools/office_author/mod.rs"))],
        artifacts: [fileInfo(join(kitDir, "verify.py")), fileInfo(join(kitDir, "xlsx_helpers.py"))],
        runtime_imports: ["verify.py", "xlsx_helpers.py", "openpyxl", "exceljs", "soffice"],
        dependencies: {
          python_runtime_packages: runtimePython.filter(p => ["openpyxl"].includes(p.import_name)),
          node_runtime_packages: officeNodePkgs.filter(p => p.name === "exceljs"),
          office_node_lock: officeNodeLock,
        },
      },
      docs: {
        status: "python_node_kit_no_genoffice_bundle",
        build_entry: null,
        note: "No GenOffice docx-engine build exists in this repository. Word authoring/verification uses kit/harness_office/{verify.py,docx_helpers.py} plus the managed runtime packages python-docx, docx and LibreOffice.",
        sources: [fileInfo(join(ROOT, "crates/core/src/tools/office_author/mod.rs"))],
        artifacts: [fileInfo(join(kitDir, "verify.py")), fileInfo(join(kitDir, "docx_helpers.py"))],
        runtime_imports: ["verify.py", "docx_helpers.py", "python-docx", "docx", "soffice"],
        dependencies: {
          python_runtime_packages: runtimePython.filter(p => ["docx"].includes(p.import_name)),
          node_runtime_packages: officeNodePkgs.filter(p => p.name === "docx"),
          office_node_lock: officeNodeLock,
        },
      },
    },
    runtime_kit: {
      source: runtime,
      files: ["__init__.py", "docx_helpers.py", "ooxml.py", "pdf_helpers.py", "pptx_helpers.js", "pptx_helpers.py", "verify.py", "xlsx_helpers.py", "slides.cjs", "genoffice.cjs", "genoffice.NOTICE"]
        .map(name => fileInfo(join(kitDir, name))),
    },
    managed_runtime: {
      office_home: officeHome,
      present: existsSync(officeHome),
      python: {
        venv_present: !!sitePackages,
        site_packages: sitePackages,
        packages: runtimePython,
      },
      node: {
        packages: officeNodePkgs,
        lock: officeNodeLock,
      },
      system_binaries: {
        node: commandVersion(process.execPath, ["--version"]),
        python3: commandVersion("python3", ["--version"]),
        soffice: commandVersion("soffice", ["--version"]),
        pdftoppm: commandVersion("sh", ["-c", "pdftoppm -v 2>&1"]),
      },
      network_policy: "All runtime packages are looked up from the local managed directories; lockfiles list only https://registry.npmjs.org/ sources. No private npm registry or online runtime dependency is configured by this repository.",
    },
    environment: {
      platform: process.platform,
      arch: process.arch,
      node: process.version,
      os_release: commandVersion("uname", ["-sr"]),
      machine: commandVersion("uname", ["-m"]),
    },
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const at = process.argv.indexOf("--out")
  const out = at > 0 ? resolve(process.argv[at + 1]) : DEFAULT_OUT
  const manifest = buildManifest()
  mkdirSync(dirname(out), { recursive: true })
  writeFileSync(out, JSON.stringify(manifest, null, 2) + "\n")
  console.log(`wrote ${out}`)
}
