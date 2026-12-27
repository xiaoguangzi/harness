import { useEffect, useRef, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, ChevronRight, Folder, FolderOpen, FolderPlus, GitBranch, GitFork, Laptop, MoreHorizontal, Plus } from "lucide-react"
import { desktop, type Branch, type RecentProject } from "@harness/sdk"
import { branchLabel, useBranch } from "./Branches"
import Menu from "./Menu"
import { basename } from "./workspace/state"

// The selected project and its checkout, set like Codex's composer bar: the
// host and the project are always visible above the input, and the overflow
// menu holds a new worktree toggle and the branch picker.
export default function ProjectContext({ cwd, projects, onProject, onNewChat, worktree, onWorktree, creating, running }: {
  cwd: string
  projects?: RecentProject[]
  onProject: (path?: string, newChat?: boolean) => Promise<unknown> | void
  onNewChat: () => void
  worktree: boolean
  onWorktree: (value: boolean) => void
  /** Only a new conversation can choose a worktree of its own. */
  creating: boolean
  running: boolean
}) {
  const client = useQueryClient()
  const projectName = cwd.endsWith("/.harness/workspaces/default") ? "默认工作区" : basename(cwd) || "工作区"
  const list = projects ?? []
  const rows = projects && !list.length ? [{ path: cwd, name: projectName }] : list
  const head = useBranch(cwd, running)
  const state = head.data
  const isRepo = !!(state && (state.branch || state.sha))
  const [more, showMore] = useState(false)
  const [branchList, showBranches] = useState(false)
  // Branch state follows the checkout while a task runs, and refreshes whenever
  // the branch list opens: another app or a terminal may have moved HEAD.
  const branchListVisible = more && branchList && isRepo
  useEffect(() => { if (branchListVisible) void head.refetch() }, [branchListVisible])
  const [busy, wait] = useState(false)
  const [problem, report] = useState("")
  const [switching, switchingTo] = useState(false)
  const [notice, inform] = useState("")
  const root = useRef<HTMLDivElement>(null)
  const trigger = useRef<HTMLButtonElement>(null)
  const branches = useQuery({ queryKey: ["branches", cwd], queryFn: desktop.branches, enabled: more && branchList && isRepo })
  function closeMore(focus = false) {
    showMore(false)
    showBranches(false)
    report("")
    if (focus) trigger.current?.focus()
  }
  useEffect(() => { closeMore() }, [cwd])
  useEffect(() => {
    if (!notice) return
    const timer = window.setTimeout(() => inform(""), 1800)
    return () => clearTimeout(timer)
  }, [notice])
  useEffect(() => {
    if (!more) return
    function outside(event: Event) {
      if (!root.current?.contains(event.target as Node)) closeMore()
    }
    function escape(event: KeyboardEvent) {
      if (event.key !== "Escape") return
      closeMore(true)
      event.preventDefault()
    }
    document.addEventListener("pointerdown", outside)
    document.addEventListener("keydown", escape)
    return () => {
      document.removeEventListener("pointerdown", outside)
      document.removeEventListener("keydown", escape)
    }
  }, [more])
  async function switchTo(path?: string, newChat = false) {
    if (switching) return
    closeMore()
    switchingTo(true)
    try { await onProject(path, newChat) }
    finally { switchingTo(false) }
  }
  async function pick(branch: Branch) {
    wait(true); report("")
    try {
      const next = await desktop.switchBranch(branch.name)
      client.setQueryData(["branch", cwd], next)
      client.setQueryData(["branches", cwd], (items: Branch[] | undefined) => items?.map(item => ({ ...item, current: item.name === branch.name })))
      closeMore()
      inform("已切换到 " + branch.name)
      // The checkout replaced files: what the panels show is out of date.
      for (const scope of ["tree", "file", "changes", "diff", "search"]) void client.invalidateQueries({ queryKey: [scope] })
    } catch (error) { report(String(error)) } finally { wait(false) }
  }
  return <div className="composer-context" ref={root}>
    <span className="context-host"><Laptop size={15}/>此计算机</span>
    <Menu className="context-project" label={`选择工作区：${projectName}`} title={cwd}
      trigger={<><Folder size={15}/><span className="truncate">{projectName}</span></>}>
      <span className="menu-label">{switching ? "正在打开…" : "工作区"}</span>
      {rows.map(project => <button key={project.path} title={project.path} disabled={switching || project.path === cwd}
        aria-current={project.path === cwd ? "true" : undefined} onClick={() => switchTo(project.path)}>
        <Folder size={15}/><span className="truncate">{project.name}</span>{project.path === cwd && <Check size={14}/>}
      </button>)}
      <button disabled={switching} onClick={() => switchTo()}><FolderPlus size={15}/>打开其他工作区…</button>
    </Menu>
    <div className="context-more-wrap">
      <button ref={trigger} type="button" className="context-more" aria-label="工作区选项" title="工作区选项" aria-expanded={more}
        onClick={() => more ? closeMore() : showMore(true)}><MoreHorizontal size={17}/></button>
      {more && <div className="context-panel" role="dialog" aria-label="工作区选项菜单">
        <div className="context-panel-title">更多设置</div>
        {creating && <label className="context-setting">
          <GitFork size={15}/><span>新建工作树</span>
          <input type="checkbox" className="context-switch" role="switch" aria-label="新建工作树" checked={worktree} onChange={event => onWorktree(event.target.checked)}/>
        </label>}
        {isRepo && <button type="button" className="context-setting branch-row" aria-expanded={branchList} disabled={busy}
          onClick={() => { report(""); showBranches(value => !value) }}>
          <GitBranch size={15}/><span>分支</span>
          <span className="context-value truncate">{busy ? "正在切换…" : state ? branchLabel(state) : ""}</span>
          <ChevronRight size={14}/>
        </button>}
        {branchList && isRepo && <div className="context-branch-list" aria-label="分支">
          {problem && <pre className="error" role="alert">{problem}</pre>}
          {branches.error ? <p className="error">{branches.error.message}</p> :
            !branches.data ? <p className="hint">正在读取分支…</p> :
            !branches.data.length ? <p className="hint">还没有提交，暂时没有可切换的分支</p> :
            branches.data.map(item => <button key={item.name} type="button" className={item.current ? "context-branch-option selected" : "context-branch-option"}
              disabled={busy || item.current || !!item.worktree} aria-current={item.current ? "true" : undefined}
              title={item.worktree ? "这个分支已在 " + item.worktree + " 中检出" : item.upstream ? "跟踪 " + item.upstream : undefined}
              onClick={() => pick(item)}>
              <span className="truncate">{item.name}</span>
              {item.worktree ? <small className="truncate">已在其他 worktree 检出</small> : item.upstream && <small className="truncate">跟踪 {item.upstream}</small>}
              {item.current && <Check size={14}/>}
            </button>)}
        </div>}
      </div>}
    </div>
    {notice && <span role="status" className="context-notice">{notice}</span>}
  </div>
}
