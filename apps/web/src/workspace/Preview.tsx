import { lazy, Suspense, useEffect, useMemo, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, Download, ExternalLink, FolderOpen, Pencil, Undo2 } from "lucide-react"
import { desktop, type Content, type FileRef, type Workspace } from "@harness/sdk"
import { JsonTree, Table, Workbook } from "./Structured"
import { Streamdown } from "streamdown/core"
import { EXTERNAL_OPEN_RE } from "./Panel"
import { key, usePanel } from "./state"
import {
  beginEdit,
  cancelEdit,
  clearEditRequested,
  editText,
  endEdit,
  hasLocalChanges,
  saveDocument,
  setComposing,
  takeover,
  useDocuments,
  TEXT_AUTOSAVE_MAX_BYTES,
} from "./documents"
import { AutoSaveToggle, ConflictBar, DraftPrompt, StatusLabel } from "./DocumentBars"

const OfficeEditor = lazy(() => import("./OfficeEditor"))
const Editor = lazy(() => import("./Editor"))
const Pdf = lazy(() => import("./Pdf"))
const OFFICE_DOC_EXTS = new Set(["docx", "docm", "dotx", "dotm", "doc", "odt", "rtf", "pptx", "pptm", "potx", "potm", "ppsx", "ppsm", "ppt", "odp"])
const OFFICE_SHEET_EXTS = new Set(["xlsx", "xlsm", "xltx", "xltm", "xls", "ods"])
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

function PreviewContent({ ws, file, data }: { ws: Workspace; file: FileRef; data: Content }) {
  const client = useQueryClient()
  const [editing, setEditing] = useState(false)
  const [error, report] = useState("")
  const entry = useDocuments(state => state.docs[file.path])
  const ext = file.path.split(".").pop()?.toLowerCase() || ""
  const office = data.mime === "application/x-harness-office"
  const isSheet = OFFICE_SHEET_EXTS.has(ext)
  const isPdf = ext === "pdf" || data.mime === "application/pdf"
  const maxTextBytes = office ? 8 * 1024 * 1024 : 2 * 1024 * 1024
  const text = useMemo(() => !isPdf && data.bytes.length <= maxTextBytes ? decoded(data) : undefined, [data, isPdf, maxTextBytes])
  const editable = !file.artifact && !office && !isPdf && !OFFICE_DOC_EXTS.has(ext) && !isSheet && text !== undefined && data.bytes.length <= 2 * 1024 * 1024
  const shownError = entry?.error || error

  async function startEditing() {
    report("")
    setEditing(true)
    try {
      await beginEdit(ws, file.path)
    } catch (e) {
      report(e instanceof Error ? e.message : String(e))
      setEditing(false)
    }
  }

  useEffect(() => {
    if (!entry?.editRequested || !editable || editing) return
    clearEditRequested(file.path)
    void startEditing()
  }, [entry?.editRequested, editable, editing, file.path])

  useEffect(() => {
    return () => {
      if (useDocuments.getState().docs[file.path]?.editing) endEdit(file.path)
    }
  }, [file.path])

  async function commit() {
    const result = await saveDocument(file.path)
    if (!result.ok) return
    await client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    await client.invalidateQueries({ queryKey: ["changes"] })
    const after = useDocuments.getState().docs[file.path]
    if (!after || (!after.dirty && !after.conflict && !hasLocalChanges(after))) {
      endEdit(file.path)
      setEditing(false)
      report("")
    }
  }

  async function cancelEditing() {
    await cancelEdit(file.path)
    await client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    await client.invalidateQueries({ queryKey: ["changes"] })
    setEditing(false)
    report("")
  }

  async function fallbackAction(fn: () => Promise<unknown>) {
    report("")
    try { await fn() } catch (e) { report(e instanceof Error ? e.message : String(e)) }
  }

  if (editing) {
    const large = (entry?.snapshot?.size ?? (entry?.text ? new TextEncoder().encode(entry.text).length : 0)) > TEXT_AUTOSAVE_MAX_BYTES
    const readOnly = entry?.readOnly ?? false
    return <>
      <div className="bar">
        <StatusLabel entry={entry}/>
        <span className="grow"/>
        <AutoSaveToggle/>
        <button onClick={() => void cancelEditing()}><Undo2 size={14}/>取消</button>
        <button className="primary" disabled={!entry?.snapshot || entry?.saving} onClick={() => void commit()}><Check size={14}/>保存</button>
      </div>
      {large && <p className="hint">文件较大，已暂停自动保存，请使用保存按钮（或 Ctrl/Cmd+S）手动保存。</p>}
      {readOnly && <div className="bar read-only-bar">
        <span>文档正由另一个窗口编辑（只读）</span>
        <button onClick={() => void takeover(ws, file.path)}>接管</button>
      </div>}
      <ConflictBar path={file.path}/>
      {shownError && !entry?.conflict && <p className="error">{shownError}</p>}
      {!entry?.snapshot
        ? <p className="hint">正在打开文档…</p>
        : <div className="preview-body" onKeyDown={event => {
            if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
              event.preventDefault()
              void commit()
            }
          }}
            onCompositionStart={() => setComposing(file.path, true)}
            onCompositionEnd={() => setComposing(file.path, false)}>
            <Editor value={entry.text ?? ""} ext={ext} editing={!readOnly} change={next => editText(ws, file.path, next)}/>
          </div>}
    </>
  }

  function render() {
    if (/^(image|video|audio)\//.test(data.mime)) return <Media data={data} alt={file.path}/>
    if (isPdf) return <Pdf data={data}/>
    if (text === undefined || data.bytes.length > maxTextBytes) {
      return <div className="preview-fallback">
        <p className="hint">此文件不支持内联预览，可以直接用系统应用打开、另存或在文件夹中查看。</p>
        <div className="preview-fallback-actions">
          {EXTERNAL_OPEN_RE.test(file.path) && <button className="primary" onClick={() => void fallbackAction(() => desktop.external(file))}><ExternalLink size={14}/>用外部应用打开</button>}
          <button onClick={() => void fallbackAction(() => desktop.reveal(file))}><FolderOpen size={14}/>在文件夹中显示</button>
          <button onClick={() => void fallbackAction(() => desktop.export(file))}><Download size={14}/>另存为</button>
        </div>
      </div>
    }
    if (office && isSheet) return <Workbook key={data.revision} text={text}/>
    if (office) {
      return <div className="report office-paper"><Streamdown mode="static" skipHtml
        disallowedElements={["a", "form", "input"]} unwrapDisallowed>
        {text}
      </Streamdown></div>
    }
    if (ext === "md" || ext === "markdown") return <div className="report"><Streamdown mode="static" skipHtml
      disallowedElements={["a", "form", "input"]} unwrapDisallowed
      components={{ img: ({ src, alt }) => <InlineImage ws={ws} source={String(src || "")} file={file} alt={alt || ""}/> }}>
      {text}
    </Streamdown></div>
    if (ext === "csv" || ext === "tsv") return <Table key={data.revision} text={text} separator={ext === "csv" ? "," : "\t"}/>
    if (ext === "json") return <JsonTree key={data.revision} text={text}/>
    return <Editor value={text} ext={ext} editing={false} change={() => undefined}/>
  }
  return <>
    {(editable || entry?.dirty) && <div className="bar">
      <button onClick={() => void startEditing()}><Pencil size={14}/>编辑</button>
    </div>}
    <ConflictBar path={file.path}/>
    {shownError && !entry?.conflict && <p className="error">{shownError}</p>}
    <div className="preview-body"><Suspense fallback={<p className="hint">正在加载…</p>}>{render()}</Suspense></div>
  </>
}

