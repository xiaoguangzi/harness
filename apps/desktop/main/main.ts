import { app, BrowserWindow, dialog, Menu, nativeTheme, net, protocol, session, shell, WebContentsView, type WebContents } from "electron"
import { spawn } from "node:child_process"
import { rmSync } from "node:fs"
import { lstat, mkdir, mkdtemp, readFile, realpath, rename, stat, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { setTimeout as delay } from "node:timers/promises"
import { basename, dirname, join, resolve, sep } from "node:path"
import { createInterface } from "node:readline"
import { BrowserManager } from "./browser"
import { ChatFolders } from "./chatFolders"
import { previewScheme } from "./htmlPreview"
import { backgroundSettings, loadBackground, releasePower, saveBackground, trackActivity } from "./background"
import { loadSidebarWidth, saveSidebarWidth, sidebarWidth } from "./sidebar"
import { loadNotifications, notificationSettings, notifySession, saveNotifications, testNotification } from "./notifications"
import { isActivelyViewing, parseNotificationPayload, projectLabel } from "./notificationText"
import { branchState, branches, switchBranch } from "./git"
import { pathToFileURL } from "node:url"
import { allowedProxyRequest } from "./proxyRules"

const origin = "app://harness"
const root = resolve(__dirname, "../../..")
const web = join(root, "apps/web/dist")
let managed = join(process.env.HOME || app.getPath("home"), ".harness/workspaces")
function outsideProject(path: string) {
  return path === managed || path.startsWith(managed + sep)
}
// Temporary copies made for "open artifact with default app"; removed on quit.
const artifactDirs = new Set<string>()
function clearArtifactDirs() {
  for (const dir of artifactDirs) {
    try { rmSync(dir, { recursive: true, force: true }) } catch { /* best effort */ }
  }
  artifactDirs.clear()
}
const EXTERNAL_OPEN_RE = /\.(pdf|docx?|docm|dotx?|dotm|xlsx?|xlsm|xltx?|xltm|xlsb|pptx?|pptm|potx?|potm|ppsx?|ppsm|odt|ods|odp|rtf|pages|numbers|key|csv|tsv|txt|md|markdown|json|xml|ya?ml|png|jpe?g|gif|webp|svg|bmp|heic|mp4|mov|mp3|wav)$/i

async function resolveWorkspaceFile(cwd: string, name: string): Promise<string> {
  const workspaceRoot = await realpath(cwd)
  const candidate = resolve(workspaceRoot, name)
  const file = await realpath(candidate)
  const boundary = workspaceRoot === sep ? sep : workspaceRoot + sep
  if (!file.startsWith(boundary) || (await lstat(candidate)).isSymbolicLink()) {
    throw new Error("文件超出工作区")
  }
  return file
}
type Connection = { url: string; token: string; workspace_id: string }
type Runtime = {
  server: Connection; cwd: string; browser: BrowserManager; window: BrowserWindow; contents: WebContents
  view?: WebContentsView; busy?: boolean; retain?: boolean; inFlight: number; lastActivity: number
  outsideDraft?: boolean; promoting?: Promise<void>; retiring?: boolean
  stop: () => void; dispose: () => void
}
const windows = new Map<BrowserWindow, Map<string, Runtime>>()
const activeWorkspaces = new Map<BrowserWindow, Runtime>()
const runtimeContexts = new Map<WebContents, Runtime>()
const workspaceSwitches = new Map<BrowserWindow, Promise<void>>()
const pendingSessions = new Map<WebContents, string>()
const activeSessions = new Map<WebContents, string | null>()
// Only idle, disposable workspaces count against the cache budget.
const MAX_RETAINED_WORKSPACES = 2
// Activity crosses two async channels (server stdout and the renderer's
// active-session post). A workspace used moments ago may already own a turn
// the main process has not heard about yet, so keep it through this switch.
const WORKSPACE_GRACE_MS = 5000
const ACTIVITY_PROBE_TIMEOUT_MS = 1500
let partition = 0
let quitting = false
let lastWindow: BrowserWindow | undefined
const MAX_RECENT_PROJECTS = 20
let recentProjects: string[] = []
type Appearance = "dark" | "light" | "system"
const appearanceModes = new Set<Appearance>(["dark", "light", "system"])
const appearanceTheme = {
  dark: { background: "#181818", top: "#202022", bottom: "#202022", border: "#ffffff14", text: "#d4d4d6", muted: "#99999e", hover: "#ffffff14" },
  light: { background: "#ffffff", top: "#fbfbfb", bottom: "#f6f6f6", border: "#e9e9e9", text: "#0d0d0d", muted: "#6b6b6b", hover: "#0000000a" },
}
let appearance: Appearance = "system"
let appearanceWrite = Promise.resolve()

function appearanceFile() {
  return join(app.getPath("userData"), "appearance.json")
}
function isAppearance(value: unknown): value is Appearance {
  return typeof value === "string" && appearanceModes.has(value as Appearance)
}
function resolvedAppearance() {
  return appearance === "system" ? (nativeTheme.shouldUseDarkColors ? "dark" : "light") : appearance
}
async function loadAppearance() {
  try {
    const parsed: unknown = JSON.parse(await readFile(appearanceFile(), "utf8"))
    const mode = parsed && typeof parsed === "object" ? (parsed as { mode?: unknown }).mode : undefined
    if (isAppearance(mode)) appearance = mode
  } catch { /* first launch or an unreadable file keeps the system look */ }
  nativeTheme.themeSource = appearance
}
function saveAppearance(mode: Appearance) {
  appearanceWrite = appearanceWrite.catch(() => {}).then(async () => {
    await mkdir(dirname(appearanceFile()), { recursive: true, mode: 0o700 })
    await writeFile(appearanceFile(), JSON.stringify({ mode }), { mode: 0o600 })
  }).catch(error => { console.error("保存外观设置失败", error) })
  return appearanceWrite
}
// The window chrome matches the palette before the page paints; index.html gets
// the resolved appearance in <html data-theme> so the first frame is right.
function applyAppearance(targets = [...runtimeContexts.keys()]) {
  const resolved = resolvedAppearance()
  for (const contents of targets) {
    if (contents.isDestroyed()) continue
    runtimeContexts.get(contents)?.window.setBackgroundColor(appearanceTheme[resolved].background)
    void contents.executeJavaScript(
      `document.documentElement.dataset.theme=${JSON.stringify(resolved)};document.documentElement.dataset.appearance=${JSON.stringify(appearance)};document.documentElement.style.colorScheme=${JSON.stringify(resolved)};window.dispatchEvent(new CustomEvent("harness:appearance-changed",{detail:{mode:${JSON.stringify(appearance)}}}))`,
    ).catch(() => {})
  }
}
nativeTheme.on("updated", () => {
  if (appearance === "system") applyAppearance()
})
// The project the app opens next time; the list itself stays in the order projects were added.
let lastProject: string | undefined
let projectsLoad: Promise<void> | undefined
let projectsWrite = Promise.resolve()

// Only fixed application events are evaluated in the trusted renderer.
const events = {
  projects: "harness:projects-changed", config: "harness:config-changed", session: "harness:open-session",
  newChat: "harness:new-chat", background: "harness:background-changed", notifications: "harness:notifications-changed",
}

function showWorkspace(window: BrowserWindow) {
  if (window.isMinimized()) window.restore()
  window.show()
  window.focus()
}

function updateDockMenu() {
  if (!app.dock) return
  app.dock.setMenu(Menu.buildFromTemplate([...activeWorkspaces].map(([window, { cwd }]) => ({
    label: outsideProject(cwd) ? "无项目" : cwd,
    click: () => showWorkspace(window),
  }))))
}

function restoreWorkspace() {
  const window = lastWindow && !lastWindow.isDestroyed() ? lastWindow : windows.keys().next().value
  if (window && !quitting) showWorkspace(window)
}

function notifyWindows(event: keyof typeof events, targets = [...runtimeContexts.keys()]) {
  const script = `window.dispatchEvent(new Event("${events[event]}"))`
  for (const contents of targets) {
    if (!contents.isDestroyed()) void contents.executeJavaScript(script).catch(() => {})
  }
}

async function synchronizeModels(source: Connection) {
  const updated = await Promise.all([...runtimeContexts.values()].map(async ({ contents, server }) => {
    if (server === source) return contents
    try {
      const response = await fetch(server.url + "/api/providers/reload", {
        method: "POST", redirect: "error", signal: AbortSignal.timeout(5000),
        headers: { Authorization: "Bearer " + server.token, Origin: origin, "X-Harness": "desktop" },
      })
      await response.body?.cancel()
      if (response.ok) return contents
    } catch { /* a closing project can disappear during synchronization */ }
  }))
  notifyWindows("config", updated.filter((contents): contents is WebContents => !!contents))
}

function projectsFile() {
  return join(app.getPath("userData"), "projects.json")
}

function lastProjectFile() {
  return join(app.getPath("userData"), "last-project")
}

async function loadRecentProjects() {
  projectsLoad ??= (async () => {
    try {
      const text = await readFile(projectsFile(), "utf8")
      const parsed: unknown = JSON.parse(text)
      if (!Array.isArray(parsed)) throw new Error("工作区列表无效")
      const projects: string[] = []
      for (const value of parsed) {
        if (typeof value !== "string") continue
        try {
          const path = await realpath(value)
          if (!outsideProject(path) && (await stat(path)).isDirectory() && !projects.includes(path)) projects.push(path)
        } catch { /* projects can be moved or removed */ }
        if (projects.length >= MAX_RECENT_PROJECTS) break
      }
      recentProjects = projects
    } catch { /* first launch or unreadable local preference */ }
    try {
      const path = await realpath((await readFile(lastProjectFile(), "utf8")).trim())
      if ((await stat(path)).isDirectory()) lastProject = path
    } catch { /* first launch or a project that moved */ }
  })()
  await projectsLoad
}

async function saveRecentProjects() {
  await mkdir(dirname(projectsFile()), { recursive: true, mode: 0o700 })
  const destination = projectsFile()
  const temporary = destination + ".tmp"
  await writeFile(temporary, JSON.stringify(recentProjects), { mode: 0o600 })
  await rename(temporary, destination)
  const last = lastProjectFile()
  await writeFile(last + ".tmp", lastProject || "", { mode: 0o600 })
  await rename(last + ".tmp", last)
}

async function rememberProject(path: string) {
  await loadRecentProjects()
  // A project stays where it was added: opening one does not reorder the sidebar.
  const outside = outsideProject(path)
  if (!outside && !recentProjects.includes(path)) recentProjects = [path, ...recentProjects].slice(0, MAX_RECENT_PROJECTS)
  // Persist the mode, never launch a new conversation in a previous chat's folder.
  lastProject = outside ? managed : path
  projectsWrite = projectsWrite.then(saveRecentProjects, saveRecentProjects).catch(() => {})
  await projectsWrite
  notifyWindows("projects")
}

// Only the added projects: the workspaces under `managed` are the app's own scratch
// spaces, never listed as projects.
async function listRecentProjects() {
  await loadRecentProjects()
  return recentProjects.map(path => ({ path, name: basename(path) || path }))
}

async function openProject(path: string, window: BrowserWindow, newWindow: boolean, conversation?: string, newChat = false): Promise<"here" | "elsewhere"> {
  const canonical = await realpath(path)
  if (!(await stat(canonical)).isDirectory()) throw new Error("项目路径必须是文件夹")
  if (newWindow) {
    await openWorkspace(canonical, undefined, conversation, false)
    return "elsewhere"
  }
  await switchWorkspace(canonical, window, conversation, newChat)
  return "here"
}

function openSession(contents: WebContents, conversation: string) {
  pendingSessions.set(contents, conversation)
  notifyWindows("session", [contents])
}

// True when a focused window is showing this session in front of the user.
function viewingSession(sessionId: string, cwd: string) {
  for (const [contents, runtime] of runtimeContexts) {
    if (runtime.cwd !== cwd || runtime.window.isDestroyed()) continue
    const window = runtime.window
    if (isActivelyViewing({
      focused: window.isFocused(), visible: window.isVisible(), minimized: window.isMinimized(),
    }, activeSessions.get(contents), sessionId)) return true
  }
  return false
}

function handleDesktopNotification(raw: unknown, cwd: string, contents: WebContents) {
  const payload = parseNotificationPayload(raw)
  if (!payload) return
  if (viewingSession(payload.session_id, cwd)) return
  notifySession(payload, projectLabel(cwd, managed), () => {
    void openNotificationTarget(payload.session_id, cwd, contents)
      .catch(error => console.error("打开通知会话失败", error))
  })
}

async function openNotificationTarget(sessionId: string, cwd: string, contents: WebContents) {
  const runtime = runtimeContexts.get(contents)
  const window = runtime && !runtime.window.isDestroyed() ? runtime.window : undefined
  if (runtime && window) {
    if (activeWorkspaces.get(window) !== runtime) {
      await switchWorkspace(cwd, window, sessionId)
      return
    }
    showWorkspace(window)
    if (!contents.isDestroyed()) {
      contents.focus()
      openSession(contents, sessionId)
    }
    return
  }
  const target = lastWindow && !lastWindow.isDestroyed()
    ? lastWindow
    : [...windows.keys()].find(candidate => !candidate.isDestroyed())
  if (target) await switchWorkspace(cwd, target, sessionId)
  else await openWorkspace(cwd, undefined, sessionId)
}

protocol.registerSchemesAsPrivileged([{
  scheme: previewScheme,
  privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true, stream: true },
}, {
  scheme: "app",
  privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true },
}])

