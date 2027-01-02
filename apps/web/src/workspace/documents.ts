import { create } from "zustand"
import {
  DocumentError, type DocumentCellEdit,
  type DocumentCellValue,
  type DocumentParagraph,
  type PptDiagnosis,
  type DocumentConflict,
  type DocumentFormat,
  type DocumentOp,
  type DocumentSelection,
  type DocumentSheet,
  type DocumentCommit,
  type DocumentInspect,
  type DocumentPrepared,
  type DocumentSnapshot,
  type DocumentTxnRequest,
  type DocxView,
  type DraftSummary, type OfficeRollbackOutcome, type WriteBackend,
  type Workspace,
  type WorkspaceEvent,
  type XlsxWorkbookView
} from "@harness/sdk"
import { setLeaveHandler, usePanel } from "./state"

export const TEXT_AUTOSAVE_MS = 600
export const OFFICE_AUTOSAVE_MS = 1200
export const APPLY_DEBOUNCE_MS = 250
export const AUTO_RETRY_MS = 2000
export const LEASE_HEARTBEAT_MS = 10_000
export const TEXT_AUTOSAVE_MAX_BYTES = 2 * 1024 * 1024
export const OFFICE_AUTOSAVE_MAX_BYTES = 8 * 1024 * 1024

const CLIENT_KEY = "harness.document.client_id"

/** One id per window/tab; survives reloads via sessionStorage. */
export function clientId(): string {
  try {
    let id = window.sessionStorage.getItem(CLIENT_KEY)
    if (!id) {
      id = crypto.randomUUID()
      window.sessionStorage.setItem(CLIENT_KEY, id)
    }
    return id
  } catch {
    return "window"
  }
}

/** Semantic P4a Office op staged from the rich editor (no op_id until sent). */
export type RichOp =
  | { kind: "set_cell"; sheet: DocumentSheet; cell: string; value: DocumentCellValue }
  | { kind: "set_formula"; sheet: DocumentSheet; cell: string; formula: string }
  | { kind: "insert_paragraph"; after_block_id?: string; before_block_id?: string; text: string; style?: string }
  | { kind: "delete_paragraph"; block_id: string }
  | { kind: "set_paragraph_style"; block_id: string; style: string }
  | { kind: "set_run_format"; block_id: string; bold?: boolean; italic?: boolean; underline?: boolean; color?: string }
  | { kind: "set_table_cell"; table: number; row: number; col: number; text: string }
  | { kind: "set_shape_bounds"; slide: number; shape_id: number; x: number; y: number; cx: number; cy: number }
  | { kind: "set_shape_text"; slide: number; shape?: string; shape_id?: number; creation_id?: string; text: string }
  | { kind: "set_shape_runs"; slide: number; shape?: string; shape_id?: number; creation_id?: string; paragraphs: DocumentParagraph[] }
  | { kind: "set_transform"; slide: number; shape?: string; shape_id?: number; creation_id?: string; x: number; y: number; cx: number; cy: number; rot_deg?: number }
  | { kind: "set_font"; slide: number; shape?: string; shape_id?: number; creation_id?: string; font_size_pt?: number; bold?: boolean; italic?: boolean; underline?: boolean; color?: string; font_family?: string }
  | { kind: "reorder_element"; slide: number; shape?: string; shape_id?: number; creation_id?: string; dir: "front" | "back" | "forward" | "backward" }
  | { kind: "add_element"; slide: number; offset: [number, number, number, number]; element: "textbox" | "rect" | "roundRect" | "ellipse" | "picture"; paragraphs?: DocumentParagraph[]; fill?: string; src?: string }
  | { kind: "duplicate_slide" | "delete_slide" | "add_blank_slide"; slide: number }
  | { kind: "move_slide"; slide: number; to: number }

export type PendingRichOp = {
  /** Stable UI key: one pending op per field/cell/cell-group. */
  key: string
  op: RichOp
  /** Draft cleared on success only if it still holds this value. */
  draftKey?: string
  draftValue?: string
}

export type DocEntry = {
  ws: Workspace
  path: string
  docId?: string
  format?: DocumentFormat
  snapshot?: DocumentSnapshot
  text?: string
  /** Semantic ops waiting for the debounced serial queue. */
  pendingOps: PendingRichOp[]
  /** Rich-editor field drafts (per-document, survive tab/sheet/slide switches). */
  drafts: Record<string, string>
  fieldErrors: Record<string, string>
  dirty: boolean
  saving: boolean
  conflict: DocumentConflict | null
  error: string
  notice: string
  readOnly: boolean
  composing: boolean
  editing: boolean
  editRequested: boolean
  loaded: boolean
  autoRetry: number
  lastSavedAt?: number
  /** Shared capability / pending-candidate / history view from /documents/inspect. */
  inspect?: DocumentInspect
  /** Version-bound PPTX diagnosis (with the revision it was computed for). */
  diagnosis?: PptDiagnosis
  diagnosisKey?: string
  diagnosisError?: string
  /** P3 XLSX: read-only workbook view bound to the revision it was read at. */
  xlsxView?: XlsxWorkbookView
  xlsxViewRevision?: string
  xlsxViewError?: string
  /** P3 XLSX: last committed transaction (cell diff + formula states). */
  lastCommit?: DocumentCommit
  /** P4 DOCX: read-only Word view bound to the revision it was read at. */
  docxView?: DocxView
  docxViewRevision?: string
  docxViewError?: string
}

type DocStore = {
  docs: Record<string, DocEntry>
  drafts: DraftSummary[]
  autoSave: boolean
  setAutoSave: (on: boolean) => void
}

function initialAutoSave(): boolean {
  try {
    return window.localStorage.getItem("harness.documents.autosave") !== "off"
  } catch {
    return true
  }
}

export const useDocuments = create<DocStore>(set => ({
  docs: {},
  drafts: [],
  autoSave: initialAutoSave(),
  setAutoSave(on) {
    try {
      window.localStorage.setItem("harness.documents.autosave", on ? "on" : "off")
    } catch { /* private mode */ }
    set({ autoSave: on })
    if (on) {
      for (const path of Object.keys(useDocuments.getState().docs)) scheduleAutoSave(path)
    } else {
      for (const path of Object.keys(useDocuments.getState().docs)) clearTimer(path, "save")
    }
  },
}))

