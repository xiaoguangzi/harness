import { lazy, Suspense, useEffect, useRef, useState } from "react"
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query"
import { AtSign, Bot, ChevronDown, ChevronRight, Download, File, FileDiff, FileText, Folder, FolderOpen,
  Activity, ExternalLink, FolderTree, GitBranch, Globe, ListTree, Pin, PinOff, Maximize2, Minimize2, Package, PanelRight, Pencil, Plus, RefreshCw, Terminal, X } from "lucide-react"
import { desktop, type Artifact, type FileRef, type Task, type Workspace } from "@harness/sdk"
import DiffView from "../DiffView"
import { ProjectTasks, type ProjectView } from "../Projects"
import Menu from "../Menu"
import { AgentSummary, useSubagents } from "../SubagentTree"
import BackgroundTasks, { useBackgroundTasks, type BackgroundView } from "../RuntimeMenu"
import { useTaskRuntime } from "../taskRuntime"
import AgentPane from "./AgentPane"
import { attach, basename, key, snapshot, usePanel, type Tab } from "./state"
import { DraftBanner } from "./DocumentBars"
import { branchLabel, useBranch } from "../Branches"
import { outsideProject, workspaceName } from "./location"
import "./panel.css"

const Shell = lazy(() => import("./Terminal"))
const Browser = lazy(() => import("./Browser"))
const Preview = lazy(() => import("./Preview"))
export const EXTERNAL_OPEN_RE = /\.(pdf|docx?|docm|dotx?|dotm|xlsx?|xlsm|xltx?|xltm|xlsb|pptx?|pptm|potx?|potm|ppsx?|ppsm|odt|ods|odp|rtf|pages|numbers|key|csv|tsv|txt|md|markdown|json|xml|ya?ml|png|jpe?g|gif|webp|svg|bmp|heic|mp4|mov|mp3|wav)$/i
const tabs = [
  ["files", "文件", FolderTree], ["preview", "预览", FileText], ["browser", "浏览器", Globe], ["terminal", "终端", Terminal],
  ["changes", "变更", FileDiff], ["artifacts", "成果", Package],
] as const

type Props = { ws: Workspace; task?: number }

function Tree({ ws, task, path = "" }: Props & { path?: string }) {
  const [expanded, set] = useState<string[]>([])
  const list = useQuery({ queryKey: ["tree", ws.id, path], queryFn: () => ws.list(path) })
  const { preview, file } = usePanel()
  if (list.error) return <p className="error">{list.error.message}</p>
  if (!list.data?.length) return <p className="hint">{list.isLoading ? "读取中…" : "空文件夹"}</p>
  return <div className="tree">{list.data.map(item => {
    const open = expanded.includes(item.path)
    const toggle = () => set(open ? expanded.filter(p => p !== item.path) : [...expanded, item.path])
    const add = () => attach(task ?? 0, item.path)
    return <div key={item.path}>
      <div className={"file-row" + (item.path === file?.path ? " current" : "")}
        onContextMenu={e => { e.preventDefault(); add() }}
        draggable onDragStart={e => e.dataTransfer.setData("application/x-harness-path", item.path)}>
        <button title={item.path} onClick={() => item.directory ? toggle() : preview({ path: item.path })}>
          {item.directory ? <>{open ? <ChevronDown/> : <ChevronRight/>}{open ? <FolderOpen/> : <Folder/>}</> : <File className="indent"/>}
          <span className="truncate">{basename(item.path)}</span>
        </button>
        <button title="添加到对话" onClick={add}><AtSign/></button>
      </div>
      {item.directory && open && <Tree ws={ws} task={task} path={item.path}/>}
    </div>
  })}</div>
}

