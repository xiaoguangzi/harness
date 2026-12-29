import { create } from "zustand"
import type { Artifact, FileRef } from "@harness/sdk"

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
    set({ tab: "preview", file, editOffice: edit ? file.path : current && key(current) === key(file) ? get().editOffice : undefined, recent: [...fixed, ...rest.slice(0, 8)] })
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
