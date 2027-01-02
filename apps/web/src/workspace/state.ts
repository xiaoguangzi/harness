import { create } from "zustand"
import type { Artifact, FileRef, Workspace } from "@harness/sdk"

export type Tab = "agents" | "summary" | "files" | "preview" | "browser" | "changes" | "artifacts" | "terminal" | "background"
type Panel = {
  tab: Tab | null
  file?: FileRef
  /** The turn the changes tab is focused on; empty shows the whole task. */
  turn: string
  recent: FileRef[]
  pinned: string[]
  dirty: boolean
  follow: boolean
  /** Current workspace handle (set by main.tsx) for artifact/snapshot actions. */
  ws?: Workspace
  setFollow: (follow: boolean) => void
  set: (state: Partial<Panel>) => void
  editOffice?: string
  preview: (file: FileRef, edit?: boolean) => void
  closeFile: (file: FileRef) => void
  reviewTurn: (turn: string) => void
}

export const key = (file: FileRef) => file.artifact ?? "/" + file.path
export const snapshot = (a: Artifact) => ({ path: a.path, artifact: a.id, version: a.version })
export const basename = (path: string) => path.split("/").pop()!
let leaveHandler: ((key: string) => void) | undefined
/** Document controller hook: discard/release a file when the panel leaves it. */
export function setLeaveHandler(handler: (key: string) => void) { leaveHandler = handler }
const followKey = "harness.workspace.followAgent"
function initialFollow() {
  try { return localStorage.getItem(followKey) !== "off" } catch { return true }
}
export const usePanel = create<Panel>((set, get) => ({
  tab: null, turn: "", dirty: false, follow: initialFollow(), recent: [], pinned: [], set,
  setFollow(follow) {
    set({ follow })
    try { localStorage.setItem(followKey, follow ? "on" : "off") } catch { /* Session only. */ }
  },
  reviewTurn(turn: string) { set({ tab: "changes", turn }) },
  preview(file, edit = false) {
    const { file: current, dirty, recent, pinned } = get()
    const switching = !!current && key(current) !== key(file)
    if (switching && dirty && !window.confirm("放弃当前未保存的修改？")) return
    if (switching && current) leaveHandler?.(key(current))
    const tabs = [file, ...recent.filter(f => key(f) !== key(file))]
    const fixed = tabs.filter(f => pinned.includes(key(f)))
    const rest = tabs.filter(f => !pinned.includes(key(f)))
    useOfficeUi.getState().setMode(file.path, edit ? "edit" : "preview")
    set({ tab: "preview", file, editOffice: edit ? file.path : undefined, recent: [...fixed, ...rest.slice(0, 8)] })
  },
  closeFile(file) {
    const { file: current, dirty, recent, pinned } = get()
    const closingCurrent = !!current && key(current) === key(file)
    if (closingCurrent && dirty && !window.confirm("放弃当前未保存的修改？")) return
    if (closingCurrent) leaveHandler?.(key(file))
    const remaining = recent.filter(f => key(f) !== key(file))
    const nextPinned = pinned.filter(id => id !== key(file))
    if (closingCurrent) set({ file: remaining[0], editOffice: undefined, recent: remaining, pinned: nextPinned, dirty: false })
    else set({ recent: remaining, pinned: nextPinned })
  },
}))

/** Direct prompt dispatch registered by the root App so a document
 *  annotation can be sent to the current Agent in one click. */
let officePromptSender: ((prompt: string) => Promise<boolean>) | undefined
export function registerOfficePromptSender(sender: ((prompt: string) => Promise<boolean>) | undefined) {
  officePromptSender = sender
}
export async function sendOfficePromptToAgent(prompt: string): Promise<boolean> {
  if (officePromptSender) return officePromptSender(prompt)
  return false
}

/** Office preview/edit mode and Codex-style annotations. */
export type OfficeMode = "preview" | "edit"
export type OfficeAnnotation = {
  id: string
  path: string
  label: string
  detail?: string
  quote?: string
  slide?: number
  rect?: { x: number; y: number; w: number; h: number }
}
export const useOfficeUi = create<{
  modes: Record<string, OfficeMode>
  annotations: Record<string, OfficeAnnotation[]>
  setMode: (path: string, mode: OfficeMode) => void
  addAnnotation: (item: OfficeAnnotation) => void
  removeAnnotation: (path: string, id: string) => void
  clearAnnotations: (path: string) => void
}>((set) => ({
  modes: {},
  annotations: {},
  setMode: (path, mode) => set(state => ({ modes: { ...state.modes, [path]: mode } })),
  addAnnotation: (item) => set(state => {
    const list = state.annotations[item.path] ?? []
    return { annotations: { ...state.annotations, [item.path]: [...list, item] } }
  }),
  removeAnnotation: (path, id) => set(state => ({
    annotations: { ...state.annotations, [path]: (state.annotations[path] ?? []).filter(item => item.id !== id) },
  })),
  clearAnnotations: (path) => set(state => ({ annotations: { ...state.annotations, [path]: [] } })),
}))

