import { useEffect, useRef, useState } from "react"
import { getDocument, GlobalWorkerOptions, type PDFDocumentProxy } from "pdfjs-dist"
import worker from "pdfjs-dist/build/pdf.worker.min.mjs?url"
import type { Content } from "@harness/sdk"

GlobalWorkerOptions.workerSrc = worker

function Page({ doc, number, ratio }: { doc: PDFDocumentProxy; number: number; ratio: number }) {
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
        const size = page.getViewport({ scale: 1 })
        host.style.aspectRatio = String(size.width / size.height)
        const viewport = page.getViewport({ scale: Math.min(3, 2600 / Math.max(size.height, size.width)) })
        const canvas = document.createElement("canvas")
        canvas.className = "pdf-page"
        canvas.width = viewport.width
        canvas.height = viewport.height
        host.append(canvas)
        const render = page.render({ canvas, viewport })
        stop = () => render.cancel()
        await render.promise
      }).catch(e => { if (!disposed) report(String(e)) })
    }, { root: host.closest(".pdf-stage"), rootMargin: "500px" })
    observer.observe(host)
    return () => { observer.disconnect(); cancel?.() }
  }, [doc, number])
  return <>
    {error && <p className="error">{error}</p>}
    <div className="paper" aria-label={`第 ${number} 页`} ref={ref} style={{ aspectRatio: ratio }}/>
  </>
}

export default function Pdf({ data }: { data: Content }) {
  const [pdf, set] = useState<{ doc: PDFDocumentProxy; ratio: number }>()
  const [zoom, scale] = useState(100)
  const [error, report] = useState("")
  useEffect(() => {
    let disposed = false
    set(undefined)
    report("")
    const job = getDocument({ data: data.bytes.slice(), useWasm: false })
    job.promise.then(async doc => {
      const size = (await doc.getPage(1)).getViewport({ scale: 1 })
      if (!disposed) set({ doc, ratio: size.width / size.height })
    }).catch(e => { if (!disposed) report(String(e)) })
    return () => { disposed = true; void job.destroy() }
  }, [data])
  if (error) return <p className="error">{error}</p>
  if (!pdf) return <p className="hint">正在排版…</p>
  return <>
    <div className="bar">共 {pdf.doc.numPages} 页
      <button aria-label="缩小" disabled={zoom <= 50} onClick={() => scale(zoom - 10)}>−</button>
      <button title="适合宽度" onClick={() => scale(100)}>{zoom === 100 ? "适合宽度" : zoom + "%"}</button>
      <button aria-label="放大" disabled={zoom >= 250} onClick={() => scale(zoom + 10)}>＋</button>
    </div>
    <div className="pdf-stage"><div style={{ width: zoom + "%", margin: "auto" }}>
      {Array.from({ length: pdf.doc.numPages }, (_, i) =>
        <Page key={i} doc={pdf.doc} number={i + 1} ratio={pdf.ratio}/>)}
    </div></div>
  </>
}