/** Human-readable Chinese message for a DocumentError code from /documents routes. */
export function describeDocumentError(error: unknown): string {
  if (error instanceof DocumentError) {
    const detail = error.message || ""
    switch (error.code) {
      case "invalid_input": return detail ? `校验失败：${detail}` : "校验失败：输入无效"
      case "read_only": return detail ? `只读：${detail}` : "只读：文档或工作表不可修改"
      case "unsupported_format": return detail ? `只读格式：${detail}` : "只读格式：不支持编辑此文件格式"
      case "unsupported": return detail ? `当前文档结构不支持此操作：${detail}` : "当前文档结构不支持此操作"
      case "too_large": return detail ? `文件过大：${detail}` : "文件过大，无法在侧栏编辑"
      case "not_found": return detail ? `未找到：${detail}` : "文档或目标不存在"
      case "exists": return detail ? `文件已存在：${detail}` : "目标文件已存在"
      case "conflict": return "冲突：磁盘文件已更新，请重新加载或选择覆盖/另存为"
      case "revision_mismatch": return "文档版本已变化，请重新加载后再试"
      case "lease_conflict": return "文档正由另一个窗口编辑（只读）"
      case "unsaved_changes": return detail ? `有未保存的修改：${detail}` : "文档有未保存的修改"
      case "scope_out_of_range": return detail ? `超出选区范围：${detail}` : "操作超出选区范围"
      case "candidate_expired": return detail ? `候选已过期：${detail}` : "候选已过期，请重新生成"
      case "input_rejected": return detail ? `输入被拒绝：${detail}` : "输入被拒绝"
      default: return detail || `请求失败（${error.status}）`
    }
  }
  return error instanceof Error ? error.message : String(error)
}

function isSemanticRejection(error: unknown): boolean {
  if (!(error instanceof DocumentError)) return false
  return ["invalid_input", "unsupported", "read_only", "unsupported_format", "too_large", "not_found", "exists", "input_rejected", "scope_out_of_range", "candidate_expired"].includes(error.code ?? "")
}

function omitKey<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record
  const next = { ...record }
  delete next[key]
  return next
}

function hasPendingWork(entry: DocEntry): boolean {
  if (!entry.snapshot) return false
  if ((entry.format ?? entry.snapshot.format) === "text") {
    return (entry.text ?? "") !== (entry.snapshot.text ?? "")
  }
  return entry.pendingOps.length > 0
}

export function hasLocalChanges(entry: DocEntry): boolean {
  if (!entry.snapshot) return false
  if ((entry.format ?? entry.snapshot.format) === "text") {
    return (entry.text ?? "") !== (entry.snapshot.text ?? "")
  }
  // Drafts remaining without a pending op are validation/backend failures that
  // must block saving the stale server view.
  return hasPendingWork(entry) || Object.keys(entry.drafts).length > 0
}

export function needsSave(entry: DocEntry | undefined): boolean {
  return !!entry && (hasLocalChanges(entry) || !!entry.snapshot?.dirty)
}

function recompute(entry: DocEntry): DocEntry {
  const pending = hasLocalChanges(entry)
  const serverDirty = !!entry.snapshot?.dirty
  const conflict = entry.conflict ?? entry.snapshot?.conflict ?? null
  return {
    ...entry,
    conflict,
    dirty: pending || serverDirty,
    readOnly: entry.readOnly,
  }
}

// ---------- timers and serial per-document queue ----------

type Timers = { apply?: number; save?: number; retry?: number; lease?: number }
const timerMap = new Map<string, Timers>()
const queues = new Map<string, Promise<unknown>>()

function timers(path: string): Timers {
  let slot = timerMap.get(path)
  if (!slot) {
    slot = {}
    timerMap.set(path, slot)
  }
  return slot
}

function clearTimer(path: string, kind: keyof Timers) {
  const slot = timerMap.get(path)
  if (!slot) return
  const id = slot[kind]
  if (id !== undefined) {
    if (kind === "lease") window.clearInterval(id)
    else window.clearTimeout(id)
    delete slot[kind]
  }
}

function clearDocTimers(path: string) {
  for (const kind of ["apply", "save", "retry"] as const) clearTimer(path, kind)
}

function enqueue<T>(path: string, task: () => Promise<T>): Promise<T> {
  const previous = queues.get(path) ?? Promise.resolve()
  const next = previous.catch(() => undefined).then(task)
  queues.set(path, next)
  void next.finally(() => {
    if (queues.get(path) === next) queues.delete(path)
  }).catch(() => undefined)
  return next
}

// ---------- panel dirty derivation / unload protection ----------

let beforeUnloadAttached = false
function beforeUnload(event: BeforeUnloadEvent) {
  event.preventDefault()
}

function syncDirty() {
  const entries = Object.values(useDocuments.getState().docs)
  const dirty = entries.some(entry => entry.dirty)
  if (usePanel.getState().dirty !== dirty) usePanel.setState({ dirty })
  if (dirty && !beforeUnloadAttached) {
    window.addEventListener("beforeunload", beforeUnload)
    beforeUnloadAttached = true
  } else if (!dirty && beforeUnloadAttached) {
    window.removeEventListener("beforeunload", beforeUnload)
    beforeUnloadAttached = false
  }
}

// ---------- file invalidation callback (registered by main.tsx) ----------

let fileWrittenHandler: ((workspaceId: string, path: string) => void) | undefined
export function setFileWrittenHandler(handler: (workspaceId: string, path: string) => void) {
  fileWrittenHandler = handler
}

function notifyWritten(workspaceId: string, path: string) {
  fileWrittenHandler?.(workspaceId, path)
}

// ---------- state patch helpers ----------

function patchEntry(path: string, changes: Partial<DocEntry> | ((entry: DocEntry) => Partial<DocEntry>)): DocEntry | undefined {
  const state = useDocuments.getState()
  const existing = state.docs[path]
  if (!existing) return undefined
  const delta = typeof changes === "function" ? changes(existing) : changes
  const next = recompute({ ...existing, ...delta })
  useDocuments.setState({ docs: { ...state.docs, [path]: next } })
  syncDirty()
  return next
}

function removeEntry(path: string) {
  clearDocTimers(path)
  clearTimer(path, "lease")
  const state = useDocuments.getState()
  if (!state.docs[path]) return
  const next = { ...state.docs }
  delete next[path]
  useDocuments.setState({ docs: next })
  syncDirty()
}

function removeDraftFromList(docId: string | undefined) {
  if (!docId) return
  const state = useDocuments.getState()
  if (!state.drafts.some(draft => draft.doc_id === docId)) return
  useDocuments.setState({ drafts: state.drafts.filter(draft => draft.doc_id !== docId) })
}

function applyFullSnapshot(path: string, snapshot: DocumentSnapshot) {
  return patchEntry(path, {
    docId: snapshot.doc_id,
    format: snapshot.format,
    snapshot,
    text: snapshot.format === "text" ? snapshot.text ?? "" : undefined,
    pendingOps: [],
    drafts: {},
    fieldErrors: {},
    conflict: snapshot.conflict ?? null,
    readOnly: snapshot.read_only,
    error: "",
    saving: false,
    autoRetry: 0,
    loaded: true,
  })
}

function makeEntry(ws: Workspace, path: string, snapshot: DocumentSnapshot, editing = false): DocEntry {
  return recompute({
    ws,
    path,
    docId: snapshot.doc_id,
    format: snapshot.format,
    snapshot,
    text: snapshot.format === "text" ? snapshot.text ?? "" : undefined,
    pendingOps: [],
    drafts: {},
    fieldErrors: {},
    dirty: !!snapshot.dirty,
    saving: false,
    conflict: snapshot.conflict ?? null,
    error: "",
    notice: "",
    readOnly: snapshot.read_only,
    composing: false,
    editing,
    editRequested: false,
    loaded: true,
    autoRetry: 0,
  })
}