export function buildAnnotationPrompt(path: string, items: OfficeAnnotation[], instruction: string): string {
  const lines = items.map((item, index) => {
    const parts = [`${index + 1}. [${item.label}]${item.detail ? " " + item.detail : ""}`]
    if (item.quote) parts.push(`   原文/选区内容：「${item.quote.length > 600 ? item.quote.slice(0, 600) + "…" : item.quote}」`)
    return parts.join("\n")
  })
  const structured = items.filter(i => i.quote || i.rect || i.label.startsWith("选区")).map(item => item.label)
  const rangeTag = structured.length && !items.some(i => i.label.startsWith("选区") || i.label.startsWith("第")) ? "" : ""
  return `请修改文档 \`${path}\`（原地保存到这个文件，保持其余未提及的内容和排版不变）。\n\n我标注了以下位置：\n${lines.join("\n")}\n${rangeTag}\n我的修改要求：${instruction.trim() || "按标注合理优化这部分内容"}\n\n修改完成后请保存文件并简要说明你改了什么；不要另存成无关的新文件名。`
}

export type PastedImage = { n: number; media_type: string; data: string }
export type DraftFile = { id: string; file: File }
export const useDraft = create<{
  drafts: Record<number, string>
  images: Record<number, PastedImage[]>
  files: Record<number, DraftFile[]>
  write: (id: number, text: string) => void
  addImages: (id: number, images: Omit<PastedImage, "n">[]) => PastedImage[]
  removeImage: (id: number, n: number) => void
  addFiles: (id: number, files: File[]) => void
  removeFile: (id: number, fileId: string) => void
  clearFiles: (id: number) => void
  clearImages: (id: number) => void
}>((set, get) => ({
  drafts: {}, images: {}, files: {},
  write: (id, text) => set(state => ({ drafts: { ...state.drafts, [id]: text } })),
  addImages: (id, images) => {
    const start = (get().images[id] || []).reduce((max, image) => Math.max(max, image.n), 0)
    const added = images.map((image, index) => ({ ...image, n: start + index + 1 }))
    set(state => ({ images: { ...state.images, [id]: [...(state.images[id] || []), ...added] } }))
    return added
  },
  removeImage: (id, n) => set(state => ({
    images: { ...state.images, [id]: (state.images[id] || []).filter(image => image.n !== n) },
  })),
  addFiles: (id, files) => set(state => ({
    files: { ...state.files, [id]: [...(state.files[id] || []), ...files.map(file => ({
      id: crypto.randomUUID(), file,
    }))] },
  })),
  removeFile: (id, fileId) => set(state => ({
    files: { ...state.files, [id]: (state.files[id] || []).filter(item => item.id !== fileId) },
  })),
  clearFiles: id => set(state => ({ files: { ...state.files, [id]: [] } })),
  clearImages: id => set(state => ({ images: { ...state.images, [id]: [] } })),
}))
export function attach(id: number, path: string) {
  const { drafts, write } = useDraft.getState()
  write(id, ((drafts[id] || "").trimEnd() + ' @"' + path + '" ').trimStart())
}

/** P3: selection handed from the Office grid to the conversation composer.
 *  It only pre-fills an input tag; the user still sends the message. */
export type XlsxSelectionTag = {
  path: string; docId?: string; revision?: string; sheet: string; range: string
  /** Compact selected values (≤6 rows × ≤8 cols, values not formulas). */
  preview: string
}
export const useXlsxSelection = create<{
  tag?: XlsxSelectionTag
  set: (tag?: XlsxSelectionTag) => void
}>((set) => ({ tag: undefined, set: (tag) => set({ tag }) }))

/** P4 Word: selection handed from the continuous editor to the composer.
 *  It only pre-fills a removable reference tag; the user still sends. */
export type DocxSelectionTag = {
  path: string; docId?: string; revision?: string; blockId: string; docxIndex: number
  start: number; end: number; expectedText: string; preview: string
}
export const useDocxSelection = create<{
  tag?: DocxSelectionTag
  set: (tag?: DocxSelectionTag) => void
}>((set) => ({ tag: undefined, set: (tag) => set({ tag }) }))
