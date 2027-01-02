import {
  AlignCenterHorizontal, AlignCenterVertical, AlignEndHorizontal, AlignEndVertical, AlignStartHorizontal, AlignStartVertical,
  ArrowDownToLine, ArrowUpToLine, Copy, ImagePlus, LayoutGrid, Play, Plus, Square, Trash2, Undo2, Redo2,
  SlidersHorizontal, Type, Wand2, Check, X, Stethoscope, ChevronDown, ChevronUp
} from "lucide-react"
import { useLayoutEffect, useRef, useState, type ChangeEvent, type PointerEvent, type ReactNode } from "react"
import { useQuery } from "@tanstack/react-query"
import type { DocumentParagraph, DocumentParagraphRun, FileRef, PptDiagnosis, Workspace } from "@harness/sdk"
import {
  acceptCandidate, refreshDiagnosis, rejectCandidate,
  setComposing, stageRichOp, type DocEntry, type RichOp
} from "./documents"
import { key, useXlsxSelection } from "./state"
import "./slides.css"

type Bounds = { x: number; y: number; cx: number; cy: number }
type Box = { x: number; y: number; w: number; h: number; rotationDeg: number }
type Chart = {
  bars: {x:number;y:number;w:number;h:number;color:string}[]
  lines: {x1:number;y1:number;x2:number;y2:number;color:string;widthPx?:number}[]
  labels: {x:number;y:number;fontSizePx:number;color:string;text:string;rotationDeg?:number}[]
  polylines: {points:number[];color:string;widthPx:number;fill?:string}[]
  markers: {x:number;y:number;r:number;color:string}[]
}
type Run = { text: string; x: number; y: number; size: number; font: string; color: string; bold: boolean; italic: boolean; underline: boolean }
type Shape = {
  kind?: string
  layout?: {text:string; align?:"center"|"right"|"left"; wrap?:boolean; insets?:{l:number;r:number;t:number;b:number}; anchor?:string}
  chart?: Chart; protectedText?: boolean; hasTextBody?: boolean
  id: number | null; name: string; box: Box; offset?: Bounds
  fill?: string; stroke?: string; strokeWidth?: number; radius?: number; image?: string
  durableId?: string; creationId?: string
  runs: Run[]
}
type Slide = { findings: {code:string;box:Box}[]; part: number; width: number; height: number; cx: number; cy: number; background: string; complex: boolean; nodes: Shape[] }
type Props = {
  ws: Workspace; file: FileRef; entry?: DocEntry; readOnly?: boolean
  page: number; onPage: (index: number) => void
  actions?: ReactNode; options?: ReactNode; fallback: ReactNode
}
type Change = { key: string; before: RichOp; after: RichOp }
type Sel = { start: number; end: number; bold: boolean; italic: boolean; underline: boolean }
type Align = "left" | "center" | "right" | "top" | "middle" | "bottom"
const GRID = 10
const SNAP = 8

function paint(color?: string) {
  return color && /^#[a-f\d]{3,8}$/i.test(color) ? color : "none"
}

function ChartArt({chart}: {chart: Chart}) {
  return <>
    {chart.lines.map((l,i)=><line key={i} x1={l.x1} y1={l.y1} x2={l.x2} y2={l.y2} stroke={paint(l.color)} strokeWidth={l.widthPx}/>)}
    {chart.bars.map((b,i)=><rect key={i} x={b.x} y={b.y} width={b.w} height={b.h} fill={paint(b.color)}/>)}
    {chart.polylines.map((p,i)=><polyline key={i} points={p.points.join(" ")} stroke={paint(p.color)} strokeWidth={p.widthPx} fill={paint(p.fill)}/>)}
    {chart.markers.map((m,i)=><circle key={i} cx={m.x} cy={m.y} r={m.r} fill={paint(m.color)}/>)}
    {chart.labels.map((l,i)=><text key={i} x={l.x} y={l.y+l.fontSizePx*.84} fontSize={l.fontSizePx}
      transform={`rotate(${l.rotationDeg ?? 0} ${l.x} ${l.y})`} fill={paint(l.color)}>{l.text}</text>)}
  </>
}

// The same native text field paints an idle shape and handles typing. SVG viewBox
// scales it with the other GenOffice primitives, including during zoom and resize.
function ShapeText({n, value, active, edit, finish, compose, select}: {
  n:Shape; value:string; active:boolean; edit?:(text:string)=>void
  finish?:(before:string, after:string)=>void; compose?:(on:boolean, composing?: boolean)=>void
  select?:(selection: Sel | null) => void
}) {
  const field=useRef<HTMLTextAreaElement>(null)
  const font=n.runs[0]
  const next=n.runs.find(r=>r.y>font.y+font.size*.5)
  const line=next ? next.y-font.y : font.size*1.2
  const inset=n.layout?.insets
  const top=Math.max(0,(font?.y ?? font?.size ?? 24)-(font?.size ?? 24))
  useLayoutEffect(()=>{
    const el=field.current
    if (!active || !el) return
    el.dataset.original=el.value
    el.focus({preventScroll:true})
    el.select()
  },[active])
  function report(el: HTMLTextAreaElement) {
    const start = el.selectionStart ?? 0
    const end = el.selectionEnd ?? 0
    if (end <= start) { select?.(null); return }
    select?.({ start, end, bold: !!font?.bold, italic: !!font?.italic, underline: !!font?.underline })
  }
  return <foreignObject width={n.box.w} height={n.box.h} overflow="visible">
    <textarea ref={field} className="slide-input" tabIndex={-1} spellCheck={false}
      aria-label={`编辑 ${n.name}`} readOnly={!active} value={value}
      wrap={n.layout?.wrap===false?"off":"soft"}
      style={{fontFamily:font?.font,fontSize:font?.size,fontWeight:font?.bold?700:400,
        fontStyle:font?.italic?"italic":"normal",textDecoration:font?.underline?"underline":"none",
        lineHeight:line+"px",color:font?.color || "#222", textAlign:n.layout?.align,
        paddingTop:top,paddingLeft:inset?.l ?? font?.x,paddingRight:inset?.r,
        pointerEvents:active?"auto":"none"}}
      onPointerDown={e=>e.stopPropagation()}
      onCompositionStart={()=>compose?.(true, true)} onCompositionEnd={()=>compose?.(false)}
      onSelect={e=>report(e.currentTarget)}
      onChange={e=>{edit?.(e.currentTarget.value); report(e.currentTarget)}}
      onBlur={e=>{
        // A composition that is still active owns the field: do not hand the
        // half-composed text to the document or to AI.
        const native = e.nativeEvent as { isComposing?: boolean }
        if (!native.isComposing) compose?.(false)
        finish?.(e.currentTarget.dataset.original ?? "",e.currentTarget.value)
        select?.(null)
        e.currentTarget.scrollTop=0
      }}
      onKeyDown={e=>{if(e.key==="Escape" && !e.nativeEvent.isComposing) e.currentTarget.blur()}}/>
  </foreignObject>
}

