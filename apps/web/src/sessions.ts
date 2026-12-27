import { api as sdk, type Question, type Info, type Session, type Task } from "@harness/sdk"

export type Listed = { key: string; created?: number }

// One project's conversations keep their places: newest created first, so a running
// task's saves and a window switching projects never reorder them.
export function byCreation<T extends Listed>(items: readonly T[]): T[] {
  return [...items].sort((a, b) => (b.created ?? 0) - (a.created ?? 0) || (a.key < b.key ? 1 : a.key > b.key ? -1 : 0))
}

export type ProjectSession = Session
export type LiveThread = {
  id: string; task: number; status: Task["status"]; waiting_on_user: boolean
  last_text: string; questions: { id: number; request: Question }[]
}
export type SessionProjectGroup = { project_id: string | null; sessions: ProjectSession[] }

export async function request<T>(path: string, body?: unknown): Promise<T> {
  const response = await fetch("/api/" + path, body === undefined ? {} : {
    method: "POST", headers: { "Content-Type": "application/json", "X-Harness": "1" },
    body: JSON.stringify(body),
  })
  if (!response.ok) {
    const text = await response.text()
    let message = text
    try { message = JSON.parse(text).error } catch { /* plain HTTP error */ }
    throw new Error(message || response.statusText)
  }
  return response.json()
}

// The SDK client plus the session project endpoints the web server now exposes.
export const api = {
  ...sdk,
  liveProject: async (id: string) => {
    const groups = await request<{ sessions: LiveThread[] }[]>("sessions/overview?live_project=" + encodeURIComponent(id))
    return groups[0]?.sessions ?? []
  },
  sessionProjects: () => request<SessionProjectGroup[]>("sessions/projects"),
  renameSession: (id: string, title: string) => request<ProjectSession>(`sessions/${encodeURIComponent(id)}/title`, { title }),
  autoTitleSession: (id: string, model?: string) => request<ProjectSession>(`sessions/${encodeURIComponent(id)}/auto-title`, model ? { model } : {}),
  setTitleModel: (model: string | null) => request<{ info: Info }>("models/title", { model }),
  setSessionProject: (id: string, project_id: string | null) => request<ProjectSession>(`sessions/${encodeURIComponent(id)}/project`, { project_id }),
  // A project coordinator: a separate entry that dispatches sessions instead
  // of doing the work itself.
  startOrchestrator: (prompt: string, model: string, images: unknown[], effort: string, title?: string) =>
    request<Task>("tasks", { prompt, model, images, effort, title, orchestrator: true, tool_mode: "full" }),
}
