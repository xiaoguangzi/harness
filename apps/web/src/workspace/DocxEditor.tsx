/**
 * P4 Word: continuous rich-text editor on Tiptap/ProseMirror.
 *
 * The document is loaded from the server's docx view (blocks/runs/tables/
 * protected placeholders) into a minimal ProseMirror schema (paragraph,
 * heading, bullet/ordered list, table, image, protected placeholder). Edits
 * are diffed back into ordered docx actions (replaceRuns / formatRange /
 * replaceRange / split / merge / insert / delete / style / list / table cell /
 * image size) and committed through the controlled document transaction
 * shared with the Agent (Node docx-engine backend, version-anchored ranges).
 *
 * Chinese IME composition is never interrupted: updates during composition
 * are not committed; the composed text is diffed after compositionend.
 */
import { useEffect, useMemo, useRef, useState } from "react"
import { Editor, Extension, Node, mergeAttributes } from "@tiptap/core"
import StarterKit from "@tiptap/starter-kit"
import { Table, TableCell, TableHeader, TableRow } from "@tiptap/extension-table"
import { TextStyle } from "@tiptap/extension-text-style"
import { Color } from "@tiptap/extension-text-style/color"
import {
  docxViewToPm, pmDocToPlan, pmNodeText, type PmDoc, type BlockRangeSelection, type DocxPlanAction
} from "./docxModel"
import { applyDocxAction, applyDocxBatch, makeDocxSelectionTag, refreshDocxView, registerOfficeFlusher, undoAi, undoLastChange, useDocuments, type DocEntry } from "./documents"
import { useDocxSelection } from "./state"

const DOCX_ATTRS = {
  blockId: { default: null, parseHTML: (el: HTMLElement) => el.getAttribute("data-block-id"), renderHTML: (attrs: any) => attrs.blockId ? { "data-block-id": attrs.blockId } : {} },
  docxIndex: { default: null, parseHTML: (el: HTMLElement) => el.getAttribute("data-docx-index") ? Number(el.getAttribute("data-docx-index")) : null, renderHTML: (attrs: any) => attrs.docxIndex != null ? { "data-docx-index": String(attrs.docxIndex) } : {} },
  pid: { default: null, parseHTML: () => null, renderHTML: () => ({}) },
  style: { default: null, parseHTML: () => null, renderHTML: () => ({}) },
  list: { default: null, parseHTML: () => null, renderHTML: () => ({}) },
  align: { default: null, parseHTML: () => null, renderHTML: () => ({}) },
}
const DocxBlockAttrs = Extension.create({
  name: "docxBlockAttrs",
  addGlobalAttributes() {
    return ["paragraph", "heading", "listItem", "tableCell", "tableHeader", "tableRow", "table"].map(type => ({
      types: [type], attributes: DOCX_ATTRS,
    }))
  },
})

const DocxPlaceholder = Node.create({
  name: "docxPlaceholder",
  group: "block",
  atom: true,
  selectable: true,
  draggable: false,
  addAttributes() {
    return {
      blockId: { default: "" },
      docxIndex: { default: 0 },
      kind: { default: "protected" },
      label: { default: "受保护结构" },
      text: { default: "" },
    }
  },
  parseHTML() {
    return [{ tag: "div[data-docx-placeholder]" }]
  },
  renderHTML({ HTMLAttributes }) {
    return ["div", mergeAttributes(HTMLAttributes, { "data-docx-placeholder": "true", class: "docx-protected-placeholder", contenteditable: "false" }),
      ["span", { class: "docx-protected-label" }, `${HTMLAttributes.label ?? "受保护结构"}（已保护，不参与编辑）`],
      ...(HTMLAttributes.text ? [["span", { class: "docx-protected-text" }, String(HTMLAttributes.text).slice(0, 120)]] : [])]
  },
})

const DocxImage = Node.create({
  name: "docxImage",
  group: "block",
  atom: true,
  selectable: true,
  draggable: false,
  addAttributes() {
    return {
      blockId: { default: "" },
      docxIndex: { default: 0 },
      src: { default: "" },
      width: { default: 240 },
      height: { default: 160 },
      alt: { default: "" },
      protected: { default: false },
      protectReason: { default: null },
    }
  },
  parseHTML() {
    return [{ tag: "figure[data-docx-image]" }]
  },
  renderHTML({ HTMLAttributes }) {
    return ["figure", mergeAttributes(HTMLAttributes, { "data-docx-image": "true", class: "docx-image-block" }),
      ["img", { src: HTMLAttributes.src, alt: HTMLAttributes.alt ?? "", width: HTMLAttributes.width, height: HTMLAttributes.height, draggable: "false" }]]
  },
})