function Art({ slide, text, selection }: { slide: Slide; text?:(n:Shape)=>ReactNode; selection?: number[] }) {
  const many = (selection?.length ?? 0) > 1
  return <svg viewBox={`0 0 ${slide.width} ${slide.height}`} aria-hidden={text ? undefined : true}>
    <rect width="100%" height="100%" fill={paint(slide.background)}/>
    {slide.nodes.map((n, i) => {
      const { x, y, w, h, rotationDeg } = n.box
      return <g key={i} transform={`translate(${x} ${y}) rotate(${rotationDeg} ${w/2} ${h/2})`}
        data-selected={many && n.id != null && selection?.includes(n.id) ? "true" : undefined}>
        <rect width={w} height={h} fill={paint(n.fill)} rx={n.radius} stroke={paint(n.stroke)} strokeWidth={n.strokeWidth}/>
        {n.chart && <ChartArt chart={n.chart}/>}
        {n.image?.startsWith("data:image/") && <image href={n.image} width={w} height={h} preserveAspectRatio="none"/>}
        {text?.(n) ?? n.runs.map((r, j) => <text key={j} x={r.x} y={r.y} fontFamily={r.font}
          fontSize={r.size} fontWeight={r.bold ? 700 : 400} fontStyle={r.italic ? "italic" : "normal"}
          textDecoration={r.underline ? "underline" : "none"} fill={paint(r.color)}>{r.text}</text>)}
      </g>
    })}
  </svg>
}

export default function Slides(props: Props) {
  const { ws, file, entry, fallback } = props
  const revision = entry?.snapshot?.view_revision
  const [legacy, chooseLegacy] = useState(false)
  const query = useQuery({
    queryKey: ["file", ws.id, key(file), "slides", revision],
    queryFn: async () => {
      const data = await ws.read(file, "slides", revision)
      return JSON.parse(new TextDecoder().decode(data.bytes)) as Slide[]
    },
    retry: false, gcTime: 10000,
    placeholderData: (old, previous) => previous?.queryKey[2] === key(file) && previous.queryKey[1] === ws.id ? old : undefined,
  })
  const controls=<div className="bar">{entry && query.data?.some(s=>s.nodes.length) && <button onClick={()=>chooseLegacy(false)}>返回画布</button>}{props.actions}{props.options}</div>
  if (query.isError) return <>{controls}<div className="bar">画布暂不可用，已切换到兼容模式</div>{fallback}</>
  if (!query.data) return <p className="hint">正在读取幻灯片…</p>
  const active = query.data[Math.min(props.page, query.data.length-1)]
  if (legacy || !active || !query.data.some(s=>s.nodes.length)) return <>{controls}{fallback}</>
  return <Canvas {...props} options={<>{props.options}</>}
    slides={query.data} slide={active} busy={query.isPlaceholderData}/>
}

function paragraphsFromRuns(text: string, style: Partial<DocumentParagraphRun> | null): DocumentParagraph[] {
  return text.split("\n").map(line => ({ runs: style ? [{ ...style, text: line }] : [{ text: line }] }))
}

function paragraphsWithSelection(text: string, sel: Sel, patch: { bold?: boolean; italic?: boolean; underline?: boolean }): DocumentParagraph[] {
  const paragraphs: DocumentParagraph[] = []
  let offset = 0
  for (const line of text.split("\n")) {
    const lineStart = offset
    const lineEnd = offset + line.length
    const runs: DocumentParagraphRun[] = []
    const push = (part: string, style?: Partial<DocumentParagraphRun>) => {
      if (!part) return
      runs.push(style ? { ...style, text: part } : { text: part })
    }
    if (sel.end <= lineStart || sel.start >= lineEnd) { push(line); }
    else {
      const a = Math.max(0, sel.start - lineStart)
      const b = Math.min(line.length, sel.end - lineStart)
      push(line.slice(0, a))
      const style: Partial<DocumentParagraphRun> = {}
      if (patch.bold !== undefined) style.bold = patch.bold
      if (patch.italic !== undefined) style.italic = patch.italic
      if (patch.underline !== undefined) style.underline = patch.underline
      push(line.slice(a, b), style)
      push(line.slice(b))
    }
    paragraphs.push({ runs: runs.length ? runs : [{ text: "" }] })
    offset = lineEnd + 1
  }
  return paragraphs
}

function runText(run: DocumentParagraphRun): string {
  const flags = [run.bold ? "粗" : "", run.italic ? "斜" : "", run.underline ? "下划线" : ""].filter(Boolean)
  return run.text + (flags.length || run.fontSize || run.fontFamily || run.color
    ? `（${[flags.join("+"), run.fontSize ? run.fontSize + "pt" : "", run.fontFamily ?? "", run.color ?? ""].filter(Boolean).join(" ")}）`
    : "")
}

