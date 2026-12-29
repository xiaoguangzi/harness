import { useEffect, useMemo, useState, type FormEvent } from "react"
import { useQueryClient } from "@tanstack/react-query"
import type { DocumentBlock, FileRef, Workspace } from "@harness/sdk"
import { key } from "./state"
import {
  beginEdit,
  cancelEdit,
  clearEditRequested,
  clearRichEdit,
  describeDocumentError,
  editDocParagraph,
  editOfficeBlock,
  endEdit,
  flushApply,
  hasLocalChanges,
  rejectRichEdit,
  reloadDocument,
  saveDocument,
  setComposing,
  setRichMeta,
  stageRichOp,
  takeover,
  useDocuments,
  OFFICE_AUTOSAVE_MAX_BYTES,
  type DocEntry,
  type RichOp,
} from "./documents"
import { AutoSaveToggle, ConflictBar, StatusLabel } from "./DocumentBars"
import {
  cellFieldKey,
  cellFormulaDraftKey,
  cellValueDraftKey,
  normalizeFormula,
  parseCellValue,
  sheetKeyOf,
  sheetOf,
  validateFormula,
  type CellInputType,
} from "./officeRich"

const PAGE_SIZE = 100
const STYLE_OPTIONS = ["Normal", "Heading1", "Heading2"]

