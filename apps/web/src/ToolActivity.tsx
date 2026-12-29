import { memo, useRef, useState, type ReactNode } from "react"
import {
  BookOpen, Bot, ChevronDown, CircleAlert, CodeXml, FileText, FolderClosed, Globe, Images, LoaderCircle,
  List, Package, Pencil, Search, SquareTerminal, Wrench, X, type LucideIcon,
} from "lucide-react"
import type { MediaBlock } from "@harness/sdk"
import { toolTree, type Step } from "./transcript"
import { basename, usePanel } from "./workspace/state"

const browserLabels: Record<string, string> = {
  open: "打开网页", navigate: "访问网址", focus: "切换标签", back: "后退", forward: "前进", reload: "刷新网页",
  close: "关闭标签", tabs: "查看任务标签", snapshot: "读取页面内容", screenshot: "截取页面并发送给模型",
  wait: "等待网页", click: "点击页面控件", type: "输入文本", select: "选择选项", scroll: "滚动页面",
  download: "下载文件到工作区", handoff: "请你接管浏览器",
}
export function browserLabel(input: unknown) {
  const action = field(input, "action")
  return Object.hasOwn(browserLabels, action) ? browserLabels[action] : "操作浏览器"
}

function field(input: unknown, key: string) {
  const value = (input as Record<string, unknown> | null)?.[key]
  return typeof value === "string" ? value : ""
}

export function Media({ items }: { items?: MediaBlock[] }) {
  const [image, setImage] = useState("")
  const dialog = useRef<HTMLDialogElement>(null)
  if (!items?.length) return null
  return <div className="media-strip">
    {items.map(({ type, title, source }, index) => {
      if (type === "document") return <span key={index}><FileText size={16}/>{title || "文档"}</span>
      if (source?.type !== "base64" || !source.data || !/^image\/(png|jpeg|webp|gif)$/.test(source.media_type || "")) return null
      const url = `data:${source.media_type};base64,${source.data}`
      return <button key={index} title="放大图片" onClick={() => { setImage(url); dialog.current?.showModal() }}>
        <img loading="lazy" alt={title || `图片 ${index + 1}`} src={url}/>
      </button>
    })}
    <dialog className="image-view" ref={dialog} aria-label="查看图片" onClose={() => setImage("")}
      onClick={e => { if (e.target === e.currentTarget) dialog.current?.close() }}>
      <button aria-label="关闭图片" className="icon-button" onClick={() => dialog.current?.close()}><X size={18}/></button>
      {image && <img alt="图片预览" src={image}/>}
    </dialog>
  </div>
}

type Action = { icon: LucideIcon; verb: string; unit: string; detail: string; file?: string }

function describe({ name, input }: Step): Action {
  const path = field(input, "path") || field(input, "file_path")
  const desc = field(input, "description")
  const pattern = field(input, "pattern") || field(input, "query")
  const file = (verb: string, icon: LucideIcon) => ({ icon, verb, unit: "个文件", file: path, detail: basename(path) || desc })
  switch (name.toLowerCase()) {
    case "read": return file("读取", BookOpen)
    case "edit": return file("编辑", Pencil)
    case "write": return file("写入", Pencil)
    case "glob": case "ls": return { icon: FolderClosed, verb: "列出", unit: "次", detail: [path, pattern].filter(Boolean).join("/") || "当前目录" }
    case "grep": case "search": case "web_search": case "tool_search":
      return { icon: Search, verb: "搜索", unit: "次", detail: pattern ? `“${pattern}”` : desc }
    case "bash": case "ssh": return { icon: SquareTerminal, verb: name === "ssh" ? "远程运行" : "运行", unit: "条命令", detail: field(input, "command") || desc }
    case "code": return { icon: CodeXml, verb: "执行", unit: "段代码", detail: desc || field(input, "code").trim().split("\n", 1)[0] }
    case "agent": return { icon: Bot, verb: "调用", unit: "个子代理", detail: desc || field(input, "agent_type") || "子代理" }
    case "message_agent": return { icon: Bot, verb: "追问", unit: "个子代理", detail: field(input, "agent_id") }
    case "stop_agent": return { icon: Bot, verb: "停止", unit: "个子代理", detail: field(input, "agent_id") }
    case "wait_tasks": return { icon: Bot, verb: "等待", unit: "次", detail: "后台任务" }
    case "artifact_publish": return { ...file("发布", Package), unit: "项成果" }
    case "web_fetch": return { icon: Globe, verb: "访问", unit: "个网页", detail: field(input, "url") }
    case "memory_save": return { icon: BookOpen, verb: "记住", unit: "条记忆", detail: field(input, "name") }
    case "memory_read": return { icon: BookOpen, verb: "查阅", unit: "条记忆", detail: field(input, "name") }
    case "memory_delete": return { icon: BookOpen, verb: "删除", unit: "条记忆", detail: field(input, "name") }
    case "browser": return { icon: Globe, verb: browserLabel(input), unit: "", detail: path || field(input, "url") }
    default: return { icon: Wrench, verb: "调用", unit: "次工具", detail: [name, desc].filter(Boolean).join(" · ") }
  }
}

