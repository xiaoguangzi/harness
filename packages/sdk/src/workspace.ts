export type Entry = { path: string; directory: boolean; size: number; modified: number }
export type Hit = { path: string; directory?: boolean; line?: number; text?: string }
export type Artifact = {
  id: string; path: string; title: string; version: number; size: number
  session_id: string; workspace_id: string; created_at: number; run_id: string; mime_type: string
  /** P5: SHA-256 of the immutable snapshot bytes. */
  sha256?: string
  report_sha256?: string | null
  quality?: Record<string, unknown> | null
  read_only?: boolean
  source_revision?: string | null
  office_verified?: boolean
  proof_read_only?: boolean
}
export type OfficeCapabilityName = "read" | "preview" | "edit" | "writeback" | "audit" | "create"
export type OfficeSwitchState = "enabled" | "disabled" | "trial"
export type OfficeSwitch = {
  format: string; capability: OfficeCapabilityName; state: OfficeSwitchState; label: string
  source: string; reason: string; default_safe: boolean
}
export type OfficeEffectiveSwitches = {
  items: OfficeSwitch[]
  read: boolean; preview: boolean; edit: boolean; writeback: boolean; audit: boolean; create: boolean
  write_backend_default: WriteBackend; backend_reason?: string | null
  node_write_enabled: boolean; node_write_selectable: boolean; node_write_reason?: string | null
  legacy_write_enabled: boolean
  rollback_available: boolean; rollback_reason?: string | null
  trial: boolean
  read_only_reason?: { code: string; message: string } | null
  notes: string[]
}
export type OfficeFormatStatus = {
  schema: string
  node_runtime_available: boolean
  node_runtime_reason?: string | null
  formats: Record<"pptx" | "xlsx" | "docx", OfficeEffectiveSwitches>
  matrix: {
    formats: { format: string; supported: boolean; capabilities: OfficeSwitch[] }[]
    config_file: string; sources: string[]; faults: string[]
  }
  rollbacks: OfficeRollbackRecord[]
  compatibility: Record<string, unknown>
}
export type OfficeRollbackRecord = {
  id: string; timestamp: number; action: string; format: string
  path?: string | null; doc_id?: string | null
  from_backend?: WriteBackend | null; to_backend?: WriteBackend | null
  revision?: string | null; pinned_draft?: string | null; recovery_copy?: string | null
  reopened: boolean; reason: string; refused_active: boolean
}
export type OfficeRollbackOutcome = {
  schema: string; ok: boolean; action: string; format?: string | null
  path?: string | null; doc_id?: string | null; message: string
  sessions: {
    doc_id: string; path: string; backend_before: WriteBackend; backend_after: WriteBackend
    reopened: boolean; refused_active: boolean; pinned_draft?: string | null
    recovery_copy?: string | null; message: string
  }[]
  recovery_copy?: string | null; pinned_draft?: string | null; snapshot?: DocumentSnapshot | null
  record?: OfficeRollbackRecord | null; recovery_hint: string
}
export type TurnFile = { path: string; created: boolean; added: number | null; removed: number | null }
export type TurnChanges = { turn: string; prompt: string; files: TurnFile[] }
export type Changes = {
  tracked: Record<string, "editor" | "agent">; recent: { path: string; kind: string }[]; turns: TurnChanges[]
}
export type Content = { bytes: Uint8Array<ArrayBuffer>; mime: string; revision: string; officeMode?: string }
export type FileRef = { path: string; artifact?: string; image?: string; version?: number }
export type DocumentFormat = "text" | "docx" | "xlsx" | "pptx"
export type DocumentActor = { type: "user" } | { type: "agent"; task?: number; turn?: string }
export type DocumentTableRef = { table: number; row: number; col: number }
export type DocumentBlock = {
  id: number; label: string; text: string; editable: boolean; table?: boolean
  block_id?: string; style?: string; sheet?: string; sheet_index?: number; cell?: string
  sheet_protected?: boolean; font_size_half_points?: number; alignment?: string
  formula?: string; slide?: number; shape?: string; shape_id?: number; bounds_emu?: [number, number, number, number]
  creation_id?: string; group_path?: number[]; table_ref?: DocumentTableRef
  bold?: boolean; italic?: boolean; underline?: boolean; color?: string
}
export type DocumentBounds = { x: number; y: number; cx: number; cy: number }
export type DocumentFontStyle = {
  font_size_pt?: number; bold?: boolean; italic?: boolean; underline?: boolean; color?: string; font_family?: string
}
export type DocumentParagraphRun = {
  text: string; bold?: boolean; italic?: boolean; underline?: boolean; fontSize?: number; fontFamily?: string; color?: string
}
export type DocumentParagraph = { runs: DocumentParagraphRun[]; align?: "left" | "center" | "right" | "justify" }
export type DocumentSheet = string | number
export type DocumentCellValue = string | number | boolean
type DocumentOpBase = { op_id: string; base_revision: string; actor?: DocumentActor; timestamp?: number }
export type DocumentCellStyle = {
  bold?: boolean; italic?: boolean; underline?: boolean; strikethrough?: boolean
  fillColor?: string; fontColor?: string; fontFamily?: string; fontSize?: number
  numberFormat?: string; horizontalAlignment?: "general" | "left" | "center" | "right" | "justify" | "centerContinuous" | "distributed"
  borderTop?: { style: string; color?: string } | null
  borderBottom?: { style: string; color?: string } | null
  borderLeft?: { style: string; color?: string } | null
  borderRight?: { style: string; color?: string } | null
}
/** One cell edit in an `apply_cells` region batch (A1 address, display coords). */
export type DocumentCellEdit = {
  cell: string; value?: DocumentCellValue; formula?: string; blank?: boolean
  style?: DocumentCellStyle; styleReset?: boolean; sheet?: DocumentSheet
}
export type DocumentOp =
  | (DocumentOpBase & { kind: "replace_text"; text: string })
  | (DocumentOpBase & { kind: "replace_office_blocks"; edits: { id: number; text: string }[] })
  | (DocumentOpBase & { kind: "set_cell"; sheet: DocumentSheet; cell: string; value: DocumentCellValue })
  | (DocumentOpBase & { kind: "set_formula"; sheet: DocumentSheet; cell: string; formula: string })
  | (DocumentOpBase & { kind: "apply_cells"; sheet: DocumentSheet; edits: DocumentCellEdit[] })
  | (DocumentOpBase & { kind: "insert_paragraph"; after_block_id?: string; before_block_id?: string; text: string; style?: string })
  | (DocumentOpBase & { kind: "delete_paragraph" | "delete_block"; block_id: string })
  | (DocumentOpBase & { kind: "set_paragraph_style"; block_id: string; style: string })
  | (DocumentOpBase & { kind: "set_run_format"; block_id: string; bold?: boolean; italic?: boolean; underline?: boolean | string; color?: string })
  | (DocumentOpBase & { kind: "set_table_cell"; table: number; row: number; col: number; text: string })
  | (DocumentOpBase & { kind: "set_shape_bounds"; slide: number; shape_id: number; x: number; y: number; cx: number; cy: number })
  | (DocumentOpBase & { kind: "set_shape_text"; slide: number; shape?: string; shape_id?: number; creation_id?: string; text: string })
  | (DocumentOpBase & { kind: "set_shape_runs"; slide: number; shape?: string; shape_id?: number; creation_id?: string; paragraphs: DocumentParagraph[] })
  | (DocumentOpBase & { kind: "set_transform"; slide: number; shape?: string; shape_id?: number; creation_id?: string; x: number; y: number; cx: number; cy: number; rot_deg?: number })
  | (DocumentOpBase & { kind: "set_font"; slide: number; shape?: string; shape_id?: number; creation_id?: string; font_size_pt?: number; bold?: boolean; italic?: boolean; underline?: boolean; color?: string; font_family?: string })
  | (DocumentOpBase & { kind: "reorder_element"; slide: number; shape?: string; shape_id?: number; creation_id?: string; dir: "front" | "back" | "forward" | "backward" })
  | (DocumentOpBase & { kind: "add_element"; slide: number; offset: [number, number, number, number]; element: "textbox" | "rect" | "roundRect" | "ellipse" | "picture"; paragraphs?: DocumentParagraph[]; fill?: string; src?: string })
  | (DocumentOpBase & { kind: "duplicate_slide" | "delete_slide" | "add_blank_slide"; slide: number })
  | (DocumentOpBase & { kind: "move_slide"; slide: number; to: number })
