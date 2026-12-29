import { create } from "zustand"
import {
  DocumentError,
  type DocumentBlock,
  type DocumentCellValue,
  type DocumentConflict,
  type DocumentFormat,
  type DocumentOp,
  type DocumentSheet,
  type DocumentSnapshot,
  type DraftSummary,
  type Workspace,
  type WorkspaceEvent,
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
  | { kind: "set_shape_text"; slide: number; shape?: string; shape_id?: number; text: string }

export type PendingRichOp = {
  /** Stable UI key: one pending op per field/cell/cell-group. */
  key: string
  op: RichOp
  /** Draft cleared on success only if it still holds this value. */
  draftKey?: string
  draftValue?: string
}

export type CellInputType = "auto" | "string" | "number" | "boolean"
export type CellInputMode = "value" | "formula"

export type DocEntry = {
  ws: Workspace
  path: string
  docId?: string
  format?: DocumentFormat
  snapshot?: DocumentSnapshot
  text?: string
  /** Legacy Office block edits keyed by numeric block id (pptx fallback / compat). */
  edits: Record<number, string>
  /** DOCX paragraph text drafts keyed by stable block_id (safe across structural ops). */
  docEdits: Record<string, string>
  /** Semantic ops waiting for the debounced serial queue. */
  pendingOps: PendingRichOp[]
  /** Rich-editor field drafts (per-document, survive tab/sheet/slide switches). */
  drafts: Record<string, string>
  fieldErrors: Record<string, string>
  cellTypes: Record<string, CellInputType>
  cellModes: Record<string, CellInputMode>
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

export function blockText(snapshot: DocumentSnapshot | undefined, id: number): string {
  return snapshot?.blocks?.find(block => block.id === id)?.text ?? ""
}

export function displayBlocks(entry: DocEntry | undefined): DocumentBlock[] {
  if (!entry?.snapshot?.blocks) return []
  return entry.snapshot.blocks.map(block => ({
    ...block,
    text: (block.block_id !== undefined ? entry.docEdits[block.block_id] : undefined) ?? entry.edits[block.id] ?? block.text,
  }))
}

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
      default: return detail || `请求失败（${error.status}）`
    }
  }
  return error instanceof Error ? error.message : String(error)
}

function isSemanticRejection(error: unknown): boolean {
  if (!(error instanceof DocumentError)) return false
  return ["invalid_input", "unsupported", "read_only", "unsupported_format", "too_large", "not_found", "exists"].includes(error.code ?? "")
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
  if (entry.pendingOps.length) return true
  if (Object.entries(entry.edits).some(([id, text]) => text !== blockText(entry.snapshot, Number(id)))) return true
  return Object.entries(entry.docEdits).some(([blockId, text]) => {
    const block = entry.snapshot?.blocks?.find(item => item.block_id === blockId)
    return block !== undefined && text !== block.text
  })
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

export function docStatus(entry: DocEntry | undefined): "clean" | "dirty" | "saving" | "conflict" | "error" | "saved" {
  if (!entry) return "clean"
  if (entry.saving) return "saving"
  if (entry.conflict) return "conflict"
  if (entry.error) return "error"
  if (entry.dirty) return "dirty"
  return entry.lastSavedAt ? "saved" : "clean"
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
    edits: {},
    docEdits: {},
    pendingOps: [],
    drafts: {},
    fieldErrors: {},
    cellTypes: {},
    cellModes: {},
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
    edits: {},
    docEdits: {},
    pendingOps: [],
    drafts: {},
    fieldErrors: {},
    cellTypes: {},
    cellModes: {},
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

export function releaseLease(path: string) {
  clearTimer(path, "lease")
  const entry = useDocuments.getState().docs[path]
  if (entry?.docId) {
    void entry.ws.leaseDocument(entry.docId, clientId(), "release").catch(() => undefined)
  }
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
  return useDocuments.getState().docs[path] ?? entry
}

export function requestEdit(path: string) {
  patchEntry(path, { editRequested: true })
}

export function clearEditRequested(path: string) {
  patchEntry(path, { editRequested: false })
}

function touch(path: string) {
  scheduleApply(path)
  scheduleAutoSave(path)
}

export function editText(ws: Workspace, path: string, text: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  if (entry.readOnly) return
  patchEntry(path, { text, error: "" })
  touch(path)
}

export function editOfficeBlock(ws: Workspace, path: string, id: number, text: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry || entry.readOnly) return
  const edits = { ...entry.edits }
  if (text === blockText(entry.snapshot, id)) delete edits[id]
  else edits[id] = text
  patchEntry(path, { edits, error: "" })
  touch(path)
}

/** Edit a DOCX paragraph's text by stable block_id (sent as replace_office_blocks). */
export function editDocParagraph(ws: Workspace, path: string, blockId: string, text: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry || entry.readOnly) return
  const docEdits = { ...entry.docEdits }
  const block = entry.snapshot?.blocks?.find(item => item.block_id === blockId)
  if (text === (block?.text ?? "")) delete docEdits[blockId]
  else docEdits[blockId] = text
  patchEntry(path, { docEdits, error: "", fieldErrors: omitKey(entry.fieldErrors, "docx:text:" + blockId) })
  touch(path)
}

// ---------- rich editor staging (semantic ops + drafts) ----------

export function setRichDraft(path: string, draftKey: string, value: string | null) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  const drafts = value === null ? omitKey(entry.drafts, draftKey) : { ...entry.drafts, [draftKey]: value }
  patchEntry(path, { drafts })
}