function stepKey(step: Step, index: number) { return step.key ?? step.id ?? index }

function CallDetail({ step, showMedia }: { step: Step; showMedia?: boolean }) {
  return <div className="call-detail">
    <div>{step.name}{step.durationMs != null && ` · ${step.durationMs < 1000 ? step.durationMs + " 毫秒" : (step.durationMs / 1000).toFixed(1) + " 秒"}`}</div>
    <pre>{JSON.stringify(step.input, null, 2)}</pre>
    {step.output !== undefined && <><div>{step.failed ? "错误" : "输出"}</div><pre>{step.output || "无输出"}</pre></>}
    {showMedia && <Media items={step.images}/>}
  </div>
}

const ActivityStep = memo(function ActivityStep({ step, running, cwd, waitingFor, nested, thought, showMedia }: {
  step: Step; running: boolean; cwd?: string; waitingFor?: string; nested?: Step[]; thought?: ReactNode; showMedia?: boolean
}) {
  const [open, toggle] = useState(false)
  const { icon, verb, detail, file } = describe(step)
  const pending = step.output === undefined
  const active = pending && running && !step.interrupted
  const waiting = active && (step.name === waitingFor || nested?.some(child => child.name === waitingFor && child.output === undefined))
  const issue = nested?.find(child => child.failed)
  const failed = step.failed || !!issue
  const Icon = failed ? CircleAlert : active && !waiting ? LoaderCircle : icon
  const path = cwd && file?.startsWith(cwd + "/") ? file.slice(cwd.length + 1) : file
  const preview = cwd !== undefined && path && !path.startsWith("/") && !path.split("/").includes("..")
  const prefix = active ? waiting ? "待确认 · " : "正在" : pending ? "已中断 · " : "已"
  const script = step.name === "code"
  const label = script && nested?.length ? scriptLabel(nested, step, !!waiting)
    : script ? (step.failed ? "执行失败" : prefix + "执行代码") + (detail ? " · " + detail : "")
    : (step.failed ? verb + "失败" : prefix + verb) + (!preview && detail ? " " + detail : "")
  return <div className={["activity-step", failed && "failed", script && "script", thought && "with-thought"].filter(Boolean).join(" ")}>
    <div className="activity-line">
      <button aria-expanded={open} onClick={() => toggle(!open)} title={detail || label}>
        <Icon size={15} className={Icon === LoaderCircle ? "spinner" : ""}/>
        <span className="truncate">{label}</span>
      </button>
      {preview && <button className="activity-file" title={file} onClick={() => usePanel.getState().preview({ path })}>{detail}</button>}
      <button className="disclose" aria-label={open ? "收起调用详情" : "展开调用详情"} aria-expanded={open} onClick={() => toggle(!open)}><ChevronDown size={13}/></button>
    </div>
    {thought}
    {open && (nested?.length ? <div className="script-detail">
      {field(step.input, "description") && <div className="script-title">{field(step.input, "description")}</div>}
      <div className="activity-rail subcalls">{nested.map((child, i) =>
        <ActivityStep key={stepKey(child, i)} step={child} running={running} waitingFor={waitingFor} cwd={cwd} showMedia/>)}</div>
      <details><summary>代码和输出</summary><CallDetail step={step} showMedia/></details>
    </div> : <CallDetail step={step} showMedia={showMedia || script || failed}/>)}
  </div>
})