export type DocumentConflict = { doc_id: string; path: string; base_revision: string; disk_revision: string }
export type DocumentSnapshot = {
  doc_id: string; workspace_id: string; path: string; format: DocumentFormat
  disk_revision: string; view_revision: string; dirty: boolean
  save_state: "clean" | "dirty" | "saving" | "conflict"
  staged_ops: DocumentOp[]; owner: { client_id: string; expires_at: number } | null
  conflict: DocumentConflict | null; read_only: boolean
  backend?: "rust" | "node"
  read_only_reason?: { code: string; message: string } | null
  text?: string; blocks?: DocumentBlock[]; conflict_copy?: string; size?: number
  /** P5 effective rollout switches for this session's format/backend. */
  switches?: OfficeEffectiveSwitches | null
}
export type WriteBackend = "rust" | "node"
export type DocumentSelection = {
  unit?: string; block_id?: string; slide?: number; shape?: string; shape_id?: number
  creation_id?: string; group_path?: number[]
  sheet?: DocumentSheet; range?: string
  /** DOCX: block anchor + UTF-16 character range and expected text. */
  start?: number; end?: number; expected_text?: string
}
export type DocumentSelectionOp = {
  op: string; text?: string; shape?: string; shape_id?: number; slide?: number
  creation_id?: string; box?: DocumentBounds; offset?: DocumentBounds; rot_deg?: number
  font?: DocumentFontStyle; dir?: "front" | "back" | "forward" | "backward"
  kind?: "textbox" | "rect" | "roundRect" | "ellipse" | "picture"
  paragraphs?: DocumentParagraph[]; fill?: string; src?: string; to?: number
  sheet?: DocumentSheet; cell?: string; value?: DocumentCellValue; formula?: string
  edits?: DocumentCellEdit[]
  /** DOCX structured actions. */
  block_id?: string; start?: number; end?: number; expected_text?: string
  replacement?: string; style?: string; paragraph_type?: string; runs?: DocumentParagraphRun[]
  into?: string; width_px?: number; height_px?: number
  row?: number; col?: number; table?: number; edit?: string
  list_kind?: "bullet" | "ordered"; num_id?: string; ilvl?: number
  paras?: { runs: DocumentParagraphRun[] }[]
  after?: string; before?: string
  op_id?: string; base_revision?: string
}
export type DocumentTxnRequest = {
  ops?: DocumentOp[]
  actions?: DocumentSelectionOp[]
  base_revision?: string
  selection?: DocumentSelection
  client_id?: string
  source?: string
  backend?: WriteBackend
  expected_digest?: string
  allowed_ops?: string[]
}
export type DocumentAffectedObject = {
  slide?: number; shape?: string; shape_id?: number; creation_id?: string
  before?: string; after?: string; changed: boolean
  before_runs?: { runs?: DocumentParagraphRun[]; font?: DocumentFontStyle }[]
  after_runs?: { runs?: DocumentParagraphRun[]; font?: DocumentFontStyle }[]
  before_box?: [number, number, number, number]; after_box?: [number, number, number, number]
}
export type PptFinding = {
  page: number; code: string; severity: "error" | "warning"
  el?: string; shape_id?: number; origin: "pre_existing" | "introduced" | "current"
  box?: { x: number; y: number; w: number; h: number }
  message: string; suggest?: { op: string; target?: Record<string, unknown>; box?: DocumentBounds; rotDeg?: number }
}
export type PptDiagnosis = {
  schema: string; revision: string; requested_revision: string; disk_revision?: string
  stale: boolean; base_compared?: boolean
  pages: { page: number; part: number; elements: number; findings: PptFinding[] }[]
  structure?: { ok: boolean; issues: { code: string; severity: string; page: number | null; message: string }[]; slide_count: number; presented_count: number; parts: number }
  fonts?: { status: "ok" | "missing" | "unchecked"; checked: boolean; declared: string[]; missing: string[]; note?: string; undeclared?: { page: number; issue: string }[] }
  summary: { errors: number; warnings: number; pre_existing: number; introduced: number; slides?: number }
}
export type XlsxCell = {
  address: string; row: number; col: number; value?: DocumentCellValue | null; type?: string
  formula?: string; formulaType?: string; formulaRef?: string; cached?: DocumentCellValue | null
  display?: string; style?: DocumentCellStyle; styleIndex?: number; styleIndexLabel?: number
}
export type XlsxSheetView = {
  name: string; sheetId: number; part: string; state: string
  cells: Record<string, XlsxCell>
  rows: Record<string, { height?: number; hidden?: boolean }>
  cols: { min: number; max: number; width: number; hidden: boolean }[]
  merges: string[]
  freeze?: { xSplit: number; ySplit: number; topLeftCell?: string; state: string }
  protection?: { sheet: boolean }
  protectedRanges: { sqref: string; name?: string }[]
  validation: string[]
  dimension?: string; features: string[]; maxRow: number; maxCol: number
  truncated?: boolean; loadedRange?: { maxRow: number; maxCol: number }; cellCount?: number
}
export type XlsxWorkbookView = {
  schema: string; revision?: string; disk_revision?: string; base_revision?: string; stale?: boolean
  requested_revision?: string
  model?: {
    schema: string; date1904: boolean; calcMode: string; fullCalcOnLoad: boolean; calcId: number
    sheets: XlsxSheetView[]
    definedNames: { name: string; value: string; localSheetId?: number; hidden: boolean }[]
    externalLinks: string[]; sharedStringsCount: number
  }
  eval?: {
    schema: string; date1904: boolean; calcMode: string; fullCalcOnLoad: boolean
    formulas: Record<string, XlsxFormulaState & { row: number; col: number }>
  }
}
export type DocumentCandidateDiff = {
  parts: { part: string; status: string }[]
  affected: DocumentAffectedObject[]
  changed_entries: number
  unexpected_entries: string[]
}
export type DocumentCandidateSummary = {
  op_id: string; base_revision: string; candidate_revision: string; candidate_digest: string
  expires_at: number; created_at: number; source: string; actor: DocumentActor
  backend: WriteBackend; ops: DocumentOp[]; selection?: DocumentSelection | null
  allowed_ops: string[]; affected: DocumentAffectedObject[]; diff: DocumentCandidateDiff
  scope?: { ok: boolean; reason?: string } | null
  expired: boolean; replay: boolean
  formulas?: Record<string, XlsxFormulaState>
  engine?: {
    touchedEntries?: string[]; removedEntries?: string[]; addedEntries?: string[]
    allowed?: string[]; allowedRemoved?: string[]; allowedAdded?: string[]
    unexpected?: string[]; changed?: { path: string; status: string }[]; gateway?: string
  } | null
  cells?: { sheet: string; cell: string; before: string; after: string; changed: boolean }[]
}
/** XLSX formula trust state: trusted cache (file cache matched), interactive
 *  trial (Harness computed, not yet saved as cache), pending recalculation
 *  (formula not understood by the evaluator), or error. */
