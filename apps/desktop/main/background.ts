import { app, powerSaveBlocker } from "electron"
import { spawn, type ChildProcess } from "node:child_process"
import { mkdir, readFile, rename, writeFile } from "node:fs/promises"
import { join } from "node:path"

type Preferences = { background: boolean; keepAwake: "tasks" | "always" | "off" }
let preferences: Preferences = { background: true, keepAwake: "tasks" }
let saving = Promise.resolve()
let blocker: number | undefined
let systemBlocker: ChildProcess | undefined
let retry: NodeJS.Timeout | undefined
const active = new Set<ChildProcess>()
const file = () => join(app.getPath("userData"), "background.json")

function valid(value: unknown): value is Preferences {
  if (!value || typeof value !== "object") return false
  const { background, keepAwake } = value as Partial<Preferences>
  return typeof background === "boolean" && (keepAwake === "tasks" || keepAwake === "always" || keepAwake === "off")
}

function updatePower() {
  const needed = preferences.keepAwake === "always" || (preferences.keepAwake === "tasks" && active.size > 0)
  if (needed && blocker === undefined) blocker = powerSaveBlocker.start("prevent-app-suspension")
  if (!needed) return releasePower()
  // Electron prevents idle sleep. During macOS maintenance wakes also hold
  // PreventSystemSleep on AC, without keeping the display on. Bind it to
  // the desktop PID so a crash cannot leave an orphaned assertion.
  if (process.platform !== "darwin" || systemBlocker || retry) return
  const child = spawn("/usr/bin/caffeinate", ["-s", "-w", String(process.pid)], { stdio: "ignore" })
  systemBlocker = child
  child.once("error", error => console.warn("Cannot start caffeinate", error))
  child.once("close", () => {
    if (systemBlocker !== child) return
    systemBlocker = undefined
    retry = setTimeout(() => {
      retry = undefined
      updatePower()
    }, 5000).unref()
  })
}

export function releasePower() {
  if (blocker !== undefined) powerSaveBlocker.stop(blocker)
  blocker = undefined
  clearTimeout(retry)
  retry = undefined
  const child = systemBlocker
  systemBlocker = undefined
  child?.kill()
}

export function trackActivity(child: ChildProcess, busy: boolean) {
  if (busy) active.add(child)
  else active.delete(child)
  updatePower()
}

export function backgroundSettings() {
  return { ...preferences, awake: blocker !== undefined && powerSaveBlocker.isStarted(blocker) }
}

export async function loadBackground() {
  try {
    const saved: unknown = JSON.parse(await readFile(file(), "utf8"))
    if (valid(saved)) preferences = saved
  } catch { /* Use defaults on first launch or if the file is unreadable. */ }
  updatePower()
}

export function saveBackground(value: unknown) {
  if (!valid(value)) throw new Error("无效的后台运行设置")
  const { background, keepAwake } = value
  saving = saving.catch(() => {}).then(async () => {
    const path = file()
    const next = { background, keepAwake }
    await mkdir(app.getPath("userData"), { recursive: true, mode: 0o700 })
    await writeFile(path + ".tmp", JSON.stringify(next), { mode: 0o600 })
    await rename(path + ".tmp", path)
    preferences = next
    updatePower()
  })
  return saving
}