export function setRichMeta(path: string, meta: {
  cellTypes?: Record<string, CellInputType>
  cellModes?: Record<string, CellInputMode>
}) {
  patchEntry(path, meta)
}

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

/** Client-side validation failed: keep the draft, drop the op, show the reason. */
export function rejectRichEdit(
  path: string,
  key: string,
  draftKey: string | null,
  draftValue: string | null,
  message: string,
) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  const drafts = draftKey === null || draftValue === null
    ? entry.drafts
    : { ...entry.drafts, [draftKey]: draftValue }
  patchEntry(path, {
    drafts,
    pendingOps: entry.pendingOps.filter(item => item.key !== key),
    fieldErrors: { ...entry.fieldErrors, [key]: message },
  })
}

/** Remove pending op / draft / field error when input returns to the snapshot value. */
export function clearRichEdit(path: string, key: string, draftKey?: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  patchEntry(path, {
    pendingOps: entry.pendingOps.filter(item => item.key !== key),
    drafts: draftKey ? omitKey(entry.drafts, draftKey) : entry.drafts,
    fieldErrors: omitKey(entry.fieldErrors, key),
  })
}

export function clearFieldError(path: string, key: string) {
  const entry = useDocuments.getState().docs[path]
  if (!entry) return
  patchEntry(path, { fieldErrors: omitKey(entry.fieldErrors, key) })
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

export function invalidateAutoSave(path: string) {
  clearTimer(path, "save")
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
      base_revision: "",
      actor: { type: "user" as const },
    } as DocumentOp
    try {
      const next = await ws.applyOps(docId, [op], clientId())
      const now = useDocuments.getState().docs[path]
      if (!now) return undefined
      let pendingOps = now.pendingOps
      let drafts = now.drafts
      if (now.pendingOps.includes(pending)) {
        pendingOps = now.pendingOps.filter(item => item !== pending)
        if (pending.draftKey !== undefined && pending.draftValue !== undefined && drafts[pending.draftKey] === pending.draftValue) {
          drafts = omitKey(drafts, pending.draftKey)
        }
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
  // 2. Text / legacy block text edits.
  const entry = useDocuments.getState().docs[path]
  if (!entry?.snapshot) return entry
  const snapshot = entry.snapshot
  const format = entry.format ?? snapshot.format
  let op: DocumentOp | undefined
  let sentEdits: { id: number; text: string }[] = []
  let sentDocEdits: [string, string][] = []
  if (format === "text") {
    const text = entry.text ?? ""
    if (text === (snapshot.text ?? "")) return entry
    op = {
      op_id: crypto.randomUUID(),
      base_revision: snapshot.view_revision,
      actor: { type: "user" },
      kind: "replace_text",
      text,
    }
  } else {
    const edits = Object.entries(entry.edits)
      .filter(([id, text]) => text !== blockText(snapshot, Number(id)))
      .map(([id, text]) => ({ id: Number(id), text }))
    let docEdits = entry.docEdits
    const missingErrors: Record<string, string> = {}
    if (format === "docx") {
      for (const [blockId, text] of Object.entries(entry.docEdits)) {
        const block = snapshot.blocks?.find(item => item.block_id === blockId)
        if (!block) {
          docEdits = omitKey(docEdits, blockId)
          missingErrors["docx:text:" + blockId] = "段落已不存在或标识已变化，请重新加载后再编辑"
          continue
        }
        if (text !== block.text) {
          edits.push({ id: block.id, text })
          sentDocEdits.push([blockId, text])
        }
      }
    }
    if (Object.keys(missingErrors).length) {
      patchEntry(path, { docEdits, fieldErrors: { ...entry.fieldErrors, ...missingErrors } })
    }
    if (!edits.length) return useDocuments.getState().docs[path]
    sentEdits = edits
    op = {
      op_id: crypto.randomUUID(),
      base_revision: snapshot.view_revision,
      actor: { type: "user" },
      kind: "replace_office_blocks",
      edits,
    }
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
    if (next.format === "text") {
      changes.text = current.text
    } else {
      const remaining: Record<number, string> = {}
      const sent = new Map<number, string>()
      for (const edit of sentEdits) sent.set(edit.id, edit.text)
      for (const [id, value] of Object.entries(current.edits)) {
        const idn = Number(id)
        if (sent.get(idn) === value) {
          if (value !== blockText(next, idn)) remaining[idn] = value
        } else {
          remaining[idn] = value
        }
      }
      changes.edits = remaining
      if (sentDocEdits.length) {
        const docEdits = { ...current.docEdits }
        for (const [blockId, value] of sentDocEdits) {
          if (docEdits[blockId] === value) delete docEdits[blockId]
        }
        changes.docEdits = docEdits
      }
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
  const message = errorMessage(error)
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
    patchEntry(path, { saving: false, autoRetry: 0, error: "" })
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
    } else {
      const remaining: Record<number, string> = {}
      for (const [id, value] of Object.entries(latest?.edits ?? {})) {
        const idn = Number(id)
        if (value !== blockText(snapshot, idn)) remaining[idn] = value
      }
      changes.edits = remaining
      const docEdits: Record<string, string> = {}
      for (const [blockId, value] of Object.entries(latest?.docEdits ?? {})) {
        const block = snapshot.blocks?.find(item => item.block_id === blockId)
        if (block && value !== block.text) docEdits[blockId] = value
      }
      changes.docEdits = docEdits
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
  return enqueue(path, () => saveInternal(path, true, false))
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
export const CONFLICT_TEXT = "磁盘文件已更新，请重新加载后再保存"
