// macOS needs a signed bundle with a stable identity for Notification Center.
// Keep pnpm's shared Electron installation untouched.
const { execFileSync } = require("node:child_process")
const { existsSync, mkdirSync, mkdtempSync, renameSync, rmSync } = require("node:fs")
const { dirname, join, resolve } = require("node:path")

function desktopRuntime() {
  const electron = require("electron")
  if (process.platform !== "darwin") return electron
  const cache = resolve(__dirname, "../../target/desktop-runtime", require("electron/package.json").version, process.arch)
  const bundle = join(cache, "Harness.app")
  const executable = join(bundle, "Contents/MacOS/Electron")
  if (existsSync(executable)) return executable
  mkdirSync(cache, { recursive: true })
  const stage = mkdtempSync(join(cache, "build-"))
  try {
    const copy = join(stage, "Harness.app")
    execFileSync("/usr/bin/ditto", [resolve(dirname(electron), "../.."), copy])
    for (const [key, value] of Object.entries({
      CFBundleIdentifier: "local.harness.desktop",
      CFBundleName: "Harness",
      CFBundleDisplayName: "Harness",
    })) {
      execFileSync("/usr/bin/plutil", ["-replace", key, "-string", value, join(copy, "Contents/Info.plist")])
    }
    execFileSync("/usr/bin/codesign", ["--force", "--deep", "--sign", "-", copy])
    execFileSync("/usr/bin/codesign", ["--verify", "--deep", copy])
    try { renameSync(copy, bundle) } catch (error) {
      if (!existsSync(executable)) throw error
    }
  } finally {
    rmSync(stage, { recursive: true, force: true })
  }
  return executable
}

module.exports = desktopRuntime()