export default function Preview({ ws, file }: { ws: Workspace; file: FileRef }) {
  const ext = file.path.split(".").pop()?.toLowerCase() || ""
  const isDocOrSlide = OFFICE_DOC_EXTS.has(ext)
  const isSheet = OFFICE_SHEET_EXTS.has(ext)
  const editing = usePanel(state => !file.artifact && state.editOffice === file.path)
  const setEditing = (on: boolean) => usePanel.setState({ editOffice: on ? file.path : undefined })
  const isOffice = isDocOrSlide || isSheet
  const [mode, setMode] = useState<"pdf" | "text" | undefined>(undefined)
  const entry = useDocuments(state => state.docs[file.path])
  const draft = useDocuments(state => file.artifact ? undefined : state.drafts.find(item => item.path === file.path))
  const showDraft = !!draft && !entry?.dirty && !entry?.conflict && !entry?.snapshot?.dirty
  const query = useQuery({
    queryKey: ["file", ws.id, key(file), mode ?? "auto"],
    queryFn: () => ws.read(file, mode),
    enabled: !editing,
    staleTime: file.artifact ? Infinity : 0,
    retry: false,
  })
  if (editing) return <>
    {showDraft && <DraftPrompt ws={ws} draft={draft}/>}
    <OfficeEditor ws={ws} file={file} close={() => setEditing(false)}/>
  </>
  const layoutFailed = isDocOrSlide && !mode && query.data?.officeMode === "text"
  const activeMode = query.data?.officeMode || (mode ?? (isSheet ? "table" : "pdf"))
  return <>
    {showDraft && <DraftPrompt ws={ws} draft={draft}/>}
    {isOffice && <div className="bar office-mode-bar">
      <span>{layoutFailed ? "排版失败，已显示文本" : isSheet ? "电子表格预览" : "Office 文档预览"}</span>
      {!["docx", "xlsx", "pptx"].includes(ext) && <span className="hint-inline" title="docm/xlsm/pptm/odt 等格式仅支持只读预览">只读格式（编辑仅支持 docx/xlsx/pptx）</span>}
      {isSheet ? <>
        <button aria-pressed={activeMode !== "pdf"} onClick={() => setMode(undefined)}>表格视图</button>
        <button aria-pressed={activeMode === "pdf"} onClick={() => setMode("pdf")}>排版预览</button>
      </> : <>
        <button aria-pressed={activeMode === "pdf"} onClick={() => {
          if (mode === "pdf") void query.refetch()
          else setMode("pdf")
        }}>{layoutFailed || query.isError ? "重试排版" : "排版预览"}</button>
        <button aria-pressed={activeMode === "text"} onClick={() => setMode("text")}>文本视图</button>
      </>}
      {["docx", "xlsx", "pptx"].includes(ext) &&
        <button onClick={() => usePanel.getState().preview({ path: file.path }, true)}><Pencil size={14}/>{file.artifact ? "编辑原件" : "编辑"}</button>}
    </div>}
    {query.error && <p className="error">读取失败：{query.error.message}</p>}
    {query.data ? <PreviewContent ws={ws} file={file} data={query.data}/> : query.isLoading && <p className="hint">{isOffice && mode !== "text" && !isSheet ? "正在渲染文档预览…" : "正在读取…"}</p>}
  </>
}
