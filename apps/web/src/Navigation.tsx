import { memo, useEffect, useRef, useState, type CSSProperties } from "react"
import { useQueryClient } from "@tanstack/react-query"
import {
  Share as CopyIcon, Archive, ArchiveRestore, BookOpen, Bot, CalendarClock, Check, ChevronDown, ChevronLeft, ChevronRight,
  Layers, CircleAlert, CirclePause, FileDiff, Folder, FolderInput, FolderOpen, FolderPlus, GitFork, GitPullRequest, Globe, LayoutGrid, MessageSquare,
  ListFilter, LoaderCircle, PanelLeft, PanelRight, Pencil, Search, Settings, Sparkles, SquarePen, SquareTerminal, Trash2, X,
} from "lucide-react"
import type { Info, RecentProject, Task } from "@harness/sdk"
import { groupProjects, type Project, type ProjectView } from "./Projects"
import { api, byCreation } from "./sessions"
import WorkspacePicker from "./WorkspacePicker"
import { deletionWarning, outsideProject } from "./workspace/location"
import { usePanel, type Tab } from "./workspace/state"
import type { SettingsSection } from "./SettingsDialog"
import Menu from "./Menu"
import ScrollTitle from "./ScrollTitle"
import { clampSidebarWidth, loadSidebarWidth, saveSidebarWidth } from "./sidebar"

export function busy(task?: Task) {
  return task?.status === "running" || task?.status === "waiting"
}

export const TITLE_LIMIT = 20
// Count Unicode code points, matching the server's title length rule.
export const titleLength = (value: string) => [...value.trim()].length
const clipInput = (value: string, limit = TITLE_LIMIT) => [...value].slice(0, limit).join("")
const titleError = (value: string, limit = TITLE_LIMIT) => {
  const length = titleLength(value)
  return length === 0 ? "标题不能为空" : length > limit ? `标题最多 ${limit} 个字` : ""
}
type TitleActive = NonNullable<Info["config"]["active"]> & { title_model?: string | null }

function RenameDialog({ entry, active, onClose, onRenamed }: {
  entry: Entry; active?: TitleActive | null; onClose: () => void; onRenamed: (id: string, title: string) => Promise<void>
}) {
  const limit = entry.orchestrator ? 40 : Math.max(TITLE_LIMIT, titleLength(entry.title))
  const dialog = useRef<HTMLDialogElement>(null)
  const [value, setValue] = useState(() => clipInput(entry.title, limit))
  const [model, setModel] = useState(() => active?.title_model || active?.default_model || "")
  const [saving, setSaving] = useState(false)
  const [auto, setAuto] = useState(false)
  const [error, setError] = useState("")
  const busy = saving || auto
  const models = active?.models || []
  useEffect(() => { if (dialog.current && !dialog.current.open) dialog.current.showModal() }, [])
  const close = () => { if (!busy) dialog.current?.close() }
  async function save() {
    const title = value.trim()
    const invalid = titleError(title, limit)
    if (invalid) { setError(invalid); return }
    if (title === entry.title) { dialog.current?.close(); return }
    setSaving(true); setError("")
    try {
      await api.renameSession(entry.key, title)
      await onRenamed(entry.key, title)
      dialog.current?.close()
    } catch (reason) { setError(String(reason instanceof Error ? reason.message : reason)) }
    finally { setSaving(false) }
  }
  async function generate() {
    setAuto(true); setError("")
    try {
      const next = await api.autoTitleSession(entry.key, model || undefined)
      const title = next.title || value
      setValue(clipInput(title, limit))
      await onRenamed(entry.key, title)
      dialog.current?.close()
    } catch (reason) { setError(String(reason instanceof Error ? reason.message : reason)) }
    finally { setAuto(false) }
  }
  return <dialog ref={dialog} className="rename-dialog" aria-label="重命名会话"
    onCancel={event => { event.preventDefault(); close() }}
    onClose={onClose}
    onClick={event => { if (event.target === event.currentTarget) close() }}>
    <form className="rename-form" autoComplete="off" aria-busy={busy} onSubmit={event => { event.preventDefault(); void save() }}>
      <header><h3>{entry.orchestrator ? "重命名项目" : "重命名会话"}</h3><button type="button" className="icon-button" aria-label="关闭" disabled={busy} onClick={close}><X size={16}/></button></header>
      <label className="rename-field">
        <span>会话名称</span>
        <span className="rename-input">
          <input autoFocus value={value} disabled={busy} spellCheck={false} placeholder={`输入名称（最多 ${limit} 字）`}
            onChange={event => { setValue(clipInput(event.target.value, limit)); setError("") }}
            onKeyDown={event => { if (event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); close() } }}/>
          <small className={titleLength(value) > limit ? "over" : undefined}>{titleLength(value)}/{limit}</small>
        </span>
      </label>
      <label className="rename-field">
        <span>自动命名模型</span>
        <select value={model} disabled={busy} onChange={event => { setModel(event.target.value); setError("") }}>
          {!models.length && <option value={model}>{model || "跟随默认模型"}</option>}
          {models.map(item => <option key={item} value={item}>{item}{item === active?.default_model ? "（默认模型）" : ""}</option>)}
          {active?.title_model && !models.includes(active.title_model) && <option value={active.title_model}>{active.title_model}（自动命名模型）</option>}
        </select>
      </label>
      <p className="rename-help">标题最长 {limit} 个字。自动命名会读取会话内容并生成标题，可能需要几秒。</p>
      {error && <p className="rename-error" role="alert">{error}</p>}
      <footer>
        <button type="button" disabled={busy} onClick={() => void generate()}>
          {auto ? <><LoaderCircle size={14} className="spinner"/>正在生成…</> : <><Sparkles size={14}/>自动命名</>}
        </button>
        <span className="rename-spacer"/>
        <button type="button" disabled={busy} onClick={close}>取消</button>
        <button type="submit" className="primary" disabled={busy || !!titleError(value, limit)}>{saving ? <><LoaderCircle size={14} className="spinner"/>正在保存…</> : "保存"}</button>
      </footer>
    </form>
  </dialog>
}

