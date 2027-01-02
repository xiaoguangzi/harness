import { useEffect, useRef, useState } from "react"
import { getDocument, GlobalWorkerOptions, TextLayer, type PDFDocumentProxy } from "pdfjs-dist"
import worker from "pdfjs-dist/build/pdf.worker.min.mjs?url"
import { MessageSquarePlus, Minus, Plus } from "lucide-react"
import type { Content } from "@harness/sdk"
import { useOfficeUi, type OfficeAnnotation } from "./state"

GlobalWorkerOptions.workerSrc = worker

type Props = {
  data: Content
  filePath?: string
  enableAnnotate?: boolean
  onAnnotate?: (annotation: OfficeAnnotation) => void
}

export default function Pdf({ data, filePath, enableAnnotate, onAnnotate }: Props) {
  const [pdf, setPdf] = useState<{ doc: PDFDocumentProxy; ratio: number }>()
  const [zoom, scale] = useState(100)
  const [error, report] = useState("")
  const [pages, setPages] = useState<number[]>([])
  const [selected, setSelected] = useState<{ page: number; text: string } | null>(null)
  const stageRef = useRef<HTMLDivElement>(null)
  const annos = useOfficeUi(s => filePath ? s.annotations[filePath] : undefined)

  useEffect(() => {
    let disposed = false
    setPdf(undefined)
    setPages([])
    report("")
    setSelected(null)
    const job = getDocument({ data: data.bytes.slice(), useWasm: false })
    job.promise.then(async doc => {
      const size = (await doc.getPage(1)).getViewport({ scale: 1 })
      if (!disposed) {
        setPdf({ doc, ratio: size.width / size.height })
        setPages(Array.from({ length: doc.numPages }, (_, i) => i + 1))
      }
    }).catch(e => { if (!disposed) report(String(e)) })
    return () => { disposed = true; void job.destroy() }
  }, [data])

  function handleMouseUp(pageNumber: number) {
    if (!enableAnnotate || !filePath) return
    window.setTimeout(() => {
      const sel = window.getSelection()
      const text = sel?.toString().trim() ?? ""
      if (!text || !sel || !sel.rangeCount) { setSelected(null); return }
      const range = sel.getRangeAt(0)
      const container = stageRef.current?.querySelector(`[data-pdf-page="${pageNumber}"]`)
      if (!container || !container.contains(range.commonAncestorContainer)) return
      setSelected({ page: pageNumber, text })
    }, 0)
  }

  if (error) return <p className="error">{error}</p>
  if (!pdf) return <p className="office-loading">正在渲染页面…</p>

  return <div className="office-pdf-view">
    <div className="office-pdf-bar">
      <span>共 {pdf.doc.numPages} 页</span>
      <div className="office-pdf-pages">
        {pages.map(n => <button key={n}
          onClick={() => stageRef.current?.querySelector(`[data-pdf-page="${n}"]`)?.scrollIntoView({ behavior: "smooth", block: "start" })}>{n}</button>)}
      </div>
      <span className="grow"/>
      {enableAnnotate && <span className="office-hint-text">选中文字即可批注</span>}
      <button aria-label="缩小" disabled={zoom <= 50} onClick={() => scale(z => Math.max(50, z - 10))}><Minus size={14}/></button>
      <button title="适合宽度" onClick={() => scale(100)}>{zoom === 100 ? "适合宽度" : zoom + "%"}</button>
      <button aria-label="放大" disabled={zoom >= 250} onClick={() => scale(z => Math.min(250, z + 10))}><Plus size={14}/></button>
    </div>
    {selected && filePath && <div className="office-annotate-pop" role="dialog" aria-label="添加批注">
      <div className="office-annotate-quote">第 {selected.page} 页 · 「{selected.text.length > 100 ? selected.text.slice(0, 100) + "…" : selected.text}」</div>
      <input autoFocus placeholder="输入批注：希望 AI 怎么改？（回车添加）"
        onKeyDown={e => {
          if (e.key === "Escape") { setSelected(null); window.getSelection()?.removeAllRanges() }
          if (e.key === "Enter" && !e.nativeEvent.isComposing) {
            onAnnotate?.({
              id: crypto.randomUUID(), path: filePath,
              label: `第 ${selected.page} 页`, detail: e.currentTarget.value.trim() || undefined, quote: selected.text,
            })
            setSelected(null)
            window.getSelection()?.removeAllRanges()
          }
        }}/>
      <div className="office-annotate-actions">
        <button onClick={() => { setSelected(null); window.getSelection()?.removeAllRanges() }}>取消</button>
        <button className="primary" onClick={() => {
          const input = document.querySelector<HTMLInputElement>(".office-annotate-pop input")?.value.trim()
          onAnnotate?.({
            id: crypto.randomUUID(), path: filePath,
            label: `第 ${selected.page} 页`, detail: input || undefined, quote: selected.text,
          })
          setSelected(null)
          window.getSelection()?.removeAllRanges()
        }}><MessageSquarePlus size={13}/>添加批注</button>
      </div>
    </div>}
    <div className="pdf-stage" ref={stageRef}>
      <div style={{ width: zoom + "%", margin: "auto" }} className="pdf-zoom-inner">
        {pages.map(number =>
          <Page key={number} doc={pdf.doc} number={number} ratio={pdf.ratio}
            onMouseUp={() => handleMouseUp(number)}
            count={(annos ?? []).filter(a => a.label === `第 ${number} 页`).length}/>)}
      </div>
    </div>
  </div>
}

