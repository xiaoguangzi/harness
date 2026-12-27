import { desktop } from "@harness/sdk"

const STORAGE_KEY = "harness:sidebar-width"
export const SIDEBAR_DEFAULT = 272
export const SIDEBAR_MIN = 220
export const SIDEBAR_MAX = 420
const SIDEBAR_COMPACT_MAX = 240

export function clampSidebarWidth(value: number, viewport = Number.POSITIVE_INFINITY) {
  if (!Number.isFinite(value)) return SIDEBAR_DEFAULT
  const max = viewport < 1050 ? Math.min(SIDEBAR_MAX, SIDEBAR_COMPACT_MAX) : SIDEBAR_MAX
  return Math.round(Math.max(SIDEBAR_MIN, Math.min(max, value)))
}

export function loadSidebarWidth() {
  const injected = document.documentElement.dataset.sidebarWidth
  if (injected !== undefined) {
    const next = clampSidebarWidth(Number(injected))
    if (Number.isFinite(next)) return next
  }
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (raw === null) return SIDEBAR_DEFAULT
    const saved = Number(raw)
    return Number.isFinite(saved) ? clampSidebarWidth(saved) : SIDEBAR_DEFAULT
  } catch {
    return SIDEBAR_DEFAULT
  }
}

export function saveSidebarWidth(width: number) {
  const next = clampSidebarWidth(width)
  try { localStorage.setItem(STORAGE_KEY, String(next)) } catch { /* storage unavailable */ }
  void desktop.setSidebar(next).catch(() => {})
}