function describeParagraphs(paras: DocumentParagraph[] | undefined): string {
  if (!paras?.length) return ""
  return paras.map(p => (p.runs ?? []).map(runText).join("")).join(" / ")
}

function CandidateBar({ path, entry }: { path: string; entry: DocEntry }) {
  const [open, setOpen] = useState(true)
  const candidate = entry.inspect?.pending.find(item => !item.expired && item.actor.type === "agent")
  if (!candidate) return null
  const affected = candidate.affected ?? []
  return <section className="slide-candidate" aria-label="AI 候选差异">
    <button className="slide-candidate-head" onClick={() => setOpen(!open)} aria-expanded={open}>
      {open ? <ChevronUp/> : <ChevronDown/>}AI 候选：{candidate.ops.length} 项修改
      {candidate.diff.parts.length > 0 && `，变更部件 ${candidate.diff.parts.map(p => p.part).join("、")}`}
    </button>
    {open && <div className="slide-candidate-body">
      {affected.map((item, i) => <div key={i} className="slide-candidate-item">
        <div className="slide-candidate-target">第 {item.slide ?? "?"} 页 · {item.shape ?? "对象"}{item.shape_id ? ` #${item.shape_id}` : ""}
          {item.creation_id ? ` · creationId ${item.creation_id.slice(0, 8)}` : ""}</div>
        {item.before !== undefined || item.after !== undefined ? <div className="slide-diff">
          <del>{item.before || "（空）"}</del>
          <ins>{item.after || "（空）"}</ins>
        </div> : null}
        {(item.before_runs?.length || item.after_runs?.length) ? <div className="slide-diff-runs">
          {item.before_runs?.length ? <span>改前：{describeParagraphs(item.before_runs.flatMap(r => (r as { runs?: DocumentParagraph[] }).runs ?? []))}</span> : null}
          {item.after_runs?.length ? <span>改后：{describeParagraphs(item.after_runs.flatMap(r => (r as { runs?: DocumentParagraph[] }).runs ?? []))}</span> : null}
        </div> : null}
        {item.before_box || item.after_box ? <div className="slide-diff-box">坐标：{JSON.stringify(item.before_box ?? "—")} → {JSON.stringify(item.after_box ?? "—")}</div> : null}
      </div>)}
      {entry.inspect && <p className="hint">能力：{entry.inspect.backend === "node" ? "受限 Node 引擎" : "Rust"} · 允许动作 {entry.inspect.capabilities.allowed_ops.join(", ")}</p>}
      <div className="slide-candidate-actions">
        <button className="primary" onClick={() => void acceptCandidate(path, candidate.op_id)}><Check/>接受</button>
        <button onClick={() => void rejectCandidate(path, candidate.op_id)}><X/>拒绝</button>
      </div>
    </div>}
  </section>
}

const CODES: Record<string, string> = {
  overlap: "内容可能重叠", off_slide: "对象完全超出页面", out_of_bounds: "对象超出页面",
  text_overflow: "文字可能超出文本框高度", text_overflow_width: "文字可能超出文本框宽度",
  picture_distorted: "图片可能被拉伸",
}

function DiagnosisPanel({ entry, slideNo }: { entry: DocEntry; slideNo: number }) {
  const report: PptDiagnosis | undefined = entry.diagnosis
  const revision = entry.snapshot?.view_revision ?? ""
  if (entry.diagnosisError && !report) return <p className="hint">{entry.diagnosisError}</p>
  if (!report) return <p className="hint">正在诊断…</p>
  if (report.stale || (report.revision && revision && report.revision !== revision)) return <p className="hint">
    诊断报告对应版本 {report.revision.slice(0, 8)}，已过期（当前 {revision.slice(0, 8)}）；不会覆盖新版本，请重新诊断。
  </p>
  const page = report.pages.find(p => p.part === slideNo) ?? report.pages[slideNo - 1]
  const structure = report.structure
  const fonts = report.fonts
  const total = report.summary
  const badge = (origin: string) => origin === "pre_existing" ? "原件已有" : origin === "introduced" ? "本次新增" : "当前"
  return <section className="slide-diagnosis" aria-label="诊断报告">
    <div className="slide-diagnosis-head">
      版本 {report.revision.slice(0, 8)} · 错误 {total.errors} · 提醒 {total.warnings}
      {report.base_compared ? ` · 原件已有 ${total.pre_existing} / 本次新增 ${total.introduced}` : " · 未对比原件"}
    </div>
    {structure && <div className="slide-diag-row">
      <b>结构：</b>{structure.ok ? "通过（" + structure.slide_count + " 页，" + structure.parts + " 个部件）" : structure.issues.map((issue, i) => <span key={i} className={"slide-diag " + issue.severity}>{issue.message}</span>)}
    </div>}
    {fonts && <div className="slide-diag-row">
      <b>字体：</b>{fonts.status === "unchecked" ? "未检查（未提供系统字体清单）" : fonts.status === "missing" ? "缺失 " + fonts.missing.join("、") : "已检查，未发现缺失"}
      {fonts.declared.length ? ` · 已声明 ${fonts.declared.join("、")}` : ""}
    </div>}
    {page ? (page.findings.length ? page.findings.map((f, i) => <div key={i} className={"slide-diag " + f.severity}>
      第 {f.page} 页 · {f.el ?? "?"}{f.shape_id ? ` #${f.shape_id}` : ""} · {f.severity === "error" ? "错误" : "提醒"} · {badge(f.origin)} · {CODES[f.code] ?? f.code}：{f.message}
      {f.suggest ? <span>（建议：{f.suggest.op}）</span> : null}
    </div>) : <p className="hint">本页无诊断问题。</p>) : <p className="hint">本页无诊断数据。</p>}
  </section>
}