export default function DocxEditor({ path, ws, entry, readOnly }: { path: string; ws: import("@harness/sdk").Workspace; entry: DocEntry; readOnly: boolean }) {
  const view = entry.docxView
  const host = useRef<HTMLDivElement>(null)
  const editorRef = useRef<Editor | null>(null)
  const composing = useRef(false)
  const applied = useRef<string>("")
  const [status, setStatus] = useState("")
  const [mounted, setMounted] = useState(true)
  const [toolbar, setToolbar] = useState({ bold: false, italic: false, underline: false, color: "#000000", heading: 0, bullet: false, ordered: false })
  const selectionTag = useDocxSelection(s => s.tag)
  const setSelectionTag = useDocxSelection(s => s.set)

  // Load the docx view whenever the document revision changes (and after a
  // commit). Stale views are discarded by the server (`stale:true`).
  useEffect(() => {
    if (entry.snapshot?.format !== "docx") return
    void refreshDocxView(ws, path)
  }, [ws, path, entry.snapshot?.view_revision])

  const pmDoc = useMemo<PmDoc | null>(() => {
    if (!view || view.stale) return null
    try { return docxViewToPm(view) } catch (e) { console.error("docx model", e); return null }
  }, [view])

  const editable = !readOnly && !!view && !view.sections?.protection?.password && !entry.composing

  const commitTimer = useRef<number | undefined>(undefined)
  const pendingPlan = useRef<{ actions: DocxPlanAction[]; doc: PmDoc } | null>(null)
  const dirtyLocal = useRef(false)

  function schedulePlan(actions: DocxPlanAction[], docForAnchor: PmDoc) {
    if (!actions.length) return
    pendingPlan.current = pendingPlan.current
      ? { actions: [...pendingPlan.current.actions, ...actions], doc: docForAnchor }
      : { actions, doc: docForAnchor }
    dirtyLocal.current = true
    if (commitTimer.current) window.clearTimeout(commitTimer.current)
    commitTimer.current = window.setTimeout(() => { void flushPlan() }, 650)
  }

  const inflightFlush = useRef<Promise<boolean> | null>(null)

  function flushPlan(): Promise<boolean> {
    if (commitTimer.current) { window.clearTimeout(commitTimer.current); commitTimer.current = undefined }
    if (inflightFlush.current) {
      return inflightFlush.current.then(async ok => {
        if (pendingPlan.current) return flushPlan()
        return ok
      })
    }
    const batch = pendingPlan.current
    if (!batch) return Promise.resolve(!dirtyLocal.current)
    pendingPlan.current = null
    const job = (async (): Promise<boolean> => {
      setStatus("正在保存修改…")
      try {
        const reqs: any[] = []
        for (const action of batch.actions) {
          if (action.action === "insertParagraph") {
            const lines = action.runs.map(r => r.text).join("").split("\n")
            for (const [i, line] of lines.entries()) {
              reqs.push({
                op: "insert_paragraph",
                after: blockIdOf(batch.doc, action.after !== undefined ? action.after : 0),
                text: line, runs: action.runs, style: i === 0 ? (action.style ?? "Normal") : "Normal",
              })
            }
            continue
          }
          const req = toActionRequest(action, batch.doc)
          if (req) reqs.push(req)
        }
        if (!reqs.length) { dirtyLocal.current = false; setStatus(""); return true }
        const result = await applyDocxBatch(path, reqs)
        let allOk = result.ok
        if (!allOk) {
          for (const req of reqs) {
            const single = await applyDocxAction(path, req)
            if (!single.ok) { setStatus(single.error ?? "部分修改未同步"); allOk = false; break }
          }
        }
        if (!allOk) { dirtyLocal.current = true; return false }
        dirtyLocal.current = false
        setStatus("")
        return true
      } finally {
        inflightFlush.current = null
      }
    })()
    inflightFlush.current = job

    return job
  }

  function toActionRequest(action: DocxPlanAction, doc: PmDoc): any | null {
    if (action.action === "replaceRuns") {
      return { op: "replace_paragraph_runs", block_id: blockIdOf(doc, action.docxIndex), runs: action.runs,
        ...(action.style ? { style: action.style } : {}), ...(action.type ? { paragraph_type: action.type } : {}), ...(action.list ? { list: action.list } : {}) }
    }
    if (action.action === "setStyle") return { op: "set_paragraph_style", block_id: blockIdOf(doc, action.docxIndex), style: action.style }
    if (action.action === "setList") return { op: "replace_paragraph_list", block_id: blockIdOf(doc, action.docxIndex), list_kind: action.kind, num_id: action.numId, ilvl: action.ilvl }
    if (action.action === "deleteParagraph") return { op: "delete_paragraph", block_id: blockIdOf(doc, action.docxIndex) }
    if (action.action === "replaceTableCellRuns") return { op: "replace_table_cell_runs", block_id: blockIdOf(doc, action.docxIndex), row: action.row, col: action.col, paras: action.paras.map(p => ({ runs: p.runs })) }
    if (action.action === "tableEdit") return { op: "table_edit", block_id: blockIdOf(doc, action.docxIndex), edit: action.edit }
    if (action.action === "imageSize") return { op: "set_image_size", block_id: blockIdOf(doc, action.docxIndex), width_px: action.widthPx, height_px: action.heightPx }
    return null
  }

  useEffect(() => {
    registerOfficeFlusher(path, flushPlan)
    return () => {
      registerOfficeFlusher(path, undefined)
      if (commitTimer.current) window.clearTimeout(commitTimer.current)
      void flushPlan()
    }
  }, [path])

  // Mount Tiptap once per view; updates afterwards are re-set only when the
  // server view changes (never during composition).
  useEffect(() => {
    if (!host.current || !pmDoc || !view) return
    const docJson = JSON.stringify(pmDoc)
    let editor: Editor | null = null
    try {
      editor = new Editor({
        element: host.current,
        editable,
        extensions: [
          StarterKit.configure({ heading: { levels: [1, 2, 3, 4] }, link: false, undoRedo: { depth: 200 } }),
          TextStyle,
          Color,
          Table.configure({ resizable: false, allowTableNodeSelection: true }),
          TableRow,
          TableCell,
          TableHeader,
          DocxBlockAttrs,
          DocxPlaceholder,
          DocxImage,
        ],
        content: pmDoc as any,
        editorProps: {
          attributes: { class: "docx-prosemirror prose", spellcheck: "false" },
          handleDOMEvents: {
            compositionstart: () => { composing.current = true; setStatus("输入法组合中…"); return false },
            compositionend: () => {
              composing.current = false
              setStatus("")
              // The transaction for the composed text arrives right after;
              // schedule the diff on the next frame.
              window.setTimeout(() => { if (editorRef.current) onEditorUpdate(editorRef.current) }, 0)
              return false
            },
          },
        },
        onUpdate: ({ editor }) => { if (!composing.current) onEditorUpdate(editor) },
        onSelectionUpdate: ({ editor }) => { updateToolbar(editor); syncSelection(editor) },
      })
    } catch (error) {
      console.error("docx editor mount failed", error)
      setMounted(false)
      return
    }
    editorRef.current = editor
    applied.current = docJson
    setMounted(true)
    setToolbarState(editor)
    return () => {
      editorRef.current = null
      editor.destroy()
    }
  }, [path, view ? 1 : 0])

  // Re-apply the server view when the revision changes (including after
  // commits) without remounting the whole editor.
  useEffect(() => {
    const editor = editorRef.current
    if (!editor || !pmDoc || composing.current) return
    if (dirtyLocal.current || inflightFlush.current || pendingPlan.current || entry.snapshot?.dirty) return
    const docJson = JSON.stringify(pmDoc)
    if (docJson === applied.current) return
    const hadFocus = editor.isFocused
    applied.current = docJson
    editor.commands.setContent(pmDoc as any, { emitUpdate: false })
    if (hadFocus) editor.commands.focus()
  }, [pmDoc])

  useEffect(() => {
    if (editorRef.current && editorRef.current.isEditable !== editable) editorRef.current.setEditable(editable)
  }, [editable])

  function blockIdOf(doc: PmDoc, docxIndex: number): string {
    for (const node of doc.content ?? []) {
      const attrs: any = (node as any).attrs ?? {}
      if (node.type === "table") {
        const first = (node as any).content?.[0]?.content?.[0]?.content?.[0]
        if (first?.attrs?.docxIndex === docxIndex) return first.attrs.blockId
        if (attrs.docxIndex === docxIndex) return attrs.blockId
        continue
      }
      if (attrs.docxIndex === docxIndex) return attrs.blockId
    }
    return `blk-${docxIndex}`
  }

  function onEditorUpdate(editor: Editor) {
    if (!view || composing.current || readOnly) return
    const json = JSON.stringify(editor.getJSON())
    if (json === applied.current) return
    const edited = editor.getJSON() as unknown as PmDoc
    const plan = pmDocToPlan(view, edited)
    if (plan.unsupported.length) {
      // Never revert keystrokes mid-typing; show a quiet notice instead.
      setStatus("部分复杂结构仅支持通过右侧批注让 AI 修改")
      return
    }
    applied.current = json
    if (!plan.actions.length) return
    schedulePlan(plan.actions, edited)
  }

  function setToolbarState(editor: Editor) {
    const color = editor.getAttributes("textStyle").color as string | undefined
    setToolbar({
      bold: editor.isActive("bold"), italic: editor.isActive("italic"),
      underline: editor.isActive("underline"), color: color ?? "#000000",
      heading: editor.isActive("heading") ? (editor.getAttributes("heading").level ?? 1) : 0,
      bullet: editor.isActive("bulletList"), ordered: editor.isActive("orderedList"),
    })
  }

  function updateToolbar(editor: Editor) {
    setToolbarState(editor)
    syncSelection(editor)
  }

  /** Capture the current text selection as a Word range anchor (block id +
   *  UTF-16 offsets + expected_text) for the composer's "交给 AI" tag. */
  function syncSelection(editor: Editor) {
    const { from, to } = editor.state.selection
    if (from === to) return
    const doc = editor.getJSON() as unknown as PmDoc
    const topIndex = editor.state.selection.$from.depth >= 1 ? editor.state.selection.$from.index(0) : 0
    const node = (doc.content ?? [])[topIndex]
    if (!node) return
    if (node.type === "table" || node.type === "docxPlaceholder" || node.type === "docxImage") return
    const text = pmNodeText(node)
    // PM positions inside a top-level node: the node starts at 0 (or after
    // previous node sizes); compute the offset within this block.
    const startPos = blockStart(editor, topIndex)
    const start = Math.max(0, from - startPos)
    const end = Math.max(start, to - startPos)
    if (end <= start || end > text.length) return
    const attrs: any = (node as any).attrs ?? {}
    const revision = view?.revision ?? entry.snapshot?.view_revision ?? ""
    const sel: BlockRangeSelection = {
      unit: "text-range", blockId: attrs.blockId, docxIndex: attrs.docxIndex,
      revision, start, end, expectedText: text.slice(start, end), text: text.slice(start, end), paragraphText: text,
    }
    const tag = makeDocxSelectionTag(path, entry, sel)
    // Only update the composer tag if the user already has a docx tag open;
    // the explicit "交给 AI" button pushes it.
    if (selectionTag?.path === path) setSelectionTag(tag)
    selectionRef.current = sel
  }
  const selectionRef = useRef<BlockRangeSelection | null>(null)

  function blockStart(editor: Editor, blockIndex: number): number {
    let pos = 0
    let seen = 0
    const doc = editor.state.doc
    doc.forEach(node => {
      if (seen < blockIndex) pos += node.nodeSize
      seen += 1
    })
    // A top-level node's content starts at pos + 1.
    return pos + 1
  }

  async function undoStep(kind: "last" | "ai") {
    const res = kind === "ai" ? await undoAi(path) : await undoLastChange(path)
    if (!res.ok) setStatus(res.error ?? "无法撤销")
    else {
      setStatus(kind === "ai" ? "已撤销上一步 AI 修改（其他修改保留）" : "已撤销上一步修改（其他修改保留）")
      await refreshDocxView(ws, path)
    }
  }

  function sendSelectionToAi() {
    const sel = selectionRef.current
    if (!sel || !view) return
    if (composing.current) { setStatus("输入法组合中，请先确认输入"); return }
    const current = useDocuments.getState().docs[path]
    if (!current) return
    const tag = makeDocxSelectionTag(path, current, { ...sel, revision: view.revision ?? sel.revision })
    setSelectionTag(tag)
    setStatus("已把选区附加到输入框（不会自动发送）")
  }

  function formatSelection(marks: { bold?: boolean; italic?: boolean; underline?: boolean; color?: string }) {
    const editor = editorRef.current
    if (!editor || readOnly) return
    if (marks.bold !== undefined) editor.chain().focus().toggleBold().run()
    if (marks.italic !== undefined) editor.chain().focus().toggleItalic().run()
    if (marks.underline !== undefined) editor.chain().focus().toggleUnderline().run()
    if (marks.color !== undefined) editor.chain().focus().setColor(marks.color).run()
  }

  function setHeading(level: number) {
    const editor = editorRef.current
    if (!editor || readOnly) return
    if (level === 0) editor.chain().focus().setParagraph().run()
    else editor.chain().focus().toggleHeading({ level: level as 1 | 2 | 3 | 4 }).run()
  }

  function toggleList(kind: "bullet" | "ordered") {
    const editor = editorRef.current
    if (!editor || readOnly) return
    if (kind === "bullet") editor.chain().focus().toggleBulletList().run()
    else editor.chain().focus().toggleOrderedList().run()
  }

  function tableOp(edit: "insert_row" | "delete_row" | "insert_column" | "delete_column") {
    const editor = editorRef.current
    if (!editor || readOnly) return
    const active = editor.isActive("table")
    if (!active) { setStatus("请先把光标放到表格中"); return }
    if (edit === "insert_row") editor.chain().focus().addRowAfter().run()
    else if (edit === "delete_row") editor.chain().focus().deleteRow().run()
    else if (edit === "insert_column") editor.chain().focus().addColumnAfter().run()
    else editor.chain().focus().deleteColumn().run()
  }

  if (!view && entry.docxViewError) {
    return <p className="hint">Word 视图加载失败：{entry.docxViewError}（已回退到兼容编辑器）</p>
  }
  if (!view || !pmDoc || !mounted) {
    return <p className="hint">{!mounted ? "连续编辑器加载失败，已回退到兼容编辑器。" : "正在读取 Word 文档结构…"}</p>
  }
  const sections = view.sections
  const page = sections?.page
  const approx = page ? { width: "100%", maxWidth: (page.widthTwips ?? 11906) / 15, minHeight: 680, margin: [(page.marginTopTwips ?? 1440)/15, (page.marginRightTwips ?? 1800)/15, (page.marginBottomTwips ?? 1440)/15, (page.marginLeftTwips ?? 1800)/15] } : null
  return <div className="docx-continuous">
    <div className="docx-continuous-bar" role="toolbar" aria-label="Word 格式工具栏">
      <label className="inline-field">样式
        <select aria-label="段落样式" disabled={readOnly} value={toolbar.heading}
          onChange={event => setHeading(Number(event.target.value))}>
          <option value={0}>正文</option><option value={1}>标题 1</option><option value={2}>标题 2</option><option value={3}>标题 3</option>
        </select>
      </label>
      <button type="button" aria-pressed={toolbar.bold} disabled={readOnly} onClick={() => formatSelection({ bold: true })}><b>B</b></button>
      <button type="button" aria-pressed={toolbar.italic} disabled={readOnly} onClick={() => formatSelection({ italic: true })}><i>I</i></button>
      <button type="button" aria-pressed={toolbar.underline} disabled={readOnly} onClick={() => formatSelection({ underline: true })}><u>U</u></button>
      <label className="inline-field">颜色
        <input type="color" aria-label="文字颜色" disabled={readOnly} value={/^#[0-9a-f]{6}$/i.test(toolbar.color) ? toolbar.color : "#000000"}
          onChange={event => formatSelection({ color: event.target.value })}/>
      </label>
      <button type="button" aria-pressed={toolbar.bullet} disabled={readOnly} onClick={() => toggleList("bullet")}>• 列表</button>
      <button type="button" aria-pressed={toolbar.ordered} disabled={readOnly} onClick={() => toggleList("ordered")}>1. 编号</button>
      <button type="button" disabled={readOnly} onClick={() => tableOp("insert_row")}>表格加行</button>
      <button type="button" disabled={readOnly} onClick={() => tableOp("delete_row")}>表格删行</button>
      <button type="button" disabled={readOnly} onClick={() => tableOp("insert_column")}>表格加列</button>
      <button type="button" disabled={readOnly} onClick={() => tableOp("delete_column")}>表格删列</button>
      <span className="grow"/>
      <button type="button" disabled={readOnly} title="把选中的文字作为批注引用到对话" onClick={sendSelectionToAi}>选区给 AI</button>
      <button type="button" title="撤销上一步已同步的修改" onClick={() => void undoStep("last")}>撤销</button>
    </div>
    {selectionTag?.path === path && <div className="docx-selection-chip" aria-label="Word 选区">
      <span>选区 {selectionTag.blockId} [{selectionTag.start}..{selectionTag.end}]：{selectionTag.preview || "（空）"}</span>
      <button type="button" title="移除选区引用" onClick={() => setSelectionTag(undefined)}>×</button>
    </div>}
    {status && <p className="hint-inline docx-status" role="status">{status}</p>}
    {sections?.protection?.password && <div className="bar read-only-bar"><span>文档带有编辑保护/修改密码，连续编辑器只读显示；请在原应用中解除保护。</span></div>}
    <div className="docx-paper" style={approx ? { width: approx.width, minHeight: approx.minHeight, padding: `${approx.margin[0]}px ${approx.margin[1]}px ${approx.margin[2]}px ${approx.margin[3]}px` } : undefined}>
      <div ref={host} className="docx-continuous-host"/>
    </div>
  </div>
}