export default function OfficeEditor({ ws, file, close }: { ws: Workspace; file: FileRef; close: () => void }) {
  const client = useQueryClient()
  const entry = useDocuments(state => state.docs[file.path])
  const [openError, setOpenError] = useState("")
  const [actionError, setActionError] = useState("")
  const [reloading, setReloading] = useState(false)

  useEffect(() => {
    let active = true
    setOpenError("")
    void beginEdit(ws, file.path).then(() => {
      if (!active) return
      const current = useDocuments.getState().docs[file.path]
      if (current?.editRequested) clearEditRequested(file.path)
      if (current?.error && !current.conflict) setOpenError(current.error)
    }).catch(error => {
      if (active) setOpenError(describeDocumentError(error))
    })
    return () => {
      active = false
      endEdit(file.path)
    }
  }, [ws, file.path])

  async function manualSave() {
    setActionError("")
    const result = await saveDocument(file.path)
    if (!result.ok) {
      setActionError(result.error || "保存失败")
      return
    }
    void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
    void client.invalidateQueries({ queryKey: ["changes"] })
    const after = useDocuments.getState().docs[file.path]
    if (!after || (!after.dirty && !after.conflict && !hasLocalChanges(after))) close()
  }

  function cancel() {
    const current = useDocuments.getState().docs[file.path]
    if ((current?.dirty || current?.conflict) && !window.confirm("放弃当前未保存的修改？")) return
    void cancelEdit(file.path).finally(() => {
      void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
      close()
    })
  }

  async function reloadFromDisk() {
    const current = useDocuments.getState().docs[file.path]
    if ((current && (current.dirty || current.conflict || hasLocalChanges(current))) &&
        !window.confirm("放弃当前未保存的修改并重新加载磁盘上的版本？")) return
    setActionError("")
    setReloading(true)
    try {
      const result = await reloadDocument(file.path)
      if (!result.ok) setActionError(result.error || "重新加载失败")
      else {
        void client.invalidateQueries({ queryKey: ["file", ws.id, key(file)] })
        void client.invalidateQueries({ queryKey: ["changes"] })
      }
    } finally {
      setReloading(false)
    }
  }

  const format = entry?.format ?? entry?.snapshot?.format
  const snapshot = entry?.snapshot
  const saving = entry?.saving ?? false
  const readOnly = entry?.readOnly ?? false
  const large = (snapshot?.size ?? 0) > OFFICE_AUTOSAVE_MAX_BYTES
  const error = openError || entry?.error || ""
  const blockedDrafts = Object.keys(entry?.drafts ?? {}).length
  const fieldErrors = entry?.fieldErrors ?? {}
  const modified = entry ? hasLocalChanges(entry) || !!snapshot?.dirty : false
  const readOnlyFormat = !!format && !["docx", "xlsx", "pptx"].includes(format)

  return <div className="office-editor" onKeyDown={event => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      event.preventDefault()
      void manualSave()
    }
  }}>
    <div className="bar">
      <StatusLabel entry={entry}/>
      {entry && <span className="hint-inline">{modified ? "已修改" : "编辑 Office 文件"}</span>}
      <span className="grow"/>
      <AutoSaveToggle/>
      <button disabled={reloading} onClick={() => void reloadFromDisk()} title="放弃未保存修改并重新加载磁盘版本">重新加载</button>
      <button disabled={saving} onClick={cancel}>取消</button>
      <button className="primary" disabled={saving || readOnly || !snapshot} onClick={() => void manualSave()}>
        {saving ? "保存中…" : "保存"}
      </button>
    </div>
    {large && <p className="hint">文件较大（超过 8 MB），已暂停自动保存，请使用保存按钮（或 Ctrl/Cmd+S）手动保存。</p>}
    {readOnly && <div className="bar read-only-bar">
      <span>文档正由另一个窗口编辑（只读）</span>
      <button onClick={() => void takeover(ws, file.path)}>接管</button>
    </div>}
    <ConflictBar path={file.path}/>
    {error && !entry?.conflict && <p className="error">{error}</p>}
    {actionError && actionError !== error && !entry?.conflict && <p className="error">{actionError}</p>}
    {blockedDrafts > 0 && !readOnly && <p className="error">有 {blockedDrafts} 处输入未通过校验或未被服务端接受，草稿已保留；请修正或放弃后再保存。</p>}
    {!entry && !openError && <p className="hint">正在读取原件…</p>}
    {snapshot && format === "xlsx" && <XlsxEditor path={file.path} entry={entry!} readOnly={readOnly}/>}
    {snapshot && format === "docx" && <DocxEditor path={file.path} entry={entry!} readOnly={readOnly}/>}
    {snapshot && format === "pptx" && <PptxEditor path={file.path} entry={entry!} readOnly={readOnly}/>}
    {snapshot && (format === "text" || readOnlyFormat) && <p className="hint">
      {readOnlyFormat ? "该格式暂不支持富编辑（docm/xlsm/pptm/odt 等仅支持只读预览）。" : "此编辑器仅用于 Office 文档。"}
    </p>}
    {snapshot && entry && Object.keys(fieldErrors).length > 0 && <p className="hint">字段错误：{Object.entries(fieldErrors).map(([k, v]) => (`${k}：${v}`)).join("；")}</p>}
  </div>
}

// ---------------- XLSX ----------------

type SheetGroup = { key: string; label: string; sheet: ReturnType<typeof sheetOf>; blocks: DocumentBlock[] }

