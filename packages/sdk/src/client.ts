export * from "./workspace.ts"
export * from "./runtime.ts"
import type { RuntimeTasks, RuntimeTask, RuntimeMetrics, RuntimeOutput, RuntimeWaitResult } from "./runtime"
export type * from "./events"
import type { TurnFile } from "./workspace"
import type { ContextUsage, MediaBlock, TokenUsage } from "./events"
export type { ContextUsage, MediaBlock, Question, TaskEvent, TokenUsage } from "./events"
export type BrowserMode = "auto" | "builtin" | "chrome"
export type ToolMode = "minimal" | "standard" | "full"
/** Who a runtime call, wait or resource claim belongs to. */
export type RuntimeIdentity = {
  runtime_task?: string; session?: string; task?: number; agent?: string; agent_type?: string
}
export type RuntimeCall = {
  id: number; call_id: string; tool: string; parent: number | null; elapsed_ms: number
  /** Human-readable status or wait reason for this call. */
  reason?: string
} & RuntimeIdentity & (
  | { phase: "preparing" | "permission" | "running" | "finishing" | "capacity" | "post_hook" }
  | {
      phase: "resource"; resource: string; owner: string; background: string | null; queued: boolean
      /** The session, task and subagent holding the resource, when known. */
      holder?: RuntimeIdentity | null
    }
  | { phase: "waiting"; tasks: string[] }
)
/** The first call a task is waiting on, with holder and actor identity. */
export type RuntimeWait = RuntimeIdentity & {
  call: number; tool: string; phase: string; reason?: string
  resource?: string | null; owner?: string | null; background?: string | null; queued?: boolean
  tasks?: string[]; holder?: RuntimeIdentity | null
}
export type RuntimeProcess = {
  id: string; command: string; service: boolean; elapsed_ms: number
} & RuntimeIdentity
/** A long-running MCP task managed by the conversation. */
export type RuntimeMcpTask = {
  id: string; server: string; tool: string; status?: string; cancel_requested?: boolean; message?: string; elapsed_ms: number
} & RuntimeIdentity
/** A subagent's live runtime, nested under its parent task. */
export type RuntimeAgent = {
  id: string; agent_type: string; status: string
  runtime: RuntimeSnapshot
  wait?: RuntimeWait | null
}
export type RuntimeSnapshot = {
  calls: RuntimeCall[]
  processes: RuntimeProcess[]
  /** Running long-lived MCP tasks, which can be stopped by task id. */
  tasks?: RuntimeMcpTask[]
  /** Live runtimes of running subagents. */
  agents?: RuntimeAgent[]
}
/** One held or queued resource claim in the cross-session scheduler. */
export type RuntimeResource = {
  id: number; resources: string[]; owner: string
  session?: string | null; task?: number | null; agent?: string | null; agent_type?: string | null
  runtime_task?: string | null; background?: string | null; running: boolean
}
export type RuntimeResources = { entries: RuntimeResource[]; tasks?: RuntimeMcpTask[] }
export type Delivery = "queue" | "steer"
/** Structured settle report for a git worktree. Nothing is merged automatically. */
export type WorktreeReport = {
  kept?: boolean; removed?: boolean; merged?: boolean; recovered?: boolean; changes?: boolean | null
  files?: number; commits?: number; untracked?: number
  branch?: string; head?: string; merge_ref?: string; dir?: string; base?: string
  reason?: string; automatic?: boolean; background?: boolean; switched?: boolean; own_commits?: number
  main_branch?: string | null; main_head?: string | null; main_advanced?: boolean; main_commits?: number
  conflicts?: string[]; has_conflicts?: boolean; message?: string; error?: string
  [key: string]: unknown
}
export type Worktree = {
  branch: string; dir: string; exists?: boolean; base?: string
  reason?: string; automatic?: boolean; report?: WorktreeReport | null
}
export type Subagent = {
  runtime?: RuntimeSnapshot | null
  id: string; agent_type: string; label: string; description: string; model: string
  effort?: string; updated_at?: number; preview?: string
  status: "running" | "completed" | "failed" | "stopped"
  background: boolean; tool_calls: number; last_call: string | null; seconds: number
  worktree?: Worktree | null
}
export type SubagentChange = { path: string; added: number; removed: number; diff: string }
export type SubagentTranscriptEntry =
  | { type: "user"; text: string }
  | { type: "text"; text: string }
  | { type: "tool"; id: string; name: string; input: unknown; output?: string; is_error?: boolean; images?: MediaBlock[]; change?: SubagentChange }
  | { type: "note"; text: string }
  | { type: "error"; text: string }