export type XlsxFormulaState = {
  state: "trusted" | "interactive" | "pending" | "error"
  formula: string; formulaType?: string; value?: DocumentCellValue; type?: string
  cached?: DocumentCellValue; error?: string; message?: string; staleCache?: boolean
  deps?: { sheet: string; ref: string }[]
}
export type DocxRun = {
  text: string; bold?: boolean; italic?: boolean; underline?: boolean; color?: string
  sizeHalfPoints?: number; link?: { href?: string; rId?: string; anchor?: string }
  commentIds?: string[]; noteRef?: { kind: string; id: string }; textStyle?: string
}
export type DocxList = { kind: "bullet" | "ordered"; numId: string; ilvl: number }
export type DocxTableRichPara = { runs: DocxRun[]; styleId?: string; list?: DocxList }
export type DocxTableCellView = {
  row: number; col: number; text: string; paras: string[]
  rich: DocxTableRichPara[]; colSpan?: number; vMerge?: string; nested?: boolean
  protected?: boolean; hasImages?: boolean
}
export type DocxTable = {
  rows: DocxTableCellView[][]; colWidthsPct?: number[]; colWidthsTwips?: number[]
  tblStyleId?: string; repeatHeaderRows?: Array<boolean | null>; rowCount: number; colCount: number
}
export type DocxBlock = {
  id: string; blockId?: string; type: string; docxIndex: number
  hidden?: boolean; editable?: boolean; protected?: boolean; protectReason?: string
  protectReasons?: string[]; label?: string; previewText?: string
  styleId?: string; level?: number; list?: DocxList; align?: string
  runs?: DocxRun[]; text?: string; bold?: boolean; italic?: boolean; underline?: boolean; color?: string
  font_size_half_points?: number; image?: { dataUrl?: string; widthPx?: number; heightPx?: number; alt?: string; wrap?: string; metafile?: boolean; broken?: boolean }
  table?: DocxTable; bookmarks?: string[]; commentStarts?: string[]; commentEnds?: string[]
  textboxes?: { text: string }[]
}
export type DocxSection = {
  page?: { widthTwips?: number; heightTwips?: number; orientation?: string; marginTopTwips?: number; marginRightTwips?: number; marginBottomTwips?: number; marginLeftTwips?: number; approx?: boolean }
  headerText?: string | null; footerText?: string | null
  headerHasPageNumber?: boolean; footerHasPageNumber?: boolean
  titlePg?: boolean; evenAndOddHeaders?: boolean
  comments?: { id: string; author: string; text: string }[]
  footnotes?: { id: string; text: string }[]; endnotes?: { id: string; text: string }[]
  fields?: { blockId: string; kind?: string; text?: string }[]
  media?: { blockId: string; docxIndex: number; bytes?: number; inTable?: boolean }[]
  hyperlinks?: { blockId: string; href: string; inTable?: boolean }[]
  protection?: { editing?: string | boolean | null; readOnlyRecommended?: boolean; password?: boolean }
  trackRevisions?: boolean; styles?: string[]; headingStyleIds?: Record<string, string>
  listParagraphStyleId?: string | null
  numbering?: { numId: string; abstractNumId: string; startOverrides: Record<string, number>; levels: number }[]
  listStyles?: { styleId: string; name: string; numId: string | null }[]
}
export type DocxView = {
  schema: string; engine?: string; revision?: string; disk_revision?: string
  base_revision?: string; stale?: boolean; blocks: DocxBlock[]; sections?: DocxSection
  extras?: { hasComments?: boolean; hasFootnotes?: boolean; hasRevisions?: boolean; hasFields?: boolean; hasEquations?: boolean; hasContentControls?: boolean; hasAltChunks?: boolean; total?: number }
}
export type DocumentPrepared = {
  candidate: DocumentCandidateSummary; snapshot: DocumentSnapshot; replayed: boolean
}
export type DocumentCommit = {
  snapshot: DocumentSnapshot; result: DocumentCandidateSummary; replayed: boolean
}
export type DocumentEngineStatus = { available: boolean; reason?: string }
export type DocumentHistoryEntry = {
  version: string; parent?: string; op_id?: string; actor?: DocumentActor
  source: string; summary: string; undone: boolean
}
export type DocumentInspect = {
  doc_id: string; path: string; format: DocumentFormat; backend: WriteBackend
  view_revision: string; disk_revision: string
  capabilities: {
    format: DocumentFormat; backend: WriteBackend; allowed_ops: string[]
    unsupported_ops: { op: string; backend: WriteBackend; reason: string }[]
    switches?: OfficeEffectiveSwitches | null
  }
  read_only: boolean
  read_only_reason?: { code: string; message: string } | null
  engine: DocumentEngineStatus
  pending: DocumentCandidateSummary[]
  history: DocumentHistoryEntry[]
  can_undo: boolean; can_redo: boolean
  switches?: OfficeEffectiveSwitches | null
}
export type DraftSummary = {
  doc_id: string; path: string; format: DocumentFormat
  base_revision: string; view_revision: string; updated_at: number
  staged_ops: number; disk_revision: string; disk_changed: boolean
}
export type WorkspaceEvent = {
  type: string; path?: string
  doc_id?: string; view_revision?: string; disk_revision?: string; origin?: string
}
export class DocumentError extends Error {
  readonly status: number
  readonly code?: string
  readonly conflict?: DocumentConflict
  constructor(message: string, status: number, code?: string, conflict?: DocumentConflict) {
    super(message)
    this.name = "DocumentError"
    this.status = status
    this.code = code
    this.conflict = conflict
  }
}