function XlsxEditor({ path, entry, readOnly }: { path: string; entry: DocEntry; readOnly: boolean }) {
  const blocks = entry.snapshot?.blocks ?? []
  const groups = useMemo(() => {
    const map = new Map<string, SheetGroup>()
    for (const block of blocks) {
      if (!block.cell) continue
      const key = sheetKeyOf(block)
      let group = map.get(key)
      if (!group) {
        group = {
          key,
          label: block.sheet ?? ("工作表 " + (block.sheet_index ?? 1)),
          sheet: sheetOf(block),
          blocks: [],
        }
        map.set(key, group)
      }
      group.blocks.push(block)
    }
    return [...map.values()]
  }, [blocks])
  const [active, setActive] = useState("")
  const [page, setPage] = useState(0)
  const [unlockedFormula, setUnlockedFormula] = useState<Record<string, boolean>>({})
  useEffect(() => {
    if (!groups.some(group => group.key === active)) setActive(groups[0]?.key ?? "")
  }, [groups, active])
  useEffect(() => { setPage(0) }, [active])
  const group = groups.find(item => item.key === active) ?? groups[0]
  const rows = group?.blocks ?? []
  const pageRows = rows.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE)
  const drafts = entry.drafts
  const errors = entry.fieldErrors
  const modes = entry.cellModes
  const types = entry.cellTypes

  function setMode(block: DocumentBlock, mode: "value" | "formula") {
    const sheet = sheetOf(block)
    const ck = cellFieldKey(sheet, block.cell!)
    setRichMeta(path, { cellModes: { ...modes, [ck]: mode } })
    if (mode === "formula") setUnlockedFormula(prev => ({ ...prev, [ck]: true }))
    else clearRichEdit(path, ck)
  }

  function setType(block: DocumentBlock, type: CellInputType) {
    const sheet = sheetOf(block)
    const ck = cellFieldKey(sheet, block.cell!)
    setRichMeta(path, { cellTypes: { ...types, [ck]: type } })
    const valKey = cellValueDraftKey(sheet, block.cell!)
    const raw = drafts[valKey]
    if (raw === undefined) return
    if (raw === block.text && type === "auto") {
      clearRichEdit(path, ck, valKey)
      return
    }
    const parsed = parseCellValue(raw, type)
    if (!parsed.ok) {
      rejectRichEdit(path, ck, valKey, raw, parsed.error)
      return
    }
    stageRichOp(path, ck, { kind: "set_cell", sheet, cell: block.cell!, value: parsed.value }, { draftKey: valKey, draftValue: raw })
  }

  function editValue(block: DocumentBlock, raw: string, type: CellInputType) {
    const sheet = sheetOf(block)
    const ck = cellFieldKey(sheet, block.cell!)
    const valKey = cellValueDraftKey(sheet, block.cell!)
    if (raw === block.text && !block.formula) {
      clearRichEdit(path, ck, valKey)
      return
    }
    const parsed = parseCellValue(raw, type)
    if (!parsed.ok) {
      rejectRichEdit(path, ck, valKey, raw, parsed.error)
      return
    }
    stageRichOp(path, ck, { kind: "set_cell", sheet, cell: block.cell!, value: parsed.value }, { draftKey: valKey, draftValue: raw })
  }

  function editFormula(block: DocumentBlock, raw: string) {
    const sheet = sheetOf(block)
    const ck = cellFieldKey(sheet, block.cell!)
    const formulaKey = cellFormulaDraftKey(sheet, block.cell!)
    const original = block.formula ?? ""
    if ((normalizeFormula(raw) === original && raw.trim() !== "") || (!original && !raw.trim())) {
      clearRichEdit(path, ck, formulaKey)
      return
    }
    const checked = validateFormula(raw)
    if (!checked.ok) {
      rejectRichEdit(path, ck, formulaKey, raw, checked.error)
      return
    }
    stageRichOp(path, ck, { kind: "set_formula", sheet, cell: block.cell!, formula: checked.formula }, { draftKey: formulaKey, draftValue: raw })
  }

  if (!groups.length) return <div className="office-fields"><p className="hint">没有可编辑的单元格</p></div>

  return <div className="office-fields xlsx-editor">
    <div className="bar sheet-tabs" role="tablist" aria-label="工作表">
      {groups.map(item => <button key={item.key} role="tab" aria-pressed={item.key === group?.key}
        onClick={() => setActive(item.key)}>{item.label}（{item.blocks.length}）</button>)}
    </div>
    <p className="hint-inline office-note">
      公式单元格默认锁定显示，点击“编辑公式”后可修改；数值输入可用类型选择器明确指定文本/数字/布尔。保存公式后由 Excel/LibreOffice 打开时全量重算。
    </p>
    <table className="xlsx-table">
      <thead><tr><th>单元格</th><th>内容 / 公式</th><th>类型 / 操作</th></tr></thead>
      <tbody>
        {pageRows.map((block, index) => {
          const sheet = sheetOf(block)
          const cell = block.cell!
          const ck = cellFieldKey(sheet, cell)
          const mode = modes[ck] ?? (block.formula !== undefined && block.formula !== null ? "formula" : "value")
          const valKey = cellValueDraftKey(sheet, cell)
          const formulaKey = cellFormulaDraftKey(sheet, cell)
          const type = types[ck] ?? "auto"
          const error = errors[ck]
          return <tr key={cell + "-" + (page * PAGE_SIZE + index)} className={error ? "has-error" : undefined}>
            <td><code>{cell}</code>{block.formula !== null && block.formula !== undefined && <div className="badge-row"><span className="badge">公式</span></div>}
              {!block.editable && (block.formula === undefined || block.formula === null) && <div className="badge-row"><span className="badge muted">只读/受保护</span></div>}
            </td>
            <td>
              {mode === "formula" ? <>
                {block.formula !== null && block.formula !== undefined && <div className="formula-preview" title="当前公式">公式：={block.formula}</div>}
                <textarea aria-label={`单元格 ${cell} 的公式`} rows={1}
                  readOnly={readOnly || !unlockedFormula[ck]}
                  value={drafts[formulaKey] ?? (block.formula !== null && block.formula !== undefined ? "=" + block.formula : "")}
                  onCompositionStart={() => setComposing(path, true)}
                  onCompositionEnd={() => setComposing(path, false)}
                  onChange={event => editFormula(block, event.target.value)}/>
              </> : <>
                <textarea aria-label={`单元格 ${cell} 的值`} rows={1}
                  readOnly={readOnly}
                  value={drafts[valKey] ?? block.text}
                  onCompositionStart={() => setComposing(path, true)}
                  onCompositionEnd={() => setComposing(path, false)}
                  onChange={event => editValue(block, event.target.value, type)}/>
              </>}
              {error && <div className="field-error" role="alert">{error}</div>}
            </td>
            <td className="cell-actions">
              {mode === "formula" ? <>
                {!unlockedFormula[ck] && <button disabled={readOnly} onClick={() => setUnlockedFormula(prev => ({ ...prev, [ck]: true }))}>编辑公式</button>}
                <button disabled={readOnly} onClick={() => setMode(block, "value")}>改为值</button>
              </> : <>
                <select aria-label={`单元格 ${cell} 的值类型`} value={type} disabled={readOnly}
                  onChange={event => setType(block, event.target.value as CellInputType)}>
                  <option value="auto">自动（数字/文本）</option>
                  <option value="string">文本</option>
                  <option value="number">数字</option>
                  <option value="boolean">布尔</option>
                </select>
                <button disabled={readOnly} onClick={() => setMode(block, "formula")}>改为公式</button>
              </>}
            </td>
          </tr>
        })}
      </tbody>
    </table>
    {rows.length > PAGE_SIZE && <div className="bar pager">
      <button disabled={!page} onClick={() => setPage(page - 1)}>上一页</button>
      <span>{page + 1}/{Math.ceil(rows.length / PAGE_SIZE)}</span>
      <button disabled={(page + 1) * PAGE_SIZE >= rows.length} onClick={() => setPage(page + 1)}>下一页</button>
    </div>}
  </div>
}