export type SubagentDetail = Subagent & { transcript: SubagentTranscriptEntry[] }
export type Skill = { disabled?: boolean; plugin?: boolean; user_invocable?: boolean; model_invocable?: boolean; name: string; description: string; dir: string; agent?: string | null; agent_available?: boolean; requires_subagents?: boolean; unavailable?: string }
export type McpStatus = { name: string; tools?: string[]; error?: string; connect_ms: number }
export type McpServerConfig = { name: string; type?: string; command?: string; args?: string[]; cwd?: string; url?: string; env?: Record<string, string>; headers?: Record<string, string>; alwaysLoad?: boolean; enabled_tools?: string[]; disabled_tools?: string[]; default_tools_approval_mode?: string; enabledTools?: string[]; disabledTools?: string[] }
export type McpServers = { servers: McpServerConfig[] }
export type ExtensionConfig = { chrome: boolean; skills: boolean; mcp: boolean; subagents: boolean; tool_mode: ToolMode; full_access: boolean; plugins: boolean }
export type Extensions = { reload_required: boolean; disabled_mcp: string[]; config: ExtensionConfig; active: ExtensionConfig; restart_required: boolean }
export type PluginOption = {
  key: string; title?: string; description?: string; kind: string; sensitive: boolean
  default?: unknown; required?: boolean; configured: boolean; value?: unknown; multiple?: boolean
  options?: string[]; min?: number; max?: number
}
export type PluginInfo = {
  id: string; enabled: boolean; loaded?: boolean; description?: string; version?: string; root?: string
  parts?: string[]; error?: string; warnings: string[]; ignored: string[]
  unconfigured: string[]; restricted?: string[]; options: PluginOption[]
  runtime?: { parts: string[] | null; warnings: string[]; error: string | null } | null
}
export type MarketplaceInfo = { name: string; source: string; auto_update: boolean; builtin: boolean; personal?: boolean }
export type AvailablePlugin = {
  id: string; name: string; description?: string; version?: string; category?: string
  installed: boolean; enabled?: boolean
}
export type AvailableMarketplace = { name: string; error?: string; plugins: AvailablePlugin[] }
export type MemoryScope = "user" | "project"
export type MemoryType = "user" | "feedback" | "project" | "reference"
export type MemoryDraft = { scope: MemoryScope; type: MemoryType; name: string; description: string; body: string }
export type Memory = MemoryDraft & { id: string; version: string; updated: number; path: string }
export type LearningConfig = { enabled: boolean; model: string | null; limit: number }
export type LearnedTask = { id: number; session: string; project: string; updated: number; body: string }
export type Memories = { learning?: LearningConfig & { calls: number; items: LearnedTask[]; digests: { project: string; body: string }[] }; enabled: boolean; project: string; folders: Record<MemoryScope, string>; memories: Memory[] }
export type ScheduleInput = {
  title: string; prompt: string; model: string | null; next_run_at: number
  interval_seconds: number | null; enabled: boolean
}
export type Schedule = ScheduleInput & {
  id: string; version: number; created_at: number; updated_at: number
  last_run_at: number | null; last_task_id: number | null; last_error: string | null
  last_session_id: string | null
}
export type Task = {
  runtime?: RuntimeSnapshot
  /** The call the task is waiting on, if any, with holder and actor identity. */
  wait?: RuntimeWait | null
  interrupted?: boolean
  /** Server-authoritative: the running turn is compacting the conversation. */
  compacting?: boolean
  project_id?: string | null
  orchestrator?: boolean
  turns?: number
  id: number
  session_id: string
  title: string
  model: string
  created: number
  effort?: string | null
  status: "idle" | "running" | "waiting" | "error" | "cancelled"
  started: number
  elapsed: number
  event_seq: number
  pending_permissions: number
  pending_questions: number
  /** Messages sent while the task runs that the model has not read yet. */
  queued?: { id: number; delivery?: Delivery; text: string; attachments?: string[] | null }[]
  context?: ContextUsage
  usage?: TokenUsage
  tool_mode?: ToolMode
  browser_mode?: BrowserMode
  permission_mode?: string
  pending_tasks?: number
  subagent_model?: string | null
  title_model?: string | null
  active?: boolean
  worktree?: Worktree | null
}
export type Session = { outside_project?: boolean; interrupted?: boolean; project_id?: string | null; orchestrator?: boolean; id: string; title: string; model: string; task: number | null; cwd: string; archived: boolean; created: number; updated: number; browser_mode?: BrowserMode | null; live_task?: Task }
export type ToolInfo = { name: string; description: string; schema: unknown; read_only: boolean }
export type Checkpoint = { message: number; prompt: string; time: number; files: number }
/**
 * Raw trajectory event returned by `GET /api/sessions/:id/trajectory`.
 * The server owns the exact event schema; this type stays open-ended so new
 * event kinds or fields never break the web build. The Trajectory UI
 * normalizes known fields at runtime and omits anything missing.
 */
