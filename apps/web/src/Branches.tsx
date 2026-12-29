import { useEffect, useRef, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, ChevronDown, GitBranch } from "lucide-react"
import { desktop, type Branch, type BranchState } from "@harness/sdk"
import { outsideProject } from "./workspace/location"

// The workspace's checkout. The agent can switch branches or commit while a
// turn runs, so it follows the task poll then.
export function useBranch(cwd: string, running = false) {
  return useQuery({
    queryKey: ["branch", cwd], queryFn: desktop.branch, enabled: !outsideProject,
    refetchInterval: running ? 3000 : false, refetchIntervalInBackground: false,
  })
}

// A detached HEAD is named by its commit; a trailing * marks files that
// differ from it.
export const branchLabel = (state: BranchState) =>
  (state.branch || (state.sha ? "(" + state.sha + ")" : "")) + (state.dirty ? "*" : "")

// The checkout's branch under the project, opening a picker for the local
// ones. Outside a repository it stays hidden.
export default function Branches({ cwd, running }: { cwd: string; running: boolean }) {
  const client = useQueryClient()
  const [open, show] = useState(false)
  const shown = useRef(false)
  const [busy, wait] = useState(false)
  const [error, report] = useState("")
  const [notice, inform] = useState("")
  const picker = useRef<HTMLDivElement>(null)
  const chip = useRef<HTMLButtonElement>(null)
  const menu = useRef<HTMLDivElement>(null)
  const head = useBranch(cwd, running)
  const list = useQuery({ queryKey: ["branches", cwd], queryFn: desktop.branches, enabled: open })
  function toggle() {
    report(""); inform("")
    shown.current = !shown.current
    show(shown.current)
    // A terminal or another app may have moved the checkout since.
    if (shown.current) void head.refetch()
  }
  async function pick(branch: Branch) {
    wait(true); report("")
    try {
      const next = await desktop.switchBranch(branch.name)
      client.setQueryData(["branch", cwd], next)
      client.setQueryData(["branches", cwd], (items: Branch[] | undefined) => items?.map(item => ({ ...item, current: item.name === branch.name })))
      shown.current = false; show(false)
      chip.current?.focus()
      inform("已切换到 " + branch.name)
      // The checkout replaced files: what the panels show is out of date.
      for (const scope of ["tree", "file", "changes", "diff", "search"]) void client.invalidateQueries({ queryKey: [scope] })
    } catch (e) { report(String(e)) } finally { wait(false) }
  }
  useEffect(() => {
    function closeOutside(event: Event) {
      if (!picker.current?.contains(event.target as Node)) { shown.current = false; show(false) }
    }
    function closeEscape(event: KeyboardEvent) {
      if (event.key !== "Escape" || !shown.current) return
      shown.current = false; show(false)
      chip.current?.focus()
      event.preventDefault()
    }
    document.addEventListener("pointerdown", closeOutside)
    document.addEventListener("focusin", closeOutside)
    document.addEventListener("keydown", closeEscape)
    return () => {
      document.removeEventListener("pointerdown", closeOutside)
      document.removeEventListener("focusin", closeOutside)
      document.removeEventListener("keydown", closeEscape)
    }
  }, [])
  useEffect(() => {
    if (!notice) return
    const timer = window.setTimeout(() => inform(""), 1800)
    return () => clearTimeout(timer)
  }, [notice])
  useEffect(() => {
    // The list opens inside the scrolling sidebar: bring all of it into view.
    if (open) menu.current?.scrollIntoView({ block: "nearest" })
  }, [open, list.data])
  const state = head.data
  if (!state || !state.branch && !state.sha) return null
  return <div className="branch-picker" ref={picker}>
    <button ref={chip} className="branch-chip" title={state.dirty ? "当前分支有未提交的改动，点击切换" : "点击切换分支"}
      aria-expanded={open} disabled={busy} onClick={toggle}>
      <GitBranch/><span className="truncate">{busy ? "正在切换…" : branchLabel(state)}</span><ChevronDown/>
    </button>
    {open && <div ref={menu} className="popover branch-menu" aria-label="分支">
      {error && <pre className="error" role="alert">{error}</pre>}
      {list.error ? <p className="error">{list.error.message}</p> :
        !list.data ? <p className="hint">正在读取分支…</p> :
        !list.data.length ? <p className="hint">还没有提交，暂时没有可切换的分支</p> :
        list.data.map(item => <button key={item.name} className={item.current ? "branch-option selected" : "branch-option"}
          disabled={busy || item.current || !!item.worktree} aria-current={item.current ? "true" : undefined}
          title={item.worktree ? "这个分支已在 " + item.worktree + " 中检出" : item.upstream ? "跟踪 " + item.upstream : undefined}
          onClick={() => pick(item)}>
          <span className="truncate">{item.name}</span>
          {item.worktree ? <small className="truncate">已在其他 worktree 检出</small> :
            item.upstream && <small className="truncate">跟踪 {item.upstream}</small>}
          {item.current && <Check/>}
        </button>)}
    </div>}
    {notice && <p role="status" className="branch-notice">{notice}</p>}
  </div>
}