const query = (file: FileRef) => "?" + new URLSearchParams({
  path: file.path, ...(file.artifact ? { artifact: file.artifact, ...(file.image ? { image: file.image } : {}) } : {}),
})
async function checked(url: string, init?: RequestInit) {
  const response = await fetch(url, init)
  if (!response.ok) {
    const message = await response.text()
    let error
    try { error = JSON.parse(message).error } catch { /* plain status */ }
    throw new Error(error || message || response.statusText)
  }
  return response
}
const json = async <T>(url: string, body?: unknown): Promise<T> =>
  (await checked(url, body === undefined ? undefined : {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })).json()

async function documentChecked(url: string, init?: RequestInit) {
  const response = await fetch(url, init)
  if (!response.ok) {
    const text = await response.text()
    let payload: any
    try { payload = JSON.parse(text) } catch { /* plain status */ }
    const conflict = payload?.code === "conflict"
      ? { doc_id: payload.doc_id || "", path: payload.path || "", base_revision: payload.base_revision || "", disk_revision: payload.disk_revision || "" }
      : undefined
    throw new DocumentError(payload?.error || text || response.statusText, response.status, payload?.code, conflict)
  }
  return response
}
const documentJson = async <T>(url: string, body?: unknown): Promise<T> =>
  (await documentChecked(url, body === undefined ? undefined : {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })).json()

