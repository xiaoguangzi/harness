// P3 Excel: Univer (Apache-2.0, @univerjs/preset-sheets-core 1.7.0) grid
// adapter. The workbook shown here is a projection of Harness' XLSX view
// (`projectToUniver`); edits are captured by diffing Univer's snapshot against
// the projection (`captureEdits`) and sent to the shared Rust transaction
// (restricted xlsx-gateway engine) — the grid itself never writes the file.
//
// Snapshot loading is one-directional (server -> Univer). After every commit
// (or rejection) the workbook is rebuilt from the fresh server view, so a
// snapshot load can never trigger a write-back loop. Univer's built-in
// toolbar/menus are hidden: only selection, formula bar display and editing
// are used; the Harness toolbar drives region paste/fill/clear/style through
// the same transaction API. If Univer fails to mount, the parent falls back
// to the editable table grid.
import { useEffect, useRef } from "react"
import type { DocumentCellEdit, XlsxWorkbookView } from "@harness/sdk"
import { createUniver, LocaleType, mergeLocales } from "@univerjs/presets"
import { UniverSheetsCorePreset } from "@univerjs/preset-sheets-core"
import UniverSheetsCoreLocale from "@univerjs/preset-sheets-core/locales/zh-CN"
import "@univerjs/preset-sheets-core/lib/index.css"
import { a1Of } from "./xlsxModel"
import { captureEdits, projectToUniver, sheetReadOnlyReason, univerRangeToA1, type Projection } from "./univerXlsx"

type UniverApi = ReturnType<typeof createUniver>["univerAPI"]
type FWorkbook = ReturnType<UniverApi["createWorkbook"]>
type UniverInstance = ReturnType<typeof createUniver>["univer"]

export type UniverSelection = { sheet: string; sheetId: string; range: string; active: string }

/** Commands that only reflect programmatic loading/recalculation, not a user edit. */
const IGNORED_COMMANDS = /^univer\.|set-formula-calculation|calculate-formula|set-worksheet|set-workbook|move-range|add-worksheet|remove-worksheet|insert-sheet|delete-sheet|set-defined-name|scroll|focus|selection|zoom|set-frozen|set-row-hidden|set-col-hidden/i

