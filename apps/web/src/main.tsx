import { Component, lazy, Suspense, useCallback, useEffect, useEffectEvent, useMemo, useReducer, useRef, useState, type ErrorInfo, type ReactNode } from "react"
import { createRoot } from "react-dom/client"
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query"
import { ArrowUp, AtSign, Blocks, CornerDownRight, FileText, Folder, Layers, GitBranch, ListTree, Paperclip, Plus, Square, Undo2, X } from "lucide-react"
import { desktop, subscribe, Workspace, type ContextUsage, type Info, type ModelDetails, type Provider, type Session, type Task, type TaskEvent } from "@harness/sdk"
import { empty, reduceEvents } from "./transcript"
import { enqueue, type Delta } from "./streamQueue"
import "./style.css"
import "./projects.css"
import { groupProjects, type ProjectView } from "./Projects"
import Panel from "./workspace/Panel"
import { attach, registerOfficePromptSender, snapshot, useDocxSelection, useDraft, usePanel, useXlsxSelection, type DraftFile } from "./workspace/state"
import { handleWorkspaceEvent, isEditingPath, refreshDrafts, setFileWrittenHandler } from "./workspace/documents"
import { api, byCreation, type ProjectSession } from "./sessions"
import SettingsDialog, { type SettingsSection } from "./SettingsDialog"
import { reloadLibrary } from "./capabilities/LibraryActions"
import { ContextMeter, TokenUsageMenu } from "./capabilities/TaskActivity"
import { Navigation, busy, type BatchResult, type Entry, type SessionAction } from "./Navigation"
import ProjectContext from "./ProjectContext"
import { deletionWarning, outsideProject, workspaceName } from "./workspace/location"
import Menu from "./Menu"
import Conversation, { RunStatus } from "./Conversation"
import ModelPicker from "./ModelPicker"
import { initAppearance } from "./appearance"
import { callStatus } from "./runtime"
import { anyRuntimeWork, fetchTasks, hasBackgroundRuntime, publishTaskRuntime, rememberTask, runtimeOf, taskSeq, useTaskRuntimeStore } from "./taskRuntime"
import { subagentStatusLabel } from "./subagents"
const Trajectory = lazy(() => import("./Trajectory"))


// New-chat drafts use 0. Task ids are positive.
const PROJECT_DRAFT = -1
// Shortest gap between two visual updates that only extend what is on screen.
const VISUAL_INTERVAL = 48

const slashCommands = [
  ["/help", "查看帮助"], ["/compact", "压缩上下文"], ["/model", "切换模型"],
  ["/effort", "调整推理强度"], ["/permissions", "查看权限设置"], ["/skills", "查看技能和自定义命令"], ["/mcp", "管理 MCP 连接"],
  ["/agents", "查看子代理"], ["/tasks", "查看后台任务"], ["/tools", "查看可用工具"],
  ["/usage", "查看 Token 用量"], ["/resume", "恢复会话"], ["/fork", "复制整个会话"], ["/rewind", "回到较早消息"],
  ["/init", "创建或更新 AGENTS.md"], ["/memory", "查看记忆，或用 /memory tidy 整理"], ["/copy", "复制最近回复"], ["/export", "导出会话"],
  ["/plugins", "管理插件"], ["/reload-plugins", "重新加载插件"], ["/chrome", "查看连接，或加上需求使用本机 Chrome"], ["/browser", "打开内置浏览器，或加上需求直接使用"], ["/sandbox", "查看沙箱设置"],
] as const
type Suggestion = { value: string; detail: string; directory?: boolean; unavailable?: string }
type SlashCommand = { name: string; args: string; line: string }

const builtinCommands = new Set<string>(slashCommands.map(([value]) => value.slice(1)))
const effortLevels = ["low", "medium", "high", "xhigh", "max"] as const
const permissionModes = [
  ["default", "执行会修改内容的工具前询问"],
  ["acceptEdits", "直接修改文件，其他修改前询问"],
  ["plan", "只读和规划，拒绝修改"],
  ["bypassPermissions", "所有工具都不询问"],
] as const

function parseSlashCommand(text: string): SlashCommand | undefined {
  const line = text.trim()
  if (!line.startsWith("/")) return
  const match = /^\/([^\s]+)(?:\s+([\s\S]*))?$/.exec(line)
  if (!match) return
  return { name: match[1], args: (match[2] || "").trim(), line }
}
function describePermission(mode: string) {
  return permissionModes.find(([value]) => value === mode)?.[1]
}

const client = new QueryClient({ defaultOptions: { queries: { retry: 1 } } })
setFileWrittenHandler((workspaceId, path) => {
  void client.invalidateQueries({ queryKey: ["file", workspaceId, "/" + path] })
  void client.invalidateQueries({ queryKey: ["sheet-preview", workspaceId, path] })
  void client.invalidateQueries({ queryKey: ["changes"] })
  window.dispatchEvent(new CustomEvent("harness:file-written", { detail: { workspaceId, path } }))
})

function refresh() {
  void client.invalidateQueries({ queryKey: ["project-overview"] })
  void client.invalidateQueries({ queryKey: ["tasks"] })
  void client.invalidateQueries({ queryKey: ["sessions"] })
}