function Files({ ws, task }: Props) {
  const [q, set] = useState("")
  const [term, search] = useState("")
  const [error, report] = useState("")
  const client = useQueryClient()
  const results = useQuery({ queryKey: ["search", ws.id, term], queryFn: () => ws.search(term), enabled: !!term })
  useEffect(() => {
    const timer = setTimeout(() => search(q.trim()), 300)
    return () => clearTimeout(timer)
  }, [q])
  return <>
    <div className="bar">
      <input value={q} onChange={e => { set(e.target.value); report("") }} placeholder="搜索文件或内容，回车打开相对路径"
        onKeyDown={async e => {
          if (e.key !== "Enter" || e.nativeEvent.isComposing || !q) return
          try {
            const entry = await ws.stat(q)
            if (entry.directory) report("请选择具体文件，或在文件树中展开目录")
            else usePanel.getState().preview(entry)
          } catch { report("未找到这个路径，请从结果中选择") }
        }}/>
      <button title="刷新文件" onClick={() => client.invalidateQueries({ queryKey: [term ? "search" : "tree"] })}><RefreshCw/></button>
    </div>
    {error && <p className="error">{error}</p>}
    <div className="pane-scroll" hidden={!!term}><Tree ws={ws} task={task}/></div>
    {term && <div className="pane-scroll">
      {results.error && <p className="error">{results.error.message}</p>}
      {!results.data?.length && <p className="hint">{results.isFetching ? "搜索中…" : "没有匹配内容"}</p>}
      {results.data?.map(hit => <button className="stack" key={hit.path}
        onClick={() => hit.directory ? attach(task ?? 0, hit.path) : usePanel.getState().preview({ path: hit.path })}>
        <span>{hit.path}{hit.line && ":" + hit.line}</span><small>{hit.directory ? "添加目录到对话" : hit.text}</small>
      </button>)}
    </div>}
  </>
}

function TurnDiff({ ws, task, turn, path }: { ws: Workspace; task?: number; turn: string; path: string }) {
  const diff = useQuery({
    queryKey: ["turn-diff", ws.id, task, turn, path],
    queryFn: () => ws.diff(path, task, turn),
    enabled: !!task,
    staleTime: Infinity,
  })
  if (diff.error) return <div className="patch"><p className="error">{diff.error.message}</p></div>
  if (!diff.data) return <div className="patch"><p className="hint">正在比较…</p></div>
  return diff.data.diff ? <DiffView text={diff.data.diff}/>
    : <div className="patch"><p className="hint">新建空文件</p></div>
}

function Changes({ ws, task }: Props) {
  const turn = usePanel(s => s.turn)
  const reviewTurn = usePanel(s => s.reviewTurn)
  const changes = useQuery({ queryKey: ["changes", ws.id, task], queryFn: () => ws.changes(task) })
  const [path, choose] = useState("")
  const list = Object.entries(changes.data?.tracked || {})
  const turns = changes.data?.turns || []
  const selected = turns.find(item => item.turn === turn)
  const diff = useQuery({ queryKey: ["diff", ws.id, task, path], queryFn: () => ws.diff(path, task), enabled: !!path && !selected })
  return <div className="pane-scroll">
    {turns.length > 0 && <>
      <div className="changes-filter">
        <select aria-label="查看轮次" value={selected ? turn : ""} onChange={event => reviewTurn(event.target.value)}>
          <option value="">全部轮次</option>
          {turns.map((item, index) => {
            const label = item.prompt.trim().split("\n", 1)[0] || "未命名提示"
            return <option key={item.turn} value={item.turn}>
              {`${index + 1}. ${label.slice(0, 40)} · ${item.files.length} 个文件`}
            </option>
          })}
        </select>
        {selected && <button onClick={() => reviewTurn("")}>显示全部</button>}
      </div>
      {selected && <p className="hint">本轮改动 {selected.files.length} 个文件</p>}
    </>}
    {selected ? <h4>本轮修改</h4> : <h4>可审查的修改</h4>}
    {changes.error && <p className="error">{changes.error.message}</p>}
    {selected ? <>
      {!selected.files.length && <p className="hint">这一轮没有可审查的文件写入。</p>}
      {selected.files.map(file => {
        const key = selected.turn + ":" + file.path
        const open = path === key
        return <div key={file.path}>
          <button className="stack" onClick={() => choose(open ? "" : key)}>
            {file.path}<small>{file.created ? "新增" : "修改"}{(file.added !== null || file.removed !== null) && ` · +${file.added ?? 0} −${file.removed ?? 0}`} · {open ? "收起" : "查看差异"}</small>
          </button>
          {open && (file.added === null || file.removed === null
            ? <div className="patch"><p className="hint">此文件不是纯文本，无法显示行级差异。<button onClick={() => usePanel.getState().preview({ path: file.path })}>打开预览</button></p></div>
            : <TurnDiff ws={ws} task={task} turn={selected.turn} path={file.path}/>)}
        </div>
      })}
    </> : <>
      {!list.length && <p className="hint">当前对话的写入和编辑器保存会显示在这里。</p>}
      {list.map(([name, source]) => <div key={name}>
        <button className="stack" onClick={() => choose(path === name ? "" : name)}>
          {name}<small>{source === "agent" ? "Agent" : "编辑器"} · {path === name ? "收起" : "查看差异"}</small>
        </button>
        {path === name && (diff.error ? <div className="patch"><p className="error">{diff.error.message}</p></div> :
          diff.data?.diff ? <DiffView text={diff.data.diff}/>
            : <div className="patch"><p className="hint">{diff.isLoading ? "正在比较…" : "当前内容没有变化"}</p></div>)}
      </div>)}
    </>}
    <h4>最近文件活动</h4>
    {changes.data?.recent.map(entry => <button className="stack" key={entry.path}
      disabled={entry.kind === "file_deleted"} onClick={() => usePanel.getState().preview({ path: entry.path })}>
      {entry.path}<small>{entry.kind === "file_deleted" ? "已删除" : entry.kind === "file_created" ? "新增" : "变更"}</small>
    </button>)}
  </div>
}

