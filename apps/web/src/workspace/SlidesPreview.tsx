import { useShallow } from "zustand/react/shallow"
import { useEffect, useRef, useState } from "react"
import { getDocument, GlobalWorkerOptions, type PDFDocumentProxy } from "pdfjs-dist"
import worker from "pdfjs-dist/build/pdf.worker.min.mjs?url"
import { ChevronLeft, ChevronRight, MessageSquarePlus, MousePointerSquareDashed, Play, X } from "lucide-react"
import type { Content } from "@harness/sdk"
import { useOfficeUi, type OfficeAnnotation } from "./state"

GlobalWorkerOptions.workerSrc = worker

/** Codex-style presentation viewer: faithful rendered slide pages (LibreOffice
 *  PDF proof, cached by file revision) with a thumbnail filmstrip, presenter
 *  mode, and rectangle-drag region annotations sent to the Agent. */
export default function SlidesPreview({ data, path, onAnnotate }: {
  data: Content
  path: string
  onAnnotate?: (item: OfficeAnnotation) => void
}) {
  const [pdf, setPdf] = useState<PDFDocumentProxy>()
  const [count, setCount] = useState(0)
  const [page, setPage] = useState(0)
  const [error, setError] = useState("")
  const [annotateMode, setAnnotateMode] = useState(false)
  const [present, setPresent] = useState(false)
  const [region, setRegion] = useState<{ x: number; y: number; w: number; h: number } | null>(null)
  const [note, setNote] = useState("")
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const thumbRefs = useRef<Map<number, HTMLCanvasElement>>(new Map())
  const stageRef = useRef<HTMLDivElement>(null)
  const dragRef = useRef<{ x: number; y: number } | null>(null)
  const annos = useOfficeUi(useShallow(s => s.annotations[path] ?? []))

  useEffect(() => {
    let disposed = false
    setPdf(undefined)
    setError("")
    setPage(0)
    setCount(0)
    const job = getDocument({ data: data.bytes.slice(), useWasm: false })
    job.promise.then(doc => {
      if (disposed) return
      setPdf(doc)
      setCount(doc.numPages)
    }).catch(e => { if (!disposed) setError(String(e)) })
    return () => { disposed = true; void job.destroy() }
  }, [data])

  // Render main slide canvas + all thumbnail canvases.
  useEffect(() => {
    if (!pdf || !count) return
    let cancelled = false
    pdf.getPage(page + 1).then(async p => {
      if (cancelled || !canvasRef.current) return
      const vp = p.getViewport({ scale: 2 })
      const canvas = canvasRef.current
      canvas.width = vp.width
      canvas.height = vp.height
      await p.render({ canvas, viewport: vp }).promise
    }).catch(() => undefined)
    for (let i = 1; i <= count; i++) {
      pdf.getPage(i).then(async p => {
        const target = thumbRefs.current.get(i)
        if (cancelled || !target) return
        const vp = p.getViewport({ scale: 200 / p.getViewport({ scale: 1 }).width })
        target.width = vp.width
        target.height = vp.height
        await p.render({ canvas: target, viewport: vp }).promise
      }).catch(() => undefined)
    }
    return () => { cancelled = true }
  }, [pdf, page, count])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return
      if (e.key === "ArrowRight" || e.key === "PageDown") setPage(p => Math.min(Math.max(0, count - 1), p + 1))
      if (e.key === "ArrowLeft" || e.key === "PageUp") setPage(p => Math.max(0, p - 1))
      if (e.key === "Escape") { setPresent(false); setRegion(null) }
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [count])

  function pointerDown(e: React.PointerEvent) {
    if (!annotateMode) return
    e.preventDefault()
    const rect = stageRef.current!.getBoundingClientRect()
    dragRef.current = { x: (e.clientX - rect.left) / rect.width, y: (e.clientY - rect.top) / rect.height }
    e.currentTarget.setPointerCapture(e.pointerId)
  }
  function pointerMove(e: React.PointerEvent) {
    const start = dragRef.current
    if (!start || !stageRef.current) return
    const rect = stageRef.current.getBoundingClientRect()
    const cur = { x: (e.clientX - rect.left) / rect.width, y: (e.clientY - rect.top) / rect.height }
    setRegion({ x: Math.max(0, Math.min(start.x, cur.x)), y: Math.max(0, Math.min(start.y, cur.y)),
      w: Math.min(1, Math.abs(cur.x - start.x)), h: Math.min(1, Math.abs(cur.y - start.y)) })
  }
  function pointerUp() { dragRef.current = null }

  const pageAnnos = annos.filter(a => a.slide === page + 1)
  return <div className={"slides-preview" + (present ? " presenting" : "")}>
    {!present && <div className="slides-preview-top">
      <div className="slides-strip-mini" role="tablist" aria-label="幻灯片列表">
        {Array.from({ length: count }, (_, i) => <button key={i} role="tab" aria-selected={i === page} className={i === page ? "active" : ""}
          onClick={() => setPage(i)}>
          <canvas ref={el => { if (el) thumbRefs.current.set(i + 1, el) }}/>
          <span>{i + 1}</span>
        </button>)}
      </div>
    </div>}
    <div className="slides-preview-stage">
      <div className="slides-preview-canvas-wrap" ref={stageRef}>
        <canvas ref={canvasRef}/>
        {pageAnnos.map((a, i) => a.rect && <div key={a.id} className="slide-anno-pin"
          title={a.detail || "批注"}
          style={{ left: (a.rect.x + a.rect.w) * 100 + "%", top: a.rect.y * 100 + "%" }}>{i + 1}</div>)}
        {region && <div className="slide-anno-box" style={{ left: region.x * 100 + "%", top: region.y * 100 + "%", width: region.w * 100 + "%", height: region.h * 100 + "%" }}/>}
        {annotateMode && <div className="slide-anno-overlay" onPointerDown={pointerDown} onPointerMove={pointerMove} onPointerUp={pointerUp}/>}
      </div>
    </div>
    {region && !present && <div className="office-annotate-pop slide-region-pop" role="dialog" aria-label="区域批注">
      <div className="office-annotate-quote">第 {page + 1} 页 · 框选区域 ({Math.round(region.w * 100)}% × {Math.round(region.h * 100)}%)</div>
      <input autoFocus value={note} onChange={e => setNote(e.target.value)} placeholder="例如：这里的标题太挤，换更清爽的配色和布局"
        onKeyDown={e => {
          if (e.key === "Escape") { setRegion(null); setNote("") }
          if (e.key === "Enter" && !e.nativeEvent.isComposing) submitRegion()
        }}/>
      <div className="office-annotate-actions">
        <button onClick={() => { setRegion(null); setNote("") }}>取消</button>
        <button className="primary" onClick={submitRegion}><MessageSquarePlus size={13}/>添加批注</button>
      </div>
    </div>}
    {error ? <p className="error">{error}</p> : <div className="slides-preview-bottom">
      <button disabled={page === 0} onClick={() => setPage(p => Math.max(0, p - 1))} aria-label="上一页"><ChevronLeft/></button>
      <span>{count ? `${page + 1} / ${count}` : "…"}</span>
      <button disabled={page >= count - 1} onClick={() => setPage(p => Math.min(count - 1, p + 1))} aria-label="下一页"><ChevronRight/></button>
      <span className="grow"/>
      <button className={annotateMode ? "active" : ""} aria-pressed={annotateMode} title="在页面上拖拽框选区域，批注给 AI 修改"
        onClick={() => { setAnnotateMode(!annotateMode); if (annotateMode) setRegion(null) }}><MousePointerSquareDashed size={14}/>框选批注</button>
      <button onClick={() => setPresent(!present)} title="演示"><Play size={13}/>{present ? "退出演示" : "演示"}</button>
      {present && <button onClick={() => setPresent(false)}><X size={13}/></button>}
    </div>}
  </div>

  function submitRegion() {
    if (!region) return
    onAnnotate?.({
      id: crypto.randomUUID(), path, label: `幻灯片第 ${page + 1} 页框选区域`, slide: page + 1, detail: note.trim() || undefined, rect: region,
    })
    setRegion(null)
    setNote("")
    setAnnotateMode(false)
  }
}
