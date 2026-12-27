import { app, Notification } from "electron"
import { mkdir, readFile, rename, writeFile } from "node:fs/promises"
import { join } from "node:path"
import {
  isDuplicateNotification, notificationBody, notificationKey, notificationTitle,
  type NotificationPayload,
} from "./notificationText"

type Preferences = { enabled: boolean }
export type NotificationPermission = "granted" | "denied" | "unknown" | "unsupported"

let preferences: Preferences = { enabled: true }
let saving = Promise.resolve()
const recent = new Map<string, number>()
const shown = new Map<string, Notification>()
const RECENT_WINDOW_MS = 60_000
const MAX_RECENT = 200
const file = () => join(app.getPath("userData"), "notifications.json")

function valid(value: unknown): value is Preferences {
  return !!value && typeof value === "object" && typeof (value as { enabled?: unknown }).enabled === "boolean"
}

function permissionState(supported: boolean): NotificationPermission {
  if (!supported) return "unsupported"
  // Electron reports platform support, not the user's macOS authorization.
  return process.platform === "darwin" ? "unknown" : "granted"
}

export function notificationSettings() {
  const supported = Notification.isSupported()
  return { enabled: preferences.enabled, supported, permission: permissionState(supported) }
}

export async function loadNotifications() {
  try {
    const saved: unknown = JSON.parse(await readFile(file(), "utf8"))
    if (valid(saved)) preferences = saved
  } catch { /* enabled by default on first launch or an unreadable file */ }
}

export function saveNotifications(value: unknown) {
  if (!valid(value)) throw new Error("无效的通知设置")
  const enabled = value.enabled
  saving = saving.catch(() => {}).then(async () => {
    const path = file()
    await mkdir(app.getPath("userData"), { recursive: true, mode: 0o700 })
    await writeFile(path + ".tmp", JSON.stringify({ enabled }), { mode: 0o600 })
    await rename(path + ".tmp", path)
    preferences = { enabled }
  })
  return saving.then(() => notificationSettings())
}

export function testNotification() {
  return new Promise<boolean>(resolve => {
    const timeout = setTimeout(() => resolve(false), 5000)
    const finish = (accepted: boolean) => {
      clearTimeout(timeout)
      resolve(accepted)
    }
    const result = notifySession({
      kind: "completed", session_id: "desktop-notification-test", title: "Harness",
      body: "桌面通知测试成功", task: Date.now(),
    }, "通知测试", () => {}, finish)
    if (!result.shown) finish(false)
  })
}

export function notifySession(payload: NotificationPayload, project: string, onClick: () => void, report?: (accepted: boolean) => void) {
  if (!preferences.enabled) return { shown: false as const, reason: "disabled" as const }
  if (!Notification.isSupported()) return { shown: false as const, reason: "unsupported" as const }
  const key = notificationKey(payload)
  const now = Date.now()
  if (isDuplicateNotification(recent, key, now, RECENT_WINDOW_MS)) {
    return { shown: false as const, reason: "duplicate" as const }
  }
  recent.set(key, now)
  if (recent.size > MAX_RECENT) {
    for (const [entry, at] of recent) {
      if (recent.size <= MAX_RECENT) break
      if (now - at >= RECENT_WINDOW_MS) recent.delete(entry)
    }
  }
  const previous = shown.get(payload.session_id)
  if (previous) {
    try { previous.close() } catch { /* the old notification may already be gone */ }
    shown.delete(payload.session_id)
  }
  try {
    const notification = new Notification({
      id: "harness-" + payload.session_id,
      groupId: "harness-" + project,
      title: notificationTitle(payload, project),
      body: notificationBody(payload),
    })
    notification.once("show", () => report?.(true))
    notification.once("failed", (_event, error) => {
      if (shown.get(payload.session_id) === notification) shown.delete(payload.session_id)
      if (recent.get(key) === now) recent.delete(key)
      console.warn("系统通知发送失败", error)
      report?.(false)
    })
    notification.on("click", () => { onClick() })
    notification.on("close", () => { if (shown.get(payload.session_id) === notification) shown.delete(payload.session_id) })
    shown.set(payload.session_id, notification)
    notification.show()
    return { shown: true as const }
  } catch (error) {
    recent.delete(key)
    shown.delete(payload.session_id)
    console.warn("系统通知发送失败", error)
    return { shown: false as const, reason: "error" as const }
  }
}
