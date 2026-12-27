import { create } from "zustand"
import { desktop } from "@harness/sdk"

export type Appearance = "dark" | "light" | "system"
export type ResolvedAppearance = "dark" | "light"

const media = window.matchMedia("(prefers-color-scheme: dark)")
const modes = new Set<Appearance>(["dark", "light", "system"])
const injected = document.documentElement.dataset.theme
const injectedMode = document.documentElement.dataset.appearance
export const isAppearance = (value: unknown): value is Appearance =>
  typeof value === "string" && modes.has(value as Appearance)

export function resolveAppearance(mode: Appearance, dark = media.matches): ResolvedAppearance {
  return mode === "system" ? (dark ? "dark" : "light") : mode
}

function paint(resolved: ResolvedAppearance) {
  document.documentElement.dataset.theme = resolved
  document.documentElement.style.colorScheme = resolved
}
const initialResolved: ResolvedAppearance = injected === "light" || injected === "dark"
  ? injected
  : resolveAppearance("system")
// The shell injects both the mode and the resolved palette, so the first frame
// and the settings panel start right without waiting for a request.
const initialMode: Appearance = isAppearance(injectedMode) ? injectedMode : "system"

export const useAppearance = create<{
  mode: Appearance
  resolved: ResolvedAppearance
  update: (mode: Appearance) => void
}>((set) => ({
  mode: initialMode,
  resolved: initialResolved,
  update(mode) {
    const resolved = resolveAppearance(mode)
    const current = useAppearance.getState()
    if (current.mode === mode && current.resolved === resolved) return
    paint(resolved)
    set({ mode, resolved })
  },
}))

// Paint before React mounts, so the first frame already uses the right palette.
if (!injected) paint(initialResolved)

export async function initAppearance() {
  media.addEventListener("change", () => {
    if (useAppearance.getState().mode === "system") useAppearance.getState().update("system")
  })
  // The desktop menu or another window changed the preference.
  window.addEventListener("harness:appearance-changed", event => {
    const detail = (event as CustomEvent<{ mode?: unknown }>).detail
    if (detail && isAppearance(detail.mode)) useAppearance.getState().update(detail.mode)
  })
  try {
    const response = await desktop.appearance()
    if (isAppearance(response.mode)) useAppearance.getState().update(response.mode)
  } catch { /* outside the desktop app the system preference applies */ }
}