async function startServer(cwd: string, contents: WebContents): Promise<{ connection: Connection; stop: () => void }> {
  const child = spawn(join(root, app.isPackaged ? "bin/harness" : "target/debug/harness"), ["--desktop"], {
    cwd, stdio: ["ignore", "pipe", "inherit"],
    env: { ...process.env, HARNESS_DESKTOP_PARENT_PID: String(process.pid) },
  })
  const lines = createInterface({ input: child.stdout })
  return new Promise((accept, reject) => {
    let stopping = false
    let halt = () => {}
    const timeout = setTimeout(() => {
      halt()
      reject(new Error("Rust 服务启动超时"))
    }, 20000)
    halt = () => {
      if (stopping) return
      stopping = true
      clearTimeout(timeout)
      contents.removeListener("destroyed", halt)
      lines.close()
      trackActivity(child, false)
      if (child.exitCode === null && child.signalCode === null) {
        child.kill("SIGINT")
        // A backend that ignores SIGINT must not outlive the released workspace.
        setTimeout(() => { if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL") }, 3000).unref()
      }
    }
    let ready = false
    contents.once("destroyed", halt)
    child.once("error", error => {
      clearTimeout(timeout)
      contents.removeListener("destroyed", halt)
      lines.close()
      reject(error)
    })
    child.once("exit", () => {
      clearTimeout(timeout)
      lines.close()
      trackActivity(child, false)
      if (!quitting) notifyWindows("background")
      if (stopping || contents.isDestroyed()) return
      if (!ready) {
        return reject(new Error("Rust 服务启动失败，请检查终端日志"))
      }
      dialog.showErrorBox("Harness", "本地服务已退出，请重新打开工作区。")
      contents.close({ waitForBeforeUnload: false })
    })
    lines.once("line", line => {
      clearTimeout(timeout)
      try {
        const info: Connection = JSON.parse(line)
        if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(info.url) || !/^[a-f0-9]{32}$/.test(info.token)
          || !/^[a-f0-9]{64}$/.test(info.workspace_id)) throw new Error()
        ready = true
        // Subsequent lines report aggregate workspace activity, independently
        // of renderer visibility and the conversation currently selected.
        lines.on("line", message => {
          if (quitting || contents.isDestroyed()) return
          let update
          try { update = JSON.parse(message) } catch { return }
          if (update?.notification) {
            handleDesktopNotification(update.notification, cwd, contents)
            return
          }
          if (typeof update?.active !== "boolean") return
          const runtime = runtimeContexts.get(contents)
          if (runtime) {
            runtime.busy = update.active
            if (update.active) runtime.lastActivity = Date.now()
          }
          trackActivity(child, update.active)
          notifyWindows("background")
        })
        accept({ connection: info, stop: halt })
      } catch { halt(); reject(new Error("无法连接本地服务")) }
    })
  })
}

// Ask a candidate's own service whether it still owns running work, instead
// of trusting only the asynchronous activity line and renderer polling.
async function serverActive(runtime: Runtime): Promise<boolean> {
  try {
    const response = await fetch(runtime.server.url + "/api/tasks", {
      headers: { Authorization: "Bearer " + runtime.server.token, Origin: origin, "X-Harness": "desktop" },
      redirect: "error", signal: AbortSignal.timeout(ACTIVITY_PROBE_TIMEOUT_MS),
    })
    if (!response.ok) return true
    const tasks: unknown = await response.json()
    if (!Array.isArray(tasks)) return true
    return tasks.some(task => {
      if (!task || typeof task !== "object") return true
      const entry = task as {
        status?: unknown; active?: unknown; pending_permissions?: unknown; pending_questions?: unknown; pending_tasks?: unknown
        runtime?: { calls?: unknown; processes?: unknown; tasks?: unknown; agents?: unknown } | null
      }
      return entry.status === "running" || entry.status === "waiting" || entry.active === true
        || !!entry.pending_permissions || !!entry.pending_questions || !!entry.pending_tasks
        || !!(Array.isArray(entry.runtime?.calls) && entry.runtime.calls.length)
        || !!(Array.isArray(entry.runtime?.processes) && entry.runtime.processes.length)
        || !!(Array.isArray(entry.runtime?.tasks) && entry.runtime.tasks.length)
        || !!(Array.isArray(entry.runtime?.agents) && entry.runtime.agents.length)
    })
  } catch {
    // If the service cannot answer, assume it may still own running work.
    return true
  }
}

function chatFolders() {
  return new ChatFolders(managed, join(app.getPath("userData"), "chat-folders"))
}

async function outsideDraft() {
  await mkdir(managed, { recursive: true, mode: 0o700 })
  managed = await realpath(managed)
  return chatFolders().draft(dir => [...runtimeContexts.values()].some(r => r.cwd === dir))
}

// A workspace id is derived from the canonical cwd. Move all staged inputs
// together, then bind the same renderer to a service rooted at the final path.
async function promoteDraft(runtime: Runtime) {
  const { cwd, contents, window } = runtime
  const owner = windows.get(window)!
  const folders = chatFolders()
  const dir = await folders.promote(cwd)
  const next = await startServer(dir, contents).catch(async error => {
    await folders.rollback(dir, cwd)
    throw error
  })
  runtime.stop()
  runtime.browser.shutdown()
  owner.delete(cwd)
  runtime.cwd = dir
  runtime.server = next.connection
  runtime.stop = next.stop
  runtime.browser = new BrowserManager(window, next.connection, dir, contents)
  runtime.browser.setActive(activeWorkspaces.get(window) === runtime)
  owner.set(dir, runtime)
  notifyWindows("config", [contents])
}

async function removeEmptyChat(runtime: Runtime, pendingDelete: string | null) {
  const { cwd, server, window } = runtime
  const folders = chatFolders()
  if (dirname(cwd) !== managed || !await folders.isSessionFolder(cwd)) return
  const inUseElsewhere = () => [...runtimeContexts.values()].some(r =>
    r !== runtime && (r.cwd === cwd || r.cwd.startsWith(cwd + sep)))
  if (inUseElsewhere()) return

  async function list(route: string): Promise<{ id: unknown }[]> {
    const response = await fetch(server.url + route, {
      headers: { Authorization: "Bearer " + server.token, Origin: origin, "X-Harness": "desktop" },
      redirect: "error", signal: AbortSignal.timeout(3000),
    })
    const items = response.ok && await response.json()
    if (!Array.isArray(items)) throw new Error("无法确认目录是否仍在使用")
    return items
  }

  // DELETE /tasks can finish before its final autosave and session removal.
  // Wait for that specific deletion, never for an unrelated fork or archive.
  const deadline = Date.now() + 3000
  for (;;) {
    if (runtime.retiring || runtimeContexts.get(runtime.contents) !== runtime) return
    if (!runtime.inFlight) {
      const [saved, tasks] = await Promise.all([list("/api/sessions"), list("/api/tasks")])
      if (tasks.length || saved.some(item => item.id !== pendingDelete)) return
      if (!saved.length && !runtime.inFlight) break
    }
    if (Date.now() >= deadline) throw new Error("会话目录仍在使用")
    await delay(50)
  }
  if (runtime.retiring || inUseElsewhere() || runtimeContexts.get(runtime.contents) !== runtime) return
  runtime.retiring = true
  try {
    if (activeWorkspaces.get(window) === runtime) await switchWorkspace(null, window, undefined, true)
  } catch (error) {
    runtime.retiring = false
    throw error
  }
  runtime.stop()
  try {
    if (!await folders.remove(cwd)) throw new Error("目录已被替换")
  } finally {
    // Let the renderer receive the DELETE response before releasing its view.
    setTimeout(runtime.dispose, 250).unref()
  }
}

function terminalURL(server: Connection) {
  return server.url.replace("http:", "ws:") + "/api/workspaces/" + server.workspace_id + "/terminal"
}

// Only the bundled renderer can use this session. No Node bridge or token in the page.
async function serve(request: Request, contents: WebContents) {
  const context = runtimeContexts.get(contents)
  if (!context) return new Response(null, { status: 503 })
  const url = new URL(request.url)
  if (url.host !== "harness") return new Response(null, { status: 403 })
  const path = url.pathname
  if (context.retiring) return path === "/desktop/active-session"
    ? Response.json({ session: null }) : new Response(null, { status: 410 })
  if (context.outsideDraft && basename(context.cwd).startsWith(".draft") && request.method === "POST"
    && ["/api/tasks", "/desktop/terminal", "/desktop/browser", "/api/schedules"].includes(path)) {
    context.promoting ??= promoteDraft(context).finally(() => { context.promoting = undefined })
  }
  if (context.promoting) await context.promoting
  const { server, cwd, browser, window } = context
  const get = request.method === "GET"
  if (get && (path === "/" || /^\/assets\/[\w.-]+$/.test(path))) {
    const file = join(web, path === "/" ? "index.html" : path)
    try {
      if (path === "/" || file.endsWith(".html")) {
        const resolved = resolvedAppearance()
        // index.html carries the resolved palette so the first paint matches the
        // stored mode; inline scripts are not allowed by its CSP.
        const html = (await readFile(file, "utf8")).replace("<html ", `<html data-outside-project="${outsideProject(cwd)}" data-theme="${resolved}" data-appearance="${appearance}" data-sidebar-width="${sidebarWidth().width}" `)
        return new Response(html, { headers: { "Content-Type": "text/html; charset=utf-8" } })
      }
      return await net.fetch(pathToFileURL(file).href)
    } catch {
      return new Response("界面资源不存在，请重新加载窗口", { status: 404, headers: { "Content-Type": "text/plain; charset=utf-8" } })
    }
  }
  if (get && path === "/desktop/appearance") return Response.json({ mode: appearance })
  if (get && path === "/desktop/background") return Response.json(backgroundSettings())
  if (get && path === "/desktop/notifications") return Response.json(notificationSettings())
  if (get && path === "/desktop/sidebar") return Response.json(sidebarWidth())
  if (request.method === "POST" && path === "/desktop/sidebar") {
    const body: unknown = await request.json()
    const value = body && typeof body === "object" ? (body as { width?: unknown }).width : undefined
    return Response.json(await saveSidebarWidth(value))
  }
  if (request.method === "POST" && path === "/desktop/background") {
    await saveBackground(await request.json())
    if (!backgroundSettings().background) {
      for (const target of windows.keys()) {
        if (!target.isVisible() && !target.isMinimized()) target.showInactive()
      }
    }
    notifyWindows("background")
    return Response.json(backgroundSettings())
  }
  if (request.method === "POST" && path === "/desktop/appearance") {
    const body: unknown = await request.json()
    const mode = body && typeof body === "object" ? (body as { mode?: unknown }).mode : undefined
    if (!isAppearance(mode)) return Response.json({ error: "无效的外观设置" }, { status: 400 })
    appearance = mode
    nativeTheme.themeSource = mode
    applyAppearance()
    await saveAppearance(mode)
    return Response.json({ mode: appearance })
  }
  if (get && path === "/desktop/projects") {
    return Response.json(await listRecentProjects())
  }
  if (get && path === "/api/sessions/all") {
    const response = await fetch(server.url + path, {
      headers: { Authorization: "Bearer " + server.token, Origin: origin, "X-Harness": "desktop" },
      signal: request.signal,
    })
    if (!response.ok) return response
    const sessions = new Map<string, Record<string, unknown>>((await response.json()).map((entry: { id: string }) => [entry.id, entry]))
    const projects = new Map([...runtimeContexts.values()].map(runtime => [runtime.cwd, runtime]))
    for (const runtime of windows.get(window)?.values() || []) projects.set(runtime.cwd, runtime)
    await Promise.all([...projects.values()].map(async ({ server, cwd }) => {
      try {
        const result = await fetch(server.url + "/api/tasks", {
          headers: { Authorization: "Bearer " + server.token, Origin: origin, "X-Harness": "desktop" },
          signal: AbortSignal.any([request.signal, AbortSignal.timeout(3000)]),
        })
        if (!result.ok) return
        for (const task of await result.json()) {
          const saved = sessions.get(task.session_id)
          sessions.set(task.session_id, {
            id: task.session_id, title: task.title, model: task.model, created: task.created, updated: task.created,
            archived: false, task: null, ...saved, cwd, live_task: task,
          })
        }
      } catch {}
    }))
    for (const entry of sessions.values()) {
      if (typeof entry.cwd === "string" && outsideProject(entry.cwd)) entry.outside_project = true
    }
    return Response.json([...sessions.values()])
  }
  if (get && path === "/desktop/branch") return Response.json(await branchState(cwd))
  if (get && path === "/desktop/branches") return Response.json(await branches(cwd))
  const headers = {
    Authorization: "Bearer " + server.token, Origin: origin,
    "X-Harness": "desktop", "Content-Type": request.headers.get("Content-Type") || "application/json",
    "X-Harness-Thinking": request.headers.get("X-Harness-Thinking") === "1" ? "1" : "0",
  }
  const prefix = "/api/workspaces/" + server.workspace_id + "/"
  if (request.method === "POST" && path === "/desktop/browser") {
    const result = await browser.command(await request.json())
    return Response.json(result)
  }
  if (request.method === "POST" && path.startsWith("/desktop/")) {
    if (path === "/desktop/open" || path === "/desktop/reopen") {
      const answer = await dialog.showOpenDialog(window, {
        properties: ["openDirectory"], defaultPath: path.endsWith("/reopen") ? managed : outsideProject(cwd) ? app.getPath("home") : cwd,
      })
      if (!answer.canceled) await openProject(answer.filePaths[0], window, url.searchParams.get("window") === "new")
    } else if (path === "/desktop/open-project") {
      const body: unknown = await request.json()
      const selected = body && typeof body === "object" ? (body as { path?: unknown }).path : undefined
      if (typeof selected !== "string" || !selected.trim()) throw new Error("需要有效的项目路径")
      const conversation = body && typeof body === "object" ? (body as { session?: unknown }).session : undefined
      if (conversation !== undefined && (typeof conversation !== "string" || !/^[\w.-]+$/.test(conversation))) throw new Error("需要有效的会话")
      const newChat = body && typeof body === "object" ? (body as { newChat?: unknown }).newChat : undefined
      if (newChat !== undefined && typeof newChat !== "boolean") throw new Error("需要有效的新聊天参数")
      const opened = await openProject(selected, window, url.searchParams.get("window") === "new", typeof conversation === "string" ? conversation : undefined, newChat === true)
      return Response.json({ opened })
    } else if (path === "/desktop/pending-session") {
      const conversation = pendingSessions.get(contents) ?? null
      pendingSessions.delete(contents)
      return Response.json({ session: conversation })
    } else if (path === "/desktop/notifications/test") {
      return Response.json({ accepted: await testNotification() })
    } else if (path === "/desktop/notifications") {
      const next = await saveNotifications(await request.json())
      notifyWindows("notifications")
      return Response.json(next)
    } else if (path === "/desktop/active-session") {
      const body: unknown = await request.json()
      const session = body && typeof body === "object" ? (body as { session?: unknown }).session : undefined
      if (session !== null && session !== undefined && (typeof session !== "string" || !session.trim())) throw new Error("需要有效的会话")
      const value = typeof session === "string" ? session : null
      activeSessions.set(contents, value)
      if (value) context.outsideDraft = false
      context.retain = (body as { retain?: boolean } | null)?.retain === true
      context.lastActivity = Date.now()
      return Response.json({ session: value })
    } else if (path === "/desktop/new") {
      if (url.searchParams.get("window") === "new") await openWorkspace(null)
      else await switchWorkspace(null, window, undefined, true)
    } else if (path === "/desktop/terminal") {
      return Response.json({ url: terminalURL(server) })
    } else if (path === "/desktop/memory-folder") {
      // The server names the folders. The page only says which.
      const result = await fetch(server.url + "/api/memory", { headers, redirect: "error" })
      if (!result.ok) return result
      const { folders } = await result.json()
      const folder = url.searchParams.get("scope") === "user" ? folders.user : folders.project
      await mkdir(folder, { recursive: true, mode: 0o700 })
      const error = await shell.openPath(folder)
      if (error) throw new Error(error)
    } else if (path === "/desktop/branch") {
      const body: unknown = await request.json()
      const branch = body && typeof body === "object" ? (body as { branch?: unknown }).branch : undefined
      return Response.json(await switchBranch(cwd, branch))
    } else if (["/desktop/export", "/desktop/reveal", "/desktop/external"].includes(path)) {
      const name = url.searchParams.get("path") || ""
      const artifact = url.searchParams.get("artifact") || ""
      if (path === "/desktop/reveal") {
        const statRes = await fetch(server.url + prefix + "files/stat?" + new URLSearchParams({ path: name }), { headers, redirect: "error" })
        if (!statRes.ok) {
          if (artifact) return Response.json({ error: "工作区原件已移动或删除，可以使用「另存为」导出此版本" }, { status: 404 })
          return statRes
        }
        const file = await resolveWorkspaceFile(cwd, name)
        shell.showItemInFolder(file)
      } else if (path === "/desktop/external") {
        if (!EXTERNAL_OPEN_RE.test(name)) throw new Error("请在文件夹中手动打开此类型的文件")
        if (artifact) {
          const result = await fetch(server.url + prefix + "files/download" + url.search, { headers, redirect: "error" })
          if (!result.ok) return result
          const safeName = basename(name).replace(/[\/:*?"<>|\x00-\x1f]/g, "_") || "artifact"
          const dir = await mkdtemp(join(tmpdir(), "harness-artifact-"))
          artifactDirs.add(dir)
          const tempFile = join(dir, safeName)
          await writeFile(tempFile, new Uint8Array(await result.arrayBuffer()), { mode: 0o600 })
          const answer = await dialog.showMessageBox(window, {
            type: "question", buttons: ["取消", "打开"], cancelId: 0, defaultId: 1,
            message: "使用系统默认应用打开此成果快照？", detail: safeName,
          })
          if (answer.response === 1) {
            const error = await shell.openPath(tempFile)
            if (error) throw new Error(error)
          }
        } else {
          const statRes = await fetch(server.url + prefix + "files/stat?" + new URLSearchParams({ path: name }), { headers, redirect: "error" })
          if (!statRes.ok) return statRes
          const entry = await statRes.json()
          const file = await resolveWorkspaceFile(cwd, name)
          if (entry.directory || !EXTERNAL_OPEN_RE.test(file))
            throw new Error("请在文件夹中手动打开此类型的文件")
          const answer = await dialog.showMessageBox(window, {
            type: "question", buttons: ["取消", "打开"], cancelId: 0, defaultId: 1,
            message: "使用系统默认应用打开原件？", detail: file,
          })
          if (answer.response === 1) {
            const error = await shell.openPath(file)
            if (error) throw new Error(error)
          }
        }
      } else {
        const answer = await dialog.showSaveDialog(window, { defaultPath: basename(name) })
        if (answer.canceled || !answer.filePath) return Response.json({ canceled: true })
        const result = await fetch(server.url + prefix + "files/download" + url.search, { headers, redirect: "error" })
        if (!result.ok) return result
        await writeFile(answer.filePath, new Uint8Array(await result.arrayBuffer()))
      }
    } else return new Response(null, { status: 403 })
    return Response.json({})
  }
  const workspace = path.startsWith(prefix) ? path.slice(prefix.length) : ""
  const allowed = allowedProxyRequest(request.method, path, workspace)
  if (!allowed) {
    return Response.json({ error: `无法访问 ${request.method} ${path}：桌面代理未授权此接口` }, { status: 403 })
  }
  // Any task mutation from the renderer (new turn, message, stop) marks the
  // workspace as just used, even before the server reports active work.
  if (path.startsWith("/api/") && !get) context.lastActivity = Date.now()
  if (!get) context.inFlight++
  let response: Response
  try {
    response = await fetch(server.url + path + url.search, {
      method: request.method, headers, redirect: "error", signal: request.signal,
      body: get ? undefined : await request.arrayBuffer(),
    })
  } finally {
    if (!get) {
      context.inFlight--
      context.lastActivity = Date.now()
    }
  }
  if (response.ok && request.method === "POST" && path === "/api/tasks") context.outsideDraft = false
  if (response.ok && request.method === "DELETE" && /^\/api\/(?:sessions\/[\w.-]+|tasks\/\d+)$/.test(path)) {
    await removeEmptyChat(context, path.startsWith("/api/tasks/") ? url.searchParams.get("session") : null).catch(error => {
      dialog.showErrorBox("Harness", "会话已删除，但未能清理会话文件夹：" + String(error))
    })
  }
  if (response.ok && ((request.method === "POST" && ["/api/providers", "/api/providers/enabled", "/api/models", "/api/models/default", "/api/models/title", "/api/models/advisor", "/api/deepseek"].includes(path)) ||
      (request.method === "PUT" && ["/api/providers", "/api/models"].includes(path)) ||
      (request.method === "DELETE" && ["/api/providers", "/api/models"].includes(path)))) {
    await synchronizeModels(server)
  }
  return response
}

async function openWorkspace(path: string | null, reuseWindow?: BrowserWindow, conversation?: string, newChat = false) {
  // Resolve the draft inside the window's switch queue, so repeated clicks
  // cannot allocate competing directories for the same unsent chat.
  const draft = path === null && reuseWindow
    ? [...(windows.get(reuseWindow)?.values() || [])].find(r => r.outsideDraft && !r.retiring && !r.promoting && !r.inFlight)
    : undefined
  const cwd = path === null ? draft?.cwd ?? await outsideDraft() : await realpath(path)
  const window = reuseWindow || new BrowserWindow({
    width: 1320, height: 840, minWidth: 760, minHeight: 540, show: false,
    titleBarStyle: "hiddenInset", backgroundColor: appearanceTheme[resolvedAppearance()].background,
    ...(process.platform === "darwin" && { trafficLightPosition: { x: 16, y: 15 } }),
    webPreferences: { session: session.fromPartition("harness-ui-" + ++partition), sandbox: true, contextIsolation: true, nodeIntegration: false },
  })
  if (!reuseWindow) {
    windows.set(window, new Map())
    window.on("focus", () => { lastWindow = window })
    window.on("resize", () => {
      const [width, height] = window.getContentSize()
      for (const runtime of windows.get(window)?.values() || []) runtime.view?.setBounds({ x: 0, y: 0, width, height })
    })
    window.on("close", event => {
      if (quitting || !backgroundSettings().background) return
      event.preventDefault()
      lastWindow = window
      // Retain the renderer, browser, PTY and workspace service together.
      if (process.platform === "darwin") window.hide()
      else window.minimize()
    })
    window.once("closed", () => {
      if (lastWindow === window) lastWindow = undefined
      const runtimes = windows.get(window)
      windows.delete(window)
      activeWorkspaces.delete(window)
      updateDockMenu()
      for (const runtime of runtimes?.values() || []) runtime.dispose()
    })
  }
  const runtimes = windows.get(window)!
  let runtime = runtimes.get(cwd)
  if (runtime?.retiring) throw new Error("会话已删除")
  const previous = activeWorkspaces.get(window)
  const view = runtime?.view || (!runtime && reuseWindow ? new WebContentsView({ webPreferences: {
    session: session.fromPartition("harness-ui-" + ++partition), sandbox: true, contextIsolation: true, nodeIntegration: false,
  } }) : undefined)
  const contents = runtime?.contents || view?.webContents || window.webContents
  const ui = contents.session
  try {
    if (!runtime) {
      if (view) {
        const [width, height] = window.getContentSize()
        view.setBounds({ x: 0, y: 0, width, height })
        view.setVisible(false)
        window.contentView.addChildView(view)
      }
      contents.setBackgroundThrottling(false)
      const clipboard = new Set(["clipboard-read", "clipboard-sanitized-write"])
      const trusted = (url: string) => url === origin || url.startsWith(origin + "/")
      ui.setPermissionRequestHandler((_contents, permission, reply, details) => {
        reply(clipboard.has(permission) && trusted(details.requestingUrl))
      })
      ui.setPermissionCheckHandler((_contents, permission, requestingOrigin) => {
        return clipboard.has(permission) && trusted(requestingOrigin)
      })
      contents.setWindowOpenHandler(() => ({ action: "deny" }))
      const preventUnload = (event: Electron.Event) => {
        showWorkspace(window)
        const answer = dialog.showMessageBoxSync(window, {
          type: "warning", buttons: ["继续编辑", "放弃修改"], cancelId: 0, defaultId: 0,
          message: "工作区有未保存的修改，确定放弃吗？",
        })
        if (answer === 1) event.preventDefault()
        else quitting = false
      }
      const prevent = (event: Electron.Event) => event.preventDefault()
      contents.on("will-prevent-unload", preventUnload)
      contents.on("will-navigate", prevent)
      contents.on("will-attach-webview", prevent)
      const started = await startServer(cwd, contents)
      const server = started.connection
      const browser = new BrowserManager(window, server, cwd, contents)
      browser.setActive(false)
      let disposed = false
      const dispose = () => {
        if (disposed) return
        disposed = true
        runtime!.stop()
        runtime!.browser.shutdown()
        runtimeContexts.delete(contents)
        const owner = windows.get(window)
        if (owner && owner.get(runtime!.cwd) === runtime) owner.delete(runtime!.cwd)
        if (activeWorkspaces.get(window) === runtime) activeWorkspaces.delete(window)
        pendingSessions.delete(contents)
        activeSessions.delete(contents)
        ui.webRequest.onBeforeSendHeaders(null)
        if (ui.protocol.isProtocolHandled("app")) ui.protocol.unhandle("app")
        if (!contents.isDestroyed()) {
          contents.removeListener("will-prevent-unload", preventUnload)
          contents.removeListener("will-navigate", prevent)
          contents.removeListener("will-attach-webview", prevent)
        }
        ui.setPermissionRequestHandler(null)
        ui.setPermissionCheckHandler(null)
        if (view && !window.isDestroyed()) window.contentView.removeChildView(view)
        // The first workspace shares the window's own WebContents, which cannot
        // close without closing the window; clear its page instead.
        if (!view) {
          if (!window.isDestroyed() && !contents.isDestroyed()) {
            contents.setBackgroundThrottling(true)
            contents.stop()
            void contents.loadURL("about:blank").catch(() => {})
          }
        } else if (!contents.isDestroyed()) {
          contents.close({ waitForBeforeUnload: false })
        }
        void ui.closeAllConnections().catch(() => {})
        void ui.clearData().catch(() => {})
      }
      runtime = { server, cwd, browser, window, contents, view, dispose, stop: started.stop, outsideDraft: path === null, inFlight: 0, lastActivity: Date.now() }
      runtimeContexts.set(contents, runtime)
      runtimes.set(cwd, runtime)
      contents.once("destroyed", dispose)
      ui.protocol.handle("app", req => serve(req, contents).catch(error =>
        Response.json({ error: error instanceof Error ? error.message : String(error) }, { status: 400 })))
      ui.webRequest.onBeforeSendHeaders({ urls: ["ws://127.0.0.1/*"] }, (details, reply) => {
        if (details.url !== terminalURL(runtime!.server) || details.webContentsId !== contents.id ||
            details.requestHeaders.Origin !== origin) return reply({ cancel: true })
        reply({ requestHeaders: { ...details.requestHeaders, Authorization: "Bearer " + runtime!.server.token } })
      })
      if (conversation) pendingSessions.set(contents, conversation)
      await contents.loadURL(origin + "/")
    } else if (conversation) {
      openSession(contents, conversation)
    } else if (newChat) {
      notifyWindows("newChat", [contents])
    }
    if (previous && previous !== runtime) {
      // The old renderer must still receive its open-project response.
      // Start its idle grace when it actually becomes hidden.
      previous.lastActivity = Date.now()
      previous.browser.setActive(false)
      previous.view?.setVisible(false)
    }
    // Touch the active runtime last so eviction drops the least recently used one.
    runtimes.delete(cwd)
    runtimes.set(cwd, runtime)
    // Disposing a renderer also stops its Rust process. Do not turn a
    // workspace switch into cancellation of someone else's running turn.
    // Busy, retained or recently used workspaces stay; only idle ones count
    // against the budget. Before releasing one, ask its own service so an
    // activity line or retain post still in flight cannot get it killed.
    const others = [...runtimes.values()].filter(r => r !== runtime)
    runtime.lastActivity = Date.now()
    const protectedRuntime = (r: Runtime) =>
      r === previous || r.promoting || r.retiring || r.busy || r.retain || r.inFlight > 0 || Date.now() - r.lastActivity < WORKSPACE_GRACE_MS
    const candidates = others.filter(r => !protectedRuntime(r))
    const protectedCount = others.length - candidates.length
    const keep = Math.max(0, MAX_RETAINED_WORKSPACES - 1 - protectedCount)
    let toDispose = Math.max(0, candidates.length - keep)
    if (toDispose > 0) {
      const active = await Promise.all(candidates.map(candidate => serverActive(candidate)))
      for (const [index, candidate] of candidates.entries()) {
        if (toDispose <= 0) break
        if (active[index]) {
          candidate.busy = true
          candidate.lastActivity = Date.now()
          continue
        }
        // Re-check: a renderer request may have reached this runtime while probing.
        if (protectedRuntime(candidate)) continue
        if (runtimes.get(candidate.cwd) !== candidate) continue
        candidate.dispose()
        toDispose--
      }
    }
    activeWorkspaces.set(window, runtime)
    if (view) {
      window.contentView.addChildView(view)
      view.setVisible(true)
    }
    runtime.browser.setActive(true)
    contents.focus()
    showWorkspace(window)
    updateDockMenu()
    await rememberProject(cwd)
  } catch (error) {
    if (!reuseWindow) window.destroy()
    else if (!runtimes.has(cwd) || runtime !== previous) {
      if (!contents.isDestroyed()) contents.close({ waitForBeforeUnload: false })
    }
    throw error
  }
}

function switchWorkspace(path: string | null, window: BrowserWindow, conversation?: string, newChat = false) {
  const previous = workspaceSwitches.get(window) || Promise.resolve()
  const pending = previous.catch(() => {}).then(() => openWorkspace(path, window, conversation, newChat))
  workspaceSwitches.set(window, pending)
  void pending.finally(() => {
    if (workspaceSwitches.get(window) === pending) workspaceSwitches.delete(window)
  }).catch(() => {})
  return pending
}

app.on("before-quit", () => { quitting = true })
app.on("will-quit", () => { releasePower(); clearArtifactDirs() })
app.on("window-all-closed", () => app.quit())

// An explicit workspace wins. Otherwise restore the last mode or the newest project.
async function startupWorkspace() {
  await loadRecentProjects()
  if (lastProject && outsideProject(lastProject)) return null
  for (const path of [lastProject, ...recentProjects]) {
    if (!path) continue
    try {
      if ((await stat(path)).isDirectory()) return path
    } catch { /* the project moved or was removed */ }
  }
  return null
}

const workspace = process.env.HARNESS_WORKSPACE
if (!app.requestSingleInstanceLock({ workspace })) {
  app.quit()
} else {
  const startup = app.whenReady().then(async () => {
    if (process.platform === "win32") app.setAppUserModelId("com.harness.desktop")
    await Promise.all([loadAppearance(), loadBackground(), loadSidebarWidth(), loadNotifications()])
    managed = await realpath(managed).catch(() => managed)
    await openWorkspace(workspace || await startupWorkspace())
  })
  startup.catch(error => { dialog.showErrorBox("Harness", error.message); app.quit() })
  app.on("activate", () => {
    if (![...windows.keys()].some(window => window.isVisible())) restoreWorkspace()
  })
  app.on("second-instance", (_event, _args, _cwd, data) => {
    void startup.then(async () => {
      if (quitting) return
      if (data && typeof data === "object" && "workspace" in data && typeof data.workspace === "string" && data.workspace) {
        const window = lastWindow || windows.keys().next().value
        if (window) await switchWorkspace(data.workspace, window)
        else await openWorkspace(data.workspace)
      } else restoreWorkspace()
    }).catch(error => dialog.showErrorBox("Harness", error.message))
  })
}