function Chat({ ws, cwd, projects, onProject, task, model, models, providers, commands, modelDetails, defaultEffort, select, setModel, opening, info, openSettings, creatingProject, cancelProject, project, subagents, forkAt }: {
  ws?: Workspace; task?: Task; model: string; models: string[]; providers: Provider[]; select: (task: Task) => void
  commands: Suggestion[]
  cwd: string
  projects?: { path: string; name: string }[]
  onProject: (path?: string | null, newChat?: boolean) => Promise<unknown> | void
  modelDetails: Record<string, ModelDetails>; defaultEffort: string
  setModel: (name: string) => void
  /** A conversation of another project is on its way to this window. */
  opening: boolean
  creatingProject: boolean
  cancelProject: () => void
  project?: ProjectView
  subagents?: boolean
  info?: Info
  openSettings: (section: SettingsSection) => void
  forkAt?: (turn?: number) => void
}) {
  const id = task?.id ?? 0
  const draft = creatingProject ? PROJECT_DRAFT : id
  const [name, setName] = useState("")
  const mainProject = !!project && project.main?.key === task?.session_id
  const [log, dispatch] = useReducer(reduceEvents, empty)
  const mounted = useRef(true)
  useEffect(() => () => { mounted.current = false }, [])
  const [error, setError] = useState("")
  const [effort, setEffort] = useState(task?.effort || modelDetails[model]?.effort || defaultEffort || "high")
  const [sending, setSending] = useState(false)
  const [online, setOnline] = useState(true)
  const [context, setContext] = useState<ContextUsage>()
  const [compacting, setCompacting] = useState(false)
  const [phase, setPhase] = useState("")
  const [notice, inform] = useState("")
  const [trajectory, showTrajectory] = useState(false)
  useEffect(() => { showTrajectory(false) }, [task?.session_id])
  const { drafts, images, files: draftFiles, write, addImages, removeImage, clearImages, addFiles, removeFile, clearFiles } = useDraft()
  const text = drafts[draft] || ""
  const selectionTag = useXlsxSelection(s => s.tag)
  const docxTag = useDocxSelection(s => s.tag)
  // A selection handed from the Excel grid fills the input once (as a
  // removable reference); it is never sent automatically.
  const lastTag = useRef<string | undefined>(undefined)
  useEffect(() => {
    if (!selectionTag) { lastTag.current = undefined; return }
    const key = selectionTag.path + selectionTag.revision + selectionTag.sheet + selectionTag.range
    if (lastTag.current === key) return
    lastTag.current = key
    const tag = `[[选区 ${selectionTag.path} › ${selectionTag.sheet}!${selectionTag.range}（${selectionTag.preview}）]]`
    const current = useDraft.getState().drafts[draft] || ""
    if (!current.includes(tag)) write(draft, current ? current.trimEnd() + " " + tag : tag)
  }, [selectionTag, draft, write])
  // Word range selection: block anchor + UTF-16 range + expected_text summary;
  // pre-fills a removable reference tag only, never auto-sends.
  const lastDocxTag = useRef<string | undefined>(undefined)
  useEffect(() => {
    if (!docxTag) { lastDocxTag.current = undefined; return }
    const key = `${docxTag.path}|${docxTag.blockId}|${docxTag.start}|${docxTag.end}|${docxTag.expectedText}`
    if (lastDocxTag.current === key) return
    lastDocxTag.current = key
    const tag = `[[Word选区 ${docxTag.path} › ${docxTag.blockId} [${docxTag.start}..${docxTag.end}]「${docxTag.preview}」]]`
    const current = useDraft.getState().drafts[draft] || ""
    if (!current.includes(tag)) write(draft, current ? current.trimEnd() + " " + tag : tag)
  }, [docxTag, draft, write])
  useEffect(() => {
    const handler = (e: Event) => {
      const prompt = (e as CustomEvent<string>).detail
      if (!prompt) return
      const current = useDraft.getState().drafts[draft] || ""
      write(draft, current ? current.trimEnd() + "\n\n" + prompt : prompt)
      requestAnimationFrame(() => input.current?.focus())
    }
    window.addEventListener("harness:office-draft", handler)
    return () => window.removeEventListener("harness:office-draft", handler)
  }, [draft, write])
  const input = useRef<HTMLTextAreaElement>(null)
  const [suggestions, setSuggestions] = useState<Suggestion[]>([])
  const [suggestionIndex, setSuggestionIndex] = useState(0)
  const suggestionList = useRef<HTMLDivElement>(null)
  const suggestionRange = useRef<{ start: number; end: number } | undefined>(undefined)
  const running = busy(task)
  useEffect(() => { setCompacting(false) }, [id])
  // The task summary is authoritative, so a missed compact event or a
  // reconnected stream cannot leave the indicator stuck on.
  useEffect(() => {
    if (typeof task?.compacting === "boolean") setCompacting(task.compacting)
  }, [id, task?.compacting])
  useEffect(() => { if (!running) setCompacting(false) }, [running])
  useEffect(() => { setEffort(task?.effort || modelDetails[model]?.effort || defaultEffort || "high") }, [task?.effort, model, modelDetails[model]?.effort, defaultEffort])
  const [uploading, upload] = useState(false)
  const [worktree, setWorktree] = useState(false)
  const worktreeReport = task?.worktree?.report
  const worktreeConflicts = Array.isArray(worktreeReport?.conflicts) ? worktreeReport.conflicts as string[] : []
  const worktreeTitle = [
    task?.worktree?.dir,
    task?.worktree?.automatic ? "自动工作树" : null,
    worktreeReport?.message,
    worktreeConflicts.length ? "潜在冲突: " + worktreeConflicts.join(", ") : null,
    worktreeReport?.main_advanced ? `主分支前进 ${worktreeReport.main_commits ?? 0} 个提交，未自动合并` : null,
  ].filter(Boolean).join("\n") || "独立工作树"
  const files = useRef<HTMLInputElement>(null)
  function importDropped(items: File[], paste = false) {
    if (sending || uploading || !items.length) return false
    const imageFiles = items.filter(file => ["image/png", "image/jpeg", "image/gif", "image/webp"].includes(file.type))
    const other = paste ? [] : items.filter(file => !imageFiles.includes(file))
    if (other.length) addFiles(draft, other)
    if (!imageFiles.length) { input.current?.focus(); return false }
    upload(true)
    void act(async () => {
      const pasted = await Promise.all(imageFiles.map(async file => {
        if (file.size > 5 * 1024 * 1024) throw new Error(file.name + " 超过 5 MiB")
        const data = await new Promise<string>((resolve, reject) => {
          const reader = new FileReader()
          reader.onerror = () => reject(new Error("读取图片失败"))
          reader.onload = () => resolve(String(reader.result).split(",", 2)[1] || "")
          reader.readAsDataURL(file)
        })
        return { media_type: file.type, data }
      }))
      addImages(draft, pasted)
    }).finally(() => { upload(false); requestAnimationFrame(() => input.current?.focus()) })
    return true
  }

  async function uploadFile(item: DraftFile) {
    if (!ws) throw new Error("当前工作区无法上传文件")
    const file = await ws.upload(item.file)
    attach(draft, file.path)
    removeFile(draft, item.id)
    void client.invalidateQueries({ queryKey: ["tree", ws.id] })
    return file
  }

  const copy = useEffectEvent(() => {
    const text = log.rows.flatMap(row => row.type === "user" ? ["## 你\n\n" + row.text] : row.type === "text" ? [row.text] : []).join("\n\n")
    void navigator.clipboard.writeText(text).then(() => inform("已复制对话正文"), () => setError("复制失败"))
  })
  useEffect(() => {
    if (!id) return
    window.addEventListener("harness:copy-chat", copy)
    return () => window.removeEventListener("harness:copy-chat", copy)
  }, [id])
  useEffect(() => {
    if (!notice) return
    const timer = window.setTimeout(() => inform(""), 1800)
    return () => clearTimeout(timer)
  }, [notice])

  useEffect(() => {
    if (!id) return
    // Replay and live tokens use the same ordered queue. Receiving an event and
    // showing it are separate: whatever the reader is waiting on (a prompt, a
    // decision, a tool, an ending) is flushed in one React update at once,
    // while text, thinking and runtime progress that only extends what is
    // already on screen join the next 24ms visual update. Each flush applies
    // every queued row and every visual value in a single render.
    let pending: TaskEvent[] = []
    let timer: number | undefined
    let invalidate: number | undefined
    const delta: Delta = { kind: "" }
    let visual: {
      context?: ContextUsage | null
      compacting?: boolean
      phase?: string
    } = {}
    let shownAt = 0
    const flush = () => {
      timer = undefined
      shownAt = performance.now()
      const events = pending
      const updates = visual
      pending = []
      visual = {}
      if (updates.context !== undefined) setContext(updates.context ?? undefined)
      if (updates.compacting !== undefined) setCompacting(updates.compacting)
      if (updates.phase !== undefined) setPhase(updates.phase)
      if (events.length) dispatch(events)
    }
    // Text, thinking and runtime progress join the next visual update. The 24ms
    // timer still folds quick bursts into one update; the spacing keeps a long
    // reply from rendering and re-laying out the page once per arriving delta
    // when deltas arrive faster than that.
    const schedule = () => {
      if (timer !== undefined) return
      const wait = Math.max(24, VISUAL_INTERVAL - (performance.now() - shownAt))
      timer = window.setTimeout(flush, wait)
    }
    let lastSubagentStatus = new Map<string, string>()
    // Events at or after this sequence happened after the snapshot that opened
    // the conversation; earlier ones are replay of existing history.
    const baselineSeq = taskSeq(id) || task?.event_seq || 0
    const stop = subscribe(id, (event, seq) => {
      if (event.type === "runtime") {
        // Runtime only drives the run indicator and background view; keep it
        // out of the transcript flush so it never renders the whole window.
        publishTaskRuntime(id, event.runtime)
        return
      }
      if (event.type === "status" && event.runtime) publishTaskRuntime(id, event.runtime)
      if (event.type === "context") { visual.context = event; schedule(); return }
      if (event.type === "compact_start") { visual.compacting = true; schedule(); return }
      if (event.type === "request_progress") { visual.phase = event.phase; schedule(); return }
      if (event.type === "reset") {
        // A reset replaces the whole transcript. Rows and progress waiting from
        // the old generation are dropped before they can flash on screen.
        if (timer !== undefined) window.clearTimeout(timer)
        timer = undefined
        pending = []
        visual = {}
        delta.kind = ""
        setContext(undefined)
        setCompacting(false)
        setPhase("")
        lastSubagentStatus = new Map()
        dispatch([event])
        return
      }
      if (["compact", "compact_skipped", "done", "cancelled", "error"].includes(event.type)) visual.compacting = false
      if (event.type === "tool_call") visual.phase = "tool"
      // Subagent lists poll while running; refresh them only when an agent's
      // status actually changes instead of on every tool-call progress event.
      if (event.type === "subagent_status") {
        const status = typeof event.status === "string" ? event.status : undefined
        const agent = typeof event.id === "string" ? event.id : undefined
        if (agent && status !== undefined && lastSubagentStatus.get(agent) !== status) {
          lastSubagentStatus.set(agent, status)
          void client.invalidateQueries({ queryKey: ["subagents", id] })
          if (seq >= baselineSeq) void client.invalidateQueries({ queryKey: ["subagent", id, agent] })
        }
      }
      if (event.type === "browser.activity" && seq >= baselineSeq) {
        const panel = usePanel.getState()
        if (event.action === "handoff") panel.set({ tab: "browser" })
        else if ((event.visible || panel.follow) && !panel.dirty) {
          panel.set({ tab: "browser" })
          void desktop.browser({ action: "focus", tab: event.tab })
            .then(() => client.invalidateQueries({ queryKey: ["browser"] }))
            .catch(() => {}) // A cancelled turn may already have closed the tab.
        }
      }
      if (event.type === "artifact.published") {
        void client.invalidateQueries({ queryKey: ["artifacts"] })
        const panel = usePanel.getState()
        if (seq >= baselineSeq && panel.follow && !panel.dirty) panel.preview(snapshot(event.artifact))
      }
      if ((event.type === "tool_result" || event.type === "done") && seq >= baselineSeq) {
        void client.invalidateQueries({ queryKey: ["changes"] })
      }
      const queued = enqueue(pending, event, delta)
      if (queued === "now") flush()
      else if (queued === "later") schedule()
      // Status changes drive the run indicator and sidebar immediately, while
      // the periodic task poll remains the safety net. The 30ms debounce folds
      // bursts (e.g. a status change with an answer) into one refresh.
      if (["status", "queue", "permission", "user_question", "permission_answered", "user_question_answered"].includes(event.type)) {
        clearTimeout(invalidate)
        invalidate = window.setTimeout(refresh, 30)
      }
    }, setOnline)
    return () => { stop(); clearTimeout(timer); clearTimeout(invalidate) }
  }, [id])
  useEffect(() => {
    const el = input.current!
    el.style.height = "auto"
    el.style.height = el.scrollHeight + "px"
  }, [text])
  useEffect(() => {
    const cursor = input.current?.selectionStart ?? text.length
    const before = text.slice(0, cursor)
    const match = /(?:^|\s)(\/[^\s]*|@[^\s]*)$/.exec(before)
    if (!match || cursor !== text.length) { setSuggestions([]); suggestionRange.current = undefined; return }
    const token = match[1]
    suggestionRange.current = { start: cursor - token.length, end: cursor }
    setSuggestionIndex(0)
    if (token.startsWith("/")) {
      const query = token.toLowerCase()
      setSuggestions([...slashCommands.filter(([value]) => value.startsWith(query)).map(([value, detail]) => ({ value, detail })), ...commands.filter(item => item.value.startsWith(query))].slice(0, 8))
      return
    }
    if (!ws) { setSuggestions([]); return }
    const query = token.slice(1)
    let cancelled = false
    const timer = window.setTimeout(() => {
      const slash = query.lastIndexOf("/")
      const folder = slash >= 0 ? query.slice(0, slash) : ""
      const prefix = slash >= 0 ? query.slice(slash + 1).toLowerCase() : query.toLowerCase()
      const request = ws.list(folder)
      void request.then(items => {
        if (cancelled) return
        setSuggestions(items.filter(item => item.path.split("/").at(-1)!.toLowerCase().startsWith(prefix)).slice(0, 8).map(item => ({ value: item.path, detail: item.directory ? "文件夹" : "文件", directory: item.directory })))
      }).catch(() => { if (!cancelled) setSuggestions([]) })
    }, 80)
    return () => { cancelled = true; clearTimeout(timer) }
  }, [text, ws])
  useEffect(() => {
    suggestionList.current?.children[suggestionIndex]?.scrollIntoView({ block: "nearest" })
  }, [suggestions, suggestionIndex])
  function chooseSuggestion(item: Suggestion) {
    const range = suggestionRange.current
    if (!range) return
    const suffix = item.directory ? "/" : " "
    const replacement = item.value.startsWith("/") ? item.value + " " : "@" + item.value + suffix
    write(draft, text.slice(0, range.start) + replacement + text.slice(range.end))
    setSuggestions([])
    suggestionRange.current = undefined
    requestAnimationFrame(() => {
      const position = range.start + replacement.length
      input.current?.focus()
      input.current?.setSelectionRange(position, position)
    })
  }

  async function act(action: () => Promise<unknown>) {
    setError("")
    try { await action(); refresh() }
    catch (e) { setError(String(e)) }
  }
  function changeModel(value: string) {
    if (value === model) return
    if (id) void act(async () => { const next = await api.model(id, value); if (mounted.current) select(next) })
    else setModel(value)
  }
  function changeEffort(value: string) {
    if (value === effort) return
    const previous = effort
    setEffort(value)
    if (id) void act(async () => {
      try { const next = await api.effort(id, value); if (mounted.current) select(next) }
      catch (e) { if (mounted.current) setEffort(previous); throw e }
    })
  }
  function finishLocal(line: string, output: string, clear = true) {
    setError("")
    dispatch([{ type: "user", text: line, at: Math.floor(Date.now() / 1000) }, { type: "note", text: output }])
    if (clear) {
      write(draft, "")
      clearImages(draft)
      clearFiles(draft)
    }
    requestAnimationFrame(() => input.current?.focus())
  }
  function runCommand(line: string, action: () => Promise<string | undefined>, clear = true) {
    const at = Math.floor(Date.now() / 1000)
    setSending(true)
    upload(true)
    void act(async () => {
      const output = await action()
      if (clear) {
        write(draft, "")
        clearImages(draft)
        clearFiles(draft)
      }
      if (mounted.current && output !== undefined) {
        dispatch([{ type: "user", text: line, at }, { type: "note", text: output }])
      }
    }).finally(() => { setSending(false); upload(false); requestAnimationFrame(() => input.current?.focus()) })
  }
  // Built-in commands run in the UI against the same APIs as the toolbar and
  // panels. Return false to send a prompt, including a browser directive.
  function handleSlashCommand(command: SlashCommand): boolean {
    const name = command.name.toLowerCase()
    const { args, line } = command
    const fail = (message: string) => { setError(message); return true }
    const local = (output: string) => { finishLocal(line, output); return true }
    const currentContext = context || task?.context
    const defaultLevel = modelDetails[model]?.effort || defaultEffort || "high"
    switch (name) {
      case "help": {
        const lines = ["可用命令：", ...slashCommands.map(([value, detail]) => `  ${value} — ${detail}`)]
        if (commands.length) lines.push("", "可用技能：", ...commands.map(item => `  ${item.value} — ${item.detail}`))
        lines.push("", "输入 / 查看命令和技能，@ 引用项目文件。")
        return local(lines.join("\n"))
      }
      case "compact":
        if (!id) return fail("还没有可压缩的对话。")
        return false
      case "init":
        return false
      case "model": {
        const currentModel = task?.model || model
        if (!args) {
          const lines = [`当前模型：${currentModel || "未设置"}`]
          if (models.length) {
            lines.push("", "可用模型：")
            for (const item of models) lines.push((item === currentModel ? "  • " : "  - ") + item)
          } else lines.push("", "尚未配置任何模型，请先在设置中添加模型服务。")
          lines.push("", "使用 /model <provider/model> 切换模型。")
          return local(lines.join("\n"))
        }
        if (id) {
          runCommand(line, async () => {
            const next = await api.model(id, args)
            if (mounted.current) select(next)
            return `模型已切换为 ${next.model || args}`
          })
          return true
        }
        const matches = models.filter(item => item === args || item.endsWith("/" + args))
        if (matches.length !== 1) return fail(`未找到模型 ${args}。${models.length ? "可用模型：" + models.join("、") : "尚未配置任何模型。"}`)
        setModel(matches[0])
        return local(`模型已切换为 ${matches[0]}`)
      }
      case "effort": {
        const currentEffort = task?.effort || effort || defaultLevel
        if (!args) {
          return local([`当前思考强度：${currentEffort}`, "可用强度：low、medium、high、xhigh、max、auto（恢复配置默认）", "使用 /effort <level> 设置。"].join("\n"))
        }
        const lower = args.toLowerCase()
        if (!(effortLevels as readonly string[]).includes(lower) && lower !== "auto" && lower !== "default") {
          return fail(`未知思考强度 ${args}，可用：low、medium、high、xhigh、max、auto。`)
        }
        const reset = lower === "auto" || lower === "default"
        const nextLevel = reset ? defaultLevel : lower
        if (id) {
          runCommand(line, async () => {
            const next = await api.effort(id, reset ? "auto" : lower)
            if (mounted.current) { select(next); setEffort(nextLevel) }
            return `思考强度已设置为 ${nextLevel}${reset ? "（配置默认）" : ""}`
          })
          return true
        }
        setEffort(nextLevel)
        return local(`思考强度已设置为 ${nextLevel}${reset ? "（配置默认）" : ""}`)
      }
      case "permissions": {
        const currentMode = task?.permission_mode
        if (!args) {
          const lines: string[] = []
          if (currentMode) {
            const description = describePermission(currentMode)
            lines.push(`当前权限模式：${currentMode}${description ? "（" + description + "）" : ""}`, "")
          }
          lines.push("权限模式：", ...permissionModes.map(([value, detail]) => `  ${value} — ${detail}`), "", "使用 /permissions <mode> 切换模式，/permissions rules 查看规则。")
          return local(lines.join("\n"))
        }
        if (args.toLowerCase() === "rules") {
          if (!id) return fail("还没有会话，暂时没有权限规则可查看。")
          runCommand(line, async () => {
            const result = await api.permissions(id)
            const lines = [`当前权限模式：${result.mode}`]
            for (const group of result.rules) {
              if (!group.rules.length) continue
              lines.push(`${group.name}：`)
              for (const rule of group.rules) lines.push("  " + rule)
            }
            if (lines.length === 1) lines.push("没有配置权限规则。")
            return lines.join("\n")
          })
          return true
        }
        const mode = permissionModes.find(([value]) => value.toLowerCase() === args.toLowerCase())
        if (!mode) return fail(`未知权限模式 ${args}，可用：${permissionModes.map(([value]) => value).join("、")}。`)
        if (!id) return fail("创建会话后才能切换权限模式。")
        runCommand(line, async () => {
          const next = await api.mode(id, mode[0])
          if (mounted.current) select(next)
          return `权限模式已切换为 ${mode[0]}（${mode[1]}）`
        })
        return true
      }
      case "agents": {
        const agents = info?.agents || []
        if (!agents.length) return local("当前没有可用的子代理类型。")
        return local(["可用子代理：", ...agents.map(agent => `  ${agent.name} — ${agent.description}`)].join("\n"))
      }
      case "tasks": {
        if (!id) return local("当前没有正在运行的子代理或后台任务。")
        runCommand(line, async () => {
          const agents = await api.subagents(id)
          const lines: string[] = []
          if (agents.length) {
            lines.push("子代理：")
            for (const agent of agents) {
              lines.push(`  ${agent.label || agent.description || agent.agent_type} · ${subagentStatusLabel(agent.status)} · ${agent.tool_calls} 次工具调用 · ${agent.seconds} 秒${agent.last_call ? " · " + agent.last_call : ""}`)
            }
          }
          const runtime = runtimeOf(task?.id, task?.runtime)
          for (const call of runtime?.calls || []) lines.push(`${call.tool} #${call.id} · ${callStatus(call)}`)
          for (const process of runtime?.processes || []) lines.push(`${process.id} · ${process.command}`)
          for (const item of runtime?.tasks || []) lines.push(`${item.id} · MCP ${item.server}/${item.tool}`)
          if (task?.pending_tasks) lines.push(`后台任务：${task.pending_tasks} 个`)
          if (!lines.length) lines.push("当前没有正在运行的子代理或后台任务。")
          return lines.join("\n")
        })
        return true
      }
      case "tools": {
        runCommand(line, async () => {
          const tools = await api.tools()
          if (!tools.length) return "当前没有可用工具。"
          return ["可用工具：", ...tools.map(tool => `  ${tool.name}${tool.read_only ? "（只读）" : ""} — ${tool.description}`)].join("\n")
        })
        return true
      }
      case "usage": {
        if (!currentContext) return local("尚无 Token 用量数据。")
        const lines = [`上下文占用：${currentContext.used_tokens.toLocaleString()} / ${currentContext.context_window_size.toLocaleString()} tokens（${currentContext.used_percentage}%）`]
        const totals = task?.usage
        if (totals && totals.requests) {
          const uncached = Math.max(0, totals.input_tokens - totals.cache_read_tokens)
          const hit = totals.input_tokens > 0 ? Math.round(100 * totals.cache_read_tokens / totals.input_tokens) : 0
          lines.push(`Token 用量：${(totals.input_tokens + totals.output_tokens).toLocaleString()} tok（输入 ${totals.input_tokens.toLocaleString()} · 缓存读取 ${totals.cache_read_tokens.toLocaleString()} · 未缓存 ${uncached.toLocaleString()} · 缓存命中 ${hit}% · 输出 ${totals.output_tokens.toLocaleString()}）`)
        }
        lines.push(`当前模型：${task?.model || model || "未设置"}`)
        return local(lines.join("\n"))
      }
      case "resume": {
        if (!args) {
          runCommand(line, async () => {
            const sessions = (await api.sessions()).filter(session => !session.archived)
            if (!sessions.length) return "当前项目暂无已保存的会话。"
            return ["已保存的会话：", ...sessions.map((session, index) => `  ${index + 1}. ${session.title || "(无标题)"} — ${session.id}${session.model ? " · " + session.model : ""}${session.task ? " · 已打开" : ""}`), "", "使用 /resume <id> 继续其中一个会话。"].join("\n")
          })
          return true
        }
        runCommand(line, async () => {
          const next = await api.resume(args.split(/\s+/)[0])
          write(draft, "")
          clearImages(draft)
          clearFiles(draft)
          if (mounted.current) select(next)
          return undefined
        }, false)
        return true
      }
      case "rewind": {
        if (!id) return fail("还没有会话可以回退。")
        if (!args) {
          runCommand(line, async () => {
            const checkpoints = await api.checkpoints(id)
            if (!checkpoints.length) return "没有可回退的提示。"
            const lines = ["可回退到之前的提示："]
            checkpoints.slice(0, 20).forEach((checkpoint, index) => {
              const first = checkpoint.prompt.split("\n").map(part => part.trim()).find(Boolean) || "（空提示）"
              lines.push(`  ${index + 1}. ${first}${checkpoint.files ? ` · ${checkpoint.files} 个文件` : ""}`)
            })
            lines.push("", "使用 /rewind <编号> [conversation|code|both] 回退（默认 both）。")
            return lines.join("\n")
          })
          return true
        }
        const [which, ...rest] = args.split(/\s+/)
        const number = Number(which)
        if (!Number.isInteger(number) || number < 1) return fail("请指定要回退的提示编号，例如 /rewind 1。")
        const choice = (rest[0] || "both").toLowerCase()
        if (!["both", "conversation", "code"].includes(choice)) return fail("回退选项可以是 conversation、code 或 both。")
        const code = choice !== "conversation"
        const conversation = choice !== "code"
        runCommand(line, async () => {
          const checkpoints = await api.checkpoints(id)
          const checkpoint = checkpoints[number - 1]
          if (!checkpoint) throw new Error(`编号 ${number} 超出范围，共有 ${checkpoints.length} 个可回退的提示。`)
          const result = await api.rewind(id, checkpoint.message, code, conversation)
          write(draft, result.prompt ?? "")
          clearImages(draft)
          clearFiles(draft)
          const restored = [code && "代码", conversation && "对话"].filter(Boolean).join("和")
          // The conversation replay resets the transcript, so confirm beside the composer.
          inform(`已回退到该提示之前（恢复${restored}）${result.prompt ? "，原提示已放回输入框" : ""}`)
          return undefined
        }, false)
        return true
      }
      case "copy": {
        const replies: string[] = []
        for (const row of log.rows) if (row.type === "text") replies.push(row.text)
        const n = args ? Number(args) : 1
        if (!Number.isInteger(n) || n < 1) return fail("/copy 接受一个从 1 开始的正整数。")
        const reply = replies.at(-n)
        if (reply === undefined) return fail(replies.length ? `没有倒数第 ${n} 条回复。` : "还没有可复制的回复。")
        void navigator.clipboard.writeText(reply).then(() => {
          if (mounted.current) finishLocal(line, n === 1 ? "已复制最近回复。" : `已复制倒数第 ${n} 条回复。`)
        }, error => { if (mounted.current) setError("复制失败：" + String(error)) })
        return true
      }
      case "fork": {
        if (!id) return fail("还没有会话可以分叉。")
        if (!forkAt) return fail("当前无法分叉会话。")
        if (args) return fail("请使用 /fork 复制整个会话；从某轮回复后分叉请点击回复下方的分叉按钮。")
        write(draft, "")
        clearImages(draft)
        clearFiles(draft)
        forkAt()
        return true
      }
      case "export": {
        const parts: string[] = []
        for (const row of log.rows) {
          switch (row.type) {
            case "user": parts.push("## 你\n\n" + row.text); break
            case "text": parts.push("## Harness\n\n" + row.text); break
            case "note": parts.push(row.text); break
          }
        }
        if (!parts.length) return fail("当前会话没有可导出的内容。")
        const requested = args.replace(/[\\/:*?"<>|]+/g, "-").trim()
        const name = requested ? (requested.endsWith(".md") ? requested : requested + ".md") :
          ((task?.title || "conversation").replace(/[\\/:*?"<>|]+/g, "-").slice(0, 80) || "conversation") + ".md"
        const blob = new Blob([parts.join("\n\n") + "\n"], { type: "text/markdown;charset=utf-8" })
        const url = URL.createObjectURL(blob)
        const anchor = document.createElement("a")
        anchor.href = url
        anchor.download = name
        anchor.click()
        window.setTimeout(() => URL.revokeObjectURL(url), 0)
        return local(`已导出为 ${name}`)
      }
      case "browser":
        if (args) return false
        usePanel.getState().set({ tab: "browser" })
        return local("已打开 Harness 内置浏览器。输入 /browser 加上需求可指定本轮使用。")
      case "chrome": {
        if (args && !/^(?:status|reconnect|select\s+\S+)$/.test(args)) return false
        if (!id && args && args !== "status") return fail("请先创建会话，再选择或重连 Chrome。")
        runCommand(line, async () => {
          const status = await api.chrome(id || undefined, args ? args.split(/\s+/) : [])
          const hint = status.automatic ? "已允许自动使用 Chrome。" : "自动使用 Chrome 不可用，请检查扩展和设置中的「能力」。"
          return [hint + " 输入 /chrome 加上需求可指定本轮使用。", ...status.lines].join("\n")
        })
        return true
      }
      case "memory":
        if (args === "tidy") return false
        finishLocal(line, "已打开记忆。")
        openSettings("memory")
        return true
      case "skills":
      case "mcp":
      case "plugins":
        finishLocal(line, "已打开插件设置。")
        openSettings(name)
        return true
      case "reload-plugins":
        runCommand(line, async () => {
          const result = await reloadLibrary(client)
          return `已重新加载 Skills、命令和插件及 MCP（刷新 ${result.tasks_refreshed} 个任务）${result.warnings.length ? "\n警告：" + result.warnings.join("\n") : ""}`
        })
        return true
      case "sandbox": {
        const runtime = info?.runtime
        if (!runtime) return local("运行环境信息暂不可用。")
        const lines = [`运行环境：${runtime.label || runtime.kind || "本机执行"}`]
        const sandbox = runtime.sandbox_status
        if (sandbox) {
          lines.push(`沙箱：${sandbox.enabled ? "已启用" : "未启用"}${sandbox.backend ? " · " + sandbox.backend : ""}${sandbox.enabled ? " · 网络 " + sandbox.network : ""}`)
          if (sandbox.startup_ms !== null) lines.push(`启动检查：${sandbox.startup_ms} ms`)
        } else lines.push(`沙箱：${runtime.sandbox ? "已启用" : "未启用"}`)
        lines.push(`完全访问：${runtime.full_access ? "已开启（Bash、SSH 和文件修改不再逐条确认）" : "已关闭（工具调用仍需确认）"}`)
        return local(lines.join("\n"))
      }
      default:
        return false
    }
  }
  function send(delivery: "queue" | "steer" = "steer") {
    if ((!text.trim() && !images[draft]?.length && !draftFiles[draft]?.length) || sending || uploading) return
    const currentText = useDraft.getState().drafts[draft] || ""
    if (creatingProject && (subagents === false || [...name.trim()].length > 40)) return
    if (!creatingProject && !images[draft]?.length && !draftFiles[draft]?.length) {
      const command = parseSlashCommand(currentText)
      if (command) {
        if (builtinCommands.has(command.name.toLowerCase())) {
          if (handleSlashCommand(command)) return
        } else if (!commands.some(item => item.value === "/" + command.name)) {
          setError(`未知命令 /${command.name}（输入 / 查看可用命令）`)
          return
        }
      }
    }
    if (!model) return
    setSending(true)
    upload(true)
    void act(async () => {
      for (const file of draftFiles[draft] || []) await uploadFile(file)
      const promptText = useDraft.getState().drafts[draft] || ""
      const pasted = images[draft] || []
      const prompt = pasted.length ? promptText + "\n" + pasted.map(image => "[Image #" + image.n + "]").join(" ") : promptText
      const result = await (id ? api.send(id, prompt, pasted, delivery)
        : creatingProject ? api.startOrchestrator(prompt, model, pasted, effort, name.trim() || undefined)
        : api.start(prompt, model, pasted, effort, worktree))
      write(draft, "")
      clearImages(draft)
      clearFiles(draft)
      if (mounted.current) select(result)
    }).finally(() => { setSending(false); upload(false); requestAnimationFrame(() => input.current?.focus()) })
  }
  function withdraw(message: number) {
    void act(async () => {
      const { text: sent, images: attached, task: next } = await api.withdraw(id, message)
      const rest = useDraft.getState().drafts[draft] || ""
      // Sending adds the placeholders of its images again.
      write(draft, [sent.replace(/\n(?:\[Image #\d+\] ?)+$/, ""), rest].filter(Boolean).join("\n"))
      const pasted = (attached || []).flatMap(({ type, source }) =>
        type === "image" && source?.media_type && source.data ? [{ media_type: source.media_type, data: source.data }] : [])
      if (pasted.length) addImages(draft, pasted)
      if (mounted.current) select(next)
      input.current?.focus()
    })
  }
  const contextUsage = context || task?.context
  // Keep the context affordance in the composer even before the first usage
  // event arrives. A new task has a valid zero state, and hiding the control
  // until the stream starts makes the composer jump when the event arrives.
  const contextWindowSize = contextUsage?.context_window_size || modelDetails[model]?.context_window || 200_000
  const contextPercent = contextUsage && contextUsage.context_window_size > 0
    ? Math.max(0, Math.min(100, Math.round(contextUsage.used_percentage)))
    : 0
  const cannotSend = (!text.trim() && !images[draft]?.length && !draftFiles[draft]?.length) || !model || sending || uploading
  const composer = <div className="composer">
    {!creatingProject && !project && <ProjectContext cwd={cwd} projects={projects} onProject={onProject} worktree={worktree} onWorktree={setWorktree} creating={!id} running={running}/>}
    {!!task?.queued?.length && <ul className="composer-queue" aria-label="等待模型读取的消息">
      {task.queued.map(item => <li key={item.id}>
        <CornerDownRight size={14}/>
        <span className="truncate" title={item.text}>{item.text}</span>
        <small>{item.delivery === "queue" ? "已排队" : "等待处理"}</small>
        <button type="button" aria-label="撤回并编辑" title="撤回并编辑" onClick={() => withdraw(item.id)}><Undo2 size={13}/></button>
      </li>)}
    </ul>}
    {!!draftFiles[draft]?.length && <div className="composer-files" aria-label="待发送文件">
      {draftFiles[draft].map(item => <div className="composer-file" key={item.id}>
        <button type="button" title={`上传并预览 ${item.file.name}`} disabled={uploading || sending || !ws} onClick={() => {
          upload(true)
          void act(async () => { usePanel.getState().preview(await uploadFile(item)) }).finally(() => upload(false))
        }}><FileText size={16}/><span className="truncate">{item.file.name}</span></button>
        <button type="button" aria-label={`移除 ${item.file.name}`} title="移除文件" disabled={sending || uploading} onClick={() => removeFile(draft, item.id)}><X size={13}/></button>
      </div>)}
    </div>}
    {!!images[draft]?.length && <div className="composer-attachments" aria-label="待发送图片">
      {images[draft].map(image => <div className="composer-image" key={image.n}>
        <img src={`data:${image.media_type};base64,${image.data}`} alt={`待发送图片 ${image.n}`} />
        <button type="button" aria-label={`移除图片 ${image.n}`} title="移除图片" disabled={sending || uploading} onClick={() => removeImage(draft, image.n)}><X size={12}/></button>
      </div>)}
    </div>}
    {selectionTag && <div className="composer-selection-tag" aria-label="Excel 选区">
      <span title="单元格选区（引用到消息，不会自动发送）">选区 {selectionTag.path} › {selectionTag.sheet}!{selectionTag.range} · {selectionTag.preview}</span>
      <button type="button" aria-label="移除选区" title="移除选区" onClick={() => useXlsxSelection.getState().set(undefined)}><X size={12}/></button>
    </div>}
    {docxTag && <div className="composer-selection-tag" aria-label="Word 选区">
      <span title="Word 选文（引用到消息，不会自动发送）">Word 选区 {docxTag.path} › {docxTag.blockId} [{docxTag.start}..{docxTag.end}]「{docxTag.preview}」</span>
      <button type="button" aria-label="移除 Word 选区" title="移除 Word 选区" onClick={() => useDocxSelection.getState().set(undefined)}><X size={12}/></button>
    </div>}
    {!!selectionTag && (text || "").includes("[[选区 ") && <button type="button" className="composer-selection-clear" onClick={() => {
      const current = useDraft.getState().drafts[draft] || ""
      write(draft, current.replace(/\[\[选区 [^\]]*\]\]\s*/g, "").trim())
    }}>从消息中移除选区引用</button>}
    {!!docxTag && (text || "").includes("[[Word选区 ") && <button type="button" className="composer-selection-clear" onClick={() => {
      const current = useDraft.getState().drafts[draft] || ""
      write(draft, current.replace(/\[\[Word选区 [^\]]*\]\]\s*/g, "").trim())
    }}>从消息中移除 Word 选区引用</button>}
    <div className="composer-entry">
      {!!suggestions.length && <div ref={suggestionList} className="composer-suggestions popover" role="listbox" aria-label="输入建议">
        {suggestions.map((item, index) => <button type="button" role="option" aria-selected={index === suggestionIndex} className={index === suggestionIndex ? "selected" : ""} key={item.value} onMouseDown={event => { event.preventDefault(); chooseSuggestion(item) }}>
          <strong>{item.value}{item.directory ? "/" : ""}</strong><span>{item.detail}{item.unavailable ? ` · 不可用：${item.unavailable}` : ""}</span>
        </button>)}
      </div>}
      <textarea ref={input} aria-label={creatingProject ? "项目目标" : "消息"} placeholder={creatingProject ? "描述项目目标，Harness 会拆分任务并汇报进展" : mainProject ? "继续安排项目工作…" : project ? "给这项任务补充说明…" : "随心输入"} rows={creatingProject ? 3 : 1} autoFocus={!creatingProject} disabled={sending || uploading} value={text}
        onBlur={() => setSuggestions([])}
        onChange={e => write(draft, e.target.value)}
        onPaste={e => {
          const pasted = Array.from(e.clipboardData.items).filter(item => item.kind === "file").map(item => item.getAsFile()).filter((file): file is File => !!file)
          if (pasted.length && importDropped(pasted, true)) e.preventDefault()
        }}
        onKeyDown={e => {
          if (suggestions.length && e.key === "Tab") {
            e.preventDefault()
            chooseSuggestion(suggestions[suggestionIndex])
            return
          }
          if (suggestions.length && ["ArrowDown", "ArrowUp"].includes(e.key)) {
            e.preventDefault()
            const delta = e.key === "ArrowUp" ? -1 : 1
            setSuggestionIndex(index => (index + delta + suggestions.length) % suggestions.length)
            return
          }
          if (suggestions.length && e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); chooseSuggestion(suggestions[suggestionIndex]); return }
          if (suggestions.length && e.key === "Escape") { e.preventDefault(); setSuggestions([]); return }
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); send(running && e.altKey ? "queue" : "steer") }
        }}/>
    </div>
    <div className="composer-controls">
      <input type="file" ref={files} multiple hidden onChange={e => {
        importDropped(Array.from(e.target.files || []))
        e.target.value = ""
      }}/>
      <Menu className="insert-menu" label="添加文件或引用" trigger={<Plus size={19}/>}>
        <button disabled={uploading || !ws || sending} onClick={() => files.current?.click()}><Paperclip size={15}/>添加文件或图片</button>
        <button disabled={uploading || !ws || sending} onClick={() => {
          write(draft, text ? text.trimEnd() + " @" : "@")
          input.current?.focus()
        }}><AtSign size={15}/>引用项目文件</button>
        <button onClick={() => openSettings("skills")}><Blocks size={15}/>使用技能</button>
      </Menu>
      {(project || creatingProject) && <span className="project-role">{mainProject || creatingProject ? <><Layers size={14}/>项目对话</> : <><GitBranch size={14}/>任务对话</>}</span>}
      {(worktree || task?.worktree?.exists !== false && task?.worktree) && <span className="worktree-info" title={worktreeTitle}><GitBranch size={14}/><span className="truncate">{task?.worktree?.branch || "独立工作树"}{task?.worktree?.automatic ? " · 自动" : ""}</span>{worktreeConflicts.length > 0 && <span className="worktree-conflict">冲突 {worktreeConflicts.length}</span>}</span>}
      {uploading && !sending && <span className="note">正在上传…</span>}
      {!!id && !trajectory && <button type="button" className="icon-button traj-entry" title="查看轨迹" aria-label="查看轨迹" onClick={() => showTrajectory(true)}><ListTree size={16} strokeWidth={1.9}/></button>}
      <TokenUsageMenu usage={task?.usage}/>
      <ContextMeter task={task} compacting={compacting} failed={setError} refresh={refresh} percent={contextPercent}
        title={`${(contextUsage?.used_tokens || 0).toLocaleString()} / ${contextWindowSize.toLocaleString()} tokens`}/>
      {model ? <ModelPicker model={model} models={models} providers={providers} modelDetails={modelDetails} effort={effort} disabled={running || sending} onModel={changeModel} onEffort={changeEffort}/> : <button className="model-missing" onClick={() => window.dispatchEvent(new Event("harness:settings"))}>连接模型服务</button>}
      {running ? <>
        {!!text.trim() || !!images[draft]?.length || !!draftFiles[draft]?.length ? <>
          <button className="send-steering" aria-label="排队发送" title="等当前工具完成再处理（Option + Enter）" disabled={sending || uploading} onClick={() => send("queue")}>排队</button>
          <button className="send-steering" aria-label="追加指令" title="尽快处理，正在运行的命令可转入后台（Enter）" disabled={sending || uploading} onClick={() => send()}><ArrowUp size={15}/>追加</button></> : null}
        <button className="send stop" aria-label="停止任务" onClick={() => act(async () => { const next = await api.cancel(id); if (mounted.current) select(next) })}><Square size={11} fill="currentColor"/></button>
      </>
        : creatingProject ? <button className="primary create-submit" disabled={cannotSend || subagents === false || [...name.trim()].length > 40} onClick={() => send()}>创建项目</button>
        : <button className="send" aria-label="发送" disabled={cannotSend} onClick={() => send()}><ArrowUp size={20}/></button>}
    </div>
  </div>

  // A conversation on its way fills the space above the composer: the composer stays where
  // the conversation will have it instead of passing through the new-chat page.
  const hasLog = id || log.rows.length > 0
  return <section className={creatingProject ? "chat new project-create" : hasLog || opening ? "chat" : "chat new"} onDragOver={e => { if (e.dataTransfer.types.includes("Files") || e.dataTransfer.types.includes("application/x-harness-path")) e.preventDefault() }} onDrop={e => {
    e.preventDefault()
    if (sending || uploading) return
    const path = e.dataTransfer.getData("application/x-harness-path")
    if (path) attach(draft, path)
    else {
      const dropped = Array.from(e.dataTransfer.files)
      importDropped(dropped)
    }
  }}>
    {trajectory && id ? <Suspense fallback={<div className="log"><p className="column hint">加载轨迹…</p></div>}>
        <Trajectory taskId={id} key={task?.session_id} session={task?.session_id ?? ""} running={running} online={online} onClose={() => showTrajectory(false)}/>
      </Suspense> : !id ? opening ? <div className="log"/> : log.rows.length > 0 ? <Conversation log={log} id={0} running={false} cwd={cwd} act={act}/> :
      creatingProject ? <div className="column create-heading">
        <h1>新建项目</h1>
        <span title={cwd}><Folder size={15}/>{workspaceName(cwd)} · 本机</span>
        <label>项目名称<input autoFocus disabled={sending} value={name} onChange={event => setName(event.target.value)} placeholder="留空将根据目标自动命名"
          onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) input.current?.focus() }}/></label>
        {[...name.trim()].length > 40 && <p className="error">项目名称最多 40 个字</p>}
        <h2>想完成什么？</h2>
      </div> :
      <div className="welcome">
        <div className="welcome-kicker" aria-hidden="true"><span className="welcome-mark">H</span><span>Harness</span></div>
        <h1>今天想完成什么？</h1>
      </div> :
      <Conversation ws={ws} log={log} id={id} running={running} cwd={cwd} act={act} project={mainProject ? project : undefined} onFork={forkAt}/>}
    <div className="column bottom" hidden={trajectory && !!id}>
      {!online && <p className="error">连接中断，正在重新连接…</p>}
      {error && <p role="alert" className="error">{error}<button aria-label="关闭提示" onClick={() => setError("")}><X size={14}/></button></p>}
      {notice && <p role="status" className="notice">{notice}</p>}
      {task?.interrupted && !running && <div className="enable-project" role="status">
        上次运行中断，已恢复保存的对话。<button disabled={sending || !online} onClick={() => {
          setSending(true)
          void act(async () => {
            const next = await api.send(id, "请从上次中断处继续。先核对已有结果和当前状态，避免重复执行已完成的操作或重复派发任务。", [])
            if (mounted.current) select(next)
          }).finally(() => setSending(false))
        }}>继续任务</button>
      </div>}
      {task && running && <RunStatus task={task} phase={phase} compacting={compacting}/>}
      {creatingProject && subagents === false && <div className="enable-project">项目需要启用子智能体。<button onClick={() => openSettings("capabilities")}>打开能力设置</button></div>}
      {composer}
      {creatingProject && <button className="cancel-project" disabled={sending || uploading} onClick={() => {
        write(draft, "")
        clearFiles(draft)
        clearImages(draft)
        cancelProject()
      }}>取消</button>}
    </div>
  </section>
}

type AppHandlers = {
  changeSession: (entry: Entry, action: SessionAction) => Promise<void>
  batchSessions: (entries: Entry[], action: "archive" | "delete") => Promise<BatchResult>
  moveSession: (entry: Entry, project_id: string | null) => Promise<void>
  forkCurrent: () => void
  forkEntry: (entry: Entry) => void
  newTask: () => void
  newProject: () => void
  settings: (section?: SettingsSection) => void
  switchProject: (path?: string | null, newWindow?: boolean, session?: string, newChat?: boolean) => Promise<"here" | "elsewhere" | undefined>
  resume: (entry: Entry) => Promise<void>
  navigate: (delta: number) => void
  onSessionRenamed: (id: string, title: string) => void
}

function App() {
  const { data: info, error } = useQuery({ queryKey: ["info"], queryFn: api.info })
  const tasks = useQuery({
    queryKey: ["tasks"], queryFn: fetchTasks, refetchIntervalInBackground: false,
    // Poll faster while a turn or background process is live. Runtime progress
    // itself is published through SSE into its own store, so this stays a
    // safety net; unchanged snapshots keep their reference and render nothing.
    refetchInterval: query => query.state.data?.some(task =>
      task.status === "running" || task.status === "waiting") || anyRuntimeWork() ? 1000 : 3000,
  })
  const history = useQuery({ queryKey: ["sessions"], queryFn: api.sessions })
  // Polled like the tasks: another window saves conversations this one is not told of.
  const saved = useQuery({ queryKey: ["sessions", "all"], queryFn: api.allSessions, refetchInterval: 3000, refetchIntervalInBackground: false })
  const projects = useQuery({ queryKey: ["projects"], queryFn: api.recentProjects })
  const [selection, setSelection] = useState<Task>()
  // Every selected task seeds the small runtime store; components that show
  // runtime state subscribe there instead of from the shared task list.
  const select = useCallback((next?: Task | ((prev: Task | undefined) => Task | undefined)) => {
    if (typeof next === "function") {
      setSelection(prev => {
        const value = next(prev)
        if (value) rememberTask(value)
        return value
      })
      return
    }
    if (next) rememberTask(next)
    setSelection(next)
  }, [])
  const [changing, setChanging] = useState<string>()
  const [forking, setForking] = useState<string>()
  const selectionVersion = useRef(0)
  const [model, setModel] = useState("")
  const [trail, setTrail] = useState<{ items: (Task | undefined)[]; index: number }>({ items: [undefined], index: 0 })
  const [settings, show] = useState(false)
  const [settingsSection, setSettingsSection] = useState<SettingsSection>("models")
  const extensions = useQuery({ queryKey: ["extensions"], queryFn: api.extensions })
  const [problem, report] = useState("")
  const [worktreeNotice, setWorktreeNotice] = useState("")
  const [creatingProject, setCreatingProject] = useState(false)
  const [pending, expect] = useState<string>()
  const [opening, expectOpening] = useState(false)
  // The sidebar receives handlers that stay identical across polls; the
  // implementation behind them always reads this render's state.
  const latest = useRef<AppHandlers | null>(null)
  const actions = useMemo<AppHandlers>(() => ({
    changeSession: (entry, action) => latest.current!.changeSession(entry, action),
    batchSessions: (items, action) => latest.current!.batchSessions(items, action),
    moveSession: (entry, project_id) => latest.current!.moveSession(entry, project_id),
    forkCurrent: () => latest.current!.forkCurrent(),
    forkEntry: entry => latest.current!.forkEntry(entry),
    newTask: () => latest.current!.newTask(),
    newProject: () => latest.current!.newProject(),
    settings: section => latest.current!.settings(section),
    switchProject: (path, newWindow, session, newChat) => latest.current!.switchProject(path, newWindow, session, newChat),
    resume: entry => latest.current!.resume(entry),
    navigate: delta => latest.current!.navigate(delta),
    onSessionRenamed: (id, title) => latest.current!.onSessionRenamed(id, title),
  }), [])
  const current = creatingProject ? undefined : tasks.data?.find(t => t.id === selection?.id) ?? selection
  const viewedSession = current?.session_id ?? null
  const hasDraft = useDraft(s => Object.values(s.drafts).some(Boolean)
    || Object.values(s.files).some(files => files.length > 0)
    || Object.values(s.images).some(images => images.length > 0))
  const dirty = usePanel(s => s.dirty)
  // A boolean selector keeps the window from re-rendering as runtimes tick.
  const backgroundRuntime = useTaskRuntimeStore(hasBackgroundRuntime)
  const retain = Boolean(hasDraft || dirty || backgroundRuntime)
  useEffect(() => {
    void fetch("/desktop/active-session", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ session: viewedSession, retain }),
    }).catch(() => {})
  }, [viewedSession, retain])
  // The sidebar shows the project it knows until the next one's info is in: one change, no flicker.
  const shown = useRef(info?.cwd)
  if (info?.cwd) shown.current = info.cwd
  const cwd = info?.cwd || shown.current || ""
  const active = info?.config.active
  // A draft selection may disappear after a settings edit in another window.
  const draftModel = active?.models.includes(model) ? model : active?.default_model
  const taskModel = current?.model
  const availableTaskModel = taskModel && active?.providers?.some(p => p.enabled && taskModel.startsWith(p.name + "/"))
    ? taskModel : undefined
  const ws = useMemo(() => info?.workspace_id ? new Workspace(info.workspace_id) : undefined, [info?.workspace_id])
  // One-click delivery of Office annotations to the Agent (Codex flow).
  useEffect(() => {
    registerOfficePromptSender(async prompt => {
      try {
        const activeTask = current && !creatingProject ? current : undefined
        if (activeTask) {
          const next = await api.send(activeTask.id, prompt, [], "steer")
          select(next)
          client.invalidateQueries({ queryKey: ["tasks"] })
          return true
        }
        const chosenModel = current ? (availableTaskModel || active?.default_model) : (draftModel || active?.default_model)
        if (!chosenModel || !ws) return false
        const next = await api.start(prompt, chosenModel, [], active?.effort)
        select(next)
        client.invalidateQueries({ queryKey: ["tasks"] })
        return true
      } catch {
        return false
      }
    })
    return () => registerOfficePromptSender(undefined)
  })
  // P5: publish the workspace handle so artifact cards can verify/save snapshots.
  useEffect(() => {
    if (ws && usePanel.getState().ws?.id !== ws.id) usePanel.setState({ ws })
  }, [ws])
  const tab = usePanel(s => s.tab)
  const [opened, setOpened] = useState(false)
  useEffect(() => {
    const openSettings = () => { setSettingsSection("models"); show(true) }
    const openProjectPicker = () => switchProject()
    const projectsChanged = () => {
      void client.invalidateQueries({ queryKey: ["projects"] })
      void client.invalidateQueries({ queryKey: ["sessions", "all"] })
    }
    const configChanged = () => {
      void client.invalidateQueries({ queryKey: ["info"] })
      void client.invalidateQueries({ queryKey: ["extensions"] })
      refresh()
    }
    const openNewChat = () => {
      setCreatingProject(false)
      selectionVersion.current++
      select(undefined)
      setTrail({ items: [undefined], index: 0 })
      expectOpening(false)
      if (usePanel.getState().tab === "summary") usePanel.setState({ tab: null })
      requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".composer textarea")?.focus())
    }
    window.addEventListener("harness:settings", openSettings)
    window.addEventListener("harness:add-project", openProjectPicker)
    window.addEventListener("harness:new-chat", openNewChat)
    window.addEventListener("harness:projects-changed", projectsChanged)
    window.addEventListener("harness:config-changed", configChanged)
    return () => {
      window.removeEventListener("harness:settings", openSettings)
      window.removeEventListener("harness:add-project", openProjectPicker)
      window.removeEventListener("harness:new-chat", openNewChat)
      window.removeEventListener("harness:projects-changed", projectsChanged)
      window.removeEventListener("harness:config-changed", configChanged)
    }
  }, [])
  useEffect(() => {
    // Background intervals pause while the window is hidden. Coming back to
    // the foreground catches up on the shared lists at once instead of waiting
    // for the next interval, while polling stays the fallback.
    let last = 0
    const sync = () => {
      if (document.visibilityState !== "visible") return
      const now = Date.now()
      if (now - last < 500) return
      last = now
      void client.invalidateQueries({ queryKey: ["tasks"] })
      void client.invalidateQueries({ queryKey: ["sessions", "all"] })
      void client.invalidateQueries({ queryKey: ["projects"] })
      void client.invalidateQueries({ queryKey: ["project-overview"] })
    }
    document.addEventListener("visibilitychange", sync)
    window.addEventListener("focus", sync)
    return () => {
      document.removeEventListener("visibilitychange", sync)
      window.removeEventListener("focus", sync)
    }
  }, [])
  useEffect(() => {
    // A window opened for a conversation, or told of one, reads which here.
    const ask = () => { void api.pendingSession().then(({ session }) => {
      if (session) { expectOpening(true); expect(session) }
    }, () => {}) }
    ask()
    window.addEventListener("harness:open-session", ask)
    return () => window.removeEventListener("harness:open-session", ask)
  }, [])
  useEffect(() => {
    // Waits for the project's service: switching projects replaces `info` first.
    if (!pending || !info) return
    expect(undefined)
    const version = ++selectionVersion.current
    void api.resume(pending).then(task => { if (version === selectionVersion.current) choose(task); refresh() },
      error => { if (version === selectionVersion.current) { expectOpening(false); report(String(error)) } })
  }, [pending, info])
  useEffect(() => { if (tab) setOpened(true) }, [tab])
  useEffect(() => {
    const compact = matchMedia("(max-width: 739px)")
    const collapseSummary = () => {
      if (compact.matches && usePanel.getState().tab === "summary") usePanel.setState({ tab: null })
    }
    compact.addEventListener("change", collapseSummary)
    return () => compact.removeEventListener("change", collapseSummary)
  }, [])
  useEffect(() => {
    if (ws) void refreshDrafts(ws)
  }, [ws])
  useEffect(() => {
    if (!ws || !opened) return
    const active = ws
    let timer: number | undefined
    const paths = new Set<string>()
    let fullReset = false
    const stop = active.watch((path, event) => {
      if (event?.type?.startsWith("workspace.document_")) {
        handleWorkspaceEvent(active, event)
        paths.add(path || "")
        timer ??= window.setTimeout(flush, 200)
        return
      }
      if (event?.type === "workspace.reset") {
        fullReset = true
        paths.add("")
        handleWorkspaceEvent(active, event)
      } else {
        paths.add(path || "")
      }
      timer ??= window.setTimeout(flush, 200)
      function flush() {
        timer = undefined
        const reset = fullReset
        fullReset = false
        for (const scope of ["tree", "file", "changes", "diff", "search", "delivery"]) {
          void client.invalidateQueries({ queryKey: [scope, active.id],
            predicate: q => {
              if (scope !== "file" && scope !== "delivery") return true
              const rawKey = String(q.queryKey[2])
              const file = (scope === "delivery" ? "/" : "") + rawKey
              const matched = file.startsWith("/") && (reset || paths.has("") || paths.has(file.slice(1)) ||
                [...paths].some(path => path && file.startsWith("/" + path + "/")))
              if (!matched) return false
              // Do not refresh an editing document's file query; the document controller owns its draft.
              if (scope === "file" && rawKey.startsWith("/") && isEditingPath(active.id, rawKey.slice(1))) return false
              return true
            } })
        }
        for (const changedPath of paths) {
          if (!changedPath) continue
          void client.invalidateQueries({ queryKey: ["sheet-preview", active.id, changedPath] })
          window.dispatchEvent(new CustomEvent("harness:file-written", { detail: { workspaceId: active.id, path: changedPath } }))
        }
        paths.clear()
      }
    })
    return () => { stop(); clearTimeout(timer) }
  }, [ws, opened])
  const fault = error || tasks.error || history.error
  // Other folders keep their own rows. Standalone chats share a list, but
  // each entry keeps its actual cwd so resume goes to the owning service.
  const { conversations, outsideChats } = useMemo(() => {
    const outside: Entry[] = []
    const groups: Record<string, Entry[]> = {}
    for (const session of (saved.data || []) as ProjectSession[]) {
      if (session.cwd === cwd) continue
      if (!session.outside_project && !projects.data?.some(project => project.path === session.cwd)) continue
      const group = session.outside_project ? outside : (groups[session.cwd] ??= [])
      group.push({ key: session.id, interrupted: session.interrupted, title: session.title, cwd: session.cwd, archived: session.archived, created: session.created, task: session.live_task, project_id: session.live_task ? session.live_task.project_id : session.project_id, orchestrator: session.live_task?.orchestrator ?? session.orchestrator })
    }
    for (const [path, group] of Object.entries(groups)) groups[path] = byCreation(group)
    return { conversations: groups, outsideChats: byCreation(outside) }
  }, [saved.data, projects.data, cwd])
  // Newest created first, so a running task's saves never reorder the list.
  const savedHere = useMemo(() => saved.data && saved.dataUpdatedAt > history.dataUpdatedAt && info?.cwd
    ? (saved.data as ProjectSession[]).filter(session => session.cwd === info.cwd)
    : history.data as ProjectSession[] | undefined, [saved.data, saved.dataUpdatedAt, history.data, history.dataUpdatedAt, info?.cwd])
  const liveTasks = useMemo(() => tasks.data ?? [], [tasks.data])
  const localTasks = useMemo(() => current && !liveTasks.some(t => t.id === current.id) ? [...liveTasks, current] : liveTasks, [liveTasks, current])
  const entries: Entry[] = useMemo(() => {
    const bySession = new Map(localTasks.map(t => [t.session_id, t]))
    const savedIds = new Set(savedHere?.map(s => s.id))
    return byCreation([
      ...localTasks.filter(t => !savedIds.has(t.session_id)).map(task => ({
        key: task.session_id, title: task.title, created: task.created, task, project_id: task.project_id, orchestrator: task.orchestrator,
      })),
      ...(savedHere ?? []).map(s => {
        const task = bySession.get(s.id)
        return { key: s.id, interrupted: s.interrupted, title: task?.title || s.title, created: s.created, archived: s.archived, task,
          project_id: task ? task.project_id : s.project_id, orchestrator: task?.orchestrator ?? s.orchestrator }
      }),
    ])
  }, [localTasks, savedHere])
  const groups = useMemo(() => groupProjects(entries), [entries])
  const group = current && groups.find(g => g.id === current.project_id && g.entries.some(item => item.key === current.session_id))
  const overview = useQuery({
    queryKey: ["project-overview", cwd, group?.id], enabled: !!group, refetchIntervalInBackground: false,
    queryFn: () => api.liveProject(group!.id), refetchInterval: 2500,
  })
  const project: ProjectView | undefined = useMemo(() => group && current ? {
    ...group, selected: current.session_id, threads: group.entries.filter(e => e !== group.main),
    live: new Map(overview.data?.map(t => [t.id, t])), error: overview.error?.message,
    open: entry => {
      if (innerWidth < 740 && usePanel.getState().tab === "summary") usePanel.setState({ tab: null })
      void actions.resume(entry)
    },
  } : undefined, [group, current, overview.data, overview.error, actions])

  async function forkSession({ key, task }: Entry, turn?: number) {
    if (forking || busy(task)) return
    setForking(key)
    report("")
    try {
      const next = task ? await api.forkTask(task.id, turn) : await api.forkSession(key, turn)
      choose(next)
      refresh()
    } catch (error) {
      report(String(error))
    } finally {
      setForking(undefined)
    }
  }

  async function changeSession({ key, title, task, archived }: Entry, action: SessionAction) {
    if (changing || busy(task)) return
    const deleting = action === "delete"
    if (deleting && !window.confirm(`删除会话「${title || "未命名会话"}」？\n${deletionWarning}`)) return
    const version = selectionVersion.current
    setChanging(key)
    report("")
    setWorktreeNotice("")
    try {
      if (deleting) {
        // Rewinding to the start can leave a task without a saved session.
        if (archived === undefined && task) {
          const result = await api.deleteTask(task.id, key)
          const wt = result.worktree
          if (wt) {
            const conflicts = Array.isArray(wt.conflicts) ? wt.conflicts : []
            const summary = wt.message || (wt.removed ? "工作树已清理（无改动）。" : "工作树已保留，改动未合并。")
            setWorktreeNotice(conflicts.length
              ? `${summary} 潜在冲突：${conflicts.join(", ")}。请手动审阅合并。`
              : summary)
          }
        } else await api.deleteSession(key)
      } else {
        await api.archiveSession(key, action === "archive")
      }
      if (client.getQueryData<Info>(["info"])?.cwd !== cwd) return
      client.setQueriesData<Session[]>({ queryKey: ["sessions"] }, rows => deleting
        ? rows?.filter(row => row.id !== key)
        : rows?.map(row => row.id === key ? { ...row, archived: action === "archive" } : row))
      if (deleting) {
        client.setQueryData<Task[]>(["tasks"], rows => rows?.filter(row => row.session_id !== key))
        if (task) {
          const draft = useDraft.getState()
          draft.write(task.id, "")
          draft.clearFiles(task.id)
          draft.clearImages(task.id)
        }
      }
      if (action !== "restore") {
        const leaving = current?.session_id === key && selectionVersion.current === version
        if (leaving && usePanel.getState().tab === "summary") usePanel.setState({ tab: null })
        select(prev => prev?.session_id === key ? undefined : prev)
        if (outsideProject && leaving && !deleting) void switchProject(null)
        setTrail(({ items, index }) => {
          const before = items.slice(0, index).filter(t => t?.session_id !== key)
          const after = items.slice(index + 1).filter(t => t?.session_id !== key)
          const page = items[index]?.session_id === key ? undefined : items[index]
          if (!page && before.length && !before.at(-1)) before.pop()
          return { items: [...before, page, ...after], index: before.length }
        })
      }
    } catch (error) {
      report(String(error))
    } finally {
      setChanging(undefined)
      refresh()
    }
  }

  async function batchSessions(items: Entry[], action: "archive" | "delete"): Promise<BatchResult> {
    const result: BatchResult = { done: 0, skipped: 0, failed: [] }
    if (changing) return { ...result, failed: ["正在处理其他会话，请稍后重试"] }
    const version = selectionVersion.current
    report("")
    for (const entry of items) {
      if (busy(entry.task)) { result.skipped++; continue }
      // Already archived needs nothing; an unsaved session has no archive state to change.
      if (action === "archive" && entry.archived !== false) { if (entry.archived === undefined) result.skipped++; continue }
      setChanging(entry.key)
      try {
        if (action === "archive") {
          await api.archiveSession(entry.key, true)
        } else if (entry.archived === undefined && entry.task) {
          const deleted = await api.deleteTask(entry.task.id, entry.key)
          if (deleted.worktree?.message) setWorktreeNotice(deleted.worktree.message)
        } else {
          await api.deleteSession(entry.key)
        }
        result.done++
        if (action === "delete") {
          client.setQueriesData<Session[]>({ queryKey: ["sessions"] }, rows => rows?.filter(row => row.id !== entry.key))
          client.setQueryData<Task[]>(["tasks"], rows => rows?.filter(row => row.session_id !== entry.key))
          if (entry.task) {
            const draft = useDraft.getState()
            draft.write(entry.task.id, "")
            draft.clearFiles(entry.task.id)
            draft.clearImages(entry.task.id)
          }
        } else {
          client.setQueriesData<Session[]>({ queryKey: ["sessions"] }, rows => rows?.map(row => row.id === entry.key ? { ...row, archived: true } : row))
        }
      } catch (error) {
        result.failed.push(`${entry.title || entry.key}：${error instanceof Error ? error.message : String(error)}`)
      }
    }
    if (result.done && current?.session_id && selectionVersion.current === version && items.some(entry => entry.key === current.session_id)) {
      if (usePanel.getState().tab === "summary") usePanel.setState({ tab: null })
      if (action === "delete") setTrail({ items: [undefined], index: 0 })
      select(undefined)
      if (outsideProject && action === "archive") void switchProject(null)
    }
    setChanging(undefined)
    await Promise.all([
      client.invalidateQueries({ queryKey: ["sessions"] }),
      client.invalidateQueries({ queryKey: ["sessions", "all"] }),
      client.invalidateQueries({ queryKey: ["sessions", "overview"] }),
      client.invalidateQueries({ queryKey: ["tasks"] }),
    ])
    if (result.failed.length) report(result.failed.join("；"))
    return result
  }

  async function moveSession({ key, project_id }: Entry, next: string | null) {
    if (next === (project_id ?? null)) return
    report("")
    try {
      await api.setSessionProject(key, next)
      refresh()
      if (next && !usePanel.getState().tab && innerWidth >= 740) usePanel.setState({ tab: "summary" })
    } catch (error) {
      report(String(error))
    }
  }

  function choose(task?: Task) {
    setCreatingProject(false)
    expectOpening(false)
    selectionVersion.current++
    report("")
    if (task?.id !== (creatingProject ? selection : current)?.id) {
      // The blank page belonged to this draft. Once sent, going back to it
      // would start another chat in a directory that now belongs to a session.
      setTrail(({ items, index }) => outsideProject && !items[index]
        ? { items: [task], index: 0 }
        : { items: [...items.slice(0, index + 1), task], index: index + 1 })
      const enteringProject = task?.project_id && task.project_id !== current?.project_id
      if (task && (!tab || (enteringProject && tab === "changes")) && (enteringProject ? innerWidth >= 740 : !current && innerWidth >= 1180)) {
        usePanel.setState({ tab: "summary" })
      }
      if (!task && tab === "summary") usePanel.setState({ tab: null })
      if (usePanel.getState().turn) usePanel.setState({ turn: "" })
    }
    select(task)
    if (!task) requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".composer textarea")?.focus())
  }
  function navigate(delta: number) {
    const index = trail.index + delta
    if (index < 0 || index >= trail.items.length) return
    selectionVersion.current++
    setCreatingProject(false)
    const next = trail.items[index]
    if (!next && tab === "summary") usePanel.setState({ tab: null })
    if (next?.project_id && !tab && innerWidth >= 740) usePanel.setState({ tab: "summary" })
    select(next)
    setTrail({ ...trail, index })
    report("")
  }
  // Resolves once the project is showing, to whether this window switched to it.
  async function switchProject(path?: string | null, newWindow = false, session?: string, newChat = false): Promise<"here" | "elsewhere" | undefined> {
    if (path && path === info?.cwd && !newWindow && !newChat) return
    try {
      if (path === null) { await api.workOutsideProject(); return "here" }
      if (path) return (await api.openWorkspace(path, newWindow, session, newChat)).opened
      await api.chooseWorkspace(newWindow)
    } catch (error) { report(String(error)) }
  }

  async function resume({ key, task, cwd: project }: Entry) {
    if (project && project !== info?.cwd) {
      await switchProject(project, false, key)
      return
    }
    const version = ++selectionVersion.current
    try {
      const next = task ?? await api.resume(key)
      if (version === selectionVersion.current) choose(next)
      refresh()
    } catch (e) { if (version === selectionVersion.current) report(String(e)) }
  }
  function showSettings(section: SettingsSection = "models") { setSettingsSection(section); show(true) }

  // Stable props let the sidebar skip commits when only transcript or run
  // state changes elsewhere in the window.
  latest.current = {
    changeSession, batchSessions, moveSession, resume, navigate, switchProject,
    settings: showSettings,
    forkCurrent: () => { if (current) void forkSession({ key: current.session_id, title: current.title, task: current }) },
    forkEntry: entry => { void forkSession(entry) },
    newTask: () => { outsideProject ? void switchProject(null) : choose() },
    newProject: () => {
      selectionVersion.current++
      expectOpening(false)
      report("")
      if (tab === "summary" || tab === "changes") usePanel.setState({ tab: null })
      setCreatingProject(true)
    },
    onSessionRenamed: (id, title) => {
      select(prev => prev?.session_id === id ? { ...prev, title } : prev)
      setTrail(({ items, index }) => ({ items: items.map(item => item?.session_id === id ? { ...item, title } : item), index }))
    },
  }
  const projectRows = useMemo(() => projects.isError ? [] : projects.data, [projects.isError, projects.data])
  const projectPicker = useMemo(() => projects.isError ? undefined : projects.data, [projects.isError, projects.data])
  const commands = useMemo(() => (info?.skills || []).map(skill => ({ value: "/" + skill.name, detail: skill.description, unavailable: skill.unavailable })), [info?.skills])

  return <main>
    <Navigation cwd={cwd} projects={projectRows} entries={entries} outsideChats={outsideChats} conversations={conversations} current={current}
      changeSession={actions.changeSession} changing={changing} batchSessions={actions.batchSessions} moveSession={actions.moveSession} forkCurrent={actions.forkCurrent} forkEntry={actions.forkEntry} forking={!!forking}
      newTask={actions.newTask} newProject={actions.newProject} settings={actions.settings}
      hasWorkspace={!!ws} unavailable={projects.isError} switchProject={actions.switchProject}
      info={info} onSessionRenamed={actions.onSessionRenamed}
      navigate={actions.navigate} back={trail.index > 0} forward={trail.index < trail.items.length - 1}
      resume={actions.resume} groups={groups} project={project} creatingProject={creatingProject}/>
    <article className="main-body">
      {(problem || fault) && <p className="error">{problem || String(fault)}</p>}
      {worktreeNotice && <p className="note worktree-report" role="status">{worktreeNotice}<button className="icon-button" aria-label="关闭工作树报告" title="关闭" onClick={() => setWorktreeNotice("")}><X size={14}/></button></p>}
      <Chat ws={ws} cwd={info?.cwd || ""} key={creatingProject ? "create-project" : current?.session_id ?? "new"} task={current} select={choose} model={current ? availableTaskModel || active?.default_model || "" : draftModel || ""}
        models={active?.models || []} providers={active?.providers || []} modelDetails={active?.model_details || {}} commands={commands} defaultEffort={active?.effort || "high"} setModel={setModel}
        opening={opening} info={info} openSettings={showSettings} project={project}
        forkAt={turn => { if (current) void forkSession({ key: current.session_id, title: current.title, task: current }, turn) }}
        creatingProject={creatingProject} subagents={extensions.data?.active.subagents} cancelProject={() => {
          setCreatingProject(false)
          if (selection && !tab && innerWidth >= (selection.project_id ? 740 : 1180)) usePanel.setState({ tab: "summary" })
        }}
        projects={projectPicker} onProject={(path, newChat) => path === cwd && !newChat ? undefined : switchProject(path, false, undefined, !!newChat)}/>
      {settings && <SettingsDialog section={settingsSection} onSectionChange={setSettingsSection} info={info} onClose={() => show(false)} onModelSaved={(name, nextInfo) => {
        setModel(name)
        client.setQueryData(["info"], nextInfo)
        refresh()
      }} invoke={name => {
        const id = creatingProject ? PROJECT_DRAFT : current?.id || 0
        const draft = useDraft.getState()
        draft.write(id, "/" + name + " " + (draft.drafts[id] || ""))
        show(false)
      }} openTask={async (id, session) => {
        const version = ++selectionVersion.current
        try {
          const task = id ? await api.task(id).catch(error => {
            if (session) return api.resume(session)
            throw error
          }) : await api.resume(session!)
          if (version === selectionVersion.current) { choose(task); show(false) }
          refresh()
        } catch (error) { report(String(error)); show(false) }
      }} onSessionsDeleted={deleted => {
        if (current?.session_id && deleted.includes(current.session_id)) {
          choose(undefined)
          if (outsideProject) show(false)
        }
        refresh()
      }}/>}
    </article>
    {ws && (opened || tab) && <Panel key={ws.id} ws={ws} project={project} task={current?.id} selectTask={choose} draft={creatingProject ? PROJECT_DRAFT : current?.id} cwd={info?.cwd || ""} branch={current?.worktree?.branch}/>}
  </main>
}