// One line describes what a script actually did. Its raw description and
// every child remain available without crowding the main timeline.
function scriptLabel(children: Step[], parent: Step, waiting: boolean) {
  const failed = children.find(child => child.failed)
  const current = failed ?? children.find(child => child.output === undefined && !child.interrupted)
  if (current) {
    const { verb, detail } = describe(current)
    const state = failed ? verb + "失败" : (waiting ? "待确认 · " : "正在") + verb
    return state + (detail ? " · " + detail : "")
  }
  const counts = summarize(children)
  if (parent.failed) return "执行失败 · " + counts
  if (parent.interrupted) return "已中断 · " + counts
  const files = new Set(children.map(child => describe(child).file).filter((name): name is string => !!name))
  const first = files.values().next().value
  const example = first ? basename(first) + (files.size > 1 ? " 等" : "") : describe(children[0]).detail
  return counts + (example ? " · " + example : "")
}

function summarize(steps: Step[]) {
  const counts = new Map<string, { count: number; unit: string; files?: Set<string> }>()
  let browser = 0
  for (const step of steps) {
    if (step.name === "browser") { browser++; continue }
    const action = describe(step)
    const label = action.verb === "列出" ? "列出文件" : action.verb
    const summary = counts.get(label) || { count: 0, unit: action.unit }
    if (action.unit === "个文件") {
      const files = summary.files ??= new Set<string>()
      if (action.file) files.add(action.file)
      else summary.count++
    } else {
      summary.count++
    }
    counts.set(label, summary)
  }
  const labels = Array.from(counts, ([verb, { count, unit, files }]) =>
    `已${verb} ${files ? files.size + count : count} ${unit}`)
  if (browser) labels.push(`已完成 ${browser} 次浏览器操作`)
  return labels.join("，")
}

function CompletedGroup({ steps, cwd }: { steps: Step[]; cwd?: string }) {
  const [expanded, setExpanded] = useState(false)
  const [showImages, toggleImages] = useState(true)
  const media = steps.flatMap(step => step.images || [])
  const onlyImages = media.length > 0 && steps.every(step => step.name === "read" && !!step.images?.length)
  const Icon = describe(steps[0]).icon
  return <>
    {!onlyImages && steps.length === 1 && <ActivityStep step={steps[0]} running={false} cwd={cwd}/>}
    {!onlyImages && steps.length > 1 && <button className="activity-toggle" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      <Icon size={15}/><span>{summarize(steps)}</span><ChevronDown size={13}/>
    </button>}
    {!!media.length && <>
      <div className="activity-line">
        <button className="activity-toggle media-toggle" aria-expanded={showImages} onClick={() => toggleImages(!showImages)}>
          <Images size={15}/>已查看 {media.length} {media.every(item => item.type === "image") ? "张图像" : "项附件"}<ChevronDown size={13}/>
        </button>
        {onlyImages && <button className="disclose" aria-expanded={expanded} title="查看读取记录" aria-label="查看读取记录" onClick={() => setExpanded(!expanded)}><List size={14}/></button>}
      </div>
      {showImages && <div className="activity-rail"><Media items={media}/></div>}
    </>}
    {expanded && <div className="activity-rail">{steps.map((step, i) =>
      <ActivityStep key={stepKey(step, i)} step={step} running={false} cwd={cwd}/>)}</div>}
  </>
}

export const ToolActivity = memo(function ToolActivity({ steps, running, cwd, waitingFor, failuresOnly, thought }: {
  steps: Step[]; running: boolean; cwd?: string; waitingFor?: string; failuresOnly?: boolean; thought?: ReactNode
}) {
  const tree = toolTree(steps)
  const nested = (step: Step) => tree.children.get(step.key ?? step.id ?? "")
  const roots = failuresOnly ? tree.roots.filter(step => step.failed || nested(step)?.some(child => child.failed)) : tree.roots
  if (!roots.length) return null
  // Keep a script in place from the first call to its last result. A
  // successful script still has its own description, output and children.
  const separate = (step: Step) => step.name === "code" || step.failed || step.output === undefined || !!nested(step)
  const items = []
  for (let i = 0; i < roots.length;) {
    const step = roots[i]
    if (separate(step)) {
      items.push(<ActivityStep key={stepKey(step, i)} step={step} running={running} waitingFor={waitingFor} cwd={cwd}
        nested={nested(step)} thought={i === 0 ? thought : undefined}/>)
      i++
      continue
    }
    let end = i + 1
    while (end < roots.length && !separate(roots[end]) && !!roots[end].images?.length === !!step.images?.length) end++
    items.push(<CompletedGroup key={stepKey(step, i)} steps={roots.slice(i, end)} cwd={cwd}/>)
    i = end
  }
  return <div className="tool">{items}</div>
})