function setEntry(entry: DocEntry) {
  const state = useDocuments.getState()
  useDocuments.setState({ docs: { ...state.docs, [entry.path]: recompute(entry) } })
  syncDirty()
}

// ---------- lease heartbeat ----------

function startHeartbeat(path: string) {
  clearTimer(path, "lease")
  timers(path).lease = window.setInterval(() => {
    void renewLease(path)
  }, LEASE_HEARTBEAT_MS)
}

async function renewLease(path: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || entry.readOnly) {
    clearTimer(path, "lease")
    return
  }
  try {
    const snap = await entry.ws.leaseDocument(entry.docId, clientId(), "renew")
    const current = useDocuments.getState().docs[path]
    if (!current) return
    patchEntry(path, {
      snapshot: current.snapshot ? { ...current.snapshot, owner: snap.owner, read_only: false } : current.snapshot,
      readOnly: false,
    })
  } catch (error) {
    const current = useDocuments.getState().docs[path]
    if (!current) return
    if (error instanceof DocumentError && error.code === "lease_conflict") {
      clearTimer(path, "lease")
      patchEntry(path, { readOnly: true, error: "文档正由另一个窗口编辑" })
    }
  }
}

export async function takeover(ws: Workspace, path: string): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path] ?? await openDocument(ws, path, { edit: true })
  if (!entry.docId) return { ok: false, error: "文档未打开" }
  try {
    const snap = await ws.leaseDocument(entry.docId, clientId(), "takeover")
    applyFullSnapshot(path, snap)
    patchEntry(path, { readOnly: false, error: "", editing: true })
    startHeartbeat(path)
    return { ok: true }
  } catch (error) {
    const message = errorMessage(error)
    patchEntry(path, { error: message })
    return { ok: false, error: message }
  }
}

export function endEdit(path: string) {
  clearTimer(path, "lease")
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  patchEntry(path, { editing: false })
  if (entry.docId) {
    void entry.ws.leaseDocument(entry.docId, clientId(), "release").catch(() => undefined)
  }
}

/** Leave Office edit mode cleanly: flush + save any local changes, then close
 *  the server session so the Agent's `office` write guard is not blocked and
 *  disk reflects the saved document for high-fidelity preview. */
const officeFlushers = new Map<string, () => Promise<boolean | void>>()
export function registerOfficeFlusher(path: string, fn: (() => Promise<boolean | void>) | undefined) {
  if (fn) officeFlushers.set(path, fn)
  else officeFlushers.delete(path)
}

export async function finishOfficeEdit(ws: Workspace, path: string): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: true }
  try {
    const flushed = await officeFlushers.get(path)?.()
    if (flushed === false) return { ok: false, error: useDocuments.getState().docs[path]?.error || "部分修改尚未同步，请重试保存" }
  } catch { /* surfaced below */ }
  try {
    await flushApply(path)
  } catch { /* best effort */ }
  const latest = useDocuments.getState().docs[path]
  if (latest?.dirty || latest?.snapshot?.dirty || hasLocalChanges(latest)) {
    const saved = await saveDocument(path)
    if (!saved.ok) return { ok: false, error: saved.error ?? "保存失败，请先处理未保存的修改" }
  }
  try {
    await entry.ws.closeDocument(entry.docId).catch(() => undefined)
    await entry.ws.leaseDocument(entry.docId, clientId(), "release").catch(() => undefined)
  } finally {
    clearDocTimers(path)
    removeEntry(path)
    notifyWritten(ws.id, path)
  }
  return { ok: true }
}

// ---------- open / local edits ----------

export async function openDocument(ws: Workspace, path: string, opts: { edit?: boolean; force?: boolean } = {}): Promise<DocEntry> {
  const existing = useDocuments.getState().docs[path]
  if (existing && existing.ws.id === ws.id && existing.snapshot && !opts.force) {
    if (opts.edit && !existing.editing) patchEntry(path, { editing: true })
    return existing
  }
  const snapshot = await ws.openDocument(path, clientId())
  const entry = makeEntry(ws, path, snapshot, !!opts.edit)
  setEntry(entry)
  return entry
}

export async function beginEdit(ws: Workspace, path: string): Promise<DocEntry> {
  const entry = await openDocument(ws, path, { edit: true })
  patchEntry(path, { editing: true, editRequested: false })
  const current = useDocuments.getState().docs[path] ?? entry
  if (!current.readOnly && current.docId) {
    try {
      const snap = await current.ws.leaseDocument(current.docId, clientId(), "acquire")
      const latest = useDocuments.getState().docs[path]
      if (latest?.snapshot) {
        patchEntry(path, {
          snapshot: { ...latest.snapshot, owner: snap.owner, read_only: snap.read_only },
          readOnly: snap.read_only,
          editing: true,
          error: "",
        })
      }
      startHeartbeat(path)
    } catch (error) {
      if (error instanceof DocumentError && error.code === "lease_conflict") {
        patchEntry(path, { readOnly: true, error: "文档正由另一个窗口编辑" })
      } else {
        patchEntry(path, { error: errorMessage(error) })
      }
    }
  }
  void refreshInspect(path)
  return useDocuments.getState().docs[path] ?? entry
}

export function clearEditRequested(path: string) {
  patchEntry(path, { editRequested: false })
}

function touch(path: string) {
  if (useDocuments.getState().docs[path]?.composing) return
  scheduleApply(path)
  scheduleAutoSave(path)
}

export function editText(path: string, text: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  if (entry.readOnly) return
  patchEntry(path, { text, error: "" })
  touch(path)
}

// ---------- rich editor staging (semantic ops + drafts) ----------

/**
 * Stage (or replace) a semantic op by UI key. The op is flushed by the serial
 * per-document queue; the optional draft is cleared only after server success.
 */
export function stageRichOp(
  path: string,
  key: string,
  op: RichOp,
  options: { draftKey?: string; draftValue?: string } = {},
) {
  const entry = useDocuments.getState().docs[path]
  if (!entry || entry.readOnly) return
  const pending: PendingRichOp = { key, op, draftKey: options.draftKey, draftValue: options.draftValue }
  const index = entry.pendingOps.findIndex(item => item.key === key)
  const pendingOps = index >= 0
    ? entry.pendingOps.map((item, i) => i === index ? pending : item)
    : [...entry.pendingOps, pending]
  const drafts = options.draftKey !== undefined && options.draftValue !== undefined
    ? { ...entry.drafts, [options.draftKey]: options.draftValue }
    : entry.drafts
  patchEntry(path, {
    pendingOps,
    drafts,
    fieldErrors: omitKey(entry.fieldErrors, key),
    error: "",
  })
  touch(path)
}

export function setComposing(path: string, composing: boolean) {
  patchEntry(path, { composing })
  if (composing) {
    clearTimer(path, "apply")
    clearTimer(path, "save")
    clearTimer(path, "retry")
  } else {
    scheduleApply(path)
    scheduleAutoSave(path)
  }
}

