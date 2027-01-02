import { useShallow } from "zustand/react/shallow"
import { useEffect, useRef, useState } from "react"
import { renderAsync } from "docx-preview"
import { MessageSquarePlus } from "lucide-react"
import { useOfficeUi, type OfficeAnnotation } from "./state"

/** High-fidelity, client-side Word preview (docx-preview renders the real
 *  OOXML package into paginated HTML with headers, footers, tables and images).
 *  Zero DocumentSession is opened, so previewing never blocks the Agent and
 *  never acquires a write lease. */
export default function DocxPreview({ bytes, path, onAnnotate, reloadToken }: {
  bytes: Uint8Array
  path: string
  onAnnotate?: (item: OfficeAnnotation) => void
  reloadToken?: number
}) {
  const host = useRef<HTMLDivElement>(null)
  const [error, setError] = useState("")
  const [ready, setReady] = useState(false)
  const [zoom, setZoom] = useState(100)
  const [picked, setPicked] = useState<{ text: string } | null>(null)
  const annos = useOfficeUi(useShallow(s => s.annotations[path] ?? []))

  useEffect(() => {
    let cancelled = false
    const el = host.current
    if (!el) return
    setReady(false)
    setError("")
    const body = document.createElement("div")
    body.className = "docx-preview-body"
    renderAsync(bytes.slice(), body, undefined, {
      className: "docx",
      inWrapper: true,
      ignoreWidth: false,
      ignoreHeight: false,
      breakPages: true,
      renderHeaders: true,
      renderFooters: true,
      renderFootnotes: true,
      renderEndnotes: true,
      renderChanges: true,
      experimental: true,
    }).then(() => {
      if (cancelled) return
      el.replaceChildren(...Array.from(body.childNodes))
      setReady(true)
    }).catch(e => {
      if (!cancelled) setError(e instanceof Error ? e.message : String(e))
    })
    return () => { cancelled = true }
  }, [bytes, reloadToken])

  function onMouseUp() {
    window.setTimeout(() => {
      const sel = window.getSelection()
      const text = sel?.toString().trim() ?? ""
      if (!text || !sel || !sel.rangeCount || !host.current) { setPicked(null); return }
      const range = sel.getRangeAt(0)
      if (!host.current.contains(range.commonAncestorContainer)) return
      setPicked({ text })
    }, 0)
  }

  return <div className="docx-preview-shell">
    <div className="office-pdf-bar">
      <span>Word 文档</span>
      <span className="office-hint-text">选中文字可批注 · 排版来自原文件</span>
      <span className="grow"/>
      <button aria-label="缩小" onClick={() => setZoom(z => Math.max(60, z - 10))}>−</button>
      <button onClick={() => setZoom(100)}>{zoom === 100 ? "适应" : zoom + "%"}</button>
      <button aria-label="放大" onClick={() => setZoom(z => Math.min(180, z + 10))}>+</button>
    </div>
    {error && <p className="error">Word 渲染失败：{error}</p>}
    {picked && <div className="office-annotate-pop" role="dialog" aria-label="添加批注">
      <div className="office-annotate-quote">「{picked.text.length > 100 ? picked.text.slice(0, 100) + "…" : picked.text}」</div>
      <input autoFocus placeholder="输入批注：希望 AI 怎么改这段内容？（回车添加）"
        onKeyDown={e => {
          if (e.key === "Escape") { setPicked(null); window.getSelection()?.removeAllRanges() }
          if (e.key === "Enter" && !e.nativeEvent.isComposing) {
            onAnnotate?.({ id: crypto.randomUUID(), path, label: "Word 选文批注", detail: e.currentTarget.value.trim() || undefined, quote: picked.text })
            setPicked(null)
            window.getSelection()?.removeAllRanges()
          }
        }}/>
      <div className="office-annotate-actions">
        <button onClick={() => { setPicked(null); window.getSelection()?.removeAllRanges() }}>取消</button>
        <button className="primary" onClick={() => {
          const input = document.querySelector<HTMLInputElement>(".office-annotate-pop input")?.value.trim()
          onAnnotate?.({ id: crypto.randomUUID(), path, label: "Word 选文批注", detail: input || undefined, quote: picked.text })
          setPicked(null)
          window.getSelection()?.removeAllRanges()
        }}><MessageSquarePlus size={13}/>添加批注</button>
      </div>
    </div>}
    {annos.length > 0 && <div className="office-anno-strip">
      {annos.map(a => <span className="office-anno-chip" key={a.id} title={a.quote}>
        {a.label}：{(a.detail || a.quote || "").slice(0, 24)}
        <button aria-label="移除批注" onClick={() => useOfficeUi.getState().removeAnnotation(path, a.id)}>×</button>
      </span>)}
    </div>}
    <div className="docx-preview-scroll" onMouseUp={onMouseUp}>
      {!ready && !error && <p className="office-loading">正在排版文档…</p>}
      <div style={{ transform: `scale(${zoom / 100})`, transformOrigin: "top center", width: zoom < 100 ? `${10000 / zoom}%` : "100%", margin: zoom < 100 ? `0 auto -${(1 - zoom / 100) * 400}px` : "0 auto" }}>
        <div ref={host} className="docx-preview-host"/>
      </div>
    </div>
  </div>
}