function Page({ doc, number, ratio, onMouseUp, count }: {
  doc: PDFDocumentProxy; number: number; ratio: number; onMouseUp?: () => void; count?: number
}) {
  const ref = useRef<HTMLDivElement>(null)
  const [error, report] = useState("")
  useEffect(() => {
    const host = ref.current!
    let cancel: (() => void) | undefined
    const observer = new IntersectionObserver(([entry]) => {
      cancel?.()
      if (!entry.isIntersecting) return
      let disposed = false
      let stop: (() => void) | undefined
      cancel = () => { disposed = true; stop?.(); host.replaceChildren() }
      doc.getPage(number).then(async page => {
        if (disposed) return
        const base = page.getViewport({ scale: 1 })
        host.style.aspectRatio = String(base.width / base.height)
        const cssScale = Math.min(2.4, (host.clientWidth || 700) / base.width)
        const viewport = page.getViewport({ scale: cssScale * 2 })
        const canvas = document.createElement("canvas")
        canvas.className = "pdf-page"
        canvas.width = viewport.width
        canvas.height = viewport.height
        canvas.style.width = "100%"
        canvas.style.height = "100%"
        host.append(canvas)
        const render = page.render({ canvas, viewport })
        stop = () => render.cancel()
        await render.promise
        if (disposed) return
        const textDiv = document.createElement("div")
        textDiv.className = "pdf-text-layer"
        host.append(textDiv)
        try {
          const textLayer = new TextLayer({
            textContentSource: page.streamTextContent(),
            container: textDiv,
            viewport: page.getViewport({ scale: cssScale }),
          })
          await textLayer.render()
        } catch { /* text selection layer optional */ }
      }).catch(e => { if (!disposed) report(String(e)) })
    }, { root: host.closest(".pdf-stage"), rootMargin: "600px" })
    observer.observe(host)
    return () => { observer.disconnect(); cancel?.() }
  }, [doc, number])
  return <div className="paper pdf-page-wrap" data-pdf-page={number} ref={ref} style={{ aspectRatio: ratio }} onMouseUp={onMouseUp}>
    {count ? <span className="pdf-anno-badge" title={`${count} 条批注`}>{count}</span> : null}
    {error && <p className="error">{error}</p>}
  </div>
}