export type BrowserState = {
  active?: string
  tabs: { id: string; title: string; url: string; loading: boolean; back: boolean; forward: boolean;
    profile: "temporary" | "workspace" | "persistent"; task?: number; human: boolean; waiting: boolean; error?: string }[]
  downloads: { id: string; path?: string; url: string; status: string }[]
}

export type BackgroundSettings = { background: boolean; keepAwake: "tasks" | "always" | "off"; awake: boolean }
export type NotificationSettings = { enabled: boolean; supported: boolean; permission: "granted" | "denied" | "unknown" | "unsupported" }
export type Appearance = "dark" | "light" | "system"
export type Branch = { name: string; current: boolean; upstream?: string; worktree?: string }
export type BranchState = { branch: string | null; sha: string | null; dirty: boolean }

export const desktop = {
  branch: () => json<BranchState>("/desktop/branch"),
  branches: () => json<Branch[]>("/desktop/branches"),
  switchBranch: (branch: string) => json<BranchState>("/desktop/branch", { branch }),
  open: (action: "new" | "open" | "reopen", newWindow = false) => json("/desktop/" + action + (newWindow ? "?window=new" : ""), {}),
  export: (file: FileRef) => json("/desktop/export" + query(file), {}),
  external: (file: FileRef) => json("/desktop/external" + query(file), {}),
  reveal: (file: FileRef) => json("/desktop/reveal" + query(file), {}),
  terminal: () => json<{ url: string }>("/desktop/terminal", {}),
  background: () => json<BackgroundSettings>("/desktop/background"),
  setBackground: (settings: Omit<BackgroundSettings, "awake">) => json<BackgroundSettings>("/desktop/background", settings),
  notifications: () => json<NotificationSettings>("/desktop/notifications"),
  testNotification: () => json<{ accepted: boolean }>("/desktop/notifications/test", {}),
  setNotifications: (enabled: boolean) => json<NotificationSettings>("/desktop/notifications", { enabled }),
  sidebar: () => json<{ width: number }>("/desktop/sidebar"),
  setSidebar: (width: number) => json<{ width: number }>("/desktop/sidebar", { width }),
  appearance: () => json<{ mode: Appearance }>("/desktop/appearance"),
  setAppearance: (mode: Appearance) => json<{ mode: Appearance }>("/desktop/appearance", { mode }),
  browser: (body: Record<string, unknown>) => json<BrowserState>("/desktop/browser", body),
  layout: (bounds?: {x: number; y: number; width: number; height: number}) => json("/desktop/browser", { action: "layout", bounds }),
}