function isLarge(entry: DocEntry): boolean {
  const size = entry.snapshot?.size ?? (entry.text ? new TextEncoder().encode(entry.text).length : 0)
  const limit = (entry.format ?? entry.snapshot?.format) === "text" ? TEXT_AUTOSAVE_MAX_BYTES : OFFICE_AUTOSAVE_MAX_BYTES
  return size > limit
}

function scheduleApply(path: string) {
  clearTimer(path, "apply")
  timers(path).apply = window.setTimeout(() => {
    delete timers(path).apply
    void flushApply(path)
  }, APPLY_DEBOUNCE_MS)
}

function scheduleAutoSave(path: string) {
  clearTimer(path, "save")
  const state = useDocuments.getState()
  const entry = state.docs[path]
  if (!entry || !state.autoSave) return
  if (entry.composing || entry.readOnly) return
  if (entry.conflict) return
  if (!entry.snapshot) return
  if (!needsSave(entry)) return
  if (isLarge(entry)) return
  const delay = (entry.format ?? entry.snapshot.format) === "text" ? TEXT_AUTOSAVE_MS : OFFICE_AUTOSAVE_MS
  timers(path).save = window.setTimeout(() => {
    delete timers(path).save
    void autoSave(path)
  }, delay)
}

// ---------- apply / save ----------

export function flushApply(path: string) {
  return enqueue(path, () => flushApplyInternal(path))
}

async function flushApplyInternal(path: string): Promise<DocEntry | undefined> {
  const initial = useDocuments.getState().docs[path]
  if (!initial?.docId || !initial.snapshot) return initial
  if (initial.readOnly) return initial
  const ws = initial.ws
  const docId = initial.docId
  // 1. Semantic P4a ops: one request per op so a bad field cannot block others.
  while (true) {
    const latest = useDocuments.getState().docs[path]
    if (!latest) return undefined
    if (latest.readOnly) return latest
    const pending = latest.pendingOps[0]
    if (!pending) break
    const op = {
      ...pending.op,
      op_id: crypto.randomUUID(),
      base_revision: latest.snapshot?.format === "pptx" ? latest.snapshot.view_revision : "",
      actor: { type: "user" as const },
    } as DocumentOp
    try {
      // A Node-backend session writes through the controlled transaction
      // protocol (shared with the agent) instead of the legacy Rust path.
      const next = latest.snapshot?.backend === "node"
        ? (await ws.documentTransaction(docId, { ops: [op], client_id: clientId() })).snapshot
        : await ws.applyOps(docId, [op], clientId())
      const now = useDocuments.getState().docs[path]
      if (!now) return undefined
      let pendingOps = now.pendingOps
      let drafts = now.drafts
      if (now.pendingOps.includes(pending)) {
        pendingOps = now.pendingOps.filter(item => item !== pending)
        if (pending.draftKey !== undefined && pending.draftValue !== undefined && drafts[pending.draftKey] === pending.draftValue) {
          drafts = omitKey(drafts, pending.draftKey)
        }
      } else if (pending.draftKey !== undefined && pending.draftValue !== undefined && drafts[pending.draftKey] === pending.draftValue) {
        // A press and release that started from a draft (e.g. dragging a draft
        // text shape) leaves the draft value identical to the snapshot: clear
        // it once the operation succeeds, otherwise the shape stays editable.
        drafts = omitKey(drafts, pending.draftKey)
      }
      patchEntry(path, {
        docId: next.doc_id,
        format: next.format,
        snapshot: next,
        conflict: next.conflict ?? null,
        readOnly: next.read_only,
        loaded: true,
        error: "",
        pendingOps,
        drafts,
        fieldErrors: omitKey(now.fieldErrors, pending.key),
      })
    } catch (error) {
      const now = useDocuments.getState().docs[path]
      if (!now) return undefined
      if (isSemanticRejection(error)) {
        const message = describeDocumentError(error)
        const still = now.pendingOps.find(item => item === pending)
        patchEntry(path, {
          pendingOps: still ? now.pendingOps.filter(item => item !== pending) : now.pendingOps,
          fieldErrors: { ...now.fieldErrors, [pending.key]: message },
          error: message,
        })
        continue
      }
      handleDocumentError(path, error, false)
      return useDocuments.getState().docs[path]
    }
  }
  // 2. Plain text edits.
  const entry = useDocuments.getState().docs[path]
  if (!entry?.snapshot) return entry
  const snapshot = entry.snapshot
  const format = entry.format ?? snapshot.format
  if (format !== "text") return entry
  const text = entry.text ?? ""
  if (text === (snapshot.text ?? "")) return entry
  const op: DocumentOp = {
    op_id: crypto.randomUUID(),
    base_revision: snapshot.view_revision,
    actor: { type: "user" },
    kind: "replace_text",
    text,
  }
  try {
    const next = await ws.applyOps(docId, [op], clientId())
    const current = useDocuments.getState().docs[path]
    if (!current) return undefined
    const changes: Partial<DocEntry> = {
      docId: next.doc_id,
      format: next.format,
      snapshot: next,
      conflict: next.conflict ?? null,
      readOnly: next.read_only,
      loaded: true,
      error: "",
    }
    const updated = patchEntry(path, changes)
    if (updated && hasPendingWork(updated)) scheduleApply(path)
    return updated
  } catch (error) {
    handleDocumentError(path, error, false)
    return useDocuments.getState().docs[path]
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function handleDocumentError(path: string, error: unknown, retryAuto: boolean) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  const code = error instanceof DocumentError ? error.code : undefined
  if (code === "conflict") {
    clearTimer(path, "save")
    const conflict = error instanceof DocumentError ? error.conflict ?? null : null
    patchEntry(path, { conflict, error: describeDocumentError(error), saving: false })
    if (conflict && entry.snapshot) {
      patchEntry(path, {
        snapshot: { ...entry.snapshot, conflict, save_state: "conflict" },
        conflict,
      })
    }
    return
  }
  if (code === "lease_conflict") {
    clearTimer(path, "save")
    clearTimer(path, "lease")
    patchEntry(path, { readOnly: true, error: describeDocumentError(error), saving: false })
    return
  }
  if (code === "revision_mismatch") {
    clearTimer(path, "save")
    patchEntry(path, { error: "编辑所基于的版本已变化，请重新加载文档", saving: false })
    return
  }
  patchEntry(path, { error: describeDocumentError(error), saving: false })
  if (retryAuto) {
    const current = useDocuments.getState().docs[path]
    if (!current) return
    const retries = current.autoRetry
    if (retries < 1 && code !== "invalid_input" && code !== "not_found" && code !== "too_large" && code !== "exists") {
      patchEntry(path, { autoRetry: retries + 1 })
      clearTimer(path, "retry")
      timers(path).retry = window.setTimeout(() => {
        delete timers(path).retry
        void autoSave(path)
      }, AUTO_RETRY_MS)
    } else {
      patchEntry(path, { autoRetry: 0 })
    }
  }
}

async function saveInternal(path: string, manual: boolean, retryAuto: boolean): Promise<{ ok: boolean; snapshot?: DocumentSnapshot; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: false, error: "文档未打开" }
  if (entry.readOnly) {
    patchEntry(path, { error: "文档为只读，请先接管编辑权" })
    return { ok: false, error: "文档为只读，请先接管编辑权" }
  }
  if (entry.composing && !manual) {
    scheduleAutoSave(path)
    return { ok: false }
  }
  clearTimer(path, "apply")
  clearTimer(path, "save")
  if (!entry.conflict || manual) {
    if (hasLocalChanges(entry)) {
      await flushApplyInternal(path)
    }
  }
  const current = useDocuments.getState().docs[path]
  if (!current?.docId) return { ok: false, error: "文档未打开" }
  if (hasPendingWork(current)) {
    // Staging the latest edit failed (conflict/lease/revision); do not overwrite disk with stale server view.
    return { ok: false, error: current.error || "无法暂存修改" }
  }
  if (Object.keys(current.drafts).length > 0) {
    const reason = Object.entries(current.fieldErrors).find(([key]) => key in current.drafts)?.[1]
      ?? Object.values(current.fieldErrors)[0]
      ?? current.error
      ?? "存在未通过校验的修改，请修正后再保存"
    patchEntry(path, { error: reason })
    return { ok: false, error: reason }
  }
  if (!current.dirty && !current.snapshot?.dirty && !current.conflict) {
    patchEntry(path, { saving: false, autoRetry: 0, error: "", lastSavedAt: manual ? Date.now() : current.lastSavedAt })
    return { ok: true, snapshot: current.snapshot }
  }
  patchEntry(path, { saving: true, error: "" })
  try {
    const snapshot = await current.ws.saveDocument(current.docId, {
      clientId: clientId(),
      revision: current.snapshot?.view_revision,
    })
    const latest = useDocuments.getState().docs[path]
    const changes: Partial<DocEntry> = {
      docId: snapshot.doc_id,
      format: snapshot.format,
      snapshot,
      saving: false,
      conflict: null,
      error: "",
      notice: "",
      readOnly: snapshot.read_only,
      autoRetry: 0,
      lastSavedAt: Date.now(),
      loaded: true,
    }
    if (snapshot.format === "text") {
      const local = latest?.text
      changes.text = local !== undefined && local !== (snapshot.text ?? "") ? local : snapshot.text ?? ""
    }
    patchEntry(path, changes)
    removeDraftFromList(current.docId)
    notifyWritten(current.ws.id, path)
    const after = useDocuments.getState().docs[path]
    if (after && needsSave(after)) {
      if (hasLocalChanges(after)) scheduleApply(path)
      if (!manual) scheduleAutoSave(path)
    }
    return { ok: true, snapshot }
  } catch (error) {
    handleDocumentError(path, error, retryAuto && !manual)
    patchEntry(path, { saving: false })
    return { ok: false, error: errorMessage(error) }
  }
}