// Last-resort fallback: a single render error (including a failed lazy chunk)
// must not unmount the whole tree and leave a blank window.
class ErrorBoundary extends Component<{ children: ReactNode }, { error?: Error }> {
  state: { error?: Error } = {}
  static getDerivedStateFromError(error: Error) { return { error } }
  componentDidCatch(error: Error, info: ErrorInfo) { console.error("界面渲染失败", error, info.componentStack) }
  render() {
    if (!this.state.error) return this.props.children
    const message = String(this.state.error?.message ?? this.state.error)
    const staleChunk = /dynamically imported module|Importing a module script failed|ChunkLoadError|Loading chunk/i.test(message)
    return <div role="alert" style={{ padding: 32, fontFamily: "system-ui, sans-serif", lineHeight: 1.6 }}>
      <h2>{staleChunk ? "界面资源已更新" : "界面发生错误"}</h2>
      <p>{staleChunk ? "当前窗口引用的旧版本界面资源已不存在，请重新加载窗口。" : "渲染时出现异常：" + message}</p>
      <button className="primary" onClick={() => location.reload()}>重新加载</button>
    </div>
  }
}

void initAppearance()
createRoot(document.getElementById("root")!).render(<ErrorBoundary><QueryClientProvider client={client}><App/></QueryClientProvider></ErrorBoundary>)