export type TrajectoryEvent = { type: string; [key: string]: unknown }
/** Token usage reported on a trajectory request or as a session total. */
export type TrajectoryUsage = {
  input_tokens?: number; output_tokens?: number
  cache_read_tokens?: number; cache_write_tokens?: number; total_tokens?: number
  [key: string]: unknown
}
/** Response of `GET /api/sessions/:id/trajectory`; only `events` is expected, the rest is optional. */
export type TrajectoryResponse = {
  session_id?: string; title?: string; model?: string
  events?: TrajectoryEvent[]; usage?: TrajectoryUsage | null
  [key: string]: unknown
}
export type RecentProject = { path: string; name: string }
export type ProviderEdit = { name: string; protocol: string; base_url?: string; api_key?: string; auth?: string; headers?: Record<string, string | null> }
export type Provider = { name: string; header_names?: string[]; has_api_key?: boolean; auth?: string | null; implicit?: boolean; protocol: string; base_url: string; api_key?: string | null; enabled: boolean; models: string[] }
export type ModelDetails = { context_window: number; max_tokens: number; effort: string; multimodal: boolean; thinking: boolean }
export type Info = {
  cwd: string; workspace_id: string
  config: { error: string | null; providers?: Provider[]; active: { default_model: string; models: string[]; effort?: string; title_model?: string | null; subagent_model?: string | null; advisor_model?: string | null; providers?: Provider[]; multimodal?: Record<string, boolean>; model_details?: Record<string, ModelDetails> } | null; deepseek?: { source: string; api_key: string } | null }
  skills: Skill[]
  skill_library?: Skill[]
  agents: { name: string; description: string; source?: string | null }[]
  mcp: McpStatus[] | null
  plugins?: PluginInfo[]
  runtime?: {
    kind: string; sandbox?: boolean; label?: string; full_access?: boolean
    sandbox_status?: { enabled: boolean; backend: string | null; network: string; startup_ms: number | null }
    ssh_targets?: (string | { name: string; host?: string })[]
  }
}
import type { TaskEvent } from "./events"