// ---------------- DOCX ----------------

function DocxEditor({ path, entry, readOnly }: { path: string; entry: DocEntry; readOnly: boolean }) {
  const blocks = entry.snapshot?.blocks ?? []
  const paragraphs = useMemo(() => blocks.filter(block => !block.table_ref), [blocks])
  const tables = useMemo(() => {
    const cells = new Map<string, { table: number; row: number; col: number; text: string; blocks: DocumentBlock[] }>()
    for (const block of blocks) {
      if (!block.table_ref) continue
      const ref = block.table_ref
      const key = `${ref.table}:${ref.row}:${ref.col}`
      let cell = cells.get(key)
      if (!cell) {
        cell = { table: ref.table, row: ref.row, col: ref.col, text: "", blocks: [] }
        cells.set(key, cell)
      }
      cell.blocks.push(block)
      cell.text = cell.blocks.map(item => item.text).join("\n")
    }
    return [...cells.values()].sort((a, b) => a.table - b.table || a.row - b.row || a.col - b.col)
  }, [blocks])
  const [page, setPage] = useState(0)
  const [insertForm, setInsertForm] = useState<{ anchor: string; where: "before" | "after"; text: string; style: string } | null>(null)
  const [insertError, setInsertError] = useState("")
  const drafts = entry.drafts
  const errors = entry.fieldErrors
  useEffect(() => {
    const max = Math.max(0, Math.ceil(paragraphs.length / PAGE_SIZE) - 1)
    if (page > max) setPage(max)
  }, [paragraphs.length, page])
  const pageRows = paragraphs.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE)
  const tableDrafts = drafts

  function submitInsert(event: FormEvent) {
    event.preventDefault()
    if (!insertForm) return
    if (!insertForm.text) {
      setInsertError("请输入新段落内容")
      return
    }
    setInsertError("")
    const anchor = insertForm.anchor
    const where = insertForm.where
    const op: RichOp = where === "after"
      ? { kind: "insert_paragraph", after_block_id: anchor, text: insertForm.text, style: insertForm.style }
      : { kind: "insert_paragraph", before_block_id: anchor, text: insertForm.text, style: insertForm.style }
    const key = `docx:insert:${anchor}:${where}`
    stageRichOp(path, key, op)
    void flushApply(path).then(updated => {
      if (!updated?.fieldErrors[key]) setInsertForm(null)
    })
  }

  function deleteParagraph(block: DocumentBlock) {
    if (!block.block_id) return
    if (!window.confirm(`确定删除段落 ${block.block_id}？此操作无法在界面中撤销。`)) return
    const key = `docx:delete:${block.block_id}`
    stageRichOp(path, key, { kind: "delete_paragraph", block_id: block.block_id })
    void flushApply(path)
  }

  function toggleFormat(block: DocumentBlock, next: { bold: boolean; italic: boolean; underline: boolean; color?: string }, colorAction?: "auto") {
    if (!block.block_id) return
    const fmtKey = `docx:fmt:${block.block_id}`
    const op: RichOp = {
      kind: "set_run_format",
      block_id: block.block_id,
      bold: next.bold,
      italic: next.italic,
      underline: next.underline,
      ...(colorAction === "auto" ? { color: "auto" } : next.color ? { color: next.color } : {}),
    }
    stageRichOp(path, fmtKey, op)
  }

  function changeColor(block: DocumentBlock, hex: string, eff: { bold: boolean; italic: boolean; underline: boolean; color?: string }) {
    toggleFormat(block, { ...eff, color: hex.replace("#", "").toUpperCase() })
  }

  return <div className="office-fields word-fields docx-editor">
    <p className="hint-inline office-note">
      段落显示稳定 block_id 与样式；文字格式作用于该段落内全部文本 run，保存后以服务端返回的段落属性为准。表格单元格通过 set_table_cell 编辑。
    </p>
    {!paragraphs.length && !tables.length && <p className="hint">没有可编辑的段落</p>}
    {pageRows.map(block => {
      const blockId = block.block_id
      if (!blockId) {
        return <div className="docx-block" key={"legacy-" + block.id}>
          <div className="docx-meta"><span className="badge">兼容文本</span></div>
          <textarea rows={1} readOnly={readOnly} value={entry.edits[block.id] ?? block.text}
            onCompositionStart={() => setComposing(path, true)}
            onCompositionEnd={() => setComposing(path, false)}
            onChange={event => editOfficeBlock(entry.ws, path, block.id, event.target.value)}/>
        </div>
      }
      const styleKey = `docx:style:${blockId}`
      const fmtKey = `docx:fmt:${blockId}`
      const deleteKey = `docx:delete:${blockId}`
      const textKey = `docx:text:${blockId}`
      const styleValue = drafts[styleKey] ?? block.style ?? "Normal"
      const styles = STYLE_OPTIONS.includes(styleValue) ? STYLE_OPTIONS : [...STYLE_OPTIONS, styleValue]
      const pendingFmt = entry.pendingOps.find(item => item.key === fmtKey)?.op
      const fmt = pendingFmt?.kind === "set_run_format" ? pendingFmt : undefined
      const eff = {
        bold: fmt?.bold ?? block.bold ?? false,
        italic: fmt?.italic ?? block.italic ?? false,
        underline: fmt?.underline ?? block.underline ?? false,
        color: fmt ? (fmt.color === "auto" ? undefined : fmt.color ?? block.color) : block.color,
      }
      const summary = [eff.bold && "加粗", eff.italic && "斜体", eff.underline && "下划线", eff.color && ("颜色 #" + eff.color)].filter(Boolean).join("、") || "默认格式"
      const textError = errors[textKey]
      return <div className="docx-block" key={blockId}>
        <div className="docx-meta">
          <code className="block-id">{blockId}</code>
          <span className="badge">{styleValue}</span>
          <span className="hint-inline">{summary}</span>
        </div>
        <div className="docx-tools" role="toolbar" aria-label={`段落 ${blockId} 样式与格式`}>
          <label className="inline-field">样式
            <select aria-label={`段落 ${blockId} 样式`} value={styleValue} disabled={readOnly}
              onChange={event => {
                const value = event.target.value
                if (value === (block.style ?? "Normal")) clearRichEdit(path, styleKey, styleKey)
                else stageRichOp(path, styleKey, { kind: "set_paragraph_style", block_id: blockId, style: value }, { draftKey: styleKey, draftValue: value })
              }}>
              {styles.map(style => <option key={style} value={style}>{style}</option>)}
            </select>
          </label>
          <button type="button" aria-pressed={eff.bold} disabled={readOnly} onClick={() => toggleFormat(block, { ...eff, bold: !eff.bold })}>加粗</button>
          <button type="button" aria-pressed={eff.italic} disabled={readOnly} onClick={() => toggleFormat(block, { ...eff, italic: !eff.italic })}>斜体</button>
          <button type="button" aria-pressed={eff.underline} disabled={readOnly} onClick={() => toggleFormat(block, { ...eff, underline: !eff.underline })}>下划线</button>
          <label className="inline-field">颜色
            <input type="color" aria-label={`段落 ${blockId} 文字颜色`} disabled={readOnly}
              value={eff.color ? "#" + eff.color.toLowerCase() : "#000000"}
              onChange={event => changeColor(block, event.target.value, eff)}/>
          </label>
          <button type="button" disabled={readOnly || !eff.color} onClick={() => toggleFormat(block, eff, "auto")}>清除颜色</button>
          <button type="button" disabled={readOnly} onClick={() => { setInsertError(""); setInsertForm({ anchor: blockId, where: "before", text: "", style: "Normal" }) }}>上方插入</button>
          <button type="button" disabled={readOnly} onClick={() => { setInsertError(""); setInsertForm({ anchor: blockId, where: "after", text: "", style: "Normal" }) }}>下方插入</button>
          <button type="button" disabled={readOnly} onClick={() => deleteParagraph(block)}>删除段落</button>
        </div>
        <textarea aria-label={`段落 ${blockId} 文本`} rows={1} readOnly={readOnly}
          value={entry.docEdits[blockId] ?? block.text}
          onCompositionStart={() => setComposing(path, true)}
          onCompositionEnd={() => setComposing(path, false)}
          onChange={event => editDocParagraph(entry.ws, path, blockId, event.target.value)}/>
        {(errors[styleKey] || errors[fmtKey] || errors[deleteKey] || textError) &&
          <div className="field-error" role="alert">{textError || errors[styleKey] || errors[fmtKey] || errors[deleteKey]}</div>}
        {insertForm && insertForm.anchor === blockId && <form className="insert-form" onSubmit={submitInsert}>
          <label className="inline-field">样式
            <select aria-label="新段落样式" value={insertForm.style}
              onChange={event => setInsertForm({ ...insertForm, style: event.target.value })}>
              {STYLE_OPTIONS.map(style => <option key={style} value={style}>{style}</option>)}
            </select>
          </label>
          <textarea aria-label="新段落内容" rows={2} placeholder="输入新段落内容…" value={insertForm.text}
            onCompositionStart={() => setComposing(path, true)}
            onCompositionEnd={() => setComposing(path, false)}
            onChange={event => setInsertForm({ ...insertForm, text: event.target.value })}/>
          <div className="form-actions">
            <button type="submit" className="primary">{insertForm.where === "after" ? "在下方插入段落" : "在上方插入段落"}</button>
            <button type="button" onClick={() => { setInsertForm(null); setInsertError("") }}>取消插入</button>
            {(insertError || errors[`docx:insert:${blockId}:${insertForm.where}`]) &&
              <span className="field-error" role="alert">{insertError || errors[`docx:insert:${blockId}:${insertForm.where}`]}</span>}
          </div>
        </form>}
      </div>
    })}
    {paragraphs.length > PAGE_SIZE && <div className="bar pager">
      <button disabled={!page} onClick={() => setPage(page - 1)}>上一页</button>
      <span>{page + 1}/{Math.ceil(paragraphs.length / PAGE_SIZE)}</span>
      <button disabled={(page + 1) * PAGE_SIZE >= paragraphs.length} onClick={() => setPage(page + 1)}>下一页</button>
    </div>}
    {tables.length > 0 && <section className="docx-tables">
      <h4>表格单元格（{tables.length}）</h4>
      <table className="docx-table">
        <thead><tr><th>位置</th><th>内容</th></tr></thead>
        <tbody>
          {tables.map(cell => {
            const key = `docx:cell:${cell.table}:${cell.row}:${cell.col}`
            const original = cell.blocks.map(item => item.text).join("\n")
            const value = tableDrafts[key] ?? original
            return <tr key={key}>
              <td><code>表 {cell.table} 行 {cell.row} 列 {cell.col}</code></td>
              <td>
                <textarea aria-label={`表格 ${cell.table} 行 ${cell.row} 列 ${cell.col} 文本`} rows={2}
                  readOnly={readOnly} value={value}
                  onCompositionStart={() => setComposing(path, true)}
                  onCompositionEnd={() => setComposing(path, false)}
                  onChange={event => {
                    const raw = event.target.value
                    if (raw === original) {
                      clearRichEdit(path, key, key)
                      return
                    }
                    stageRichOp(path, key, { kind: "set_table_cell", table: cell.table, row: cell.row, col: cell.col, text: raw }, { draftKey: key, draftValue: raw })
                  }}/>
                {errors[key] && <div className="field-error" role="alert">{errors[key]}</div>}
              </td>
            </tr>
          })}
        </tbody>
      </table>
    </section>}
  </div>
}