function useOpenHtml() {
  const client = useQueryClient()
  return async (path: string) => {
    const state = await desktop.browser({ action: "open", path })
    client.setQueryData(["browser"], state)
    usePanel.setState({ tab: "browser" })
  }
}

export function ArtifactCard({ item }: { item: Artifact | { path: string; size: number } }) {
  const openHtml = useOpenHtml()
  const [error, report] = useState("")
  const file: FileRef = "id" in item ? snapshot(item) : { path: item.path }
  const name = basename(item.path)
  const ext = name.split(".").pop()!.toLowerCase()
  const badge = ({ docx: "W", xlsx: "X", pptx: "P", pdf: "PDF" } as Record<string, string>)[ext]
  const preview = usePanel(state => state.preview)
  const ws = usePanel(state => state.ws)
  const [verifying, setVerifying] = useState(false)
  const [verifyNote, setVerifyNote] = useState("")
  async function verifySnapshot() {
    if (!(("id" in item) && ws)) return
    setVerifying(true)
    setVerifyNote("")
    try {
      const result = await ws.verifyArtifact((item as Artifact).id)
      setVerifyNote("摘要校验通过（" + result.sha256.slice(0, 12) + "…）" + (result.report_sha256 ? (result.report_ok ? " · 报告绑定一致" : " · 报告绑定不一致") : " · 未绑定质量报告") + " · " + (result.office_verified ? "已用真实 Office 验证" : "未用真实 Office 验证") + " · 只读快照")
    } catch (e) {
      setVerifyNote(e instanceof Error ? e.message : String(e))
    } finally {
      setVerifying(false)
    }
  }
  async function saveSnapshotAs() {
    if (!(("id" in item) && ws)) return
    const name = basename(item.path)
    const dot = name.lastIndexOf(".")
    const stem = dot > 0 ? name.slice(0, dot) : name
    const ext = dot > 0 ? name.slice(dot) : ""
    const target = window.prompt("另存历史版本为新文件（工作区相对路径，不覆盖原件）", stem + ".v" + ("version" in item ? item.version : 1) + ext)
    if (!target) return
    try {
      const result = await ws.saveArtifactAs((item as Artifact).id, target)
      setVerifyNote("已另存历史版本：" + result.path)
      preview({ path: result.path })
    } catch (e) {
      setVerifyNote(e instanceof Error ? e.message : String(e))
    }
  }
  function act(action: Promise<unknown>) {
    report("")
    void action.catch(e => report(e.message))
  }
  return <div className="delivery">
    <button className="artifact-card" title={"预览 " + item.path} onClick={() => preview(file)}>
      {badge ? <b className={"file-badge " + ext}>{badge}</b> : <FileText size={22}/>}
      <span className="truncate">{name}<small className="truncate">
        {"id" in item ? (item.title !== name ? item.title + " · " : "") + "v" + item.version : "工作区原件"} · {Math.ceil(item.size / 1024)} KB
      </small></span>
    </button>
    {/\.html?$/i.test(name) && <button className="open-original" title="在内置浏览器打开原件" onClick={() => act(openHtml(item.path))}><Globe size={14}/>{file.artifact ? "打开原件" : "浏览器打开"}</button>}
    {EXTERNAL_OPEN_RE.test(name) && <button className="open-original" title="用系统默认应用打开原件" onClick={() => act(desktop.external({ path: item.path }))}><ExternalLink size={14}/>打开</button>}
    {["docx", "xlsx", "pptx"].includes(ext) &&
      <button title="编辑原件" onClick={() => preview({ path: item.path }, true)}><Pencil size={15}/>编辑</button>}
    <Menu className="delivery-menu" label="更多文件操作" trigger={<ChevronDown size={16}/>}>
      <button onClick={() => preview(file)}>预览{file.artifact ? "交付版本" : "原件"}</button>
      {file.artifact && EXTERNAL_OPEN_RE.test(name) && <button onClick={() => act(desktop.external(file))}>打开此版本副本</button>}
      <button onClick={() => act(desktop.export(file))}><Download size={15}/>另存为</button>
      <button onClick={() => act(desktop.reveal(file))}><FolderOpen size={15}/>显示原件位置</button>
      {file.artifact && <button disabled={verifying} onClick={() => void verifySnapshot()} title="校验只读快照摘要与质量报告绑定">校验快照</button>}
      {file.artifact && <button onClick={() => void saveSnapshotAs()} title="把只读快照另存为新文件，不覆盖当前原件">另存历史版本</button>}
    </Menu>
    {verifyNote && <small className="hint">{verifyNote}</small>}
    {error && <small className="error">{error}</small>}
  </div>
}