export async function autoSave(path: string): Promise<void> {
  await enqueue(path, async () => {
    const state = useDocuments.getState()
    const entry = state.docs[path]
    if (!state.autoSave || !entry || entry.composing || entry.readOnly || entry.conflict) return
    if (!entry.snapshot || isLarge(entry)) return
    if (!needsSave(entry)) return
    await saveInternal(path, false, true)
  })
}

export function saveDocument(path: string): Promise<{ ok: boolean; snapshot?: DocumentSnapshot; error?: string }> {
  return enqueue(path, async () => {
    // Flush editor-local debounced edits (e.g. Word continuous typing) before saving.
    const flushed = await officeFlushers.get(path)?.()
    if (flushed === false) return { ok: false, error: useDocuments.getState().docs[path]?.error || "修改尚未同步，请重试保存" }
    return saveInternal(path, true, false)
  })
}

// ---------- reload / discard / conflict resolution ----------

export function reloadDocument(path: string): Promise<{ ok: boolean; snapshot?: DocumentSnapshot; error?: string }> {
  return enqueue(path, async () => {
    const entry = useDocuments.getState().docs[path]
    if (!entry?.docId) return { ok: false, error: "文档未打开" }
    clearDocTimers(path)
    patchEntry(path, { saving: true, error: "" })
    try {
      const snapshot = await entry.ws.reloadDocument(entry.docId, clientId())
      applyFullSnapshot(path, snapshot)
      removeDraftFromList(entry.docId)
      notifyWritten(entry.ws.id, path)
      return { ok: true, snapshot }
    } catch (error) {
      handleDocumentError(path, error, false)
      patchEntry(path, { saving: false })
      return { ok: false, error: errorMessage(error) }
    }
  })
}

export function discardDocument(path: string): Promise<{ ok: boolean; error?: string }> {
  return enqueue(path, async () => {
    const entry = useDocuments.getState().docs[path]
    if (!entry) return { ok: true }
    clearDocTimers(path)
    if (!entry.docId) {
      removeEntry(path)
      return { ok: true }
    }
    try {
      await entry.ws.discardDocument(entry.docId, clientId()).catch(() => undefined)
      const snapshot = await entry.ws.reloadDocument(entry.docId, clientId()).catch(() => undefined)
      if (snapshot && "view_revision" in snapshot) applyFullSnapshot(path, snapshot)
      else applyFullSnapshot(path, { ...entry.snapshot!, dirty: false, save_state: "clean", conflict: null, staged_ops: [] })
    } catch (error) {
      handleDocumentError(path, error, false)
      return { ok: false, error: errorMessage(error) }
    }
    removeDraftFromList(entry.docId)
    notifyWritten(entry.ws.id, path)
    return { ok: true }
  })
}

export function resolveConflict(
  path: string,
  action: "reload" | "overwrite" | "save_as",
  target?: string,
): Promise<{ ok: boolean; snapshot?: DocumentSnapshot; conflictCopy?: string; error?: string }> {
  if (action === "reload") return reloadDocument(path)
  return enqueue(path, async () => {
    const entry = useDocuments.getState().docs[path]
    if (!entry?.docId) return { ok: false, error: "文档未打开" }
    clearDocTimers(path)
    if (hasLocalChanges(entry)) {
      await flushApplyInternal(path)
    }
    const current = useDocuments.getState().docs[path]
    if (!current?.docId) return { ok: false, error: "文档未打开" }
    if (hasLocalChanges(current)) {
      return { ok: false, error: current.error || "无法暂存修改" }
    }
    patchEntry(path, { saving: true, error: "" })
    try {
      const snapshot = await current.ws.resolveDocument(current.docId, action, {
        path: action === "save_as" ? target : undefined,
        clientId: clientId(),
      })
      removeDraftFromList(current.docId)
      if (action === "save_as") {
        removeEntry(path)
        const next = makeEntry(current.ws, snapshot.path, snapshot)
        next.editing = false
        next.editRequested = true
        setEntry(next)
        notifyWritten(current.ws.id, snapshot.path)
        return { ok: true, snapshot }
      }
      applyFullSnapshot(path, snapshot)
      if (snapshot.conflict_copy) {
        patchEntry(path, { notice: `已将外部版本备份为 ${snapshot.conflict_copy}` })
      }
      notifyWritten(current.ws.id, path)
      return { ok: true, snapshot, conflictCopy: snapshot.conflict_copy }
    } catch (error) {
      handleDocumentError(path, error, false)
      patchEntry(path, { saving: false })
      return { ok: false, error: errorMessage(error) }
    }
  })
}