export class Workspace {
  readonly base: string
  readonly id: string
  constructor(id: string) {
    this.id = id
    this.base = "/api/workspaces/" + id + "/"
  }
  stat = (path: string) => json<Entry>(this.base + "files/stat" + query({ path }))
  list = (path: string) => json<Entry[]>(this.base + "files" + query({ path }))
  search = (text: string) => json<Hit[]>(this.base + "files/search", { query: text })
  move = (from: string, to: string) => json<FileRef>(this.base + "files/move", { from, to })
  publish = (path: string, task?: number, options: { title?: string; revision?: string; report?: unknown; expected_revision?: string } = {}) =>
    json<Artifact>(this.base + "artifacts", { path, task, ...options })
  artifacts = () => json<Artifact[]>(this.base + "artifacts")
  /** P5: verify a published immutable snapshot's digest and bound report digest. */
  verifyArtifact = (id: string) => json<{ id: string; path: string; version: number; sha256: string; digest_ok: boolean; report_sha256?: string | null; report_ok: boolean; read_only: boolean; office_verified: boolean; quality?: unknown }>(this.base + "artifacts/" + encodeURIComponent(id) + "/verify")
  /** P5: save a historical snapshot as a new workspace file (never overwrites the original). */
  saveArtifactAs = (id: string, path: string) => json<{ path: string; revision: string }>(this.base + "artifacts/" + encodeURIComponent(id) + "/save-as", { path })
  changes = (task?: number) => json<Changes>(this.base + "changes" + (task ? "?task=" + task : ""))
  projectChanges = (project: string) => json<{ session: string; task: number; paths: string[] }[]>(
    this.base + "project-changes?project_id=" + encodeURIComponent(project))
  diff = (path: string, task?: number, turn?: string) =>
    json<{ diff: string }>(this.base + "files/diff" + query({ path }) + (task ? "&task=" + task : "") + (turn === undefined ? "" : "&turn=" + encodeURIComponent(turn)))

  async upload(file: File): Promise<FileRef> {
    if (file.size > 32 * 1024 * 1024) throw new Error("文件不能超过 32 MiB")
    return (await checked(this.base + "files/upload" + query({ path: file.name }), {
      method: "POST", body: await file.arrayBuffer(),
    })).json()
  }