function Versions({ ws }: Props) {
  const query = useQuery({ queryKey: ["artifacts", ws.id], queryFn: ws.artifacts })
  return <div className="pane-scroll">
    <h4>成果与历史版本</h4>
    {!query.data?.length && <p className="hint">预览文件后点「发布成果」，即可保留当前版本。快照只保存在本机。</p>}
    {query.error && <p className="error">{query.error.message}</p>}
    {query.data?.map(item => <ArtifactCard key={item.id} item={item}/>)}
  </div>
}

function Actions({ ws, task, file, draft }: Props & { file: FileRef; draft: number }) {
  const client = useQueryClient()
  const openHtml = useOpenHtml()
  const { preview, closeFile, dirty, recent, pinned, set } = usePanel()
  const fixed = pinned.includes(key(file))
  const [error, report] = useState("")
  const [moving, move] = useState(false)
  const [busy, wait] = useState(false)
  async function act(fn: () => Promise<unknown>) {
    wait(true)
    report("")
    try { await fn() } catch (e) { report(e instanceof Error ? e.message : String(e)) } finally { wait(false) }
  }
  const isOfficeFile = /\.(docx|xlsx|pptx|docm|xlsm|pptm|pdf|doc|xls|ppt)$/i.test(file.path)
  if (isOfficeFile) return <>
    <div className="file-actions file-actions-office">
      <div className="bar path-bar">
        <span className="truncate" title={file.path}>{file.path}</span>
        <button title={fixed ? "取消固定" : "固定标签"} onClick={() =>
          set({ pinned: fixed ? pinned.filter(id => id !== key(file)) : [...pinned, key(file)] })}>{fixed ? <PinOff/> : <Pin/>}</button>
        <button title="用系统默认应用打开" onClick={() => act(() => desktop.external(file))}><ExternalLink/>外部打开</button>
        <button title="另存为" disabled={busy} onClick={() => act(() => desktop.export(file))}><Download/></button>
        {!file.artifact ? <button disabled={busy || dirty} title="发布为成果快照" onClick={() => act(async () => {
          const artifact = await ws.publish(file.path, task)
          void client.invalidateQueries({ queryKey: ["artifacts"] })
          preview(snapshot(artifact))
        })}><Package/>发布</button>
          : <button onClick={() => preview({ path: file.path })}>查看原件</button>}
        <button title="关闭文件" aria-label="关闭文件" onClick={() => closeFile(file)}><X/></button>
      </div>
      {moving && <form className="bar" onSubmit={e => {
        e.preventDefault()
        const path = String(new FormData(e.currentTarget).get("path"))
        void act(async () => {
          const next = await ws.move(file.path, path)
          set({ recent: recent.filter(f => key(f) !== key(file)), pinned: pinned.map(id => id === key(file) ? key(next) : id) })
          preview(next)
          void client.invalidateQueries({ queryKey: ["tree"] })
        })
      }}><input name="path" defaultValue={file.path}/><button disabled={busy || dirty}>确认移动</button></form>}
      {error && <p className="error">{error}</p>}
    </div>
  </>
  return <>
    <div className="file-actions">
      <div className="bar path-bar">
        <span className="truncate" title={file.path}>{file.path} {file.version && "· v" + file.version}</span>
        <button title={fixed ? "取消固定" : "固定标签"} onClick={() =>
          set({ pinned: fixed ? pinned.filter(id => id !== key(file)) : [...pinned, key(file)] })}>{fixed ? <PinOff/> : <Pin/>}</button>
        {EXTERNAL_OPEN_RE.test(file.path) &&
          <button title={file.artifact ? "用外部应用打开此版本" : "用外部应用打开"} onClick={() => act(() => desktop.external(file))}><ExternalLink/>{file.artifact ? "打开副本" : "打开"}</button>}
        {!file.artifact && <button disabled={dirty} title="移动或重命名" onClick={() => move(!moving)}><Pencil/></button>}
        <button title="在文件夹中显示原件" onClick={() => act(() => desktop.reveal(file))}><FolderOpen/></button>
        <button title="另存为" disabled={busy} onClick={() => act(() => desktop.export(file))}><Download/></button>
        <button title="关闭文件" aria-label="关闭文件" onClick={() => closeFile(file)}><X/></button>
      </div>
      <div className="bar">
        <button title="添加到对话" disabled={busy} onClick={() => act(async () => {
          if (!file.artifact) return attach(draft, file.path)
          const response = await fetch(ws.base + "files/download?artifact=" + file.artifact)
          if (!response.ok) throw new Error("无法读取历史版本")
          const copy = await ws.upload(new window.File([await response.blob()], basename(file.path)))
          attach(draft, copy.path)
        })}><AtSign/>{file.artifact ? "复制并引用" : "添加到对话"}</button>
        {/\.html?$/i.test(file.path) && <button disabled={busy || dirty} onClick={() => act(() => openHtml(file.path))}>
          <Globe/>{file.artifact ? "在内置浏览器打开原件" : "在内置浏览器打开"}</button>}
        {file.artifact ?
          <button onClick={() => preview({ path: file.path })}>查看原件</button> :
          <button disabled={busy || dirty} onClick={() => act(async () => {
            const artifact = await ws.publish(file.path, task)
            void client.invalidateQueries({ queryKey: ["artifacts"] })
            preview(snapshot(artifact))
          })}><Package/>发布成果</button>}
      </div>
    </div>
    {moving && <form className="bar" onSubmit={e => {
      e.preventDefault()
      const path = String(new FormData(e.currentTarget).get("path"))
      void act(async () => {
        const next = await ws.move(file.path, path)
        set({ recent: recent.filter(f => key(f) !== key(file)), pinned: pinned.map(id => id === key(file) ? key(next) : id) })
        preview(next)
        void client.invalidateQueries({ queryKey: ["tree"] })
      })
    }}><input name="path" defaultValue={file.path}/><button disabled={busy || dirty}>确认移动</button></form>}
    {error && <p className="error">{error}</p>}
  </>
}