// ---------- P1: capability inspect, controlled transactions, AI candidate ----------

export async function refreshInspect(path: string): Promise<DocumentInspect | undefined> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return undefined
  try {
    const inspect = await entry.ws.inspectDocumentSession(entry.docId, clientId())
    // P5: a switch-disabled format is read-only even if the lease is held by
    // this window; reflect the backend reason in the entry so editors disable.
    const switchReason = inspect.switches?.read_only_reason?.message
    const switchReadOnly = !!switchReason
    patchEntry(path, {
      inspect,
      readOnly: entry.readOnly ? true : switchReadOnly,
      ...(switchReadOnly && inspect.switches?.read_only_reason
        ? { snapshot: entry.snapshot ? { ...entry.snapshot, read_only: true, read_only_reason: inspect.switches.read_only_reason, switches: inspect.switches } : entry.snapshot }
        : {}),
    })
    return inspect
  } catch (error) {
    patchEntry(path, { error: describeDocumentError(error) })
    return undefined
  }
}

/** P5: roll this session back to the legacy Rust write backend. */
export async function rollbackDocument(path: string): Promise<{ ok: boolean; outcome?: OfficeRollbackOutcome; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: false, error: "文档未打开" }
  try {
    const outcome = await entry.ws.rollbackDocument(entry.docId, clientId())
    if (outcome.snapshot) {
      applyFullSnapshot(path, outcome.snapshot)
      const current = useDocuments.getState().docs[path]
      if (current?.snapshot) patchEntry(path, { snapshot: { ...current.snapshot }, readOnly: outcome.snapshot.read_only })
    }
    if (outcome.ok && outcome.record?.reopened) {
      patchEntry(path, { error: "", notice: outcome.recovery_hint })
    }
    void refreshInspect(path)
    return { ok: outcome.ok, outcome }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    return { ok: false, error: message }
  }
}

/** P5: format-level rollback (admin/operator action). Disables Node writeback
 *  for the format and rolls back its open sessions to the old Rust writer. */
export async function rollbackFormat(ws: Workspace, format: string): Promise<{ ok: boolean; outcome?: OfficeRollbackOutcome; error?: string }> {
  try {
    const outcome = await ws.rollbackFormat(format, clientId())
    for (const session of outcome.sessions) {
      const doc = Object.values(useDocuments.getState().docs).find(item => item.docId === session.doc_id)
      if (!doc) continue
      if (session.reopened) {
        void refreshInspect(doc.path)
      }
    }
    return { ok: outcome.ok, outcome }
  } catch (error) {
    return { ok: false, error: describeDocumentError(error) }
  }
}

/** Version-bound PPTX diagnosis. The report is cached with the revision it
 *  was computed for; a newer view revision replaces it, and a stale response is
 *  discarded instead of overwriting the current report. */
export async function refreshDiagnosis(path: string, options: { fonts?: string[] } = {}): Promise<PptDiagnosis | undefined> {
  const entry = useDocuments.getState().docs[path]
  const revision = entry?.snapshot?.view_revision
  if (!entry?.docId || !entry.snapshot || entry.format !== "pptx" || !revision) return undefined
  const key = revision + ":" + (options.fonts?.join(",") ?? "")
  try {
    const report = await entry.ws.diagnoseDocument({ docId: entry.docId, path, revision, fonts: options.fonts })
    const now = useDocuments.getState().docs[path]
    // Never let an older report overwrite a newer revision.
    if (!now || now.snapshot?.view_revision !== revision) return undefined
    for (let i = 0; i < 3; i++) {
      const latest = useDocuments.getState().docs[path]
      if (!latest || latest.snapshot?.view_revision !== revision) return undefined
      patchEntry(path, {
        diagnosis: report,
        diagnosisKey: key,
        diagnosisError: report.stale ? "诊断结果已过期（版本已变化）" : "",
      })
      return report
    }
    return report
  } catch (error) {
    patchEntry(path, { diagnosisError: describeDocumentError(error) })
    return undefined
  }
}

/** IME guard: a composition in progress must never be handed to AI. */
export function canSendSelectionToAi(path: string): { ok: boolean; reason?: string } {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return { ok: false, reason: "文档未打开" }
  if (entry.composing) return { ok: false, reason: "输入法组合中，请先确认输入再交给 AI" }
  return { ok: true }
}

function applyCommit(path: string, commit: DocumentCommit) {
  const current = useDocuments.getState().docs[path]
  if (!current) return
  patchEntry(path, {
    snapshot: commit.snapshot,
    conflict: commit.snapshot.conflict ?? null,
    readOnly: commit.snapshot.read_only,
    error: "",
  })
}

export async function acceptCandidate(path: string, opId: string): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || !opId) return { ok: false, error: "没有待确认的候选" }
  try {
    const commit = await entry.ws.commitDocumentCandidate(entry.docId, opId, clientId())
    applyCommit(path, commit)
    void refreshInspect(path)
    return { ok: true }
  } catch (error) {
    patchEntry(path, { error: describeDocumentError(error) })
    void refreshInspect(path)
    return { ok: false, error: describeDocumentError(error) }
  }
}

export async function rejectCandidate(path: string, opId: string): Promise<void> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || !opId) return
  try {
    const inspect = await entry.ws.rejectDocumentCandidate(entry.docId, opId)
    patchEntry(path, { inspect, error: "" })
  } catch (error) {
    patchEntry(path, { error: describeDocumentError(error) })
  }
}

/** Undo the last AI change (creates a new version; refuses after manual edits). */
export async function undoAi(path: string): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: false, error: "文档未打开" }
  try {
    const commit = await entry.ws.undoDocumentAi(entry.docId, clientId())
    applyCommit(path, commit)
    void refreshInspect(path)
    return { ok: true }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    return { ok: false, error: message }
  }
}

/** Silently switch a clean session to the Node rich-write backend so Word
 *  continuous editing and Excel/PPT rich ops work out of the box (no debug
 *  switch bar shown to the user). */
export async function ensureNodeBackend(path: string): Promise<boolean> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return false
  if (entry.inspect?.backend === "node" || entry.snapshot?.backend === "node") return true
  if (entry.inspect && entry.inspect.switches?.node_write_selectable === false) return false
  try {
    await setDocumentBackend(path, "node")
    await refreshInspect(path)
    return useDocuments.getState().docs[path]?.inspect?.backend === "node"
  } catch {
    return false
  }
}

export async function setDocumentBackend(path: string, backend: WriteBackend): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: false, error: "文档未打开" }
  try {
    const snapshot = await entry.ws.setDocumentBackend(entry.docId, backend, clientId())
    patchEntry(path, { snapshot, error: "" })
    void refreshInspect(path)
    return { ok: true }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    return { ok: false, error: message }
  }
}