export default function UniverXlsx({ view, activeSheet, editable, revisionKey, onSelection, onCommit, onUnavailable }: {
  view: XlsxWorkbookView
  activeSheet: string
  editable: boolean
  /** Changes whenever the view revision or sheet set changes; rebuilds the workbook. */
  revisionKey: string
  onSelection: (selection: UniverSelection | null) => void
  onCommit: (sheet: string, edits: DocumentCellEdit[]) => Promise<{ ok: boolean; error?: string }>
  onUnavailable: (reason: string) => void
}) {
  const container = useRef<HTMLDivElement>(null)
  const state = useRef<{
    univer?: UniverInstance
    api?: UniverApi
    workbook?: FWorkbook
    projection?: Projection
    studies: { dispose(): void }[]
    ready: boolean
    disposed: boolean
  }>({ studies: [], ready: false, disposed: false })
  // Latest callbacks/values for event handlers registered once per workbook.
  const latest = useRef({ onSelection, onCommit, activeSheet, view, editable, sheetId: "", sheetName: activeSheet })
  latest.current = { onSelection, onCommit, activeSheet, view, editable, sheetId: latest.current.sheetId, sheetName: latest.current.sheetName }

  // Capture edits requested by a Univer command: debounce so the command
  // family returning from one Enter/paste is captured once.
  const pending = useRef<{ timer?: number; busy: boolean }>({ busy: false })

  function applyActiveSheet(workbook: FWorkbook, sheetName: string) {
    const sheet = workbook.getSheetByName(sheetName) ?? workbook.getActiveSheet()
    if (sheet) {
      workbook.setActiveSheet(sheet)
      latest.current.sheetId = sheet.getSheetId()
      latest.current.sheetName = sheet.getSheetName()
    }
  }

  async function flushCapture() {
    const s = state.current
    const api = s.api
    const workbook = s.workbook
    const projection = s.projection
    if (!api || !workbook || !projection || pending.current.busy || !s.ready) return
    pending.current.busy = true
    try {
      const sheetId = latest.current.sheetId || workbook.getActiveSheet()?.getSheetId()
      if (!sheetId) return
      const sheet = workbook.getSheetBySheetId(sheetId) ?? workbook.getActiveSheet()
      const sheetName = sheet?.getSheetName?.() ?? latest.current.sheetName
      const live = workbook.save() as unknown as Parameters<typeof captureEdits>[1]
      const modelSheet = latest.current.view.model?.sheets.find(item => item.name === sheetName)
      if (!modelSheet) return
      const loaded = modelSheet.loadedRange ?? { maxRow: modelSheet.maxRow, maxCol: modelSheet.maxCol }
      const batch = captureEdits(projection, live, sheetId, loaded)
      if (batch.unloaded.length) {
        await onCommitFailed(`单元格 ${batch.unloaded.join("、")} 超出已加载范围，未写回`)
        return
      }
      if (!batch.edits.length) return
      // Read-only/blocked sheets never submit (defense in depth; Univer is
      // also set non-editable for them).
      const blocked = sheetReadOnlyReason(latest.current.view, sheetName)
      if (blocked) {
        await onCommitFailed(blocked)
        return
      }
      const result = await latest.current.onCommit(sheetName, batch.edits)
      if (!result.ok) await onCommitFailed(result.error ?? "提交失败")
    } catch (error) {
      await onCommitFailed(error instanceof Error ? error.message : String(error))
    } finally {
      pending.current.busy = false
    }
  }

  async function onCommitFailed(message: string) {
    // Surface the server's rejection reason; the parent refreshes the view
    // and bumps revisionKey so the workbook reloads from the unchanged server
    // state (a rejected batch never leaves local grid edits behind).
    window.dispatchEvent(new CustomEvent("harness-xlsx-commit-failed", { detail: message }))
  }

  function scheduleCapture() {
    if (pending.current.timer) window.clearTimeout(pending.current.timer)
    pending.current.timer = window.setTimeout(() => {
      pending.current.timer = undefined
      void flushCapture()
    }, 80)
  }

  // Mount once.
  useEffect(() => {
    const s = state.current
    if (!container.current) return
    let univer: UniverInstance | undefined
    try {
      const created = createUniver({
        locale: LocaleType.ZH_CN,
        locales: { [LocaleType.ZH_CN]: mergeLocales(UniverSheetsCoreLocale) },
        presets: [UniverSheetsCorePreset({
          container: container.current,
          header: false,
          toolbar: false,
          contextMenu: false,
          menu: {},
          footer: { sheetBar: true, statisticBar: false, zoomSlider: false },
          formulaBar: true,
          disableAutoFocus: true,
        })],
      })
      univer = created.univer
      s.univer = univer
      s.api = created.univerAPI
      s.disposed = false
    } catch (error) {
      onUnavailable(error instanceof Error ? error.message : String(error))
      return
    }
    return () => {
      s.disposed = true
      for (const study of s.studies) study.dispose()
      s.studies = []
      if (pending.current.timer) window.clearTimeout(pending.current.timer)
      try {
        if (s.api && s.workbook) s.api.disposeUnit(s.workbook.getId())
        univer?.dispose?.()
      } catch { /* already disposed */ }
      s.univer = undefined
      s.api = undefined
      s.workbook = undefined
      s.ready = false
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // (Re)build the workbook from the server view whenever the revision or
  // sheet projection changes. Loading the snapshot never triggers a commit:
  // commands raised while `ready` is false are ignored.
  useEffect(() => {
    const s = state.current
    const api = s.api
    if (!api) return
    s.ready = false
    if (pending.current.timer) window.clearTimeout(pending.current.timer)
    const projection = projectToUniver(view, activeSheet)
    if (!projection) {
      onUnavailable("工作簿视图为空")
      return
    }
    try {
      for (const study of s.studies) study.dispose()
      s.studies = []
      if (s.workbook) api.disposeUnit(s.workbook.getId())
      const workbook = api.createWorkbook(projection.workbook as never)
      s.workbook = workbook
      s.projection = projection
      applyActiveSheet(workbook, activeSheet)
      workbook.setEditable(editable)
      const applySelection = (ranges: { startRow: number; endRow: number; startColumn: number; endColumn: number }[]) => {
        const range = ranges?.[0]
        if (!range) { onSelection(null); return }
        const sheetName = latest.current.sheetName || workbook.getActiveSheet()?.getSheetName() || ""
        const a1 = univerRangeToA1(range)
        const single = a1.split(":")[0]
        latest.current.onSelection({ sheet: sheetName, sheetId: latest.current.sheetId, range: a1, active: single })
      }
      s.studies.push(workbook.onSelectionChange(applySelection))
      s.studies.push(workbook.onCommandExecuted((command: { id: string; type?: number }) => {
        if (!s.ready || s.disposed) return
        if (IGNORED_COMMANDS.test(command.id ?? "")) return
        scheduleCapture()
      }))
      // Track active-sheet switches made through Univer's own sheet bar.
      const onActive = workbook.onCommandExecuted((command: { id: string }) => {
        if (!/change-active-sheet|set-active-sheet|active-sheet/i.test(command.id ?? "")) return
        const active = workbook.getActiveSheet()
        if (!active) return
        latest.current.sheetId = active.getSheetId()
        latest.current.sheetName = active.getSheetName()
        latest.current.onSelection(null)
      })
      if (onActive) s.studies.push(onActive)
      const active = workbook.getActiveSheet()
      if (active) {
        latest.current.sheetId = active.getSheetId()
        latest.current.sheetName = active.getSheetName()
        const sel = workbook.getActiveRange()
        if (sel) {
          const r = sel.getRange()
          latest.current.onSelection({
            sheet: latest.current.sheetName, sheetId: latest.current.sheetId,
            range: univerRangeToA1(r), active: a1Of({ row: r.startRow + 1, col: r.startColumn + 1 }),
          })
        }
      }
      // Flip ready on the next frame so mutation commands emitted synchronously
      // by createWorkbook/setEditable are still ignored.
      requestAnimationFrame(() => { if (!s.disposed) s.ready = true })
      // Ensure a selection exists at A1 when the sheet opens with none.
      requestAnimationFrame(() => {
        if (s.disposed || !s.ready) return
        const sheet = workbook.getActiveSheet()
        if (sheet && !workbook.getActiveRange()) {
          try { sheet.getRange(0, 0).activate?.() } catch { /* selection helper optional */ }
        }
      })
    } catch (error) {
      onUnavailable(error instanceof Error ? error.message : String(error))
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revisionKey])

  // Switch active sheet when the Harness sheet tab changes (no rebuild).
  useEffect(() => {
    const s = state.current
    if (!s.workbook || !s.ready) return
    if (latest.current.sheetName === activeSheet && latest.current.sheetId) return
    try {
      applyActiveSheet(s.workbook, activeSheet)
      s.workbook.setEditable(editable)
    } catch { /* sheet set changed; the revisionKey effect will rebuild */ }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSheet])

  useEffect(() => {
    const s = state.current
    if (!s.workbook || !s.ready) return
    try { s.workbook.setEditable(editable) } catch { /* noop */ }
  }, [editable])

  return <div ref={container} className="univer-xlsx" data-testid="univer-xlsx" style={{ width: "100%", height: "100%", minHeight: 360 }}/>
}
