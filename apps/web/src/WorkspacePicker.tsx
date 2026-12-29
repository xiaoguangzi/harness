import { useRef, useState } from "react"
import { Check, ChevronDown, Folder, FolderOpen, FolderPlus, MessageSquare, Search, X } from "lucide-react"
import type { RecentProject } from "@harness/sdk"
import Menu from "./Menu"
import { outsideProject, workspaceName } from "./workspace/location"

export default function WorkspacePicker({ cwd, projects = [], sidebar, switching, onSelect }: {
  cwd: string
  projects?: RecentProject[]
  sidebar?: boolean
  switching?: boolean
  /** A folder path, null for no project, or undefined for the system picker. */
  onSelect: (path?: string | null) => void
}) {
  const [query, setQuery] = useState("")
  const input = useRef<HTMLInputElement>(null)
  const name = workspaceName(cwd)
  const Icon = outsideProject ? MessageSquare : sidebar ? FolderOpen : Folder
  const rows = projects.filter(row => row.name.toLowerCase().includes(query.trim().toLowerCase()))
  const trigger = <><Icon size={15}/><span className="truncate">{switching ? "正在打开…" : name}</span></>
  return <Menu className={"workspace-picker " + (sidebar ? "brand-menu" : "context-project")}
    label={sidebar ? "选择工作区" : "选择工作区：" + name} title={cwd}
    onToggle={open => {
      if (open) input.current?.focus({ preventScroll: true })
      else setQuery("")
    }}
    trigger={sidebar ? <span className="current-project">{trigger}<ChevronDown/></span> : trigger}>
    <label className="workspace-search">
      <Search size={15}/>
      <input ref={input} aria-label="搜索项目" placeholder="搜索项目" value={query} spellCheck={false}
        onChange={e => setQuery(e.target.value)}
        onKeyDown={e => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing && query.trim()) {
            e.preventDefault()
            e.currentTarget.closest(".popover")?.querySelector<HTMLButtonElement>(".workspace-options button")?.click()
          }
        }}/>
    </label>
    {(rows.length > 0 || query.trim()) && <div className="workspace-options">
      {rows.map(row => <button key={row.path} title={row.path} disabled={switching}
        aria-current={row.path === cwd ? "true" : undefined}
        onClick={() => { if (row.path !== cwd) onSelect(row.path) }}>
        <Folder size={15}/><span className="truncate">{row.name}</span>{row.path === cwd && <Check size={14}/>}
      </button>)}
      {!rows.length && <span className="menu-label">没有匹配的项目</span>}
    </div>}
    <button disabled={switching} onClick={() => onSelect()}><FolderPlus size={15}/>打开其他工作区…</button>
    <button disabled={switching} aria-current={outsideProject ? "true" : undefined}
      onClick={() => { if (!outsideProject) onSelect(null) }}>
      <X size={15}/>不在项目中工作{outsideProject && <Check size={14}/>}
    </button>
  </Menu>
}