export async function cancelEdit(path: string): Promise<void> {
  clearDocTimers(path)
  await discardDocument(path)
  endEdit(path)
}

/** Called by the panel when the user confirms leaving/closing a file. */
function leaveFileKey(key: string) {
  if (!key.startsWith("/")) return
  const path = key.slice(1)
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  const docId = entry.docId
  const ws = entry.ws
  clearDocTimers(path)
  clearTimer(path, "lease")
  removeEntry(path)
  if (docId) {
    void ws.discardDocument(docId, clientId()).catch(() => undefined)
      .then(() => ws.closeDocument(docId).catch(() => undefined))
      .then(() => ws.leaseDocument(docId, clientId(), "release").catch(() => undefined))
    removeDraftFromList(docId)
  }
  notifyWritten(ws.id, path)
}
setLeaveHandler(leaveFileKey)

// ---------- recovery drafts ----------

export async function refreshDrafts(ws: Workspace) {
  try {
    const drafts = await ws.drafts()
    useDocuments.setState({ drafts })
  } catch { /* drafts API unavailable */ }
}

export async function restoreDraft(ws: Workspace, docId: string): Promise<{ ok: boolean; snapshot?: DocumentSnapshot; error?: string }> {
  try {
    const snapshot = await ws.restoreDocument(docId, clientId())
    removeDraftFromList(docId)
    const existing = useDocuments.getState().docs[snapshot.path]
    const next = makeEntry(ws, snapshot.path, snapshot, existing?.editing ?? false)
    next.editRequested = true
    next.dirty = true
    if (existing?.editing) next.editing = true
    setEntry(next)
    notifyWritten(ws.id, snapshot.path)
    return { ok: true, snapshot }
  } catch (error) {
    return { ok: false, error: errorMessage(error) }
  }
}

export async function discardRecoverableDraft(ws: Workspace, docId: string): Promise<boolean> {
  try {
    await ws.discardDocument(docId, clientId())
  } catch { /* already gone */ }
  removeDraftFromList(docId)
  return true
}

// ---------- SSE events ----------

function findEntry(ws: Workspace, docId?: string, path?: string): DocEntry | undefined {
  const entries = Object.values(useDocuments.getState().docs)
  if (docId) {
    const byId = entries.find(entry => entry.docId === docId && entry.ws.id === ws.id)
    if (byId) return byId
  }
  if (path) return entries.find(entry => entry.path === path && entry.ws.id === ws.id)
  return undefined
}

export function isEditingPath(workspaceId: string, path: string): boolean {
  const entry = useDocuments.getState().docs[path]
  if (!entry || entry.ws.id !== workspaceId) return false
  return entry.editing || entry.dirty || !!entry.conflict
}

export async function refreshSnapshot(ws: Workspace, path: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return
  try {
    const snapshot = await ws.openDocument(path, clientId())
    const current = useDocuments.getState().docs[path]
    if (!current) return
    if (hasLocalChanges(current) || current.conflict) {
      patchEntry(path, {
        snapshot: current.snapshot ? { ...snapshot, text: current.snapshot.text, blocks: current.snapshot.blocks } : snapshot,
        conflict: snapshot.conflict ?? current.conflict,
        readOnly: snapshot.read_only,
      })
    } else {
      applyFullSnapshot(path, snapshot)
    }
  } catch { /* file vanished or session closed */ }
}

export function handleWorkspaceEvent(ws: Workspace, event: WorkspaceEvent) {
  const mine = clientId()
  if (event.type === "workspace.reset") {
    void refreshDrafts(ws)
    for (const path of Object.keys(useDocuments.getState().docs)) {
      void refreshSnapshot(ws, path)
    }
    return
  }
  if (event.type === "workspace.document_changed") {
    if (event.origin === mine) return
    const entry = findEntry(ws, event.doc_id, event.path)
    if (!entry) return
    void refreshSnapshot(ws, entry.path)
    return
  }
  if (event.type === "workspace.document_conflict") {
    const entry = findEntry(ws, event.doc_id, event.path)
    if (!entry) return
    clearTimer(entry.path, "save")
    const conflict: DocumentConflict | null = event.doc_id && event.path && event.disk_revision
      ? {
          doc_id: event.doc_id,
          path: event.path,
          base_revision: entry.snapshot?.disk_revision ?? "",
          disk_revision: event.disk_revision,
        }
      : entry.conflict
    patchEntry(entry.path, {
      conflict,
      error: "磁盘文件已更新，请重新加载后再保存",
    })
    if (entry.snapshot && conflict) {
      patchEntry(entry.path, {
        snapshot: { ...entry.snapshot, conflict, save_state: "conflict" },
        conflict,
      })
    }
    void refreshSnapshot(ws, entry.path)
  }
}

/** The conflict message shown next to the editor (kept compatible with old UI text). */
export const EXTERNAL_CHANGE_TEXT = "文件已被其他程序修改"

// ---------- P3 Excel: view, region transactions, undo ----------

/** Read-only workbook view for the Excel grid, bound to a view revision. */
export async function refreshXlsxView(ws: Workspace, path: string): Promise<XlsxWorkbookView | undefined> {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return undefined
  const revision = entry.snapshot?.view_revision
  try {
    const view = await ws.xlsxView({ docId: entry.docId, path, revision })
    if (view.stale) return undefined
    // A newer revision replaced the one we asked for: never show this view.
    const now = useDocuments.getState().docs[path]
    if (now?.snapshot?.view_revision !== revision) return undefined
    patchEntry(path, { xlsxView: view, xlsxViewRevision: revision ?? "" })
    return view
  } catch (error) {
    patchEntry(path, { xlsxViewError: describeDocumentError(error) })
    return undefined
  }
}

/** Run one cell-edit batch as a single version through the session's write
 *  backend (restricted Node xlsx-gateway for XLSX). The batch is one
 *  transaction: any precheck/validation/engine failure leaves the view
 *  untouched (no partial success). */
/** Selection scope for a region batch (sheet + bounding A1 range). The
 *  server re-validates every edited cell against it. */
function selectionForEdits(sheet: DocumentSheet, edits: DocumentCellEdit[]): DocumentSelection | undefined {
  if (!edits.length) return undefined
  let r1 = Number.MAX_SAFE_INTEGER, c1 = Number.MAX_SAFE_INTEGER
  let r2 = 0, c2 = 0
  for (const edit of edits) {
    const m = /^\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})$/.exec(edit.cell.trim())
    if (!m) return undefined
    let col = 0
    for (const ch of m[1].toUpperCase()) col = col * 26 + ch.charCodeAt(0) - 64
    const row = Number(m[2])
    if (col < 1 || col > 16_384 || row < 1 || row > 1_048_576) return undefined
    r1 = Math.min(r1, row); c1 = Math.min(c1, col)
    r2 = Math.max(r2, row); c2 = Math.max(c2, col)
  }
  const a1 = (row: number, col: number) => {
    let name = ""
    let c = col
    while (c > 0) {
      const rem = (c - 1) % 26
      name = String.fromCharCode(65 + rem) + name
      c = Math.floor((c - 1) / 26)
    }
    return name + row
  }
  const range = r1 === r2 && c1 === c2 ? a1(r1, c1) : `${a1(r1, c1)}:${a1(r2, c2)}`
  return { unit: "range", sheet, range }
}