async function request<T>(path: string, body?: unknown, method = body === undefined ? "GET" : "POST"): Promise<T> {
  const url = path.startsWith("desktop/") ? "/" + path : "/api/" + path
  const response = await fetch(url, method === "GET" ? {} : {
    method, headers: { "Content-Type": "application/json", "X-Harness": "1" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  })
  if (!response.ok) {
    const text = await response.text()
    let message = text
    try { message = JSON.parse(text).error } catch { /* plain HTTP error */ }
    throw new Error(message || response.statusText)
  }
  return response.json()
}

export const api = {
  recentProjects: () => request<RecentProject[]>("desktop/projects"),
  openWorkspace: (path: string, newWindow = false, session?: string, newChat = false) => request<{ opened: "here" | "elsewhere" }>("desktop/open-project" + (newWindow ? "?window=new" : ""), { path, session, ...(newChat ? { newChat: true } : {}) }),
  workOutsideProject: () => request<void>("desktop/new", {}),
  chooseWorkspace: (newWindow = false) => request<void>("desktop/open" + (newWindow ? "?window=new" : ""), {}),
  pendingSession: () => request<{ session: string | null }>("desktop/pending-session", {}),
  info: () => request<Info>("info"),
  sessions: () => request<Session[]>("sessions"),
  allSessions: () => request<Session[]>("sessions/all"),
  archiveSession: (id: string, archived: boolean) => request<{ id: string; archived: boolean }>(`sessions/${encodeURIComponent(id)}/archive`, { archived }),
  deleteSession: (id: string) => request<{ deleted: string }>(`sessions/${encodeURIComponent(id)}`, undefined, "DELETE"),
  // Read-only trajectory snapshot and its JSONL export URL (a plain GET link).
  // Adjust the export path/query here if the server route differs.
  trajectory: (id: string) => request<TrajectoryResponse>(`sessions/${encodeURIComponent(id)}/trajectory`),
  trajectoryExportUrl: (id: string, format = "jsonl") => `/api/sessions/${encodeURIComponent(id)}/trajectory/export?format=${encodeURIComponent(format)}`,
  deleteTask: (id: number, session: string) => request<{ deleted: number; worktree?: WorktreeReport }>(`tasks/${id}?session=${encodeURIComponent(session)}`, undefined, "DELETE"),
  tasks: () => request<Task[]>("tasks"),
  task: (id: number) => request<Task>(`tasks/${id}`),
  /** Cross-session resource claims: holders and queued waiters. */
  resources: () => request<RuntimeResources>("runtime/resources"),
  runtimeTasks: (id: number) => request<RuntimeTasks>(`tasks/${id}/runtime`),
  runtimeMetrics: (id: number) => request<{ v: 1; metrics: RuntimeMetrics }>(`tasks/${id}/runtime/metrics`),
  recoverRuntimeTask: (id: number, task_id: string, action: "acknowledge" | "adopt") =>
    request<RuntimeTask>(`tasks/${id}/runtime/recover`, { task_id, action }),
  runtimeOutput: (id: number, task: string) =>
    request<RuntimeOutput>(`tasks/${id}/runtime/${encodeURIComponent(task)}/output`),
  cancelRuntimeTask: (id: number, task: string) =>
    request<RuntimeTask>(`tasks/${id}/runtime/${encodeURIComponent(task)}/cancel`, {}),
  waitRuntimeTasks: (id: number, task_ids: string[], mode: "any" | "all" = "all", timeout_ms?: number) =>
    request<RuntimeWaitResult>(`tasks/${id}/runtime/wait`, { task_ids, mode, timeout_ms }),
  start: (prompt: string, model: string, tool_mode?: ToolMode, images: PastedImage[] = [], effort?: string, worktree = false, browser_mode?: BrowserMode) => request<Task>("tasks", { prompt, model, tool_mode, images, effort, worktree, browser_mode }),
  resume: (id: string) => request<Task>(`sessions/${encodeURIComponent(id)}/resume`, {}),
  forkTask: (id: number, turn?: number) => request<Task>(`tasks/${id}/fork`, turn === undefined ? {} : { turn }),
  forkSession: (id: string, turn?: number) => request<Task>(`sessions/${encodeURIComponent(id)}/fork`, turn === undefined ? {} : { turn }),
  send: (id: number, prompt: string, images: PastedImage[] = [], delivery: Delivery = "steer") => request<Task>(`tasks/${id}/messages`, { prompt, images, delivery }),
  /** Stops a background shell (`shell_N`) or a long-lived MCP task (`mcp_N`). */
  stopProcess: (id: number, process: string) => request<Task>(`tasks/${id}/processes/${encodeURIComponent(process)}/stop`, {}),
  /** Takes back a queued message; fails once the model has read it. */
  withdraw: (id: number, message: number) =>
    request<{ text: string; images?: MediaBlock[] | null; task: Task }>(`tasks/${id}/messages/${message}/withdraw`, {}),
  cancel: (id: number) => request<Task>(`tasks/${id}/cancel`, {}),
  model: (id: number, model: string) => request<Task>(`tasks/${id}/model`, { model }),
  effort: (id: number, effort?: string) => request<Task>(`tasks/${id}/effort`, { effort }),
  mode: (id: number, mode: string) => request<Task>(`tasks/${id}/mode`, { mode }),
  chrome: (task?: number, args: string[] = []) => request<{ lines: string[]; automatic: boolean }>("chrome", { task, args }),
  browser: (id: number, mode: BrowserMode) => request<Task>(`tasks/${id}/browser`, { mode }),
  permissions: (id: number) => request<{ mode: string; rules: { name: string; rules: string[] }[] }>(`tasks/${id}/permissions`),
  tools: () => request<ToolInfo[]>("tools"),
  checkpoints: (id: number) => request<Checkpoint[]>(`tasks/${id}/checkpoints`),
  rewind: (id: number, message: number, code: boolean, conversation: boolean) =>
    request<{ prompt: string | null }>(`tasks/${id}/rewind`, { message, code, conversation }),
  approve: (id: number, question: number, answer: "allow" | "deny" | "always") =>
    request(`tasks/${id}/permissions/${question}`, { answer }),
  answer: (id: number, question: number, answer: string | number) =>
    request(`tasks/${id}/questions/${question}`, typeof answer === "number"
      ? { status: "selected", index: answer }
      : answer ? { status: "custom", text: answer } : { status: "cancelled" }),
  addProvider: (config: ProviderEdit & {base_url: string}) => request<{info: Info}>("providers", config),
  updateProvider: (config: ProviderEdit) => request<{info: Info}>("providers", config, "PUT"),
  deleteProvider: (provider: string) => request<{info: Info}>("providers", { provider }, "DELETE"),
  setProviderEnabled: (provider: string, enabled: boolean) => request<{info: Info}>("providers/enabled", { provider, enabled }),
  addModel: (provider: string, model: string, options: {context_window?: number; max_tokens?: number; effort?: string; thinking?: boolean; multimodal?: boolean} = {}) => request<{info: Info}>("models", { provider, model, ...options }),
  deleteModel: (provider: string, model: string) => request<{info: Info}>("models", { provider, model }, "DELETE"),
  listProviderModels: (provider: string) => request<{models: Array<Record<string, unknown>>}>("providers/models", { provider }),
  defaultModel: (model: string) => request<{info: Info}>("models/default", { model }),
  setTitleModel: (model: string | null) => request<{info: Info}>("models/title", { model }),
  renameSession: (id: string, title: string) => request<Session>(`sessions/${encodeURIComponent(id)}/title`, { title }),
  autoTitleSession: (id: string, model?: string | null) => request<Session>(`sessions/${encodeURIComponent(id)}/auto-title`, model ? { model } : {}),
  saveDeepseek: (api_key: string) => request<{info: Info}>("deepseek", { api_key }),
  subagents: (id: number) => request<Subagent[]>(`tasks/${id}/subagents`),
  subagent: (id: number, agent: string) => request<SubagentDetail>(`tasks/${id}/subagents/${encodeURIComponent(agent)}`),
  stopSubagent: (id: number, agent: string) => request<{stopped: boolean}>(`tasks/${id}/subagents/${encodeURIComponent(agent)}/stop`, {}),
  extensions: () => request<Extensions>("extensions"),
  saveExtensions: (config: Partial<ExtensionConfig>) => request<Extensions>("extensions", config, "PUT"),
  reloadExtensions: () => request<{ info: Info; warnings: string[]; tasks_refreshed: number; tasks_busy: number }>("extensions/reload", {}),
  switchExtension: (target: "skills" | "mcp" | "plugins" | "server" | "skill", enabled: boolean, name?: string) =>
    request<{reload_required: boolean}>("extensions/switch", { target, enabled, name }),
  addSkill: (text: string) => request<{name: string}>("extensions/skills", { text }),
  mcpServers: async () => {
    const result = await request<{ servers: Array<Partial<McpServerConfig> & { name: string; config?: unknown }> }>("mcp-servers")
    return { ...result, servers: result.servers.map(server => {
      const config = server.config && typeof server.config === "object" && !Array.isArray(server.config) ? server.config as Record<string, unknown> : server
      return { ...config, name: server.name } as McpServerConfig
    }) }
  },
  saveMcpServer: (name: string, config: Record<string, unknown>, create = false) => request<{ server: { name: string; config: Record<string, unknown> }; reload_required: boolean }>("mcp-servers", { name, config, create }, "PUT"),
  importMcpServers: (servers: Record<string, Record<string, unknown>>, replace: string[] = []) => request<{ imported: number; reload_required: boolean }>("mcp-servers/import", { servers, replace }, "POST"),
  deleteMcpServer: (name: string) => request<{deleted: boolean}>(`mcp-servers/${encodeURIComponent(name)}`, undefined, "DELETE"),
  plugins: () => request<{plugins: PluginInfo[]}>("plugins"),
  pluginMarketplaces: () => request<{marketplaces: MarketplaceInfo[]}>("plugins/marketplaces"),
  availablePlugins: (market?: string) => request<{marketplaces: AvailableMarketplace[]}>("plugins/available" + (market ? "?market=" + encodeURIComponent(market) : "")),
  pluginDetails: (id: string) => request<PluginInfo>("plugins/details?id=" + encodeURIComponent(id)),
  installPlugin: (id: string, options: Record<string, unknown>, secrets: Record<string, unknown>) => request<{lines: string[]}>("plugins/install", { id, options, secrets }),
  configurePlugin: (id: string, options: Record<string, unknown>, secrets: Record<string, unknown>) => request<{lines: string[]}>("plugins/configure", { id, options, secrets }),
  uninstallPlugin: (id: string, keepData = false) => request<{lines: string[]}>("plugins/uninstall", { id, keep_data: keepData }),
  setPluginEnabled: (id: string, enabled: boolean) => request<{lines: string[]}>(enabled ? "plugins/enable" : "plugins/disable", { id, enabled }),
  updatePlugins: () => request<{lines: string[]}>("plugins/update", {}),
  addMarketplace: (source: string, autoUpdate = false) => request<{lines: string[]}>("plugins/marketplaces/add", { source, auto_update: autoUpdate }),
  removeMarketplace: (name: string) => request<{lines: string[]}>("plugins/marketplaces/remove", { name }),
  memory: () => request<Memories>("memory"),
  configureLearning: (config: LearningConfig) => request<Memories>("memory/learning", config),
  learnMemory: () => request<Memories>("memory/run", {}),
  forgetTask: (id: number) => request<{ deleted: boolean }>("memory/forget", { id }),
  saveMemory: (memory: MemoryDraft, original?: Memory) => request<Memory>("memory", {
    memory, original: original && { scope: original.scope, id: original.id, version: original.version },
  }, "PUT"),
  deleteMemory: ({ scope, id, version }: Memory) => request<{ deleted: boolean }>("memory/delete", { scope, id, version }),
  enableMemory: (enabled: boolean) => request<Memories>("memory/enabled", { enabled }),
  openMemoryFolder: (scope: MemoryScope) => request<object>("desktop/memory-folder?scope=" + scope, {}),
  schedules: () => request<Schedule[]>("schedules"),
  schedule: (input: ScheduleInput) => request<Schedule>("schedules", input),
  updateSchedule: (schedule: Schedule) => request<Schedule>(`schedules/${encodeURIComponent(schedule.id)}`, schedule, "PUT"),
  deleteSchedule: (schedule: Schedule) => request<{deleted: boolean}>(`schedules/${encodeURIComponent(schedule.id)}?version=${schedule.version}`, undefined, "DELETE"),
}

export type PastedImage = { n: number; media_type: string; data: string }

// Axum sends one JSON data line per event. Sequence numbers start at zero.
export function subscribe(id: number, receive: (event: TaskEvent, seq: number) => void, online: (ok: boolean) => void) {
  const controller = new AbortController()
  const { signal } = controller
  let last = -1
  let timer: ReturnType<typeof setTimeout>
  async function connect() {
    try {
      const after = last < 0 ? "" : "?after=" + last
      const response = await fetch(`/api/tasks/${id}/events` + after, {
        signal, headers: { "X-Harness-Thinking": "1" },
      })
      if (!response.ok || !response.body) throw new Error("SSE unavailable")
      online(true)
      let buffer = ""
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
      while (!signal.aborted) {
        const chunk = await reader.read()
        if (chunk.done) break
        buffer += chunk.value
        const frames = buffer.split(/\r?\n\r?\n/)
        buffer = frames.pop()!
        for (const frame of frames) {
          const seq = /^id: *(\d+)/m.exec(frame)
          const data = /^data: *(.*)$/m.exec(frame)
          if (!data || signal.aborted) continue
          const event = JSON.parse(data[1]) as TaskEvent
          if (!seq) {
            // Live snapshots have no durable cursor. Reconnecting replays
            // the transcript from the last numbered event.
            if (event.type === "runtime" || event.type === "status") receive(event, last)
            continue
          }
          const number = Number(seq[1])
          // A real reset (rewind) also has a new id. An old duplicate must
          // never erase frames we already rendered.
          if (number <= last || signal.aborted) continue
          receive(event, number)
          last = number
        }
      }
    } catch (error) {
      if (!signal.aborted) console.warn("Event stream disconnected", error)
    }
    if (!signal.aborted) {
      online(false)
      timer = setTimeout(connect, 1000)
    }
  }
  void connect()
  return () => { controller.abort(); clearTimeout(timer) }
}
