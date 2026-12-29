export type Entry = { path: string; directory: boolean; size: number; modified: number }
export type Hit = { path: string; directory?: boolean; line?: number; text?: string }
export type Artifact = {
  id: string; path: string; title: string; version: number; size: number
  session_id: string; workspace_id: string; created_at: number; run_id: string; mime_type: string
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
  formula?: string; slide?: number; shape?: string; shape_id?: number; table_ref?: DocumentTableRef
  bold?: boolean; italic?: boolean; underline?: boolean; color?: string
}
export type DocumentSheet = string | number
export type DocumentCellValue = string | number | boolean
type DocumentOpBase = { op_id: string; base_revision: string; actor?: DocumentActor; timestamp?: number }
export type DocumentOp =
  | (DocumentOpBase & { kind: "replace_text"; text: string })
  | (DocumentOpBase & { kind: "replace_office_blocks"; edits: { id: number; text: string }[] })
  | (DocumentOpBase & { kind: "set_cell"; sheet: DocumentSheet; cell: string; value: DocumentCellValue })
  | (DocumentOpBase & { kind: "set_formula"; sheet: DocumentSheet; cell: string; formula: string })
  | (DocumentOpBase & { kind: "insert_paragraph"; after_block_id?: string; before_block_id?: string; text: string; style?: string })
  | (DocumentOpBase & { kind: "delete_paragraph" | "delete_block"; block_id: string })
  | (DocumentOpBase & { kind: "set_paragraph_style"; block_id: string; style: string })
  | (DocumentOpBase & { kind: "set_run_format"; block_id: string; bold?: boolean; italic?: boolean; underline?: boolean | string; color?: string })
  | (DocumentOpBase & { kind: "set_table_cell"; table: number; row: number; col: number; text: string })
  | (DocumentOpBase & { kind: "set_shape_text"; slide: number; shape?: string; shape_id?: number; text: string })
export type DocumentConflict = { doc_id: string; path: string; base_revision: string; disk_revision: string }
export type DocumentSnapshot = {
  doc_id: string; workspace_id: string; path: string; format: DocumentFormat
  disk_revision: string; view_revision: string; dirty: boolean
  save_state: "clean" | "dirty" | "saving" | "conflict"
  staged_ops: DocumentOp[]; owner: { client_id: string; expires_at: number } | null
  conflict: DocumentConflict | null; read_only: boolean
  text?: string; blocks?: DocumentBlock[]; conflict_copy?: string; size?: number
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
  publish = (path: string, task?: number) => json<Artifact>(this.base + "artifacts", { path, task })
  artifacts = () => json<Artifact[]>(this.base + "artifacts")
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

  async read(file: FileRef, mode?: "pdf" | "text"): Promise<Content> {
    const suffix = mode ? "&mode=" + encodeURIComponent(mode) : ""
    const result = await checked(this.base + "files/content" + query(file) + suffix)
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