// ---------------- PPTX ----------------

type PptxShapeGroup = {
  key: string
  legacy: boolean
  blocks: DocumentBlock[]
  text: string
  shape?: string
  shapeId?: number
}

function groupPptxShapes(slide: number, blocks: DocumentBlock[]): PptxShapeGroup[] {
  const groups = new Map<string, PptxShapeGroup>()
  for (const block of blocks) {
    const shape = block.shape
    const shapeId = block.shape_id
    if (!shape && shapeId === undefined) {
      groups.set("legacy:" + block.id, { key: "legacy:" + block.id, legacy: true, blocks: [block], text: block.text })
      continue
    }
    const key = `pptx:shape:${slide}:${shapeId ?? shape}`
    const existing = groups.get(key)
    if (existing) {
      existing.blocks.push(block)
      existing.text = existing.blocks.map(item => item.text).join("\n")
    } else {
      groups.set(key, { key, legacy: false, blocks: [block], text: block.text, shape, shapeId })
    }
  }
  return [...groups.values()]
}

function PptxEditor({ path, entry, readOnly }: { path: string; entry: DocEntry; readOnly: boolean }) {
  const blocks = entry.snapshot?.blocks ?? []
  const slides = useMemo(() => {
    const map = new Map<number, DocumentBlock[]>()
    for (const block of blocks) {
      const slide = block.slide ?? 1
      const list = map.get(slide) ?? []
      list.push(block)
      map.set(slide, list)
    }
    return [...map.entries()].sort((a, b) => a[0] - b[0])
  }, [blocks])
  const [active, setActive] = useState<number>(slides[0]?.[0] ?? 1)
  useEffect(() => {
    if (!slides.some(([slide]) => slide === active)) setActive(slides[0]?.[0] ?? 1)
  }, [slides, active])
  const current = slides.find(([slide]) => slide === active) ?? slides[0]
  const currentSlide = current?.[0] ?? 1
  const shapes = groupPptxShapes(currentSlide, current?.[1] ?? [])
  const drafts = entry.drafts
  const errors = entry.fieldErrors
  if (!slides.length) return <div className="office-fields"><p className="hint">没有包含文本的形状</p></div>
  return <div className="office-fields pptx-editor">
    <div className="bar sheet-tabs" role="tablist" aria-label="幻灯片">
      {slides.map(([slide, list]) => <button key={slide} role="tab" aria-pressed={slide === currentSlide}
        onClick={() => setActive(slide)}>幻灯片 {slide}（{groupPptxShapes(slide, list).length}）</button>)}
    </div>
    <p className="hint-inline office-note">
      只列出包含文本的形状；无文本的形状不可在此编辑。多行文本保存后对应多个段落。
    </p>
    {shapes.map(group => {
      if (group.legacy) {
        const block = group.blocks[0]
        // Compatibility fallback for packages without cNvPr metadata.
        return <div className="pptx-shape" key={group.key}>
          <div className="docx-meta"><span className="badge">未命名文本</span><span className="hint-inline">缺少形状标识，使用兼容文本编辑</span></div>
          <textarea rows={3} readOnly={readOnly} value={entry.edits[block.id] ?? block.text}
            onCompositionStart={() => setComposing(path, true)}
            onCompositionEnd={() => setComposing(path, false)}
            onChange={event => editOfficeBlock(entry.ws, path, block.id, event.target.value)}/>
        </div>
      }
      const fieldKey = group.key
      const value = drafts[fieldKey] ?? group.text
      const shape = group.shape
      const shapeId = group.shapeId
      const slide = group.blocks[0].slide ?? 1
      return <div className="pptx-shape" key={fieldKey}>
        <div className="docx-meta">
          <span className="badge">幻灯片 {slide}</span>
          <span className="shape-name">{shape ?? "未命名形状"}</span>
          {shapeId !== undefined && <code>#{shapeId}</code>}
        </div>
        <textarea aria-label={`幻灯片 ${slide} 形状 ${shape ?? shapeId} 文本`} rows={3}
          readOnly={readOnly} value={value}
          onCompositionStart={() => setComposing(path, true)}
          onCompositionEnd={() => setComposing(path, false)}
          onChange={event => {
            const raw = event.target.value
            if (raw === group.text) {
              clearRichEdit(path, fieldKey, fieldKey)
              return
            }
            stageRichOp(path, fieldKey, {
              kind: "set_shape_text",
              slide,
              ...(shape !== undefined ? { shape } : {}),
              shape_id: shapeId,
              text: raw,
            }, { draftKey: fieldKey, draftValue: raw })
          }}/>
        {errors[fieldKey] && <div className="field-error" role="alert">{errors[fieldKey]}</div>}
      </div>
    })}
  </div>
}