  async read(file: FileRef, mode?: "pdf" | "text" | "slides" | "raw", revision?: string): Promise<Content> {
    const suffix = mode ? "&mode=" + encodeURIComponent(mode) : ""
    const result = await checked(this.base + "files/content" + query(file) + suffix + (revision ? "&revision=" + encodeURIComponent(revision) : ""))
    return {
      bytes: new Uint8Array(await result.arrayBuffer()),
      mime: result.headers.get("x-file-type") || "",
      revision: result.headers.get("x-revision") || "",
      officeMode: result.headers.get("x-office-mode") || undefined,
    }
  }
  officeDocument(path: string) {
    return json<{ revision: string; blocks: { id: number; label: string; text: string; editable: boolean }[] }>(
      this.base + "files/office-edit" + query({ path }))
  }
  async saveOffice(path: string, revision: string, edits: { id: number; text: string }[]) {
    await checked(this.base + "files/office-edit" + query({ path }), {
      method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ revision, edits }),
    })
  }
  async save(path: string, revision: string, text: string): Promise<{ revision: string }> {
    return (await checked(this.base + "files/content" + query({ path }) + "&revision=" + revision, {
      method: "PUT", body: text,
    })).json()
  }
  documents = () => documentJson<DocumentSnapshot[]>(this.base + "documents")
  openDocument(path: string, clientId?: string) {
    const params = new URLSearchParams({ path, ...(clientId ? { client_id: clientId } : {}) })
    return documentJson<DocumentSnapshot>(this.base + "documents?" + params)
  }
  applyOps(docId: string, ops: DocumentOp[], clientId?: string) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/ops",
      { ops, ...(clientId ? { client_id: clientId } : {}) })
  }
  saveDocument(docId: string, options: { clientId?: string; revision?: string } = {}) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/save",
      { ...(options.clientId ? { client_id: options.clientId } : {}), ...(options.revision ? { revision: options.revision } : {}) })
  }
  reloadDocument(docId: string, clientId?: string) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/reload",
      clientId ? { client_id: clientId } : {})
  }
  resolveDocument(docId: string, action: "reload" | "overwrite" | "save_as", options: { path?: string; clientId?: string } = {}) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/resolve",
      { action, ...(options.path ? { path: options.path } : {}), ...(options.clientId ? { client_id: options.clientId } : {}) })
  }
  discardDocument(docId: string, clientId?: string) {
    return documentJson<DocumentSnapshot | { doc_id: string; discarded: boolean }>(this.base + "documents/" + encodeURIComponent(docId) + "/discard",
      clientId ? { client_id: clientId } : {})
  }
  closeDocument(docId: string) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/close", {})
  }
  drafts = () => documentJson<DraftSummary[]>(this.base + "documents/drafts")
  restoreDocument(docId: string, clientId?: string) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/restore",
      clientId ? { client_id: clientId } : {})
  }
  leaseDocument(docId: string, clientId: string, action: "acquire" | "renew" | "release" | "takeover" = "acquire") {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/lease",
      { client_id: clientId, action })
  }
  inspectDocument(options: { path?: string; docId?: string; clientId?: string } = {}) {
    const params = new URLSearchParams()
    if (options.path) params.set("path", options.path)
    if (options.docId) params.set("doc", options.docId)
    if (options.clientId) params.set("client_id", options.clientId)
    return documentJson<DocumentInspect>(this.base + "documents/inspect?" + params)
  }
  inspectDocumentSession(docId: string, clientId?: string) {
    return documentJson<DocumentInspect>(this.base + "documents/" + encodeURIComponent(docId) + "/inspect",
      clientId ? { client_id: clientId } : {})
  }
  /** Version-bound PPTX diagnosis; pass the current view revision. */
  diagnoseDocument(options: { path?: string; docId?: string; revision?: string; fonts?: string[] }) {
    const params = new URLSearchParams()
    if (options.path) params.set("path", options.path)
    if (options.docId) params.set("doc", options.docId)
    if (options.revision) params.set("revision", options.revision)
    if (options.fonts?.length) params.set("fonts", options.fonts.join(","))
    return documentJson<PptDiagnosis>(this.base + "documents/diagnose?" + params)
  }
  documentTransaction(docId: string, request: DocumentTxnRequest) {
    return documentJson<DocumentCommit>(this.base + "documents/" + encodeURIComponent(docId) + "/txn", request)
  }
  prepareDocumentTransaction(docId: string, request: DocumentTxnRequest) {
    return documentJson<DocumentPrepared>(this.base + "documents/" + encodeURIComponent(docId) + "/prepare", request)
  }
  commitDocumentCandidate(docId: string, opId: string, clientId?: string) {
    return documentJson<DocumentCommit>(this.base + "documents/" + encodeURIComponent(docId) + "/commit",
      { op_id: opId, ...(clientId ? { client_id: clientId } : {}) })
  }
  rejectDocumentCandidate(docId: string, opId: string) {
    return documentJson<DocumentInspect>(this.base + "documents/" + encodeURIComponent(docId) + "/reject", { op_id: opId })
  }
  undoDocumentAi(docId: string, clientId?: string) {
    return documentJson<DocumentCommit>(this.base + "documents/" + encodeURIComponent(docId) + "/undo",
      clientId ? { client_id: clientId } : {})
  }
  setDocumentBackend(docId: string, backend: WriteBackend, clientId?: string) {
    return documentJson<DocumentSnapshot>(this.base + "documents/" + encodeURIComponent(docId) + "/backend",
      { backend, ...(clientId ? { client_id: clientId } : {}) })
  }
  /** P5: effective rollout status (per-format switches, reasons, rollback log, runtime). */
  officeStatus() {
    return json<OfficeFormatStatus>(this.base + "documents/status")
  }
  /** P5: change one switch (persisted to the config file; env vars still win). */
  setOfficeSwitch(request: { format: string; capability: OfficeCapabilityName; state?: OfficeSwitchState; enabled?: boolean; remove?: boolean }) {
    return json<{ updated: OfficeSwitch; status: OfficeFormatStatus }>(this.base + "documents/switches", request)
  }
  /** P5: roll one session back to the legacy Rust write backend (active sessions refused, drafts pinned). */
  rollbackDocument(docId: string, clientId?: string) {
    return documentJson<OfficeRollbackOutcome>(this.base + "documents/" + encodeURIComponent(docId) + "/rollback",
      clientId ? { client_id: clientId } : {})
  }
  /** P5: format-level rollback (disables Node writeback for the format and rolls back its open sessions). */
  rollbackFormat(format: string, clientId?: string) {
    return json<OfficeRollbackOutcome>(this.base + "documents/rollback", { format, ...(clientId ? { client_id: clientId } : {}) })
  }
  /** Undo the latest transaction (manual region batch or AI change) as a new version. */
  undoLastChange(docId: string, clientId?: string) {
    return documentJson<DocumentCommit>(this.base + "documents/" + encodeURIComponent(docId) + "/undo-last",
      clientId ? { client_id: clientId } : {})
  }
  /** Read-only XLSX grid view bound to a view revision (stale:true when old). */
  xlsxView(options: { path?: string; docId?: string; revision?: string }) {
    const params = new URLSearchParams()
    if (options.path) params.set("path", options.path)
    if (options.docId) params.set("doc", options.docId)
    if (options.revision) params.set("revision", options.revision)
    return documentJson<XlsxWorkbookView>(this.base + "documents/xlsx-view?" + params)
  }
  /** Read-only DOCX view bound to a view revision (stale:true when old). */
  docxView(options: { path?: string; docId?: string; revision?: string }) {
    const params = new URLSearchParams()
    if (options.path) params.set("path", options.path)
    if (options.docId) params.set("doc", options.docId)
    if (options.revision) params.set("revision", options.revision)
    return documentJson<DocxView>(this.base + "documents/docx-view?" + params)
  }
  watch(refresh: (path?: string, event?: WorkspaceEvent) => void) {
    const controller = new AbortController()
    const { signal } = controller
    let retry: number | undefined
    async function listen(url: string) {
      try {
        const response = await checked(url, { signal })
        refresh()
        const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader()
        let buffer = ""
        while (!signal.aborted) {
          const chunk = await reader.read()
          if (chunk.done) break
          buffer += chunk.value
          const lines = buffer.split("\n")
          buffer = lines.pop()!
          for (const line of lines) {
            if (line.startsWith("data:")) {
              try {
                const event = JSON.parse(line.slice(5)) as WorkspaceEvent
                refresh(event.path, event)
              } catch { /* ignore malformed frames */ }
            }
          }
        }
      } catch { /* reconnect and reload the snapshot */ }
      if (!signal.aborted) retry = window.setTimeout(() => listen(url), 1500)
    }
    void listen(this.base + "events")
    return () => { controller.abort(); clearTimeout(retry) }
  }
}
