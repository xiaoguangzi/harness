import { app } from "electron"
import { mkdir, readFile, rename, writeFile } from "node:fs/promises"
import { join } from "node:path"

export const SIDEBAR_DEFAULT = 272
export const SIDEBAR_MIN = 220
export const SIDEBAR_MAX = 420
const COMPACT_MAX = 240
let width = SIDEBAR_DEFAULT
let writing = Promise.resolve()
const file = () => join(app.getPath("userData"), "sidebar.json")

function bounded(value: unknown, viewport = Number.POSITIVE_INFINITY): number | undefined {
  const number = typeof value === "number" ? value : Number(value)
  if (!Number.isFinite(number)) return undefined
  const max = viewport < 1050 ? Math.min(SIDEBAR_MAX, COMPACT_MAX) : SIDEBAR_MAX
  return Math.round(Math.max(SIDEBAR_MIN, Math.min(max, number)))
}

export function sidebarWidth() {
  return { width }
}

export async function loadSidebarWidth() {
  try {
    const saved: unknown = JSON.parse(await readFile(file(), "utf8"))
    const next = bounded(saved && typeof saved === "object" ? (saved as { width?: unknown }).width : saved)
    if (next !== undefined) width = next
  } catch { /* defaults on first launch or unreadable file */ }
}

export function saveSidebarWidth(value: unknown) {
  const next = bounded(value)
  if (next === undefined) throw new Error("无效的侧栏宽度")
  writing = writing.catch(() => {}).then(async () => {
    const path = file()
    await mkdir(app.getPath("userData"), { recursive: true, mode: 0o700 })
    await writeFile(path + ".tmp", JSON.stringify({ width: next }), { mode: 0o600 })
    await rename(path + ".tmp", path)
    width = next
  })
  return writing.then(() => ({ width }))
}