type PanelProps = Props & { cwd: string; branch?: string }

function Summary({ ws, task, cwd, branch, background, selectTask }: PanelProps & { background: BackgroundView; selectTask?: (task: Task) => void }) {
  const agents = useSubagents(task)
  const head = useBranch(cwd)
  const ref = branch || (head.data && branchLabel(head.data))
  const changes = useQuery({ queryKey: ["changes", ws.id, task], queryFn: () => ws.changes(task) })
  const paths = Object.keys(changes.data?.tracked ?? {})
  // Count only complete, reviewable diffs. Avoid a request per file for large projects.
  const diffs = useQueries({ queries: (paths.length <= 20 ? paths : []).map(path => ({
    queryKey: ["diff", ws.id, task, path],
    queryFn: () => ws.diff(path, task),
    retry: false,
  })) })
  let added = 0, removed = 0
  for (const result of diffs) {
    const lines = result.data?.diff.split("\n") || []
    let inHunk = false
    for (const line of lines) {
      if (line.startsWith("@@")) inHunk = true
      if (!inHunk) continue
      if (line.startsWith("+")) added++
      if (line.startsWith("-")) removed++
    }
  }
  const counts = diffs.length === paths.length && diffs.every(d => d.isSuccess)
  return <div className="summary-body">
    <h3>更改</h3>
    <button className="summary-project" onClick={() => usePanel.setState({ tab: "changes" })} title={cwd + (ref ? " · " + ref : "")}>
      {outsideProject ? <Folder/> : <GitBranch/>}<span className="truncate">{workspaceName(cwd)}{ref && " · " + ref}</span>
      {changes.data && (counts && paths.length > 0 ? <span className="diff-stats"><ins>+{added.toLocaleString()}</ins> <del>−{removed.toLocaleString()}</del></span> :
        <small>{paths.length ? paths.length + " 个文件" : "暂无更改"}</small>)}
    </button>
    {changes.error && <p className="error">{changes.error.message}</p>}
    {!!agents.data?.length && <section className="summary-agents">
      <h3>子智能体</h3>
      <AgentSummary agents={agents.data} onOpen={() => usePanel.setState({ tab: "agents" })}/>
    </section>}
    {agents.error && <p className="error">子智能体状态读取失败，{agents.error.message}</p>}
    {task && (background.processes.length > 0 || background.remote.length > 0 || background.recovery.length > 0) && <section className="summary-background">
      <h3>后台命令</h3>
      <BackgroundTasks id={task} view={background} select={selectTask}/>
    </section>}
  </div>
}

