import { useEffect, useState } from "react"
import { useQueryClient } from "@tanstack/react-query"
import { Check, Loader2, RotateCcw, X } from "lucide-react"
import type { FileRef, Workspace } from "@harness/sdk"
import Slides from "./Slides"
import DocxContinuous from "./DocxEditor"
import XlsxWorkbench from "./XlsxWorkbench"
import { key, useOfficeUi } from "./state"
import {
  beginEdit, endEdit, ensureNodeBackend, finishOfficeEdit, reloadDocument,
  refreshDocxView, refreshInspect, refreshXlsxView, saveDocument, takeover,
  undoLastChange, useDocuments,
} from "./documents"
import { AutoSaveToggle, ConflictBar, StatusLabel } from "./DocumentBars"

/** Codex-style Office edit surface: one slim status bar + real editor on a
 *  clean stage. No backend switches, no form-textarea fallback, no debug bars.
 *  Entering edit acquires the write lease and silently enables the Node
 *  rich-write engine; "完成编辑" saves & closes the session so preview and
 *  the Agent stay unblocked. */
export default function OfficeEditor({ ws, file }: { ws: Workspace; file: FileRef }) {
  const client = useQueryClient()
  const entry = useDocuments(s => s.docs[file.path])
  const [error, setError] = useState("")
  const [savingExit, setSavingExit] = useState(false)
  const [page, setPage] = useState(0)
  const [ready, setReady] = useState(false)

  useEffect(() => {
    let active = true
    setError("")
    setReady(false)
    void (async () => {
      try {
        await beginEdit(ws, file.path)
        if (!active) return
        await ensureNodeBackend(file.path)
        if (!active) return
        await refreshInspect(file.path)
        const fmt = useDocuments.getState().docs[file.path]?.snapshot?.format
        if (fmt === "docx") void refreshDocxView(ws, file.path)
        if (fmt === "xlsx") await refreshXlsxView(ws, file.path)
        if (active) setReady(true)
      } catch (e) {
        if (active) setError(e instanceof Error ? e.message : String(e))
      }
    })()
    return () => {
      active = false
      endEdit(file.path)
    }
  }, [ws, file.path])

  const format = entry?.snapshot?.format
  const snapshot = entry?.snapshot
  const readOnly = entry?.readOnly ?? false
  const saving = entry?.saving ?? false
  const large = (snapshot?.size ?? 0) > 8 * 1024 * 1024

  async function manualSave() {
    setError("")
    const result = await saveDocument(file.path)
    if (!result.ok) { setError(result.error || "保存失败"); return }
    void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    void client.invalidateQueries({ queryKey: ["changes"] })
    if (format === "docx") void refreshDocxView(ws, file.path)
    if (format === "xlsx") void refreshXlsxView(ws, file.path)
  }

  async function exitToPreview() {
    setSavingExit(true)
    setError("")
    const result = await finishOfficeEdit(ws, file.path)
    setSavingExit(false)
    if (!result.ok) { setError(result.error || "退出编辑前保存失败"); return }
    useOfficeUi.getState().setMode(file.path, "preview")
    void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    void client.invalidateQueries({ queryKey: ["sheet-preview", ws.id, file.path] })
    void client.invalidateQueries({ queryKey: ["changes"] })
  }

  async function manualReload() {
    if (!window.confirm("放弃未保存的修改并重新加载磁盘版本？")) return
    setError("")
    const result = await reloadDocument(file.path)
    if (!result.ok) setError(result.error || "重新加载失败")
    if (format === "docx") void refreshDocxView(ws, file.path)
    if (format === "xlsx") void refreshXlsxView(ws, file.path)
  }

  return <div className="office-editor" onKeyDown={event => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      event.preventDefault()
      void manualSave()
    }
  }}>
    {format !== "pptx" && <div className="office-edit-bar">
      <StatusLabel entry={entry}/>
      <span className="grow"/>
      {!readOnly && format === "xlsx" && <button title="撤销上一步修改" onClick={() => void undoLastChange(file.path)}><RotateCcw size={14}/></button>}
      <AutoSaveToggle/>
      <button disabled={saving || !snapshot} title="重新加载磁盘版本" onClick={() => void manualReload()}>重载</button>
      <button className="primary" disabled={saving || readOnly || !snapshot} onClick={() => void manualSave()}>
        <Check size={14}/>{saving ? "保存中" : "保存"}
      </button>
      <button disabled={savingExit} onClick={() => void exitToPreview()}>
        {savingExit ? <Loader2 size={14} className="spin"/> : <X size={14}/>}完成编辑
      </button>
    </div>}
    {large && <p className="hint">文件较大，已暂停自动保存，请手动保存。</p>}
    {readOnly && <div className="office-notice-bar">
      <span>文档正被另一个窗口编辑（当前只读）</span>
      <button onClick={() => void takeover(ws, file.path)}>接管编辑</button>
    </div>}
    <ConflictBar path={file.path}/>
    {(error || (entry?.error && !entry?.conflict)) && <p className="error office-inline-error">{error || entry?.error}</p>}
    {Object.keys(entry?.fieldErrors ?? {}).length > 0 && !readOnly &&
      <p className="error office-inline-error">有 {Object.keys(entry!.fieldErrors).length} 处输入未通过校验，请修正后再保存。</p>}
    {(!snapshot || !ready) && !error && <p className="office-loading">正在准备编辑器…</p>}

    {ready && snapshot && format === "docx" &&
      <div className="office-docx-stage">
        <DocxContinuous ws={ws} path={file.path} entry={entry!} readOnly={readOnly}/>
      </div>}

    {ready && snapshot && format === "xlsx" &&
      <div className="office-xlsx-stage">
        <XlsxWorkbench path={file.path} ws={ws} entry={entry!} readOnly={readOnly}/>
      </div>}

    {ready && snapshot && format === "pptx" &&
      <div className="office-pptx-stage">
        <Slides key={file.path} ws={ws} file={file} entry={entry!} readOnly={readOnly}
          actions={<>
            <StatusLabel entry={entry}/>
            <button title="保存 (⌘S)" disabled={saving || readOnly} onClick={() => void manualSave()}><Check size={14}/>保存</button>
            <button title="保存并返回预览" disabled={savingExit} onClick={() => void exitToPreview()}>完成编辑</button>
          </>}
          options={<AutoSaveToggle/>}
          page={page} onPage={setPage}
          fallback={<p className="office-loading">此演示文稿包含复杂对象，建议在系统应用中编辑。</p>}/>
      </div>}
  </div>
}