function Canvas({ file, slides, slide, onPage, entry, readOnly, fallback, busy, actions, options }: Props & {
  slides: Slide[]; slide: Slide; busy: boolean
}) {
  const path = file.path
  const [selected, select] = useState<number[]>([])
  const [typing, type] = useState<number>()
  const [outline, setOutline] = useState<Box>()
  const drag = useRef<{ x: number; y: number; resize: boolean } | null>(null)
  const [undo, history] = useState<Change[]>([])
  const [redo, future] = useState<Change[]>([])
  const [review, showReview] = useState(false)
  const [diagnose, showDiagnose] = useState(false)
  const [zoom, scale] = useState(100)
  const [grid, showGrid] = useState(false)
  const [present, play] = useState(false)
  const [settings, menu] = useState(false)
  const [snap, setSnap] = useState(false)
  const [sel, setSel] = useState<Sel | null>(null)
  const [busyMsg, setBusyMsg] = useState("")
  const composing = useRef(false)
  const pictureInput = useRef<HTMLInputElement>(null)
  const work = useRef<HTMLDivElement>(null)
  const stage = useRef<HTMLDivElement>(null)
  const index = slides.indexOf(slide)
  const canEdit = entry && !readOnly && !entry.conflict && !present
  const usingNode = entry?.snapshot?.backend === "node"
  const nodeMissing = !entry?.inspect?.engine.available
  const canNode = !!canEdit && usingNode
  function go(i: number) {
    showGrid(false); select([]); type(undefined); setOutline(undefined); setSel(null); onPage(i)
  }
  function toggleSelect(id: number, additive: boolean) {
    select(ids => additive ? (ids.includes(id) ? ids.filter(x => x !== id) : [...ids, id]) : [id])
  }
  function apply(key: string, op: RichOp) {
    stageRichOp(path, key, op, op.kind === "set_shape_text" ? { draftKey:key, draftValue:op.text } : {})
  }
  function record(change: Change) {
    history(items=>[...items.slice(-49),change])
    future([])
  }
  function revert(back: boolean) {
    const change = (back ? undo : redo).at(-1)
    if (!change || !canEdit) return
    apply(change.key, back ? change.before : change.after)
    ;(back ? history : future)(items=>items.slice(0,-1))
    ;(back ? future : history)(items=>[...items,change])
    const action = change.after
    if ("slide" in action) go(Math.max(0,slides.findIndex(s=>s.part===action.slide)))
  }
  // Snap the *delta* rather than the absolute position so a shape that did
  // not start on the grid keeps its offset, and near-centre moves land on the
  // horizontal/vertical centre line.
  function snapDelta(base: number, delta: number, size: number, total: number) {
    if (!grid && !snap) return delta
    const raw = base + delta
    const centered = Math.abs((raw + size / 2) - total / 2) <= GRID
    if (centered) return (total - size) / 2 - base
    return Math.round(delta / SNAP) * SNAP
  }
  function move(event: PointerEvent, n: Shape, end: boolean) {
    const start = drag.current
    if (!start || !event.currentTarget.hasPointerCapture(event.pointerId) || !stage.current || !n.offset || n.id == null) return
    const ratio = slide.width / stage.current.clientWidth
    const dx = (event.clientX-start.x)*ratio
    const dy = (event.clientY-start.y)*ratio
    const b = n.box
    // Snapping is applied only on release (never mid-move), and a press that
    // moves less than 3px is treated as a click (a double-click must not move
    // the object). One drag commits exactly once, on pointer release.
    const moved = Math.abs(dx) + Math.abs(dy)
    if (start.resize) {
      const w = Math.max(20, Math.min(slide.width-b.x,b.w+dx)), h = Math.max(12,Math.min(slide.height-b.y,b.h+dy))
      const next = {...b,w,h}
      if (!end) { setOutline(next); return }
      drag.current = null; setOutline(undefined)
      if (moved < 2) return
      const geometry = { x: Math.round(b.x*slide.cx/slide.width), y: Math.round(b.y*slide.cy/slide.height),
        cx: Math.round((end && (grid || snap) ? b.w + Math.round((w-b.w)/SNAP)*SNAP : w)*slide.cx/slide.width),
        cy: Math.round((end && (grid || snap) ? b.h + Math.round((h-b.h)/SNAP)*SNAP : h)*slide.cy/slide.height) }
      commitGeometry(n, geometry)
      return
    }
    const sx = end ? snapDelta(b.x, dx, b.w, slide.width) : dx
    const sy = end ? snapDelta(b.y, dy, b.h, slide.height) : dy
    const next = {...b, x: Math.max(0,Math.min(slide.width-b.w,b.x+sx)), y: Math.max(0,Math.min(slide.height-b.h,b.y+sy))}
    if (!end) { setOutline(next); return }
    drag.current = null
    setOutline(undefined)
    if (moved < 2) return
    commitGeometry(n, { x:Math.round(next.x*slide.cx/slide.width), y:Math.round(next.y*slide.cy/slide.height),
      cx:Math.round(next.w*slide.cx/slide.width), cy:Math.round(next.h*slide.cy/slide.height) })
  }
  function commitGeometry(n: Shape, geometry: { x: number; y: number; cx: number; cy: number }) {
    if (!n.offset || n.id == null) return
    if (geometry.x === n.offset.x && geometry.y === n.offset.y && geometry.cx === n.offset.cx && geometry.cy === n.offset.cy) return
    const key = `pptx:bounds:${slide.part}:${n.id}`
    // A drag commits exactly once, on pointer release. The Rust backend uses
    // set_shape_bounds; a Node-backend session uses the allow-listed set_transform.
    const before: RichOp = { kind: "set_shape_bounds", slide: slide.part, shape_id: n.id, ...n.offset }
    const after: RichOp = usingNode
      ? { kind: "set_transform", slide: slide.part, shape_id: n.id,
          creation_id: blocks.find(b => b.shape_id === n.id)?.creation_id, ...geometry }
      : { kind: "set_shape_bounds", slide: slide.part, shape_id: n.id, ...geometry }
    apply(key, after); record({ key, before, after })
  }
  function position(b: Box) {
    return { left:b.x/slide.width*100+"%", top:b.y/slide.height*100+"%", width:b.w/slide.width*100+"%",
      height:b.h/slide.height*100+"%", transform:`rotate(${b.rotationDeg}deg)` }
  }
  const blocks = entry?.snapshot?.blocks?.filter(b=>b.slide===slide.part) ?? []
  const nodes=slide.nodes.map(n=>{
    if (!n.offset || n.id==null) return n
    const pending=entry?.pendingOps.find(p=>p.key===`pptx:bounds:${slide.part}:${n.id}`)?.op
    const block=blocks.find(b=>b.shape_id===n.id)
    const b=block?.bounds_emu
    const offset=pending?.kind==="set_shape_bounds" || pending?.kind==="set_transform"
      ? { x: pending.x, y: pending.y, cx: pending.cx, cy: pending.cy }
      : b ? {x:b[0],y:b[1],cx:b[2],cy:b[3]} : undefined
    if (!offset || (!pending && !busy)) return n
    return {...n,offset,box:{...n.box,x:offset.x*slide.width/slide.cx,y:offset.y*slide.height/slide.cy,
      w:offset.cx*slide.width/slide.cx,h:offset.cy*slide.height/slide.cy}}
  })
  const display={...slide,nodes:nodes.map(n=>outline && n.id===selected[0]?{...n,box:outline}:n)}
  function canType(n:Shape) {
    return n.hasTextBody && !n.protectedText && blocks.every(b=>b.shape_id!==n.id || b.editable)
  }
  function identity(n: Shape, id: number) {
    const block = blocks.find(b => b.shape_id === id)
    return { creationId: block?.creation_id ?? n.creationId, groupPath: block?.group_path }
  }
  function text(n:Shape) {
    const id=n.id
    if (id==null || !canType(n) || (!n.layout && typing!==id)) return null
    const key=`pptx:shape:${slide.part}:${id}`
    const parts=blocks.filter(b=>b.shape_id===id)
    const draft = entry?.drafts[key]
    const value=draft ?? (parts.length ? parts.map(b=>b.text).join("\n") : n.layout?.text ?? "")
    const op=(text:string):RichOp=>({kind:"set_shape_text",slide:slide.part,shape_id:id,creation_id:identity(n,id).creationId,text})
    return <ShapeText key={key} n={n} value={value} active={!!canEdit && typing===id}
      compose={(on, active?: boolean) => { composing.current = active === true && on; setComposing(path, on) }} edit={str=>apply(key,op(str))}
      select={setSel}
      finish={(before,after)=>{
        if(before!==after) record({key,before:op(before),after:op(after)})
        type(undefined); setSel(null)
      }}/>
  }
  // -------- rich text / transform / structure actions (Node engine) --------
  const primary = selected.length ? selected[selected.length - 1] : undefined
  const targetNode = primary !== undefined ? nodes.find(n => n.id === primary) : undefined
  const targetKey = primary !== undefined ? `pptx:shape:${slide.part}:${primary}` : ""
  const targetValue = primary !== undefined
    ? (entry?.drafts[targetKey] ?? (blocks.filter(b => b.shape_id === primary).map(b => b.text).join("\n") || targetNode?.layout?.text || ""))
    : ""
  const nodeOp = (op: Partial<RichOp> & { kind: RichOp["kind"] }): RichOp | null => {
    if (!canNode) {
      setBusyMsg(nodeMissing ? "受限 Node 引擎运行时缺失，无法执行该动作" : "正在准备编辑器，请稍后再试")
      return null
    }
    setBusyMsg("")
    return { ...op, slide: slide.part, shape_id: primary, creation_id: primary !== undefined && targetNode ? identity(targetNode, primary).creationId : undefined } as RichOp
  }
  function applyRunFormat(patch: { bold?: boolean; italic?: boolean; underline?: boolean }) {
    if (primary === undefined || !targetNode) { setBusyMsg("请先选中一个文本对象"); return }
    const key = `pptx:runs:${slide.part}:${primary}`
    const nextSel: Sel = sel ? { ...sel, ...patch } : { start: 0, end: targetValue.length, bold: !!patch.bold, italic: !!patch.italic, underline: !!patch.underline }
    const paragraphs = sel && sel.end > sel.start
      ? paragraphsWithSelection(targetValue, sel, patch)
      : paragraphsFromRuns(targetValue, { ...patch })
    const op = nodeOp({ kind: "set_shape_runs", paragraphs } as Partial<RichOp> & { kind: RichOp["kind"] })
    if (!op) return
    const before: RichOp = { kind: "set_shape_runs", slide: slide.part, shape_id: primary, paragraphs: paragraphsFromRuns(targetValue, null) }
    apply(key, op); record({ key, before, after: op })
    if (!sel) setSel(nextSel)
  }
  function applyFont(patch: { font_size_pt?: number; color?: string; font_family?: string; bold?: boolean; italic?: boolean; underline?: boolean }) {
    if (primary === undefined) { setBusyMsg("请先选中一个对象"); return }
    const key = `pptx:font:${slide.part}:${primary}`
    const op = nodeOp({ kind: "set_font", ...patch } as Partial<RichOp> & { kind: RichOp["kind"] })
    if (!op) return
    apply(key, op); record({ key, before: { kind: "set_font", slide: slide.part, shape_id: primary }, after: op })
  }
  function align(kind: Align) {
    const ids = selected.filter(id => nodes.some(n => n.id === id && n.offset))
    if (!ids.length) { setBusyMsg("请先选中至少一个可移动对象"); return }
    if (!canNode) { setBusyMsg(nodeMissing ? "受限 Node 引擎运行时缺失，无法对齐" : "对齐引擎准备中，请稍后再试"); return }
    setBusyMsg("")
    for (const id of ids) {
      const n = nodes.find(x => x.id === id)!
      const off = n.offset!
      let x = n.box.x, y = n.box.y
      if (kind === "left") x = 16
      if (kind === "center") x = (slide.width - n.box.w) / 2
      if (kind === "right") x = slide.width - n.box.w - 16
      if (kind === "top") y = 16
      if (kind === "middle") y = (slide.height - n.box.h) / 2
      if (kind === "bottom") y = slide.height - n.box.h - 16
      if (ids.length > 1) {
        const boxes = ids.map(i => nodes.find(x => x.id === i)!.box)
        if (kind === "left") x = Math.min(...boxes.map(b => b.x))
        if (kind === "right") x = Math.max(...boxes.map(b => b.x + b.w)) - n.box.w
        if (kind === "center") x = (Math.min(...boxes.map(b => b.x)) + Math.max(...boxes.map(b => b.x + b.w)) - n.box.w) / 2
        if (kind === "top") y = Math.min(...boxes.map(b => b.y))
        if (kind === "bottom") y = Math.max(...boxes.map(b => b.y + b.h)) - n.box.h
        if (kind === "middle") y = (Math.min(...boxes.map(b => b.y)) + Math.max(...boxes.map(b => b.y + b.h)) - n.box.h) / 2
      }
      const op = nodeOp({
        kind: "set_transform",
        x: Math.round(x * slide.cx / slide.width), y: Math.round(y * slide.cy / slide.height),
        cx: off.cx, cy: off.cy,
      } as Partial<RichOp> & { kind: RichOp["kind"] })
      if (!op) return
      apply(`pptx:transform:${slide.part}:${id}`, op)
    }
  }
  function reorder(dir: "front" | "back" | "forward" | "backward") {
    if (primary === undefined) { setBusyMsg("请先选中一个对象"); return }
    const key = `pptx:reorder:${slide.part}:${primary}`
    const op = nodeOp({ kind: "reorder_element", dir } as Partial<RichOp> & { kind: RichOp["kind"] })
    if (!op) return
    apply(key, op)
  }
  function insertElement(kind: "textbox" | "rect" | "roundRect" | "ellipse" | "picture", src?: string) {
    if (!canNode) { setBusyMsg(nodeMissing ? "受限 Node 引擎运行时缺失，无法插入对象" : "编辑器正在准备，请稍后再试"); return }
    const width = Math.round(slide.cx / 4)
    const height = kind === "textbox" ? Math.round(slide.cy / 8) : Math.round(slide.cx / 6)
    const x = Math.round(slide.cx / 10), y = Math.round(slide.cy / 3)
    const base = { kind: "add_element" as const, slide: slide.part, offset: [x, y, width, height] as [number, number, number, number], element: kind }
    const op: RichOp = kind === "textbox"
      ? { ...base, paragraphs: [{ runs: [{ text: "新文本框", fontSize: 18 }] }] }
      : kind === "picture"
        ? { ...base, src }
        : { ...base, fill: kind === "rect" ? "#E6F2F1" : kind === "roundRect" ? "#DCEFEE" : "#F0E6D2" }
    apply(`pptx:add:${slide.part}:${Date.now()}`, op)
    setBusyMsg("")
  }
  function slideAction(action: "duplicate_slide" | "delete_slide" | "add_blank_slide" | "move_slide", to?: number) {
    if (!canNode) { setBusyMsg(nodeMissing ? "受限 Node 引擎运行时缺失，无法调整幻灯片" : "编辑器正在准备，请稍后再试"); return }
    const op: RichOp = action === "move_slide"
      ? { kind: "move_slide", slide: slide.part, to: to ?? 0 }
      : { kind: action, slide: slide.part }
    apply(`pptx:slide:${action}:${slide.part}:${Date.now()}`, op)
    setBusyMsg("")
  }
  async function onPicture(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0]
    e.target.value = ""
    if (!file) return
    if (file.size > 2 * 1024 * 1024) { setBusyMsg("图片需小于 2 MB（data URL 上限）"); return }
    if (!/^image\/(png|jpe?g|gif|webp)$/i.test(file.type)) { setBusyMsg("仅支持 png/jpeg/gif/webp 图片"); return }
    const reader = new FileReader()
    reader.onload = () => insertElement("picture", String(reader.result))
    reader.readAsDataURL(file)
  }
  // Attach the selected shape to the chat composer. IME composition blocks the hand-off.
  const [handoff, setHandoff] = useState("")
  function proposeAi() {
    if (primary === undefined) return
    const shape = nodes.find(n => n.id === primary)
    const text = targetValue || shape?.layout?.text || ""
    const label = `第 ${slide.part} 页 · ${shape?.name ?? "对象"}`
    useXlsxSelection.getState().set({
      path, sheet: `第${slide.part}页 ${shape?.name ?? "对象"}`, range: label,
      preview: text.slice(0, 80) || "（选中对象）",
    })
    setHandoff("已把该对象选区附加到输入框，请补充修改要求后发送。")
  }
  function presentSlides(on:boolean) {
    play(on); showGrid(false); menu(false); select([]); setSel(null)
    work.current?.focus()
  }
  const charBadge = sel ? `已选 ${sel.end - sel.start} 字` : (primary !== undefined && targetValue ? "未选局部：作用于整个对象" : "")
  return <div className={"slide-work"+(present?" presenting":"")} ref={work} tabIndex={-1}
    onKeyDown={e=>{
      if(e.nativeEvent.isComposing || e.target instanceof HTMLTextAreaElement || e.target instanceof HTMLSelectElement || e.target instanceof HTMLInputElement) return
      if(e.key==="Escape"){e.stopPropagation();presentSlides(false); return}
      if((e.metaKey || e.ctrlKey) && e.key.toLowerCase()==="z" && canEdit && !present){
        e.preventDefault(); revert(!e.shiftKey); return
      }
      if(["ArrowRight","ArrowDown","PageDown"].includes(e.key) && index<slides.length-1) go(index+1)
      if(["ArrowLeft","ArrowUp","PageUp"].includes(e.key) && index>0) go(index-1)
    }}>
    {!present && <div className="slide-tools">
      <div>
        <select aria-label="缩放" value={zoom} onChange={e=>scale(Number(e.target.value))}>
          <option value={100}>适应窗口</option>{[75,125,150,200].map(z=><option key={z} value={z}>{z}%</option>)}
        </select>
        <button disabled={slide.complex} onClick={()=>presentSlides(true)}><Play/>演示</button>
      </div>
      <div>
        <button title="幻灯片概览" aria-label="幻灯片概览" aria-pressed={grid} onClick={()=>showGrid(!grid)}><LayoutGrid/></button>
        <button title={snap ? "关闭吸附（网格/中线）" : "开启吸附（网格/中线）"} aria-label="吸附" aria-pressed={snap} onClick={()=>setSnap(!snap)}>吸附</button>
        {canEdit && <>
          <button title="撤销" aria-label="撤销" disabled={!undo.length && typing==null} onClick={()=>revert(true)}><Undo2/></button>
          <button title="重做" aria-label="重做" disabled={!redo.length} onClick={()=>revert(false)}><Redo2/></button>
          <button title="把选中的幻灯片对象作为引用放入对话输入框，交给大模型修改" aria-label="将选区交给 AI" disabled={primary==null || !!entry.composing}
            onClick={() => proposeAi()}><Wand2/>选区给 AI</button>
        </>}
        {actions}
        {entry && <button title="设置" aria-label="设置" aria-expanded={settings} onClick={()=>menu(!settings)}><SlidersHorizontal/></button>}
      </div>
      {settings && <section>{options}</section>}
      {false && !!slide.findings.length && <button aria-pressed={review} onClick={()=>showReview(!review)}>排版提醒 {slide.findings.length}</button>}
      {false && entry && <button aria-pressed={diagnose} aria-label="诊断" onClick={()=>{
        const next = !diagnose; showDiagnose(next)
        if (next) void refreshDiagnosis(path)
      }}><Stethoscope/>诊断</button>}
    </div>}
    {!present && canEdit && <div className="slide-format" role="toolbar" aria-label="格式与插入">
      <div className="slide-format-group" title="富文本（局部选中或整个对象；需受限 Node 引擎）">
        <button aria-label="加粗" aria-pressed={sel?.bold ?? false} disabled={primary==null} onClick={()=>applyRunFormat({ bold: !(sel?.bold ?? targetNode?.runs[0]?.bold ?? false) })}><b>B</b></button>
        <button aria-label="斜体" aria-pressed={sel?.italic ?? false} disabled={primary==null} onClick={()=>applyRunFormat({ italic: !(sel?.italic ?? targetNode?.runs[0]?.italic ?? false) })}><i>I</i></button>
        <button aria-label="下划线" aria-pressed={sel?.underline ?? false} disabled={primary==null} onClick={()=>applyRunFormat({ underline: !(sel?.underline ?? targetNode?.runs[0]?.underline ?? false) })}><u>U</u></button>
        <select aria-label="字号" disabled={primary==null} value="" onChange={e=>{ if (e.target.value) applyFont({ font_size_pt: Number(e.target.value) }); e.target.value = "" }}>
          <option value="">字号</option>{[12,14,16,18,20,24,28,32,40,48,60].map(s=><option key={s} value={s}>{s}pt</option>)}
        </select>
        <input aria-label="字体颜色" type="color" disabled={primary==null} value={/^#[0-9a-f]{6}$/i.test(targetNode?.runs[0]?.color ?? "") ? targetNode!.runs[0].color : "#112233"}
          onChange={e=>applyFont({ color: e.target.value.toUpperCase() })}/>
        <select aria-label="字体" disabled={primary==null} value="" onChange={e=>{ if (e.target.value) applyFont({ font_family: e.target.value }); e.target.value = "" }}>
          <option value="">字体</option>{["PingFang SC","Songti SC","Heiti SC","Arial","Helvetica","Times New Roman","Noto Sans CJK SC"].map(f=><option key={f} value={f}>{f}</option>)}
        </select>
      </div>
      <div className="slide-format-group" title="插入对象（需受限 Node 引擎）">
        <button aria-label="插入文本框" disabled={!canNode} onClick={()=>insertElement("textbox")}><Type/>文本框</button>
        <button aria-label="插入矩形" disabled={!canNode} onClick={()=>insertElement("rect")}><Square/>矩形</button>
        <button aria-label="插入圆角矩形" disabled={!canNode} onClick={()=>insertElement("roundRect")}>圆角</button>
        <button aria-label="插入椭圆" disabled={!canNode} onClick={()=>insertElement("ellipse")}>椭圆</button>
        <button aria-label="插入图片" disabled={!canNode} onClick={()=>pictureInput.current?.click()}><ImagePlus/>图片</button>
        <input ref={pictureInput} type="file" accept="image/png,image/jpeg,image/gif,image/webp" hidden onChange={e=>void onPicture(e)}/>
      </div>
      <div className="slide-format-group" title="对齐、层级与幻灯片结构（需受限 Node 引擎）">
        <button aria-label="左对齐" disabled={!canNode || !selected.length} onClick={()=>align("left")}><AlignStartVertical/></button>
        <button aria-label="水平居中" disabled={!canNode || !selected.length} onClick={()=>align("center")}><AlignCenterVertical/></button>
        <button aria-label="右对齐" disabled={!canNode || !selected.length} onClick={()=>align("right")}><AlignEndVertical/></button>
        <button aria-label="顶对齐" disabled={!canNode || !selected.length} onClick={()=>align("top")}><AlignStartHorizontal/></button>
        <button aria-label="垂直居中" disabled={!canNode || !selected.length} onClick={()=>align("middle")}><AlignCenterHorizontal/></button>
        <button aria-label="底对齐" disabled={!canNode || !selected.length} onClick={()=>align("bottom")}><AlignEndHorizontal/></button>
        <button aria-label="置顶" disabled={!canNode || primary==null} onClick={()=>reorder("front")}><ArrowUpToLine/></button>
        <button aria-label="上移一层" disabled={!canNode || primary==null} onClick={()=>reorder("forward")}>上移</button>
        <button aria-label="下移一层" disabled={!canNode || primary==null} onClick={()=>reorder("backward")}>下移</button>
        <button aria-label="置底" disabled={!canNode || primary==null} onClick={()=>reorder("back")}><ArrowDownToLine/></button>
      </div>
      <div className="slide-format-group" title="幻灯片结构（需受限 Node 引擎）">
        <button aria-label="复制幻灯片" disabled={!canNode} onClick={()=>slideAction("duplicate_slide")}><Copy/>复制页</button>
        <button aria-label="新增空白页" disabled={!canNode} onClick={()=>slideAction("add_blank_slide")}><Plus/>空白页</button>
        <button aria-label="删除幻灯片" disabled={!canNode || slides.length<=1} onClick={()=>slideAction("delete_slide")}><Trash2/>删除页</button>
        <button aria-label="前移幻灯片" disabled={!canNode || index===0} onClick={()=>slideAction("move_slide", Math.max(0, index-1))}>前移</button>
        <button aria-label="后移幻灯片" disabled={!canNode || index===slides.length-1} onClick={()=>slideAction("move_slide", Math.min(slides.length-1, index+1))}>后移</button>
      </div>
      <span className="hint slide-format-badge" aria-live="polite">{charBadge}</span>
    </div>}
    {present && <button className="slide-exit" onClick={()=>presentSlides(false)}>退出演示</button>}
    {!present && <div className={grid?"slide-strip":"slide-ticks"}>{slides.map((s,i)=><button key={s.part}
      title={`第 ${i+1} 张幻灯片`} aria-label={`第 ${i+1} 张幻灯片`}
      aria-pressed={i===index} onClick={()=>go(i)}>
      {grid && !s.complex && <Art slide={s} text={n=>n.layout?<ShapeText n={n} value={n.layout.text} active={false}/>:null}/>}<span>{i+1}</span>
    </button>)}</div>}
    {grid ? null : slide.complex ? <><p className="hint">此页含复杂对象，使用兼容视图。</p>{fallback}</> :
    <div className="slide-scroll" onPointerDown={()=>{select([]);setSel(null);menu(false)}}>
      <div className="slide-stage" ref={stage} style={{width:`min(${present?100:zoom}cqw, ${(present?100:zoom)*slide.width/slide.height}cqh)`,aspectRatio:slide.width/slide.height}}
        onClick={()=>{if(present && index<slides.length-1) go(index+1)}}
        onDoubleClick={e=>{
          // A double-click can land on the SVG text layer (the hit target is
          // briefly replaced while selection re-renders); resolve the object
          // under the pointer from the slide geometry and start typing it.
          if (!canEdit || present || typing != null || !stage.current) return
          const rect = stage.current.getBoundingClientRect()
          if (!rect.width || !rect.height) return
          const x = (e.clientX - rect.left) * slide.width / rect.width
          const y = (e.clientY - rect.top) * slide.height / rect.height
          const hit = [...nodes].reverse().find(n => n.id != null && x >= n.box.x && x <= n.box.x + n.box.w && y >= n.box.y && y <= n.box.y + n.box.h)
          if (hit && hit.id != null && canType(hit)) { select([hit.id]); type(hit.id) }
        }}>
        <Art slide={display} text={text} selection={selected}/>
        {canEdit && !present && nodes.map(n=>{
          const id=n.id
          if (id==null) return null
          const key=`pptx:shape:${slide.part}:${id}`
          const active = selected.includes(id)
          return <div key={key} className="slide-target" role="button" tabIndex={typing===id?-1:0}
              title={n.protectedText ? "复杂文本保留原始排版，请用外部应用修改文字" : n.name} aria-label={`选择 ${n.name}`}
              aria-pressed={active} style={{...position(active && id===selected[0] && outline || n.box),pointerEvents:typing===id?"none":"auto"}}
              onDoubleClick={()=>{if(canType(n)){select([id]);type(id)}}}
              onKeyDown={e=>{if(e.key==="Enter" && canType(n)){select([id]);type(id)}}}
              onPointerDown={e=>{
                e.stopPropagation();menu(false)
                if (e.shiftKey || e.metaKey || e.ctrlKey) { toggleSelect(id, true); return }
                if (!active) select([id])
                if (!n.offset || e.button!==0) return
                e.currentTarget.setPointerCapture(e.pointerId)
                drag.current={x:e.clientX,y:e.clientY,resize:e.target!==e.currentTarget}
              }}
              onPointerMove={e=>move(e,n,false)} onPointerUp={e=>move(e,n,true)}
              onPointerCancel={()=>{drag.current=null;setOutline(undefined)}}>
              {active && typing!==id && n.offset && <i/>}
            </div>
        })}
        {review && !present && slide.findings.map((finding,i)=><div className="slide-alert" key={i}
          style={position({...finding.box,rotationDeg:0})}/>)}

      </div>
    </div>}
      {entry && <CandidateBar path={path} entry={entry}/>}
      {diagnose && !present && entry && <DiagnosisPanel entry={entry} slideNo={slide.part}/>}
      {handoff && <p className="hint">{handoff}</p>}
      {busyMsg && <p className="hint">{busyMsg}</p>}
      {review && !present && slide.findings.map(({code},i)=><p key={i} className="hint">{CODES[code] ?? code}</p>)}
  </div>
}