export async function applyCellBatch(
  path: string,
  sheet: DocumentSheet,
  edits: DocumentCellEdit[],
): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || !entry.snapshot) return { ok: false, error: "文档未打开" }
  if (entry.readOnly) return { ok: false, error: "文档为只读" }
  const base = entry.snapshot.view_revision
  const selection = selectionForEdits(sheet, edits)
  if (!selection) return { ok: false, error: "无效的单元格地址" }
  try {
    const commit = await entry.ws.documentTransaction(entry.docId, {
      client_id: clientId(),
      base_revision: base,
      source: "user",
      selection,
      allowed_ops: ["apply_cells"],
      ops: [{
        op_id: crypto.randomUUID(),
        base_revision: base,
        actor: { type: "user" },
        kind: "apply_cells",
        sheet,
        edits,
      }],
    })
    const current = useDocuments.getState().docs[path]
    if (!current) return { ok: false, error: "文档未打开" }
    patchEntry(path, {
      snapshot: commit.snapshot,
      conflict: commit.snapshot.conflict ?? null,
      readOnly: commit.snapshot.read_only,
      error: "",
      lastCommit: commit,
    })
    void refreshInspect(path)
    scheduleAutoSave(path)
    return { ok: true }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    void refreshInspect(path)
    return { ok: false, error: message }
  }
}

/** Undo the most recent version (a manual region batch or an AI change) as a
 *  new version. Only ever reverts the latest transaction. */
export async function undoLastChange(path: string): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId) return { ok: false, error: "文档未打开" }
  try {
    const commit = await entry.ws.undoLastChange(entry.docId, clientId())
    applyCommit(path, commit)
    void refreshInspect(path)
    return { ok: true }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    return { ok: false, error: message }
  }
}


// ---------- P4 Word: docx view, node transactions, fixed AI actions ----------

/** Read-only Word view for the continuous editor, bound to a view revision. */
export async function refreshDocxView(ws: Workspace, path: string): Promise<DocxView | undefined> {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return undefined
  const revision = entry.snapshot?.view_revision
  try {
    const view = await ws.docxView({ docId: entry.docId, path, revision })
    if (view.stale) return undefined
    const now = useDocuments.getState().docs[path]
    if (now?.snapshot?.view_revision !== revision) return undefined
    patchEntry(path, { docxView: view, docxViewRevision: revision ?? "", docxViewError: undefined })
    return view
  } catch (error) {
    patchEntry(path, { docxViewError: describeDocumentError(error) })
    return undefined
  }
}

/** Selection handed from the Word editor to the conversation composer. */
export type DocxSelectionTag = {
  path: string; docId?: string; revision?: string; blockId: string; docxIndex: number
  start: number; end: number; expectedText: string; preview: string
  /** UI-only context tag id; never auto-sent by itself (only the composer does). */
  tagId?: string
}

export function makeDocxSelectionTag(path: string, entry: Pick<DocEntry, "docId" | "snapshot">, selection: {
  blockId: string; docxIndex: number; revision: string; start: number; end: number; expectedText: string
}): DocxSelectionTag {
  const previewText = selection.expectedText.replace(/\s+/g, " ").trim()
  return {
    path,
    docId: entry.docId,
    revision: selection.revision,
    blockId: selection.blockId,
    docxIndex: selection.docxIndex,
    start: selection.start,
    end: selection.end,
    expectedText: selection.expectedText,
    preview: previewText.length > 80 ? previewText.slice(0, 77) + "…" : previewText,
    tagId: crypto.randomUUID(),
  }
}

/** One DOCX action through the shared prepare and commit protocol. */
export async function applyDocxAction(
  path: string,
  action: DocumentTxnRequest["actions"] extends (infer A)[] | undefined ? A : never,
  options: { selection?: DocumentSelection; expectedDigest?: string; allowedOps?: string[] } = {},
): Promise<{ ok: boolean; error?: string; candidate?: DocumentPrepared["candidate"] }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || !entry.snapshot) return { ok: false, error: "文档未打开" }
  if (entry.readOnly) return { ok: false, error: "文档为只读" }
  const base = entry.snapshot.view_revision
  const request: DocumentTxnRequest = {
    client_id: clientId(),
    base_revision: base,
    source: "user",
    selection: options.selection,
    expected_digest: options.expectedDigest,
    allowed_ops: options.allowedOps,
    actions: [{ ...action, op_id: crypto.randomUUID(), base_revision: base }],
  }
  try {
    const commit = await entry.ws.documentTransaction(entry.docId, request)
    const current = useDocuments.getState().docs[path]
    if (!current) return { ok: false, error: "文档未打开" }
    patchEntry(path, {
      snapshot: commit.snapshot,
      conflict: commit.snapshot.conflict ?? null,
      readOnly: commit.snapshot.read_only,
      error: "",
      lastCommit: commit,
      docxView: undefined,
    })
    void refreshInspect(path)
    void refreshDocxView(entry.ws, path)
    return { ok: true, candidate: commit.result }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    void refreshInspect(path)
    return { ok: false, error: message }
  }
}

/** Commit a batch of DOCX SelectionOp actions as ONE atomic transaction
 *  (used by the continuous Word editor so a pause in typing = one version). */
export async function applyDocxBatch(
  path: string,
  actions: NonNullable<DocumentTxnRequest["actions"]>,
): Promise<{ ok: boolean; error?: string }> {
  const entry = useDocuments.getState().docs[path]
  if (!entry?.docId || !entry.snapshot) return { ok: false, error: "文档未打开" }
  if (entry.readOnly) return { ok: false, error: "文档为只读" }
  if (!actions.length) return { ok: true }
  const base = entry.snapshot.view_revision
  try {
    const commit = await entry.ws.documentTransaction(entry.docId, {
      client_id: clientId(),
      base_revision: base,
      source: "user",
      actions: actions.map((action, i) => ({ ...action, op_id: action.op_id || crypto.randomUUID(), base_revision: i === 0 ? base : "" })),
    } as DocumentTxnRequest)
    const current = useDocuments.getState().docs[path]
    if (!current) return { ok: false, error: "文档未打开" }
    patchEntry(path, {
      snapshot: commit.snapshot,
      conflict: commit.snapshot.conflict ?? null,
      readOnly: commit.snapshot.read_only,
      error: "",
      lastCommit: commit,
    })
    void refreshInspect(path)
    scheduleAutoSave(path)
    return { ok: true }
  } catch (error) {
    const message = describeDocumentError(error)
    patchEntry(path, { error: message })
    void refreshInspect(path)
    return { ok: false, error: message }
  }
}
