import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { _electron } from "playwright"
import { makeTempDir } from "./support/temp.mjs"

test("macOS app runs outside the checkout with its bundled Rust server", {
  skip: process.platform !== "darwin", timeout: 45000,
}, async t => {
  const home = await realpath(await makeTempDir(t, "app-"))
  t.after(() => rm(home, { recursive: true, force: true }))
  // Node resolution in target/ could silently fall back to the repo's node_modules.
  const bundle = join(home, "Harness.app")
  execFileSync("/usr/bin/ditto", ["target/Harness.app", bundle])
  execFileSync("/usr/bin/codesign", ["--verify", "--deep", "--strict", bundle])
  const workspace = join(home, "project")
  await mkdir(workspace)
  const desktop = await _electron.launch({
    executablePath: join(bundle, "Contents/MacOS/Harness"),
    args: ["--user-data-dir=" + join(home, "profile")],
    cwd: home, timeout: 15000,
    env: { HOME: home, PATH: "/usr/bin:/bin:/usr/sbin:/sbin", SHELL: "/bin/bash", HARNESS_WORKSPACE: workspace },
  })
  try {
    assert.equal(await desktop.evaluate(({ app }) => app.isPackaged), true)
    assert.equal(await desktop.evaluate(({ app }) => app.getAppPath()), join(bundle, "Contents/Resources/app"))
    const page = await desktop.firstWindow({ timeout: 12000 })
    await page.locator(".composer textarea").waitFor({ timeout: 8000 })
    const info = await page.evaluate(async () => {
      const response = await fetch("/api/info", { headers: { "X-Harness": "1" } })
      return response.json()
    })
    assert.equal(info.cwd, workspace)
    assert.ok(info.workspace_id)
  } finally {
    await desktop.close()
  }
})
