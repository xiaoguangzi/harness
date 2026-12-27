// Give the app its own session and no terminal file descriptors. Running the
// Electron executable directly also avoids the CLI wrapper forwarding signals.
const { spawn } = require("node:child_process")
if (process.argv[2] === "--foreground") {
  const child = spawn(require("./runtime.cjs"), [__dirname, ...process.argv.slice(3)], { stdio: "inherit" })
  child.on("exit", code => { process.exitCode = code ?? 1 })
  return
}
const child = spawn(require("./runtime.cjs"), [__dirname, ...process.argv.slice(2)], {
  detached: true, stdio: "ignore",
})
child.on("error", error => {
  console.error("无法启动 Harness", error)
  process.exitCode = 1
})
child.unref()
