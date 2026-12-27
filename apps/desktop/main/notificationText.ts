import { basename, sep } from "node:path"

export type NotificationKind = "completed" | "error" | "permission" | "question"

export type NotificationPayload = {
  kind: NotificationKind
  session_id: string
  title: string
  body: string
  task?: number
  turn?: number
  question?: number
}

const KINDS = new Set<NotificationKind>(["completed", "error", "permission", "question"])

/** Validates the notification line a workspace service prints to its parent. */
export function parseNotificationPayload(value: unknown): NotificationPayload | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined
  const raw = value as Record<string, unknown>
  if (typeof raw.kind !== "string" || !KINDS.has(raw.kind as NotificationKind)) return undefined
  if (typeof raw.session_id !== "string" || !raw.session_id.trim()) return undefined
  const number = (field: unknown) => typeof field === "number" && Number.isFinite(field) ? field : undefined
  return {
    kind: raw.kind as NotificationKind,
    session_id: raw.session_id.slice(0, 256),
    title: typeof raw.title === "string" ? raw.title.trim().slice(0, 200) : "",
    body: typeof raw.body === "string" ? raw.body : "",
    task: number(raw.task),
    turn: number(raw.turn),
    question: number(raw.question),
  }
}

/** The first non-empty line, whitespace-collapsed and cut to `max` characters. */
export function firstLine(text: string, max = 160): string {
  const line = text.split(/\r?\n/).map(part => part.replace(/\s+/g, " ").trim()).find(Boolean) ?? ""
  const chars = [...line]
  if (chars.length <= max) return line
  return chars.slice(0, Math.max(0, max - 1)).join("") + "…"
}

export function projectLabel(cwd: string, managed: string): string {
  if (cwd === managed || cwd.startsWith(managed + sep)) return "临时工作区"
  return basename(cwd) || "工作区"
}

export function notificationTitle(payload: NotificationPayload, project: string): string {
  const joined = [firstLine(payload.title, 60), firstLine(project, 40)].filter(Boolean).join(" · ")
  return firstLine(joined || "Harness", 90)
}

export function notificationBody(payload: NotificationPayload): string {
  const line = firstLine(payload.body)
  if (payload.kind === "completed") return line || "任务已完成"
  if (payload.kind === "error") return line ? firstLine("出错：" + line) : "任务出错"
  if (payload.kind === "permission") return line ? firstLine("等待确认：" + line) : "需要你的确认"
  return line ? firstLine("需要回答：" + line) : "等待你的输入"
}

/** One notification per turn (or pending question), per session. */
export function notificationKey(payload: NotificationPayload): string {
  const detail = payload.kind === "completed" || payload.kind === "error"
    ? payload.turn ?? payload.task ?? ""
    : payload.question ?? ""
  return [payload.session_id, payload.kind, payload.task ?? "", detail].join(":")
}

export function isDuplicateNotification(
  recent: ReadonlyMap<string, number>,
  key: string,
  now: number,
  windowMs = 60_000,
): boolean {
  const seen = recent.get(key)
  return seen !== undefined && now - seen < windowMs
}

export type WindowState = { focused: boolean; visible: boolean; minimized: boolean }

/** Whether this window is showing the session in front of the user. */
export function isActivelyViewing(
  window: WindowState,
  activeSession: string | null | undefined,
  sessionId: string,
): boolean {
  return window.focused && window.visible && !window.minimized && activeSession === sessionId
}