function ProjectChanges({ project, ws }: { project: ProjectView; ws: Workspace }) {
  const changes = useQuery({
    queryKey: ["changes", ws.id, "project", project.id],
    queryFn: () => ws.projectChanges(project.id),
  })
  const [selection, select] = useState<{ task: number; path: string }>()
  const groups = (changes.data || []).filter(group => project.entries.some(entry => entry.key === group.session))
  const diff = useQuery({
    queryKey: ["diff", ws.id, selection?.task, selection?.path],
    queryFn: () => ws.diff(selection!.path, selection!.task),
    enabled: !!selection,
  })
  return <div className="pane-scroll project-files">
    {changes.error && <p className="error">{changes.error.message}</p>}
    {changes.isLoading && <p className="hint">正在读取更改…</p>}
    {changes.isSuccess && !groups.length && <p className="hint">项目任务还没有可审查的文件更改。</p>}
    {groups.map(group => <section key={group.task}>
      <h4>{project.entries.find(entry => entry.key === group.session)?.title}</h4>
      {group.paths.map(path => {
        const open = selection?.task === group.task && selection.path === path
        return <div key={path}>
          <button className="stack" aria-expanded={open} onClick={() => select(open ? undefined : { task: group.task, path })}>
            <FileDiff/><span>{path}</span>
          </button>
          {open && (diff.data?.diff ? <DiffView text={diff.data.diff}/> :
            <p className={diff.error ? "error" : "hint"}>{diff.error?.message || (diff.isLoading ? "正在比较…" : "内容没有变化")}</p>)}
        </div>
      })}
    </section>)}
    {project.threads.some(t => !t.task) && <p className="hint">打开历史会话后可查看其保存的更改。</p>}
    <button onClick={() => usePanel.setState({ tab: "changes", turn: "" })}>查看当前会话与工作区更改<ChevronRight/></button>
  </div>
}