const mac = navigator.platform.startsWith("Mac")
const mod = mac ? "⌘" : "Ctrl+"
const compact = window.matchMedia("(max-width: 850px)")
const split = window.matchMedia("(max-width: 1150px)")
const projectSplit = window.matchMedia("(max-width: 980px)")
export type Entry = { interrupted?: boolean; key: string; title: string; task?: Task; cwd?: string; archived?: boolean; created?: number; project_id?: string | null; orchestrator?: boolean }
export type SessionAction = "archive" | "restore" | "delete"
export type BatchResult = { done: number; skipped: number; failed: string[] }
type Projects = {
  cwd: string
  /** Only explicitly added folders, in sidebar order. */
  projects: RecentProject[] | undefined
  switchProject: (path?: string | null, newWindow?: boolean, session?: string, newChat?: boolean) => void
}

type Props = Projects & {
  groups: Project[]; project?: ProjectView; creatingProject: boolean
  entries: Entry[]; outsideChats: Entry[]; conversations: Record<string, Entry[]>; current?: Task; hasWorkspace: boolean; unavailable: boolean
  forkCurrent: () => void; forkEntry?: (entry: Entry) => void; forking?: boolean
  newTask: () => void; newProject: () => void; resume: (entry: Entry) => void; settings: (section?: SettingsSection) => void
  navigate: (delta: number) => void; back: boolean; forward: boolean
  changeSession: (entry: Entry, action: SessionAction) => void; changing?: string
  batchSessions?: (entries: Entry[], action: "archive" | "delete") => Promise<BatchResult>
  moveSession: (entry: Entry, project_id: string | null) => void | Promise<void>
  info?: Info
  onSessionRenamed?: (id: string, title: string) => void
}

