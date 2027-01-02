// Build a standalone local macOS app without modifying the development runtime.
import { execFileSync } from "node:child_process"
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, renameSync, rmSync, writeFileSync,
} from "node:fs"
import { createRequire } from "node:module"
import { dirname, join, resolve } from "node:path"

if (process.platform !== "darwin") throw new Error("pnpm build:app requires macOS")
process.chdir(resolve(import.meta.dirname, ".."))
const desktop = createRequire(resolve("apps/desktop/package.json"))
const electron = desktop("electron")
const electronBundle = resolve(dirname(electron), "../..")
const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--locked", "--no-deps", "--format-version=1"]))
const { id, version } = metadata.packages.find(pkg => pkg.name === "harness")
const output = resolve("target/Harness.app")
mkdirSync(dirname(output), { recursive: true })
const stage = mkdtempSync(resolve("target/.build-app-"))
const bundle = join(stage, "Harness.app")
const contents = join(bundle, "Contents")
const resources = join(contents, "Resources")
const app = join(resources, "app")

function run(command, ...args) {
  execFileSync(command, args, { stdio: "inherit" })
}

function buildServer() {
  // Ask Cargo for the actual executable, including any configured target triple.
  const messages = execFileSync("cargo", [
    "build", "--locked", "--release", "-p", "harness", "--bin", "harness", "--message-format=json-render-diagnostics",
  ], { encoding: "utf8", maxBuffer: 16 * 1024 * 1024, stdio: ["ignore", "pipe", "inherit"] })
  const binary = messages.trim().split("\n").map(line => JSON.parse(line))
    .find(msg => msg.reason === "compiler-artifact" && msg.package_id === id && msg.executable)
  if (!binary) throw new Error("Cargo did not produce the harness executable")
  const arch = process.arch === "x64" ? "x86_64" : process.arch
  for (const file of [electron, binary.executable]) run("/usr/bin/lipo", file, "-verify_arch", arch)
  return binary.executable
}

function prepareBundle() {
  run("/usr/bin/ditto", electronBundle, bundle)
  renameSync(join(contents, "MacOS/Electron"), join(contents, "MacOS/Harness"))
  rmSync(join(resources, "default_app.asar"))
  rmSync(join(resources, "electron.icns"))
  copyFileSync("apps/desktop/AppIcon.icns", join(resources, "AppIcon.icns"))
  for (const file of ["LICENSE", "LICENSES.chromium.html"]) {
    copyFileSync(join(dirname(electronBundle), file), join(resources, file))
  }

  const plist = join(contents, "Info.plist")
  run("/usr/bin/plutil", "-remove", "ElectronAsarIntegrity", plist)
  for (const [key, value] of Object.entries({
    CFBundleName: "Harness",
    CFBundleDisplayName: "Harness",
    CFBundleExecutable: "Harness",
    CFBundleIdentifier: "com.example.harness", // Preserve the installed app's notification identity.
    CFBundleIconFile: "AppIcon.icns",
    CFBundleShortVersionString: version,
    CFBundleVersion: version,
  })) run("/usr/bin/plutil", "-replace", key, "-string", value, plist)
}

// P5: package the Office offline build manifest, NOTICE files and switch
// example into the signed Resources bundle. Runtime never fetches npm; these
// files are the in-app release/offline record (licenses + digests).
function prepareOfficeResources() {
  const office = join(resources, "office")
  mkdirSync(office, { recursive: true })
  const kit = "crates/core/src/tools/office_author/kit/harness_office"
  for (const name of ["genoffice.NOTICE", "xlsx_gateway.NOTICE", "docx_engine.NOTICE"]) {
    copyFileSync(join(kit, name), join(office, name))
  }
  copyFileSync("docs/office-p5/switches.example.json", join(office, "switches.example.json"))
  // Regenerate the manifest directly into the bundle (offline, no tests).
  run(process.execPath, "scripts/office-p5/release-check.mjs", "--out", join(office, "release-manifest.json"))
}

function buildClient() {
  // Match main.ts's relative paths. Build into empty directories so old Vite
  // chunks and removed main-process modules never enter the release.
  run("pnpm", "--filter", "@harness/web", "run", "build", "--outDir", join(app, "apps/web/dist"))
  run("pnpm", "--filter", "@harness/desktop", "run", "build", "--outDir", join(app, "apps/desktop/dist"))
  const main = join("apps/desktop", desktop("./package.json").main)
  writeFileSync(join(app, "package.json"), JSON.stringify({ name: "Harness", version, main }) + "\n")

  // Use the workspace lockfile and a self-contained production dependency tree.
  const deploy = join(stage, "deploy")
  run("pnpm", "--filter", "@harness/desktop", "--config.inject-workspace-packages=true",
    "--config.node-linker=hoisted", "deploy", "--prod", "--offline", "--frozen-lockfile", deploy)
  const modules = join(app, "node_modules")
  mkdirSync(modules)
  for (const name of readdirSync(join(deploy, "node_modules"))) {
    if (!name.startsWith(".")) renameSync(join(deploy, "node_modules", name), join(modules, name))
  }
}

try {
  const server = buildServer()
  prepareBundle()
  prepareOfficeResources()
  buildClient()
  const backend = join(app, "bin/harness")
  mkdirSync(dirname(backend))
  copyFileSync(server, backend)
  run("/usr/bin/codesign", "--force", "--sign", "-", backend)
  run("/usr/bin/codesign", "--force", "--deep", "--sign", "-", bundle)
  run("/usr/bin/codesign", "--verify", "--deep", "--strict", bundle)

  // Keep the last verified build available if compilation or signing fails.
  const previous = join(stage, "previous.app")
  if (existsSync(output)) renameSync(output, previous)
  try {
    renameSync(bundle, output)
  } catch (error) {
    if (existsSync(previous)) renameSync(previous, output)
    throw error
  }
  console.log(`Built Harness ${version} at ${output}`)
} catch (error) {
  // The compiler already printed diagnostics. Keep Cargo's JSON out of the error log.
  console.error("Harness build failed:", error.message)
  process.exitCode = error.status || 1
} finally {
  rmSync(stage, { recursive: true, force: true })
}