function ProjectSummary({ project, ws, close }: { project: ProjectView; ws: Workspace; close: () => void }) {
  const [files, showFiles] = useState(false)
  return <>
    <div className="panel-head project-tabs">
      <button aria-pressed={!files} onClick={() => showFiles(false)}>任务</button>
      <button aria-pressed={files} onClick={() => showFiles(true)}>更改</button>
      <span className="grow"/>
      <button title="切换到文件" onClick={() => usePanel.setState({ tab: "files" })}><ListTree/></button>
      <button title="关闭面板" onClick={close}><PanelRight/></button>
    </div>
    {files ? <ProjectChanges project={project} ws={ws}/> : <ProjectTasks project={project}/>}
  </>
}

export default function Panel({ ws, task, cwd, branch, project, selectTask, draft = task ?? 0 }: PanelProps & { project?: ProjectView; draft?: number; selectTask?: (task: Task) => void }) {
  const { tab, set, file, recent, follow, preview, closeFile, dirty, pinned } = usePanel()
  const [widths, resize] = useState({ summary: 300, agents: 710, workspace: 465, preview: 0 })
  const [max, maximize] = useState(false)
  const [term, launch] = useState(0)
  const [error, report] = useState("")
  // Runtime lives in its own store: only this panel re-renders when a live
  // snapshot arrives, never the sidebar or transcript around it.
  const runtime = useTaskRuntime(task)
  const background = useBackgroundTasks(task, runtime, !!tab)
  const hasBackground = background.processes.length > 0 || background.remote.length > 0 || background.recovery.length > 0
  const current = useRef<Tab>("files")
  if (tab) current.current = tab
  const active = current.current
  const summary = active === "summary"
  const agents = active === "agents"
  const kind = summary || agents ? active : "workspace"
  const minWidth = summary ? 280 : 335
  const maxWidth = Math.max(minWidth, Math.min(summary || active === "preview" ? Infinity : 900, innerWidth - 380))
  useEffect(() => {
    if (tab === "agents" && !task) { maximize(false); set({ tab: null }) }
  }, [tab, task, set])
  useEffect(() => {
    if (tab === "background" && !hasBackground) set({ tab: "files" })
  }, [tab, hasBackground, set])
  const close = () => { maximize(false); set({ tab: null }) }
  function open(action: "new" | "open" | "reopen") {
    report("")
    void desktop.open(action).catch(e => report(String(e)))
  }
  return <div className={"panel" + (max && !summary ? " maximized" : "") + (kind === "workspace" ? "" : " " + kind)} style={{ width: active === "preview" ? widths.preview || "64vw" : widths[kind] }} hidden={!tab}>
    <div className="resizer" onPointerDown={e => e.currentTarget.setPointerCapture(e.pointerId)}
      onPointerMove={e => { if (e.currentTarget.hasPointerCapture(e.pointerId)) resize({ ...widths, [active === "preview" ? "preview" : kind]: Math.max(minWidth, Math.min(maxWidth, innerWidth - e.clientX)) }) }}/>
    {summary && project ? tab && <ProjectSummary key={project.id} project={project} ws={ws} close={close}/> : summary ? <>
      <div className="panel-head">
        <strong>摘要</strong><span className="grow"/>
        <button title="切换到文件" className="summary-tab" onClick={() => set({ tab: "files" })}><ListTree/></button>
        <button title="关闭面板" onClick={close}><PanelRight/></button>
      </div>
      {tab && <Summary ws={ws} task={task} cwd={cwd} branch={branch} background={background} selectTask={selectTask}/>}
    </> : agents ? <>
      <div className="panel-head agent-tabs">
        <div className="agent-tab"><Bot/>子智能体
          <button title="返回摘要" aria-label="返回摘要" onClick={() => { maximize(false); set({ tab: "summary" }) }}><X/></button>
        </div>
        <Menu className="agent-menu" label="打开工作区标签" trigger={<Plus/>}>
          <button onClick={() => { maximize(false); set({ tab: "summary" }) }}><ListTree/>摘要</button>
          {tabs.map(([name, label, Icon]) => <button key={name} onClick={() => set({ tab: name })}><Icon/>{label}</button>)}
        </Menu>
        <span className="grow"/>
        <button title={max ? "还原" : "最大化"} onClick={() => maximize(!max)}>{max ? <Minimize2/> : <Maximize2/>}</button>
        <button title="关闭面板" onClick={close}><PanelRight/></button>
      </div>
      {tab && task && <AgentPane key={task} task={task} cwd={cwd}/>}
    </> : <>
    <div className="panel-head">
      <button onClick={() => open("open")}><FolderOpen/>打开目录</button>
      <button onClick={() => open("new")}><Plus/>临时空间</button>
      <button title="打开保留的临时空间" onClick={() => open("reopen")}>历史</button>
      <span className="grow"/>
      <button title={max ? "还原" : "最大化"} onClick={() => maximize(!max)}>{max ? <Minimize2/> : <Maximize2/>}</button>
      <button title={project ? "项目任务" : "摘要"} onClick={() => { maximize(false); set({ tab: "summary" }) }}><ListTree/>{project && "任务"}</button>
      <button title="关闭面板" onClick={close}><PanelRight/></button>
    </div>
    {error && <p className="error">{error}</p>}
    <div className="ws-tabs">{tabs.map(([name, label, Icon]) =>
      <button key={name} aria-pressed={name === active} onClick={() => set({ tab: name })}>
        <Icon/>{label}{name === "preview" && dirty ? " *" : ""}
      </button>)}
      {hasBackground && <button title="后台命令" aria-label="后台命令" aria-pressed={active === "background"} onClick={() => set({ tab: "background" })}><Activity/>后台</button>}
    </div>
    </>}
    <div hidden={active !== "files"} className="pane"><Files ws={ws} task={draft}/></div>
    <div hidden={active !== "preview"} className="pane">
      <DraftBanner ws={ws}/>
      {recent.length > 1 && <div className="recents">{recent.map(f =>
        <div key={key(f)} className={"recent-tab" + (file && key(file) === key(f) ? " selected" : "")}>
          <button title={f.path} onClick={() => preview(f)}>
            {pinned.includes(key(f)) && <Pin className="inline"/>} {basename(f.path)}{f.version && " v" + f.version}
          </button>
          <button className="recent-close" title="关闭文件" aria-label={"关闭 " + basename(f.path)} onClick={() => closeFile(f)}><X/></button>
        </div>)}</div>}
      {file ? <>
        <Actions key={"actions" + key(file)} file={file} ws={ws} task={task} draft={draft}/>
        <Suspense fallback={<p className="hint">加载预览…</p>}><Preview key={key(file)} ws={ws} file={file}/></Suspense>
      </> : <p className="hint">从文件树或成果列表选择文件。</p>}
    </div>
    {tab && active === "background" && task && hasBackground && <BackgroundTasks key={task} id={task} view={background} select={selectTask}/>}
    {tab && active === "changes" && <Changes ws={ws} task={task} key={task}/>}
    {tab && active === "artifacts" && <Versions ws={ws}/>}
    <div hidden={active !== "browser"} className="pane"><Suspense fallback={<p className="hint">加载浏览器…</p>}>{tab === "browser" && <Browser key={ws.id}/>}</Suspense></div>
    <div hidden={active !== "terminal"} className="pane">
      {term ? <>
        <div className="bar"><span>本机 Shell · 手动输入直接执行</span>
          <button onClick={() => launch(term + 1)}>重启</button>
          <button title="结束终端" onClick={() => launch(0)}><X/></button></div>
        <Suspense fallback="启动中…"><Shell key={term}/></Suspense>
      </> : <div className="terminal-start"><Terminal/><p>在当前工作区启动本机 Shell。你输入的命令会直接执行，无需 Agent 审批。</p>
        <button className="primary" onClick={() => launch(1)}>启动终端</button></div>}
    </div>
    {!summary && !agents && <div className="panel-footer"><label><input type="checkbox" checked={follow} onChange={e => usePanel.getState().setFollow(e.target.checked)}/> 跟随 Agent</label>
      <span>{follow ? "自动查看后台网页与新成果" : "仅显示主动打开的网页"}</span></div>}
  </div>
}