// The sidebar keeps its props stable (memoized lists and stable handlers), so
// polling that returns the same data or a transcript update elsewhere in the
// window never commits this tree.
export const Navigation = memo(function Navigation({ groups, project, creatingProject, entries, outsideChats, conversations, current, newTask, newProject, resume, settings, hasWorkspace, unavailable, navigate, back, forward, changeSession, changing, batchSessions, moveSession, forkCurrent, forkEntry, forking, info, onSessionRenamed, ...projects }: Props) {
  const { cwd, projects: known, switchProject } = projects
  const rows = known ?? []
  const client = useQueryClient()
  const active = info?.config.active as TitleActive | null | undefined
  const [editing, setEditing] = useState<{ key: string; value: string; limit: number; error: string; saving: boolean } | null>(null)
  const [dialogEntry, setDialogEntry] = useState<Entry | null>(null)
  const [dialogKey, setDialogKey] = useState(0)
  const renameInput = useRef<HTMLInputElement>(null)
  const [searching, find] = useState(false)
  // Each project keeps its own folds while the window is open, so opening
  // another project's conversation leaves the other lists as they are.
  const [expanded, expand] = useState<Record<string, boolean>>({})
  const [folded, fold] = useState<Record<string, boolean>>({})
  const [runningOnly, limit] = useState(false)
  const [archivedOnly, showArchived] = useState(false)
  const [more, showMore] = useState(false)
  const [filter, search] = useState("")
  const [projectGroupsOpen, showProjectGroups] = useState(true)
  const [groupBusy, setGroupBusy] = useState<Record<string, "archive" | "delete">>({})
  const [moving, setMoving] = useState<Entry>()
  const [groupNotice, setGroupNotice] = useState("")
  const [collapsed, collapse] = useState(false)
  const [drawer, setDrawer] = useState(false)
  const [sidebarWidth, setSidebarWidth] = useState(loadSidebarWidth)
  const widthRef = useRef(sidebarWidth)
  const resize = useRef<{ startX: number; startWidth: number } | undefined>(undefined)
  const foldProject = (path: string) => fold(map => ({ ...map, [path]: !map[path] }))
  const input = useRef<HTMLInputElement>(null)
  const tab = usePanel(s => s.tab)
  const splitWidth = project && tab === "summary" ? projectSplit : split
  const narrow = () => compact.matches || (!!tab && splitWidth.matches)
  const [overlay, setOverlay] = useState(narrow)
  const visible = overlay ? drawer : !collapsed
  const toggle = () => overlay ? setDrawer(!drawer) : collapse(!collapsed)
  const selectedEntry = entries.find(entry => entry.key === current?.session_id)
  const filtering = searching || runningOnly || archivedOnly
  const recent = outsideProject ? byCreation([...entries, ...outsideChats]) : entries
  const matches = recent.filter(entry => filtering || !entry.project_id).filter(entry => runningOnly ? busy(entry.task) : !!entry.archived === archivedOnly)
    .filter(entry => (entry.title ?? "").toLowerCase().includes(filter.trim().toLowerCase()))
  function create() { search(""); find(false); showArchived(false); limit(false); setDrawer(false); newTask() }
  function createProject() { search(""); find(false); showArchived(false); limit(false); showProjectGroups(true); setDrawer(false); newProject() }
  function openProject(path?: string | null, newWindow?: boolean, newChat?: boolean) { setDrawer(false); switchProject(path, newWindow, undefined, newChat) }
  function focusSearch() {
    find(true)
    if (overlay) setDrawer(true)
    else collapse(false)
    requestAnimationFrame(() => { input.current?.focus(); input.current?.select() })
  }
  useEffect(() => { search(""); find(false); showArchived(false); limit(false); setDrawer(false) }, [cwd])
  useEffect(() => { document.documentElement.style.setProperty("--sidebar-width", sidebarWidth + "px") }, [sidebarWidth])
  useEffect(() => {
    const update = () => { setOverlay(narrow()); setDrawer(false) }
    update()
    compact.addEventListener("change", update)
    splitWidth.addEventListener("change", update)
    return () => { compact.removeEventListener("change", update); splitWidth.removeEventListener("change", update) }
  }, [!!tab, splitWidth])
  useEffect(() => {
    function keydown(e: KeyboardEvent) {
      if (e.defaultPrevented || e.isComposing || document.querySelector("dialog[open]")) return
      if (e.key === "Escape") { if (searching) { find(false); search("") } else setDrawer(false); return }
      if (!(mac ? e.metaKey : e.ctrlKey) || e.shiftKey || e.altKey || (e.target as HTMLElement).closest(".pty, .cm-editor")) return
      switch (e.key.toLowerCase()) {
        case "k": focusSearch(); break
        case "n": create(); break
        case "b": toggle(); break
        case ",": settings(); break
        default: return
      }
      e.preventDefault()
    }
    window.addEventListener("keydown", keydown)
    return () => window.removeEventListener("keydown", keydown)
  })
  const sideToggle = <button className="icon-button sidebar-toggle" aria-label="切换侧栏" title={`切换侧栏 (${mod}B)`} aria-expanded={visible} onClick={toggle}><PanelLeft size={17}/></button>

  // Up to five conversations, or all of them once expanded; a selected one
  // past the fifth takes the last place.
  const shown = (path: string, items: Entry[], all: boolean) => {
    if (all || expanded[path] || items.length <= 5) return items
    const at = items.findIndex(entry => entry.key === current?.session_id)
    return at >= 5 ? [...items.slice(0, 4), items[at]] : items.slice(0, 5)
  }
  const foldButton = (path: string, name: string) => {
    const open = !folded[path]
    return <button className="icon-button project-fold" title={open ? "收起会话" : "展开会话"} aria-label={`${open ? "收起" : "展开"} ${name} 的会话`}
      aria-expanded={open} onClick={() => foldProject(path)}><ChevronDown/></button>
  }
  async function refreshTitles() {
    for (const queryKey of [["sessions"], ["sessions", "all"], ["sessions", "overview"], ["tasks"]]) {
      await client.invalidateQueries({ queryKey })
    }
  }
  async function renamed(id: string, title: string) {
    client.setQueriesData<{ id: string; title: string }[]>({ queryKey: ["sessions"] }, rows =>
      Array.isArray(rows) ? rows.map(row => row?.id === id ? { ...row, title } : row) : rows)
    client.setQueryData<{ session_id: string; title: string }[]>(["tasks"], rows =>
      Array.isArray(rows) ? rows.map(row => row?.session_id === id ? { ...row, title } : row) : rows)
    onSessionRenamed?.(id, title)
    await refreshTitles()
  }
  function startRename(entry: Entry) {
    const limit = Math.max(TITLE_LIMIT, titleLength(entry.title))
    setEditing({ key: entry.key, value: clipInput(entry.title, limit), limit, error: "", saving: false })
    requestAnimationFrame(() => { renameInput.current?.focus(); renameInput.current?.select() })
  }
  async function submitRename() {
    if (!editing || editing.saving) return
    const title = editing.value.trim()
    const original = entries.find(item => item.key === editing.key)?.title ?? ""
    if (!title || title === original) { setEditing(null); return }
    const invalid = titleError(title, editing.limit)
    if (invalid) { setEditing({ ...editing, error: invalid }); return }
    setEditing({ ...editing, saving: true, error: "" })
    try {
      await api.renameSession(editing.key, title)
      setEditing(null)
      await renamed(editing.key, title)
    } catch (reason) {
      setEditing(current => current ? { ...current, saving: false, error: String(reason instanceof Error ? reason.message : reason) } : current)
    }
  }
  function actions(entry: Entry, inline = false) {
    const label = entry.archived ? "取消归档" : "归档会话"
    const reason = busy(entry.task) ? "请先停止任务" : changing ? "正在处理会话" : ""
    const archiveReason = reason || (entry.archived === undefined ? "会话尚未保存" : "")
    return <>
      {inline && <button title="重命名会话" aria-label="重命名会话" onClick={() => entry.project_id ? setDialogEntry(entry) : startRename(entry)}>
        <Pencil size={15}/>
      </button>}
      {forkEntry && <button title={reason || (forking ? "正在分叉会话" : "分叉会话")} aria-label="分叉会话" disabled={!!reason || !!forking}
        onClick={() => forkEntry(entry)}><GitFork size={15}/>{!inline && "分叉会话"}</button>}
      <button title={archiveReason || label} aria-label={label} disabled={!!archiveReason}
        onClick={() => changeSession(entry, entry.archived ? "restore" : "archive")}>
        {entry.archived ? <ArchiveRestore size={15}/> : <Archive size={15}/>}{!inline && label}
      </button>
      <button className="delete-session" title={reason || "删除会话"} aria-label="删除会话" disabled={!!reason}
        onClick={() => changeSession(entry, "delete")}><Trash2 size={15}/>{!inline && "删除会话"}</button>
    </>
  }
  function sessionRow(entry: Entry, withActions: boolean) {
    const { key, title, task } = entry
    const selected = key === current?.session_id
    if (editing?.key === key) {
      return <div key={key} className="session-row editing">
        <form className="session-rename" onSubmit={event => { event.preventDefault(); void submitRename() }}>
          <input ref={renameInput} aria-label="会话名称" value={editing.value} disabled={editing.saving}
            placeholder={`输入会话名称（最多 ${editing.limit} 字）`} spellCheck={false} autoComplete="off"
            onChange={event => setEditing(current => current ? { ...current, value: clipInput(event.target.value, current.limit), error: "" } : current)}
            onKeyDown={event => {
              if (event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); event.stopPropagation(); setEditing(null) }
            }}
            onBlur={event => {
              if (!editing.saving && !event.currentTarget.form?.contains(event.relatedTarget as Node | null)) void submitRename()
            }}/>
          <span className="session-rename-count">{titleLength(editing.value)}/{editing.limit}</span>
          {editing.saving && <LoaderCircle className="spinner session-rename-spinner"/>}
          {editing.error && <p className="session-rename-error" role="alert">{editing.error}</p>}
        </form>
      </div>
    }
    return <div key={key} className="session-row">
      <button aria-label={title} aria-current={selected ? "page" : undefined} className={selected ? "session selected" : "session"}
        disabled={changing === key} onClick={() => { setDrawer(false); resume(entry) }}>
        <ScrollTitle text={title}/>
        <span className="session-state" aria-hidden="true">
          {task?.pending_permissions || task?.pending_questions || (task?.interrupted ?? entry.interrupted) ? <CirclePause className="waiting"/> :
            busy(task) || changing === key ? <LoaderCircle className="spinner"/> : task?.status === "error" ? <CircleAlert className="failed"/> : null}
        </span>
      </button>
      {withActions && <div className="session-actions">{actions(entry, true)}</div>}
    </div>
  }
  function sessions(path: string, items: Entry[], all = false) {
    return <div className="session-list">
      {shown(path, items, all).map(entry => sessionRow(entry, path === cwd && (!entry.cwd || entry.cwd === cwd)))}
      {items.length > 5 && !all && <button className="expand-list" onClick={() => expand(map => ({ ...map, [path]: !map[path] }))}>{expanded[path] ? "收起显示" : "展开显示"}</button>}
      {!items.length && <small>{path === cwd && (filter || runningOnly) ? "没有匹配的会话" : archivedOnly ? "暂无已归档会话" : "暂无会话"}</small>}
    </div>
  }
  function openTab(name: Tab) {
    setDrawer(false)
    const next = usePanel.getState().tab
    usePanel.setState({ tab: next === name ? null : name, turn: "" })
  }
  function openSettings(section: SettingsSection) { setDrawer(false); settings(section) }
  function projectRows(items: Project[], local: boolean) {
    return items.map(group => {
      const selected = local && group.id === project?.id
      const waiting = group.entries.some(e => e.task?.pending_questions || e.task?.pending_permissions || (e.task?.interrupted ?? e.interrupted))
      const running = group.entries.some(e => busy(e.task))
      const action = groupBusy[group.id]
      return <div className="project-group" key={group.id}>
        <button className="project-group-title" aria-current={selected ? "page" : undefined}
          onClick={() => { setDrawer(false); resume(group.main ?? group.entries[0]) }}>
          <Layers/><ScrollTitle text={group.name}/>
          <span className="project-state" aria-hidden="true">
            {waiting ? <span className="project-dot" aria-label="等你确认"/> : running ? <LoaderCircle className="spinner"/> : null}
          </span>
        </button>
        {local && batchSessions && <div className="project-group-actions">
          <button title="归档项目" aria-label={`归档项目 ${group.name}`} disabled={!!action || running}
            onClick={() => void runGroupAction(group, "archive")}><Archive/></button>
          <button className="delete-group" title="删除项目" aria-label={`删除项目 ${group.name}`} disabled={!!action || running}
            onClick={() => void runGroupAction(group, "delete")}><Trash2/></button>
        </div>}
      </div>
    })
  }
  function summarize(action: "archive" | "delete", result: BatchResult) {
    const verb = action === "archive" ? "归档" : "删除"
    const parts: string[] = []
    if (result.done) parts.push(`已${verb} ${result.done} 个会话`)
    if (result.skipped) parts.push(`跳过 ${result.skipped} 个（运行中或未保存）`)
    if (result.failed.length) parts.push(`${result.failed.length} 个失败：${result.failed[0]}`)
    return parts.length ? parts.join("，") : "没有可处理的会话"
  }
  async function runGroupAction({ id: projectId, name, entries: items }: Project, action: "archive" | "delete") {
    if (!batchSessions || groupBusy[projectId]) return
    if (action === "delete") {
      const ok = window.confirm(`删除项目「${name}」的全部 ${items.length} 个会话？\n${deletionWarning}`)
      if (!ok) return
    }
    setGroupBusy(map => ({ ...map, [projectId]: action }))
    setGroupNotice("")
    try {
      const result = await batchSessions(items, action)
      const text = `项目「${name}」：${summarize(action, result)}`
      setGroupNotice(text)
    } catch (error) {
      const text = `项目「${name}」操作失败：${error instanceof Error ? error.message : String(error)}`
      setGroupNotice(text)
    } finally {
      setGroupBusy(map => {
        const next = { ...map }
        delete next[projectId]
        return next
      })
    }
  }
  return <>
    {visible && overlay && <div className="sidebar-shade" onClick={() => setDrawer(false)}/>}
    {visible && <aside className={overlay ? "drawer" : ""} aria-label="侧栏" style={{ "--sidebar-width": sidebarWidth + "px" } as CSSProperties}>
      {!overlay && <div className="sidebar-resizer" role="separator" aria-orientation="vertical" aria-label="调整侧栏宽度"
        onPointerDown={event => {
          event.preventDefault()
          event.currentTarget.setPointerCapture(event.pointerId)
          const rendered = event.currentTarget.parentElement?.getBoundingClientRect().width
          resize.current = { startX: event.clientX, startWidth: rendered || sidebarWidth }
        }}
        onPointerMove={event => {
          if (!resize.current || !event.currentTarget.hasPointerCapture(event.pointerId)) return
          const next = clampSidebarWidth(resize.current.startWidth + event.clientX - resize.current.startX, window.innerWidth)
          widthRef.current = next
          setSidebarWidth(next)
        }}
        onPointerUp={event => {
          if (!resize.current) return
          resize.current = undefined
          if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId)
          saveSidebarWidth(widthRef.current)
        }}
        onPointerCancel={() => { resize.current = undefined }}
        onDoubleClick={() => { const next = 272; widthRef.current = next; setSidebarWidth(next); saveSidebarWidth(next) }}/>}
      <div className="sidebar-titlebar">
        {sideToggle}
        <button className="icon-button" title="后退到上一个会话" disabled={!back} onClick={() => navigate(-1)}><ChevronLeft size={16}/></button>
        <button className="icon-button" title="前进到下一个会话" disabled={!forward} onClick={() => navigate(1)}><ChevronRight size={16}/></button>
      </div>
      <div className="brand">
        <strong className="brand-name"><span className="welcome-mark">H</span>Harness</strong>
        <button className="icon-button" title={archivedOnly ? "返回会话列表" : "查看已归档会话"} aria-label="已归档会话" aria-pressed={archivedOnly}
          onClick={() => { showArchived(!archivedOnly); limit(false) }}><Archive size={16}/></button>
        <button className="icon-button" title="仅显示运行中的会话" aria-pressed={runningOnly} onClick={() => { limit(!runningOnly); showArchived(false) }}><ListFilter size={17}/></button>
        <button className="icon-button" title={`搜索会话 (${mod}K)`} aria-pressed={searching} onClick={() => {
          if (searching) { find(false); search("") } else focusSearch()
        }}><Search size={16}/></button>
      </div>
      {searching && <div className="search">
        <Search size={15}/><input ref={input} aria-label="搜索历史" placeholder={outsideProject ? "搜索无项目聊天" : "搜索当前工作区的会话"} value={filter} onChange={e => search(e.target.value)}
          onKeyDown={e => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing && matches[0]) { setDrawer(false); resume(matches[0]) }
          }}/>
        <button className="icon-button" aria-label="关闭搜索" onClick={() => { search(""); find(false) }}><X size={14}/></button>
      </div>}
      <div className="sidebar-scroll">
        {!filtering && <div className="workspace-switch">
          <WorkspacePicker sidebar cwd={cwd} projects={rows} onSelect={openProject}/>
          <button className="icon-button" title="添加工作区" aria-label="添加工作区" onClick={() => openProject()}><FolderPlus size={16}/></button>
        </div>}
        {!searching && <div className="shortcuts">
          <button aria-label="新建任务" title={`新聊天 (${mod}N)`} onClick={create}><SquarePen/>新聊天</button>
          <button aria-label="新建项目" aria-pressed={creatingProject} onClick={createProject}><FolderPlus/>新建项目</button>
          <button aria-expanded={more} onClick={() => showMore(!more)}><LayoutGrid/>{more ? "收起" : "更多"}</button>
          {more && <>
            <button onClick={() => openSettings("capabilities")}><Bot/>智能体</button>
            <button onClick={() => openTab("changes")}><GitPullRequest/>代码审查</button>
            <button onClick={() => openTab("browser")}><Globe/>浏览器</button>
            <button onClick={() => openTab("terminal")}><SquareTerminal/>终端</button>
            <button onClick={() => openSettings("schedules")}><CalendarClock/>定时任务</button>
            <button onClick={() => openSettings("memory")}><BookOpen/>记忆</button>
          </>}
        </div>}
        {!filtering && groups.length > 0 && <>
          <div className="section-heading project-groups-heading">
            <h3>项目</h3>
            <button className="icon-button project-groups-toggle" aria-label={projectGroupsOpen ? "收起项目" : "展开项目"}
              aria-expanded={projectGroupsOpen} onClick={() => showProjectGroups(open => !open)}><ChevronDown size={15}/></button>
          </div>
          {projectGroupsOpen && <div className="project-groups" aria-label="项目">{projectRows(groups, true)}</div>}
        </>}
        <div className="section-heading"><h3>{archivedOnly ? "已归档" : runningOnly ? "运行中" : searching ? "搜索结果" : "最近聊天"}</h3>
          {(archivedOnly || runningOnly) && <button className="icon-button exit-archive" aria-label="返回会话列表" onClick={() => { showArchived(false); limit(false) }}><X size={15}/></button>}
        </div>
        <nav className="project-list" aria-label="会话">
          <div className="project-row current" key={cwd}>
            {sessions(cwd, matches, filtering)}
          </div>
          {!filtering && outsideProject && projectRows(groupProjects(outsideChats), false)}
          {!filtering && !outsideProject && outsideChats.some(item => !item.archived) && <div className="project-row">
            <button className="project" onClick={() => openProject(null)}><MessageSquare/>无项目</button>
            {foldButton("outside", "无项目")}
            <button className="icon-button project-new-chat" title="新聊天" aria-label="新建无项目聊天" onClick={() => openProject(null)}><SquarePen/></button>
            {!folded.outside && <>
              {projectRows(groupProjects(outsideChats), false)}
              {sessions("outside", outsideChats.filter(item => !item.archived && !item.project_id))}
            </>}
          </div>}
          {!filtering && rows.some(row => row.path !== cwd) && <div className="section-heading"><h3>其他工作区</h3></div>}
          {!filtering && rows.filter(row => row.path !== cwd).map(row => {
            const items = (conversations[row.path] || []).filter(item => !item.archived)
            return <div className="project-row" key={row.path}>
              <button className="project" title={row.path} onClick={() => openProject(row.path)}><Folder/><span className="truncate">{row.name}</span></button>
              {foldButton(row.path, row.name)}
              <button className="icon-button project-new-chat" title="新聊天" aria-label={`在 ${row.name} 新聊天`} onClick={() => openProject(row.path, false, true)}><SquarePen/></button>
              {!folded[row.path] && <>
                {projectRows(groupProjects(items), false)}
                {(!items.length || items.some(item => !item.project_id)) && sessions(row.path, items.filter(item => !item.project_id))}
              </>}
            </div>
          })}
          {unavailable && <small>工作区列表暂不可用</small>}
        </nav>
        {groupNotice && <small className="project-groups-feedback" role="status">{groupNotice}</small>}
      </div>
      <div className="sidebar-footer">
        <button className="settings-entry" aria-label="设置" title={`设置 (${mod},)`} onClick={() => openSettings("models")}><span className="avatar">H</span>Harness</button>
        <button className="icon-button" title="偏好设置" aria-label="偏好选项" onClick={() => openSettings("models")}><Settings size={19}/></button>
        <button className="icon-button" aria-label="工作空间" title="工作空间" aria-expanded={!!tab && tab !== "summary"} disabled={!hasWorkspace}
          onClick={() => usePanel.setState({ tab: tab && tab !== "summary" ? null : "files" })}><PanelRight size={18}/></button>
      </div>
    </aside>}
    <header className={"titlebar" + (!visible || overlay ? " standalone" : "")}>
      {!visible && sideToggle}
      {project?.main && project.main.key !== project.selected && <button className="project-back" aria-label="返回项目主对话" onClick={() => project.open(project.main!)}><ChevronLeft size={15}/><ScrollTitle text={project.name}/></button>}
      <Menu className="task-menu" label="会话菜单" trigger={<><ScrollTitle text={creatingProject ? "新建项目" : current?.title || "新聊天"}/><ChevronDown size={13}/></>}>
        <button onClick={create}><SquarePen size={15}/>新聊天</button>
        <button onClick={() => openTab("changes")}><FileDiff size={15}/>查看更改</button>
        <button onClick={() => openTab("terminal")}><SquareTerminal size={15}/>终端</button>
        {selectedEntry && <>
          <button onClick={() => { setDialogEntry(selectedEntry); setDialogKey(key => key + 1); setEditing(null) }}><Pencil size={15}/>{selectedEntry.orchestrator ? "重命名项目…" : "重命名…"}</button>
          {!selectedEntry.orchestrator && <button onClick={() => setMoving(selectedEntry)}><FolderInput size={15}/>移动到项目…</button>}
          {actions(selectedEntry)}
        </>}
      </Menu>
      {project?.main?.key && project.selected === project.main.key && <span className="main-caption">主对话</span>}
      <div className="header-actions">
        {!visible && <button className="icon-button" aria-label="工作空间" title="工作空间" disabled={!hasWorkspace} onClick={() => openTab("files")}><FolderOpen size={16}/></button>}
        {current && <button className="icon-button" title="复制会话" onClick={() => window.dispatchEvent(new Event("harness:copy-chat"))}><CopyIcon size={16}/></button>}
        {current && <button className="icon-button" title={forking ? "正在分叉会话" : busy(current) ? "请先停止任务" : "分叉会话"} aria-label="分叉会话"
          disabled={forking || busy(current)} onClick={forkCurrent}><GitFork size={16}/></button>}
        {project && tab !== "summary" && <button className="show-tasks" title="项目任务" onClick={() => openTab("summary")}><PanelRight size={16}/>任务</button>}
        {!tab && !project && <button className="icon-button" title="打开摘要" disabled={!hasWorkspace} onClick={() => openTab("summary")}><PanelRight size={16}/></button>}
      </div>
    </header>
    {moving && <dialog className="rename-dialog move-project" aria-label="移动到项目" ref={el => { if (el && !el.open) el.showModal() }} onClose={() => setMoving(undefined)}>
      <header><h3>移动到项目</h3><button aria-label="关闭" onClick={() => setMoving(undefined)}><X size={16}/></button></header>
      {!groups.length && <p>请先在当前工作区新建一个项目。</p>}
      {groups.map(g => <button key={g.id} disabled={g.id === moving.project_id} onClick={() => { void moveSession(moving, g.id); setMoving(undefined) }}>
        <Layers size={16}/><span className="truncate">{g.name}</span>{g.id === moving.project_id && <Check size={15}/>}
      </button>)}
      {moving.project_id && <button onClick={() => { void moveSession(moving, null); setMoving(undefined) }}><FolderInput size={16}/>移出项目</button>}
    </dialog>}
    {dialogEntry && <RenameDialog key={dialogKey} entry={dialogEntry} active={active} onClose={() => setDialogEntry(null)}
      onRenamed={renamed}/>}
  </>
})
