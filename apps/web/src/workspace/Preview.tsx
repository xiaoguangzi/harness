import { useShallow } from "zustand/react/shallow"
import { lazy, Suspense, useEffect, useMemo, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import {
  Check, ExternalLink, Loader2,
  MessageSquarePlus, Pencil, Send, Sparkles, Trash2, Undo2, X
} from "lucide-react"
import { desktop, type Content, type FileRef, type Workspace } from "@harness/sdk"
import { Streamdown } from "streamdown/core"
import { JsonTree, Table } from "./Structured"
import {
  buildAnnotationPrompt, key, sendOfficePromptToAgent, useOfficeUi, useXlsxSelection, useDocxSelection,
  type OfficeAnnotation
} from "./state"
import {
  beginEdit, cancelEdit, clearEditRequested, editText, endEdit, hasLocalChanges,
  saveDocument, useDocuments
} from "./documents"
import { ConflictBar, DraftPrompt, StatusLabel } from "./DocumentBars"

const Editor = lazy(() => import("./Editor"))
const Pdf = lazy(() => import("./Pdf"))
const DocxPreview = lazy(() => import("./DocxPreview"))
const SlidesPreview = lazy(() => import("./SlidesPreview"))
const SheetPreview = lazy(() => import("./SheetPreview"))
const OfficeEditor = lazy(() => import("./OfficeEditor"))

const OFFICE_DOC_EXTS = new Set(["docx", "docm", "dotx", "dotm", "doc", "odt", "rtf", "pptx", "pptm", "potx", "potm", "ppsx", "ppsm", "ppt", "odp"])
const OFFICE_SHEET_EXTS = new Set(["xlsx", "xlsm", "xltx", "xltm", "xls", "ods"])
const RICH_OFFICE = new Set(["docx", "xlsx", "pptx"])
const DOCX_LIKE = new Set(["docx", "doc", "odt", "rtf", "dotx"])
const SLIDE_LIKE = new Set(["pptx", "ppt", "odp", "potx", "ppsx"])

const decoded = (value: Content) => {
  if (value.bytes.includes(0)) return
  try { return new TextDecoder("utf-8", { fatal: true }).decode(value.bytes) } catch { return }
}

function Media({ data, alt }: { data: Content; alt: string }) {
  const [src, set] = useState("")
  useEffect(() => {
    const url = URL.createObjectURL(new Blob([data.bytes], { type: data.mime }))
    set(url)
    return () => URL.revokeObjectURL(url)
  }, [data])
  if (!src) return null
  if (data.mime.startsWith("image/")) return <img className="preview-image" src={src} alt={alt}/>
  if (data.mime.startsWith("audio/")) return <audio controls src={src}/>
  return <video controls src={src}/>
}

// Only resolve local relative images. Never fetch URLs embedded in a report.
function InlineImage({ ws, source, file, alt }: { ws: Workspace; source: string; file: FileRef; alt: string }) {
  const parts = file.path.split("/").slice(0, -1)
  let valid = !!source && !/^(?:[a-z]+:|\/)/i.test(source)
  for (const part of source.split("/")) {
    if (part === "..") { if (!parts.pop()) valid = false }
    else if (part && part !== ".") {
      try { parts.push(decodeURIComponent(part)) } catch { valid = false }
    }
  }
  const path = parts.join("/")
  const image = useQuery({
    queryKey: ["file", ws.id, (file.artifact ?? "") + "/" + path], enabled: valid,
    queryFn: () => ws.read(file.artifact ? { ...file, image: path } : { path }),
  })
  if (!image.data?.mime.startsWith("image/")) return <span>{alt}</span>
  return <Media data={image.data} alt={alt}/>
}

/** Markdown-style draft input + send button for queued annotations. */
function AnnotationTray({ path, onClose }: { path: string; onClose: () => void }) {
  const annotations = useOfficeUi(useShallow(s => s.annotations[path] ?? []))
  const removeAnnotation = useOfficeUi(s => s.removeAnnotation)
  const clearAnnotations = useOfficeUi(s => s.clearAnnotations)
  const [instruction, setInstruction] = useState("")
  const [sending, setSending] = useState(false)
  const [error, setError] = useState("")
  const [done, setDone] = useState("")

  async function dispatch() {
    if (!annotations.length || sending) return
    setSending(true)
    setError("")
    setDone("")
    const prompt = buildAnnotationPrompt(path, annotations, instruction)
    const sent = await sendOfficePromptToAgent(prompt)
    if (sent) {
      clearAnnotations(path)
      setInstruction("")
      setDone("已交给 Agent，右侧预览会在保存后自动更新。")
      window.setTimeout(() => { setDone(""); onClose() }, 1800)
    } else {
      // Fallback: attach to composer input for manual send.
      const draftKey = document.querySelector<HTMLTextAreaElement>(".composer textarea")
      window.dispatchEvent(new CustomEvent("harness:office-draft", { detail: prompt }))
      void draftKey
      setError("未能自动发送，已尝试放入对话输入框。")
    }
    setSending(false)
  }

  return <div className="office-anno-tray" role="region" aria-label="批注列表">
    <div className="office-anno-tray-head">
      <Sparkles size={14}/>
      <strong>批注给 AI（{annotations.length}）</strong>
      <span className="grow"/>
      {annotations.length > 0 && <button className="link-btn" onClick={() => clearAnnotations(path)}>清空</button>}
      <button className="icon-only" aria-label="收起批注" onClick={onClose}><X size={14}/></button>
    </div>
    <div className="office-anno-list">
      {annotations.map((item, i) => <div className="office-anno-item" key={item.id}>
        <div className="office-anno-item-head">
          <span className="office-anno-index">{i + 1}</span>
          <b>{item.label}</b>
          <button className="icon-only" aria-label="删除批注" onClick={() => removeAnnotation(path, item.id)}><Trash2 size={13}/></button>
        </div>
        {item.quote && <div className="office-anno-item-quote">{item.quote.length > 140 ? item.quote.slice(0, 140) + "…" : item.quote}</div>}
        {item.detail && <div className="office-anno-item-note">→ {item.detail}</div>}
      </div>)}
      {!annotations.length && <p className="office-hint-p">在文档上选中文字或框选幻灯片区域，即可添加批注。</p>}
    </div>
    <textarea className="office-anno-instruction" rows={2} value={instruction} onChange={e => setInstruction(e.target.value)}
      placeholder="补充说明整体修改要求（可选），如：整体语气更简洁专业…"/>
    {done && <p className="office-anno-ok"><Check size={13}/>{done}</p>}
    {error && <p className="error">{error}</p>}
    <button className="primary office-anno-send" disabled={!annotations.length || sending} onClick={() => void dispatch()}>
      {sending ? <Loader2 size={14} className="spin"/> : <Send size={14}/>}发送给 AI 修改
    </button>
  </div>
}

function OfficePreview({ ws, file, ext }: { ws: Workspace; file: FileRef; ext: string }) {
  const mode = useOfficeUi(s => s.modes[file.path] ?? "preview")
  const annotations = useOfficeUi(useShallow(s => s.annotations[file.path] ?? []))
  const [viewKind, setViewKind] = useState<"default" | "pdf" | "text">("default")
  const [annoOpen, setAnnoOpen] = useState(false)
  const [reloadToken, setReloadToken] = useState(0)
  const xlsxTag = useXlsxSelection(s => s.tag)
  const docxTag = useDocxSelection(s => s.tag)

  const isDocxLike = DOCX_LIKE.has(ext)
  const isSlideLike = SLIDE_LIKE.has(ext)
  const isSheet = OFFICE_SHEET_EXTS.has(ext)
  const isRich = RICH_OFFICE.has(ext)
  const isEditing = isRich && !file.artifact && mode === "edit"
  const editingEntry = useDocuments(s => s.docs[file.path])
  const sessionRev = isEditing ? editingEntry?.snapshot?.view_revision : undefined

  const query = useQuery({
    queryKey: ["file", ws.id, key(file), isEditing ? "edit-session" : viewKind, sessionRev ?? "", reloadToken],
    queryFn: async (): Promise<{ kind: "pdf" | "raw" | "text"; data: Content }> => {
      if (isDocxLike && viewKind === "default" && ext === "docx") {
        // Prefer instant client-side docx rendering of real session/disk bytes.
        try {
          const raw = await ws.read(file, "raw", sessionRev)
          return { kind: "raw", data: raw }
        } catch {
          const pdf = await ws.read(file, "pdf", sessionRev)
          if (pdf.officeMode === "pdf" || pdf.mime === "application/pdf") return { kind: "pdf", data: pdf }
          return { kind: "text", data: pdf }
        }
      }
      const reqMode = isSlideLike && viewKind === "default" ? "pdf" : viewKind === "pdf" ? "pdf" : viewKind === "text" ? "text" : undefined
      const data = await ws.read(file, reqMode, isEditing ? sessionRev : undefined)
      if (data.officeMode === "pdf" || data.mime === "application/pdf") return { kind: "pdf", data }
      if (data.officeMode === "text" || data.officeMode === "table") return { kind: "text", data }
      return { kind: "raw", data }
    },
    enabled: !(isSlideLike && mode === "edit" && !file.artifact),
    staleTime: 0,
    retry: false,
  })

  // When the Agent finishes editing/saving the file on disk, the global
  // workspace file watcher invalidates ["file", ws.id, key(file)] — refresh.
  const addAnno = (item: OfficeAnnotation) => {
    useOfficeUi.getState().addAnnotation(item)
    setAnnoOpen(true)
  }

  useEffect(() => {
    if (isEditing) return
    const onSaved = (e: Event) => {
      const detail = (e as CustomEvent<{ workspaceId: string; path: string }>).detail
      if (detail?.workspaceId === ws.id && detail?.path === file.path) setReloadToken(t => t + 1)
    }
    window.addEventListener("harness:file-written", onSaved)
    return () => window.removeEventListener("harness:file-written", onSaved)
  }, [isEditing, ws.id, file.path])

  const draft = useDocuments(s => file.artifact ? undefined : s.drafts.find(d => d.path === file.path))
  const showDraft = !!draft && !editingEntry?.dirty && !editingEntry?.conflict

  return <div className="office-viewer">
    <div className="office-viewer-bar">
      {isEditing ? <span className="office-badge-edit">正在编辑原件</span>
        : file.artifact ? <span className="office-badge-snap">交付快照 v{file.version ?? ""}</span>
        : <span className="office-file-kind">{ext.toUpperCase()}</span>}
      <span className="office-path-sub truncate" title={file.path}>{file.path}</span>
      <span className="grow"/>
      {!isEditing && (
        <div className="office-segment" role="group" aria-label="预览方式">
          {(isDocxLike || isSlideLike) && <>
            <button aria-pressed={viewKind === "default"} onClick={() => setViewKind("default")}>原稿预览</button>
            {ext !== "pptx" && <button aria-pressed={viewKind === "pdf"} onClick={() => setViewKind("pdf")}>PDF 排版</button>}
          </>}
          {isSheet && <>
            <button aria-pressed={viewKind === "default"} onClick={() => setViewKind("default")}>表格</button>
            <button aria-pressed={viewKind === "pdf"} onClick={() => setViewKind("pdf")}>打印预览</button>
          </>}
          <button aria-pressed={viewKind === "text"} onClick={() => setViewKind("text")}>纯文本</button>
        </div>
      )}
      {!isEditing && <button className={"office-anno-toggle" + (annoOpen ? " active" : "")} onClick={() => setAnnoOpen(!annoOpen)}>
        <MessageSquarePlus size={14}/>批注{annotations.length > 0 ? ` (${annotations.length})` : ""}
      </button>}
      {!isEditing && !file.artifact && isRich &&
        <button className="primary office-edit-btn" onClick={() => {
          if (xlsxTag?.path === file.path) useXlsxSelection.getState().set(undefined)
          useOfficeUi.getState().setMode(file.path, "edit")
        }}><Pencil size={13}/>编辑</button>}
      {isEditing && <button onClick={() => {
        useOfficeUi.getState().setMode(file.path, "preview")
      }}><Undo2 size={13}/>预览</button>}
    </div>
    {showDraft && draft && <DraftPrompt ws={ws} draft={draft}/>}
    {isEditing && ext === "docx" && docxTag?.path === file.path &&
      <div className="office-notice-bar"><span>已选 Word 选区（{docxTag.preview.slice(0, 30)}），可在输入框补充要求后发送</span></div>}
    {isEditing ? <OfficeEditor ws={ws} file={file}/>
      : <div className="office-preview-split">
        <div className="office-preview-main">
          {query.error && <p className="error">预览失败：{(query.error as Error).message}</p>}
          {query.isLoading && <p className="office-loading">{isSlideLike || viewKind === "pdf" ? "正在渲染高保真排版…" : "正在加载预览…"}</p>}
          <Suspense fallback={<p className="office-loading">正在加载渲染器…</p>}>
            {query.data && (() => {
              const { kind, data } = query.data
              if (isDocxLike && (kind === "raw" || (viewKind === "default" && ext === "docx" && data.officeMode === "raw"))) {
                return <DocxPreview bytes={data.bytes} path={file.path} onAnnotate={addAnno} reloadToken={reloadToken}/>
              }
              if (isSheet && viewKind === "default") {
                return <SheetPreview ws={ws} path={file.path} onAnnotate={addAnno}
                  onEdit={(sheet, range) => {
                    useOfficeUi.getState().setMode(file.path, "edit")
                    if (range) useXlsxSelection.getState().set({ path: file.path, sheet: sheet ?? "Sheet1", range, preview: "" })
                  }}/>
              }
              if (kind === "pdf") {
                if (isSlideLike) return <SlidesPreview data={data} path={file.path} onAnnotate={addAnno}/>
                return <Pdf data={data} filePath={file.path} enableAnnotate onAnnotate={addAnno}/>
              }
              if (kind === "raw") {
                if (data.mime.startsWith("image/")) return <Media data={data} alt={file.path}/>
                return <p className="office-loading">此格式暂不支持内联预览，请点右上角「在外部打开」。</p>
              }
              const text = decoded(data) ?? ""
              return <div className="preview-body office-text-body"><div className="report office-paper">
                <Streamdown mode="static" skipHtml disallowedElements={["a", "form", "input"]} unwrapDisallowed>{text}</Streamdown>
              </div></div>
            })()}
          </Suspense>
        </div>
        {annoOpen && !isEditing && <AnnotationTray path={file.path} onClose={() => setAnnoOpen(false)}/>}
      </div>}
  </div>
}

export default function Preview({ ws, file }: { ws: Workspace; file: FileRef }) {
  const ext = file.path.split(".").pop()?.toLowerCase() || ""
  const isOffice = OFFICE_DOC_EXTS.has(ext) || OFFICE_SHEET_EXTS.has(ext)
  if (isOffice) return <OfficePreview ws={ws} file={file} ext={ext}/>
  return <PlainPreview ws={ws} file={file} ext={ext}/>
}

function PlainPreview({ ws, file, ext }: { ws: Workspace; file: FileRef; ext: string }) {
  const client = useQueryClient()
  const [editing, setEditing] = useState(false)
  const [error, report] = useState("")
  const entry = useDocuments(state => state.docs[file.path])
  const isPdf = ext === "pdf"
  const query = useQuery({
    queryKey: ["file", ws.id, key(file), "plain"],
    queryFn: () => ws.read(file),
    staleTime: file.artifact ? Infinity : 0,
  })
  const data = query.data
  const text = useMemo(() => data ? decoded(data) : undefined, [data])
  const editable = !file.artifact && !isPdf && text !== undefined && data!.bytes.length <= 2 * 1024 * 1024

  useEffect(() => () => { if (useDocuments.getState().docs[file.path]?.editing) endEdit(file.path) }, [file.path])
  useEffect(() => {
    if (!entry?.editRequested || !editable || editing) return
    clearEditRequested(file.path)
    void startEditing()
  }, [entry?.editRequested, editable, editing])

  async function startEditing() {
    report("")
    setEditing(true)
    try { await beginEdit(ws, file.path) } catch (e) { report(String(e)); setEditing(false) }
  }
  async function commit() {
    const result = await saveDocument(file.path)
    if (!result.ok) return
    await client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    await client.invalidateQueries({ queryKey: ["changes"] })
    const after = useDocuments.getState().docs[file.path]
    if (!after || (!after.dirty && !after.conflict && !hasLocalChanges(after))) {
      endEdit(file.path)
      setEditing(false)
    }
  }
  async function cancelEditing() {
    await cancelEdit(file.path)
    await client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    setEditing(false)
  }

  if (query.isLoading) return <p className="office-loading">正在读取…</p>
  if (query.error) return <p className="error">读取失败：{query.error.message}</p>
  if (!data) return null

  if (editing) {
    const readOnly = entry?.readOnly ?? false
    return <>
      <div className="bar"><StatusLabel entry={entry}/><span className="grow"/>
        <button onClick={() => void cancelEditing()}><Undo2 size={14}/>取消</button>
        <button className="primary" disabled={!entry?.snapshot || entry?.saving} onClick={() => void commit()}>保存</button></div>
      <ConflictBar path={file.path}/>
      <div className="preview-body"><Suspense fallback={<p className="office-loading">…</p>}>
        <Editor value={entry?.text ?? ""} ext={ext} editing={!readOnly} change={next => editText(file.path, next)}/>
      </Suspense></div>
    </>
  }

  let body: React.ReactNode
  if (data.mime.startsWith("image/") || data.mime.startsWith("video/") || data.mime.startsWith("audio/")) body = <Media data={data} alt={file.path}/>
  else if (isPdf || data.mime === "application/pdf") body = <Suspense fallback={<p className="office-loading">…</p>}><Pdf data={data}/></Suspense>
  else if (ext === "md" || ext === "markdown") body = <div className="report"><Streamdown mode="static" skipHtml
    disallowedElements={["a", "form", "input"]} unwrapDisallowed
    components={{ img: ({ src, alt }) => <InlineImage ws={ws} source={String(src || "")} file={file} alt={alt || ""}/> }}>{text}</Streamdown></div>
  else if (ext === "csv" || ext === "tsv") body = <Table key={data.revision} text={text ?? ""} separator={ext === "csv" ? "," : "\t"}/>
  else if (ext === "json") body = <JsonTree key={data.revision} text={text ?? ""}/>
  else if (text !== undefined) body = <Suspense fallback={<p className="office-loading">…</p>}><Editor value={text} ext={ext} editing={false} change={() => undefined}/></Suspense>
  else body = <div className="preview-fallback">
    <p className="hint">此文件不支持内联预览。</p>
    <button onClick={() => void desktop.external(file)}><ExternalLink size={14}/>用外部应用打开</button>
  </div>

  return <div className="preview-body">
    {editable && <div className="bar"><button onClick={() => void startEditing()}><Pencil size={14}/>编辑</button></div>}
    {error && <p className="error">{error}</p>}
    {body}
  </div>
}
