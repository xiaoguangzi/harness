// Harness interface to the pinned GenOffice docx-engine bundle.
//
// P4 Word engine: parseDocx for a structured, version-bound view (blocks, runs,
// styles, numbering, tables, media, hyperlinks, sections/headers/footers and
// protected structures), and saveDocx driven by a COMPLETE ORDERED SaveBlock
// plan: untouched blocks reference original + docxIndex (byte-preserved),
// changed blocks are generated locally. Never sends a dirty-only list.
//
// No paths, scripts or network addresses are ever accepted from callers: the
// process only receives bytes and validated JSON actions on stdin/stdout and
// writes one output file in its private temp directory.
const fs = require('node:fs')
const crypto = require('node:crypto')
const engine = require('./docx_engine.cjs')

const MAX_INPUT_BYTES = 32 * 1024 * 1024
const MAX_OUTPUT_BYTES = 32 * 1024 * 1024
const MAX_BLOCKS = 20000
const MAX_RANGE = 4000
const MAX_TEXT = 40000
const MAX_RUNS = 400
const CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f]/
const STYLE_RE = /^[A-Za-z0-9_\-\u4e00-\u9fff]{1,80}$/
const HEX = /^[0-9A-Fa-f]{6}$/

function plain(text) {
  return typeof text === 'string' && !CONTROL.test(text) && text.length <= MAX_TEXT
}

/** Parse the docx into a JSON-safe view. The parser always re-reads bytes. */
function parseView(bytes) {
  return engine.parseDocx(bytes)
}

function runView(run) {
  const out = { text: run.text ?? '' }
  if (run.bold !== undefined) out.bold = !!run.bold
  if (run.italic !== undefined) out.italic = !!run.italic
  if (run.underline !== undefined) out.underline = !!run.underline
  if (run.underlineStyle !== undefined) out.underlineStyle = run.underlineStyle
  if (run.strike !== undefined) out.strike = !!run.strike
  if (run.color !== undefined) out.color = run.color
  if (run.sizeHalfPoints !== undefined) out.sizeHalfPoints = run.sizeHalfPoints
  if (run.styleId !== undefined) out.styleId = run.styleId
  if (run.link) out.link = { href: run.link.href, rId: run.link.rId, anchor: run.link.anchor }
  if (run.noteRef) out.noteRef = { kind: run.noteRef.kind, id: run.noteRef.id }
  if (run.commentIds) out.commentIds = run.commentIds
  if (run.ins) out.ins = true
  if (run.del) out.del = true
  if (run.math) out.math = true
  if (run.image) out.image = { mime: run.image.mime }
  if (run.fldBeginXml || run.instrField || run.refField) out.field = true
  if (run.sdtCheckboxXml) out.sdt = true
  if (run.xeTerm !== undefined) out.indexEntry = true
  return out
}

function stableId(text, paraId, occurrences) {
  if (paraId) return 'p-' + String(paraId).toLowerCase()
  const short = crypto.createHash('sha256').update(text, 'utf8').digest('hex').slice(0, 12)
  const count = (occurrences.get(short) ?? 0) + 1
  occurrences.set(short, count)
  return count === 1 ? 'p-' + short : `p-${short}-${count}`
}

function paraIdOf(xml) {
  const m = /<w:p\b[^>]*\bw14:paraId="([^"]+)"/.exec(xml ?? '')
  return m && m[1] ? m[1] : null
}

function blockView(block, stable) {
  const out = {
    id: block.id,
    blockId: stable,
    type: block.type,
    docxIndex: block.docxIndex,
    hidden: !!block.hidden,
    editable: true,
    protected: false,
    protectReason: null,
  }
  if (block.styleId) out.styleId = block.styleId
  if (block.level) out.level = block.level
  if (block.list) out.list = block.list
  if (block.label) out.label = block.label
  if (block.previewText) out.previewText = block.previewText
  if (block.bookmarks?.length) out.bookmarks = block.bookmarks
  if (block.commentStarts?.length) out.commentStarts = block.commentStarts
  if (block.commentEnds?.length) out.commentEnds = block.commentEnds
  if (block.revisionRecords?.length) out.revisions = block.revisionRecords.length
  if (block.format?.effective?.align) out.align = block.format.effective.align
  if (block.format?.effective?.indent) out.indent = block.format.effective.indent
  if (block.format?.effective?.spacing) out.spacing = block.format.effective.spacing
  if (block.runs) {
    out.runs = block.runs.map(runView)
    out.text = block.runs.map(r => r.text ?? '').join('')
    const flags = runFlags(block.runs)
    if (flags.bold !== undefined) out.bold = flags.bold
    if (flags.italic !== undefined) out.italic = flags.italic
    if (flags.underline !== undefined) out.underline = flags.underline
    if (flags.color !== undefined) out.color = flags.color
    if (flags.sizeHalfPoints !== undefined) out.font_size_half_points = flags.sizeHalfPoints
  } else if (block.type === 'table') {
    out.table = tableView(block.table)
    out.text = ''
    out.protected = true
    out.protectReason = 'table'
  } else if (block.type === 'image') {
    out.text = ''
    out.image = {
      dataUrl: block.imageDataUrl,
      widthPx: block.imageWidthPx,
      heightPx: block.imageHeightPx,
      alt: block.imageAlt,
      wrap: block.imageWrap,
      link: block.imageLink,
      metafile: !!block.imageMetafile,
      broken: !!block.brokenImage,
    }
    out.protected = true
    out.protectReason = 'image'
  } else {
    out.text = block.previewText ?? ''
  }
  // Protected / unsupported structures: visible placeholder + explicit reason,
  // never silently overwritten.
  const reasons = []
  if (block.type === 'passthrough') reasons.push(block.label ? `passthrough:${block.label}` : 'passthrough')
  if (block.fieldDisplay) reasons.push('field')
  if (block.revisionRecords?.length) reasons.push('revision')
  if (block.oleProgId) reasons.push('ole')
  if (block.equation) reasons.push('equation')
  if (block.runs?.some(r => r.ins || r.del || r.rPrChange)) reasons.push('revision')
  if (block.runs?.some(r => r.math)) reasons.push('equation')
  if (block.runs?.some(r => r.noteRef)) reasons.push('footnote')
  if (block.runs?.some(r => r.instrField || r.refField || r.fldBeginXml)) reasons.push('field')
  if (block.commentStarts?.length || block.commentEnds?.length || block.runs?.some(r => r.commentIds?.length)) reasons.push('comment')
  if (block.runs?.some(r => r.link)) reasons.push('hyperlink')
  if (block.sdtShell) reasons.push('contentControl')
  if (block.altChunk) reasons.push('altChunk')
  if (block.hidden && block.type !== 'passthrough') reasons.push('hidden')
  if (reasons.length) {
    // Editable protected text is only safe when a text-only rewrite keeps the
    // markers (bookmarks/comments) and no unsupported structure is present.
    const hard = reasons.some(r => !['comment', 'field'].includes(r.split(':')[0]))
    if (hard || block.type !== 'paragraph' && block.type !== 'heading' && block.type !== 'listItem') {
      out.protected = true
      out.protectReason = reasons[0]
    }
    out.protectReasons = reasons
  }
  if (block.textboxes?.length) {
    out.textboxes = block.textboxes.map(tb => ({ text: (tb.paras ?? []).map(p => (p.runs ?? []).map(r => r.text).join('')).join('\n') }))
  }
  return out
}

function runFlags(runs) {
  const flags = {}
  const visible = runs.filter(r => (r.text ?? '').length > 0)
  if (!visible.length) return flags
  const all = fn => visible.every(fn)
  const any = fn => visible.some(fn)
  if (all(r => !!r.bold)) flags.bold = true
  else if (any(r => !!r.bold)) flags.bold = false
  else flags.bold = false
  if (all(r => !!r.italic)) flags.italic = true
  else flags.italic = false
  if (all(r => !!r.underline)) flags.underline = true
  else flags.underline = false
  const colors = visible.map(r => r.color ?? 'auto')
  flags.color = colors.every(c => c === colors[0]) && colors[0] !== 'auto' ? colors[0] : undefined
  const sizes = visible.map(r => r.sizeHalfPoints).filter(v => v !== undefined)
  if (sizes.length && sizes.every(v => v === sizes[0])) flags.sizeHalfPoints = sizes[0]
  return flags
}

function tableView(table) {
  if (!table) return null
  const rows = (table.rows ?? []).map((row, r) => (row ?? []).map((cell, c) => {
    const rich = (cell.richParas ?? []).map(p => ({
      runs: (p.runs ?? []).map(runView),
      styleId: p.styleId,
      list: p.list,
    }))
    const text = (cell.paras ?? []).join('\n')
    const richRuns = (cell.richParas ?? []).flatMap(p => p.runs ?? [])
    const protectedCell = !!(cell.nestedTables?.length || cell.colSpan || cell.vMerge || cell.gridGap || richRuns.some(r => r.image || r.math || r.commentIds?.length || r.link || r.instrField || r.refField || r.fldChar || r.ins || r.del || r.rPrChange || r.noteRef))
    return {
      row: r,
      col: c,
      text,
      paras: cell.paras ?? [],
      rich,
      colSpan: cell.colSpan,
      vMerge: cell.vMerge,
      nested: !!(cell.nestedTables?.length),
      protected: protectedCell,
      hasImages: richRuns.some(r => r.image),
    }
  }))
  return {
    rows,
    colWidthsPct: table.colWidthsPct,
    colWidthsTwips: table.colWidthsTwips,
    tblStyleId: table.tblStyleId,
    repeatHeaderRows: table.repeatHeaderRows,
    rowCount: rows.length,
    colCount: Math.max(0, ...rows.map(r => r.length)),
  }
}

function sectionView(doc) {
  // The parser exposes the trailing <w:sectPr> via a hidden passthrough block
  // and the default header/footer text; page geometry is read from
  // word/document.xml sectPr (twips -> CSS px at 1/15).
  const blocks = doc.blocks ?? []
  const sect = [...blocks].reverse().find(b => b.type === 'passthrough' && /sectPr/i.test(b.originalXml ?? ''))
  const xml = sect?.originalXml ?? ''
  const num = (tag) => {
    const m = new RegExp('<' + tag + '\\b[^>]*w:w="(\\d+)"').exec(xml)
    return m ? Number(m[1]) : undefined
  }
  const orient = /w:pgSz\b[^>]*w:orient="landscape"/.test(xml)
  const w = num('w:pgSz')
  const h = num('w:pgSz') // same tag; orient distinguishes
  const tw = (tag) => {
    const m = new RegExp('<' + tag + '\\b[^>]*w:w="(\\d+)"').exec(xml)
    return m ? Number(m[1]) : undefined
  }
  const page = {
    widthTwips: w ?? 11906,
    heightTwips: h ?? 16838,
    orientation: orient ? 'landscape' : 'portrait',
    marginTopTwips: tw('w:pgMar'),
    marginRightTwips: undefined,
    marginBottomTwips: undefined,
    marginLeftTwips: undefined,
    approx: true,
  }
  const pgMar = /<w:pgMar\b([^>]*)\/?>/.exec(xml)
  if (pgMar) {
    const attr = (name) => {
      const m = new RegExp('w:' + name + '="(\\d+)"').exec(pgMar[1])
      return m ? Number(m[1]) : undefined
    }
    page.marginTopTwips = attr('top')
    page.marginRightTwips = attr('right')
    page.marginBottomTwips = attr('bottom')
    page.marginLeftTwips = attr('left')
  }
  if (orient) {
    // landscape swaps the page box in Word when w/h were written unswapped.
    page.widthTwips = Math.max(w ?? 11906, h ?? 16838)
    page.heightTwips = Math.min(w ?? 11906, h ?? 16838)
  }
  return {
    page,
    headerText: doc.headerText ?? null,
    footerText: doc.footerText ?? null,
    headerHasPageNumber: !!doc.headerHasPageNumber,
    footerHasPageNumber: !!doc.footerHasPageNumber,
    titlePg: !!doc.titlePg,
    evenAndOddHeaders: !!doc.evenAndOddHeaders,
    headerParas: (doc.headerParas ?? []).map(p => ({ runs: (p.runs ?? []).map(r => ({ text: r.text ?? '' })) })),
    footerParas: (doc.footerParas ?? []).map(p => ({ runs: (p.runs ?? []).map(r => ({ text: r.text ?? '' })) })),
    comments: (doc.comments ?? []).map(c => ({ id: c.id, author: c.author, text: c.text })),
    footnotes: (doc.footnotes ?? []).map(n => ({ id: n.id, text: n.text })),
    endnotes: (doc.endnotes ?? []).map(n => ({ id: n.id, text: n.text })),
    fields: [],
    media: [],
    hyperlinks: [],
    protection: {
      editing: doc.protection ? (doc.protection.edit ?? true) : null,
      readOnlyRecommended: !!doc.writeProtection?.readOnlyRecommended,
      password: !!(doc.writeProtection?.hashValue || doc.protection?.enforcement),
    },
    trackRevisions: !!doc.trackRevisions,
    styles: [...(doc.styles?.keys?.() ?? [])].slice(0, 200),
    headingStyleIds: Object.fromEntries(doc.headingStyleIds ?? []),
    listParagraphStyleId: doc.listParagraphStyleId ?? null,
    numbering: [...(doc.numbering?.keys?.() ?? [])].slice(0, 200).map(numId => {
      const def = doc.numbering.get(numId)
      return { numId, abstractNumId: def.abstractNumId, startOverrides: def.startOverrides, levels: Object.keys(def.levels ?? {}).length }
    }),
    listStyles: (doc.listStyles ?? []).map(s => ({ styleId: s.styleId, name: s.name, numId: s.numId ?? null })),
    hasCommentsPart: (doc.comments ?? []).length > 0,
  }
}

async function parseCommand(bytes) {
  const doc = await parseView(bytes)
  const occurrences = new Map()
  const ids = new Map()
  for (const block of doc.blocks ?? []) {
    const textual = block.type === 'paragraph' || block.type === 'heading' || block.type === 'listItem'
    if (textual) {
      const text = (block.runs ?? []).map(r => r.text ?? '').join('')
      ids.set(block.id, block.type !== 'table' && paraIdOf(block.originalXml) ? stableId(text, paraIdOf(block.originalXml), occurrences) : 'p-idx-' + (block.docxIndex ?? 0))
    } else if (block.type === 'table') {
      ids.set(block.id, 'tbl-' + crypto.createHash('sha256').update(block.originalXml ?? '', 'utf8').digest('hex').slice(0, 12))
    } else {
      ids.set(block.id, 'blk-' + (block.docxIndex ?? 0))
    }
  }
  const blocks = (doc.blocks ?? []).slice(0, MAX_BLOCKS).map(block => blockView(block, ids.get(block.id)))
  const sections = sectionView(doc)
  // media / hyperlink census for protection and UI
  const media = []
  const hyperlinks = []
  for (const block of doc.blocks ?? []) {
    if (block.type === 'image') media.push({ blockId: block.id, docxIndex: block.docxIndex, bytes: (block.imageDataUrl ?? '').length })
    for (const run of block.runs ?? []) if (run.link) hyperlinks.push({ blockId: block.id, href: run.link.href ?? run.link.anchor ?? '' })
    for (const row of block.table?.rows ?? []) for (const cell of row ?? []) {
      for (const p of cell?.richParas ?? []) for (const r of p.runs ?? []) {
        if (r.image) media.push({ blockId: block.id, docxIndex: block.docxIndex, inTable: true, bytes: 0 })
        if (r.link) hyperlinks.push({ blockId: block.id, href: r.link.href ?? r.link.anchor ?? '', inTable: true })
      }
    }
  }
  sections.media = media
  sections.hyperlinks = hyperlinks
  sections.fields = (doc.blocks ?? []).flatMap(b => [
    ...(b.fieldDisplay ? [{ blockId: b.id, kind: b.fieldDisplay.kind, text: b.fieldDisplay.left ?? '' }] : []),
    ...((b.runs ?? []).filter(r => r.instrField || r.refField || r.fldChar).map(r => ({ blockId: b.id, text: r.text ?? '' }))),
  ])
  return {
    schema: 'harness-docx-view/2',
    engine: 'genoffice-docx-690a971',
    blocks,
    sections,
    extras: {
      hasComments: (doc.comments ?? []).length > 0,
      hasFootnotes: (doc.footnotes ?? []).length > 0 || (doc.endnotes ?? []).length > 0,
      hasRevisions: (doc.blocks ?? []).some(b => b.type === 'passthrough' && /Revised|revision/i.test(b.label ?? '') || (b.revisionRecords?.length ?? 0) > 0),
      hasFields: (doc.blocks ?? []).some(b => b.fieldDisplay || (b.runs ?? []).some(r => r.instrField || r.refField || r.fldChar)),
      hasEquations: (doc.blocks ?? []).some(b => (b.runs ?? []).some(r => r.math)),
      hasContentControls: (doc.blocks ?? []).some(b => b.sdtShell),
      hasAltChunks: (doc.blocks ?? []).some(b => b.altChunk),
      omit: 0,
      total: (doc.blocks ?? []).length,
    },
  }
}

// ---------- code-point safe text slicing ----------
// Indexes are UTF-16 code units on the wire (JS/UI); conversions to Rust byte
// offsets happen in Rust. Ranges never split a surrogate pair.

function fixBoundary(text, index) {
  if (index <= 0) return 0
  if (index >= text.length) return text.length
  const code = text.charCodeAt(index)
  if (code >= 0xDC00 && code <= 0xDFFF) return index - 1
  return index
}

function sliceRuns(runs, start, end) {
  // start/end are character indexes in the concatenated plain text.
  let pos = 0
  const out = []
  for (const run of runs) {
    const text = run.text ?? ''
    const a = pos
    const b = pos + text.length
    pos = b
    if (b <= start || a >= end) continue
    const from = Math.max(start, a) - a
    const to = Math.min(end, b) - a
    if (to > from) {
      const copy = { ...run, text: text.slice(from, to) }
      delete copy.image
      delete copy.math
      out.push(copy)
    }
  }
  return out
}

function runRangeEditable(runs, start, end) {
  // Refuse ranges that touch a run carrying an unsupported inline structure
  // (hyperlink, comment, field, note, revision, equation, image, content control).
  let pos = 0
  for (const run of runs) {
    const text = run.text ?? ''
    const a = pos
    const b = pos + text.length
    pos = b
    const overlaps = b > start && a < end
    // An empty range (cursor position) only matters for split/insert points.
    if (!overlaps && !(start === end && a <= start && start <= b)) continue
    const unsupported = run.image || run.math || run.noteRef || run.fldBeginXml || run.instrField || run.refField || run.fldChar || run.ins || run.del || run.rPrChange || run.sdtCheckboxXml || run.xeTerm !== undefined || run.link || (run.commentIds && run.commentIds.length)
    if (unsupported) return false
  }
  return true
}

function hardProtected(block) {
  const runs = block.runs ?? []
  if (runs.some(r => r.image || r.math || r.noteRef || r.fldBeginXml || r.instrField || r.refField || r.fldChar || r.ins || r.del || r.rPrChange || r.sdtCheckboxXml || r.xeTerm !== undefined || r.link || (r.commentIds && r.commentIds.length))) return true
  if (block.commentStarts?.length || block.commentEnds?.length || block.sdtShell || block.altChunk || block.revisionRecords?.length || block.fieldDisplay) return true
  return false
}

function mergeRuns(runs) {
  const out = []
  const keyOf = (r) => JSON.stringify([
    r.bold, r.italic, r.underline, r.underlineStyle, r.color, r.sizeHalfPoints, r.styleId,
    r.rawRPr ?? null, r.link ?? null, r.commentIds ?? null, r.image ?? null, r.math ?? null,
  ])
  const lastKey = () => out.length ? keyOf(out[out.length - 1]) : ''
  for (const run of runs) {
    if (!run.text) continue
    if (out.length && lastKey() === keyOf(run)) out[out.length - 1].text += run.text
    else out.push({ ...run })
  }
  return out.length ? out : [{ text: '' }]
}

function setRunFlags(runs, start, end, patch) {
  const out = []
  let pos = 0
  for (const run of runs) {
    const text = run.text ?? ''
    const a = pos
    const b = pos + text.length
    pos = b
    if (b <= start || a >= end) { out.push(run); continue }
    const from = Math.max(start, a) - a
    const to = Math.min(end, b) - a
    const applyPatch = (part) => {
      if (patch.bold !== undefined) part.bold = patch.bold
      if (patch.italic !== undefined) part.italic = patch.italic
      if (patch.underline !== undefined) {
        part.underline = patch.underline
        if (patch.underline) part.underlineStyle = undefined
      }
      if (patch.color !== undefined) {
        if (patch.color === null || patch.color === 'auto') part.color = 'auto'
        else part.color = patch.color.toUpperCase()
      }
      // Keep rawRPr: GenOffice mergeRPrModel rebuilds only the modeled groups
      // that changed and preserves unmodeled run properties (fonts, size...).
      return part
    }
    // The range covers this whole run? (positions are in concatenated text)
    if (from === 0 && to === text.length && a >= start && b <= end) {
      out.push(applyPatch({ ...run }))
      continue
    }
    if (from > 0) out.push({ ...run, text: text.slice(0, from) })
    const mid = applyPatch({ ...run, text: text.slice(from, to) })
    out.push(mid)
    if (to < text.length) out.push({ ...run, text: text.slice(to) })
  }
  return mergeRuns(out)
}

// ---------- Save plan (complete ordered SaveBlock[]) ----------

const docxIndexes = (doc) => (doc.blocks ?? []).map((b, i) => ({ block: b, index: b.docxIndex ?? i }))

/** Build the COMPLETE ordered SaveBlock plan from the requested mutations. */
function buildSavePlan(doc, request) {
  const blocks = doc.blocks ?? []
  const visible = blocks.filter(b => !b.hidden)
  const byIndex = new Map()
  for (const b of blocks) byIndex.set(b.docxIndex ?? -1, b)
  // Mutations keyed by docxIndex of the original block. Every block not named
  // here is emitted as {kind:'original', docxIndex} — never omitted.
  const edits = request.edits ?? {}
  const insertions = request.insertions ?? []
  const deletions = new Set(request.deletions ?? [])
  // Validate insertions/deletions against visible original blocks.
  const visibleSet = new Set(visible.map(b => b.docxIndex))
  for (const idx of Object.keys(edits)) {
    const n = Number(idx)
    if (!visibleSet.has(n)) throw new Error(`docxIndex ${idx} is not a visible block`)
  }
  for (const idx of deletions) if (!visibleSet.has(idx)) throw new Error(`delete docxIndex ${idx} is not a visible block`)
  const plan = []
  const emitInsertionsBefore = (docxIndex) => {
    for (const ins of insertions) {
      if (ins && Number(ins.before) === docxIndex && !ins._done) {
        plan.push(ins.plan)
        ins._done = true
      }
    }
  }
  const emitInsertionsAfter = (docxIndex) => {
    for (const ins of insertions) {
      if (ins && Number(ins.after) === docxIndex && !ins._done) {
        plan.push(ins.plan)
        ins._done = true
      }
    }
  }
  for (const block of visible) {
    const idx = block.docxIndex
    emitInsertionsBefore(idx)
    if (deletions.has(idx)) { emitInsertionsAfter(idx); continue }
    if (Object.prototype.hasOwnProperty.call(edits, String(idx))) {
      plan.push(edits[String(idx)])
    } else {
      plan.push({ kind: 'original', docxIndex: idx })
    }
    emitInsertionsAfter(idx)
  }
  // Insertions anchored to the start/end when no target index matched.
  for (const ins of insertions) {
    if (!ins._done) throw new Error(`insertion anchor ${ins.before ?? ins.after} not found`)
  }
  return plan
}

function originalBlock(doc, index) {
  const block = (doc.blocks ?? []).find(b => b.docxIndex === index)
  if (!block) throw new Error(`block ${index} not found`)
  return block
}

function styleRun(run) {
  const out = { text: run.text ?? '' }
  if (run.bold !== undefined) out.bold = !!run.bold
  if (run.italic !== undefined) out.italic = !!run.italic
  if (run.underline !== undefined) out.underline = !!run.underline
  if (run.underlineStyle !== undefined) out.underlineStyle = run.underlineStyle
  if (run.color !== undefined) out.color = run.color
  if (run.sizeHalfPoints !== undefined) out.sizeHalfPoints = run.sizeHalfPoints
  if (run.styleId !== undefined) out.styleId = run.styleId
  if (run.rawRPr !== undefined) out.rawRPr = run.rawRPr
  if (run.link) out.link = run.link
  if (run.commentIds) out.commentIds = run.commentIds
  if (run.bookmarks) out.bookmarks = run.bookmarks
  if (run.ins) out.ins = run.ins
  if (run.del) out.del = run.del
  return out
}

function generatedParagraph(doc, block, runs, opts = {}) {
  const copy = { ...block }
  delete copy.id
  delete copy.docxIndex
  delete copy.originalXml
  delete copy.table
  delete copy.imageDataUrl
  copy.type = opts.type ?? (block.type === 'listItem' || block.type === 'heading' ? block.type : 'paragraph')
  copy.runs = runs.map(styleRun)
  if (opts.styleId !== undefined) copy.styleId = opts.styleId
  if (opts.removeStyle) delete copy.styleId
  if (opts.list !== undefined) { if (opts.list === null) delete copy.list; else copy.list = opts.list }
  // rawPPr reproduces the original <w:pPr> byte-exact; it must be dropped when
  // pStyle/numPr changes, otherwise the change would be silently ignored.
  const pPrChanged = opts.styleId !== undefined || opts.removeStyle || opts.list !== undefined
    || (opts.type !== undefined && opts.type !== block.type)
  if (opts.rawPPr !== undefined) copy.rawPPr = opts.rawPPr
  else if (pPrChanged) delete copy.rawPPr
  else if (block.rawPPr !== undefined) copy.rawPPr = block.rawPPr
  // Keep bookmark/comment markers that live in this paragraph so text edits
  // don't drop anchors. They are re-emitted by generateParagraphXml.
  if (block.bookmarks?.length) copy.bookmarks = block.bookmarks
  if (block.hiddenBookmarks?.length) copy.hiddenBookmarks = block.hiddenBookmarks
  if (block.commentStarts?.length) copy.commentStarts = block.commentStarts
  if (block.commentEnds?.length) copy.commentEnds = block.commentEnds
  return copy
}

function listRunXml(retain) {
  // Generate a paragraph fragment for the table cell path using the same
  // generator as saveDocx; returns OOXML <w:p>.
  const ctx = {
    headingStyleIds: retain.headingStyleIds,
    listParagraphStyleId: retain.listParagraphStyleId ?? undefined,
  }
  return engine.generateParagraphXml(retain.generated, ctx)
}

/**
 * Frontend payloads carry only text/bold/italic/underline/color. Map each
 * incoming run onto the original run covering the same text offset so its
 * rawRPr is carried into saveDocx: unmodeled properties (font family, size,
 * theme links, spacing) survive model-level edits via mergeRPrModel.
 */
function backfillRawRPr(originalRuns, runs) {
  const oldText = (originalRuns ?? []).map(r => r.text ?? '').join('')
  const ranges = []
  let pos = 0
  for (const run of originalRuns ?? []) {
    const len = (run.text ?? '').length
    ranges.push({ start: pos, end: pos + len, rawRPr: run.rawRPr })
    pos += len
  }
  if (!oldText.length || !ranges.length) return runs
  let at = 0
  return runs.map(run => {
    const len = (run.text ?? '').length
    const start = at
    at += len
    if (run.rawRPr !== undefined) return run
    const offset = Math.max(0, Math.min(oldText.length === start ? start - 1 : start, oldText.length === start && start > 0 ? start - 1 : start))
    const probe = Math.max(0, Math.min(offset, oldText.length - 1))
    const hit = ranges.find(r => probe >= r.start && probe < r.end) || ranges[ranges.length - 1]
    return hit?.rawRPr !== undefined ? { ...run, rawRPr: hit.rawRPr } : run
  })
}

/**
 * Apply one allow-listed docx action to a copy of the document bytes. The
 * result is the complete candidate package; Rust independently checks it.
 */
async function applyAction(bytes, action) {
  const doc = await parseView(bytes)
  const blocks = doc.blocks ?? []
  const originalBytes = doc.internal.originalBytes
  const findVisible = (kind, pred) => {
    const list = blocks.filter(b => !b.hidden && kind(b))
    const matched = list.filter(pred)
    if (matched.length !== 1) throw new Error(`expected exactly one matching block, found ${matched.length}`)
    return matched[0]
  }
  const requirePlain = (v, label) => {
    if (typeof v !== 'string' || !plain(v)) throw new Error(`${label} text is invalid`)
    return v
  }
  const edits = {}
  const insertions = []
  const deletions = []
  const after = {}
  let options = { savedAt: '2000-01-01T00:00:00Z' }

  switch (action.action) {
    case 'applyBlocks': {
      const list = action.edits ?? []
      if (!Array.isArray(list) || list.length === 0 || list.length > 500) throw new Error('edits must be 1..500')
      for (const edit of list) {
        const idx = Number(edit.docxIndex)
        if (!Number.isInteger(idx)) throw new Error('docxIndex required')
        const block = originalBlock(doc, idx)
        if (block.hidden || block.type === 'table' || block.type === 'image' || block.type === 'passthrough' || hardProtected(block)) {
          throw new Error(`block ${idx} is protected (${block.type}) and cannot be rewritten`)
        }
        if (edit.runs !== undefined) {
          if (!Array.isArray(edit.runs) || edit.runs.length === 0 || edit.runs.length > MAX_RUNS) throw new Error(`block ${idx} runs 1..${MAX_RUNS}`)
          for (const run of edit.runs) requirePlain(run.text ?? '', 'run')
          const g = generatedParagraph(doc, block, edit.runs, {
            styleId: edit.styleId,
            removeStyle: edit.removeStyle,
            type: edit.type,
            list: edit.list,
          })
          edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
        } else if (edit.delete !== true) {
          throw new Error(`block ${idx} edit has neither runs nor delete`)
        }
        if (edit.delete === true) deletions.push(idx)
      }
      break
    }
    case 'replaceRange': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || block.type === 'table' || block.type === 'image' || block.type === 'passthrough' || hardProtected(block)) throw new Error('protected block')
      const runs = block.runs ?? []
      const text = runs.map(r => r.text ?? '').join('')
      const start = fixBoundary(text, Number(action.start))
      const end = fixBoundary(text, Number(action.end))
      if (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < start || end > text.length) throw new Error('range invalid')
      if (action.expected !== undefined && action.expected !== text.slice(start, end)) throw new Error('expected_text mismatch')
      if (!runRangeEditable(runs, start, end)) throw new Error('range crosses an unsupported structure')
      const replacement = action.replacement === undefined ? text.slice(start, end) : requirePlain(action.replacement, 'replacement')
      // Run model text uses this separator for tabs/breaks (OOXML w:tab/w:br).
      if (replacement.includes('\n') || replacement.includes('\t')) throw new Error('replacement must not contain newline or tab')
      const patch = action.format ?? {}
      const left = sliceRuns(runs, 0, start)
      const middle = sliceRuns(runs, start, end)
      const right = sliceRuns(runs, end, text.length)
      let midRuns = replacement === '' ? [] : []
      if (replacement !== '') {
        if (middle.length && middle.every(r => r.text !== '')) {
          // Rewrite the selected text while preserving the selection's runs.
          const total = middle.reduce((n, r) => n + (r.text ?? '').length, 0)
          let consumed = 0
          for (const run of middle) {
            const len = (run.text ?? '').length
            const take = consumed + len >= total ? replacement.length : Math.round(replacement.length * (len / total))
            const piece = replacement.slice(consumed, take)
            if (piece) midRuns.push({ ...run, text: piece })
            consumed = take
          }
          if (midRuns.length === 0) midRuns = [{ text: replacement }]
        } else {
          const base = runs[0] ? { ...runs[0], text: replacement } : { text: replacement }
          delete base.image; delete base.math; delete base.link; delete base.commentIds
          midRuns = [base]
        }
      }
      if (midRuns.length) midRuns = setRunFlags(midRuns, 0, replacement.length, patch)
      else if (Object.keys(patch).length && replacement === '') {
        // formatting-only on an empty selection is a no-op
      }
      const next = mergeRuns([...left, ...midRuns, ...right])
      const g = generatedParagraph(doc, block, next, {})
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
      break
    }
    case 'formatRange': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || block.type === 'table' || block.type === 'image' || block.type === 'passthrough' || hardProtected(block)) throw new Error('protected block')
      const runs = block.runs ?? []
      const text = runs.map(r => r.text ?? '').join('')
      const start = fixBoundary(text, Number(action.start))
      const end = fixBoundary(text, Number(action.end))
      if (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < start || end > text.length) throw new Error('range invalid')
      if (action.expected !== undefined && action.expected !== text.slice(start, end)) throw new Error('expected_text mismatch')
      if (!runRangeEditable(runs, start, end)) throw new Error('range crosses an unsupported structure')
      const patch = action.format ?? {}
      for (const key of Object.keys(patch)) {
        if (!['bold', 'italic', 'underline', 'color'].includes(key)) throw new Error(`unsupported format field ${key}`)
      }
      if (patch.color !== undefined && patch.color !== null && patch.color !== 'auto' && !HEX.test(String(patch.color))) throw new Error('color must be hex')
      const next = setRunFlags(runs, start, end, {
        bold: patch.bold,
        italic: patch.italic,
        underline: patch.underline,
        color: patch.color,
      })
      const g = generatedParagraph(doc, block, next, {})
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
      break
    }
    case 'setStyle': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || block.type === 'table' || block.type === 'image' || block.type === 'passthrough' || hardProtected(block)) throw new Error('protected block')
      const style = String(action.style ?? '')
      if (!STYLE_RE.test(style)) throw new Error('invalid style')
      const g = generatedParagraph(doc, block, block.runs ?? [{ text: '' }], { styleId: style })
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
      break
    }
    case 'insertParagraph': {
      // after/before: docxIndex of an original visible block; style optional.
      const style = action.style ? String(action.style) : 'Normal'
      if (!STYLE_RE.test(style)) throw new Error('invalid style')
      const runs = Array.isArray(action.runs) && action.runs.length ? action.runs : [{ text: requirePlain(action.text ?? '', 'paragraph') }]
      if (runs.length > MAX_RUNS) throw new Error('too many runs')
      for (const r of runs) requirePlain(r.text ?? '', 'run')
      const headingMatch = /^Heading([1-9])$/.exec(style)
      const generated = {
        type: headingMatch ? 'heading' : 'paragraph',
        ...(headingMatch ? { level: Number(headingMatch[1]) } : {}),
        styleId: style === 'Normal' ? undefined : style,
        runs: runs.map(styleRun),
      }
      const list = action.list
      if (list) {
        if (!['bullet', 'ordered'].includes(list.kind)) throw new Error('invalid list kind')
        if (!/^[A-Za-z0-9]{1,20}$/.test(String(list.numId))) throw new Error('invalid numId')
        generated.type = 'listItem'
        generated.list = { kind: list.kind, numId: String(list.numId), ilvl: Number(list.ilvl ?? 0) }
        if (action.numDef) {
          if (!['bullet', 'ordered'].includes(action.numDef.kind)) throw new Error('invalid numDef.kind')
          options.numbering = options.numbering ?? {}
          options.numbering.newDefs = [...(options.numbering.newDefs ?? []), {
            numId: String(list.numId),
            kind: action.numDef.kind,
            ...(action.numDef.levels ? { levels: action.numDef.levels } : {}),
          }]
        }
      }
      const plan = { kind: 'generated', block: generated }
      if (action.after !== undefined) insertions.push({ after: Number(action.after), plan })
      else if (action.before !== undefined) insertions.push({ before: Number(action.before), plan })
      else throw new Error('insertParagraph needs before or after')
      break
    }
    case 'deleteParagraph': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || block.type === 'table' || block.type === 'image' || block.type === 'passthrough' || hardProtected(block)) throw new Error('protected block')
      deletions.push(idx)
      break
    }
    case 'mergeParagraphs': {
      // Merge `docxIndex` (the second paragraph) into the preceding visible
      // block `into`: concatenate runs and delete the second block.
      const into = Number(action.into)
      const from = Number(action.docxIndex)
      const a = originalBlock(doc, into)
      const b = originalBlock(doc, from)
      for (const block of [a, b]) {
        if (block.hidden || !['paragraph', 'heading', 'listItem'].includes(block.type) || hardProtected(block)) throw new Error('merge requires editable paragraphs')
      }
      if (!runRangeEditable(b.runs ?? [], 0, b.runs ? (b.runs.reduce((n, r) => n + (r.text ?? '').length, 0)) : 0)) throw new Error('merge source crosses unsupported structure')
      const aRuns = a.runs ?? [{ text: '' }]
      const bRuns = b.runs ?? []
      const combined = mergeRuns([...aRuns, ...bRuns])
      const g = generatedParagraph(doc, a, combined, {})
      edits[String(into)] = { kind: 'generated', docxIndex: into, block: g }
      deletions.push(from)
      break
    }
    case 'setTableCell': {
      // patched in place on the table original XML: only the requested cell's
      // paragraph text changes, every other row/cell/tblPr stays byte-exact.
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.type !== 'table' || !block.table) throw new Error('not a table')
      const table = block.table
      const row = Number(action.row), col = Number(action.col)
      const cell = table.rows?.[row]?.[col]
      if (!cell) throw new Error('cell not found')
      if (action.expected !== undefined && action.expected !== (cell.paras ?? []).join('\n')) throw new Error('expected_text mismatch')
      const paras = action.paras
      if (!Array.isArray(paras) || !paras.length || paras.length > 20) throw new Error('paras must be 1..20')
      for (const p of paras) requirePlain(p, 'cell paragraph')
      // Build a patched table XML via patchTableCellTexts, preserving the
      // original table bytes for every other cell.
      const patches = []
      for (let r = 0; r < table.rows.length; r++) {
        const rowPatches = []
        for (let c = 0; c < (table.rows[r]?.length ?? 0); c++) {
          rowPatches.push(r === row && c === col ? paras : null)
        }
        patches.push(rowPatches)
      }
      const rebuilt = engine.patchTableCellTexts(block.originalXml, patches, table)
      if (!rebuilt || rebuilt === block.originalXml) throw new Error('table patch produced no change')
      edits[String(idx)] = { kind: 'xml', xml: rebuilt, docxIndex: idx }
      break
    }
    case 'imageSize': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.type !== 'image' || !block.originalXml) throw new Error('not an image block')
      const widthPx = Number(action.widthPx), heightPx = Number(action.heightPx)
      if (!(widthPx > 4 && widthPx < 4000 && heightPx > 4 && heightPx < 4000)) throw new Error('image size out of range')
      const rebuilt = engine.patchDrawingExtent(block.originalXml, widthPx, heightPx)
      if (rebuilt === block.originalXml) throw new Error('image extent unchanged')
      edits[String(idx)] = { kind: 'xml', xml: rebuilt, docxIndex: idx }
      break
    }
    case 'splitParagraph': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || !['paragraph', 'heading', 'listItem'].includes(block.type) || hardProtected(block)) throw new Error('split requires an editable paragraph')
      const runs = block.runs ?? []
      const text = runs.map(r => r.text ?? '').join('')
      const at = fixBoundary(text, Number(action.at))
      if (!Number.isInteger(at) || at < 0 || at > text.length) throw new Error('split index invalid')
      if (action.expected !== undefined && action.expected !== text) throw new Error('expected_text mismatch')
      if (!runRangeEditable(runs, 0, text.length)) throw new Error('paragraph contains unsupported structure')
      const left = mergeRuns(sliceRuns(runs, 0, at))
      const rightRunsRaw = sliceRuns(runs, at, text.length)
      const right = rightRunsRaw.length ? mergeRuns(rightRunsRaw) : (runs[0] ? [{ ...runs[0], text: '', rawRPr: undefined }] : [{ text: '' }])
      const leftGen = generatedParagraph(doc, block, left.length ? left : [{ text: '' }], {})
      const rightGen = generatedParagraph(doc, block, right, {})
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: leftGen }
      insertions.push({ after: idx, plan: { kind: 'generated', block: rightGen } })
      break
    }
    case 'replaceRuns': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || !['paragraph', 'heading', 'listItem'].includes(block.type) || hardProtected(block)) throw new Error('protected block')
      if (!Array.isArray(action.runs) || action.runs.length === 0 || action.runs.length > MAX_RUNS) throw new Error('runs 1..' + MAX_RUNS)
      for (const run of action.runs) requirePlain(run.text ?? '', 'run')
      const g = generatedParagraph(doc, block, backfillRawRPr(block.runs, action.runs), {
        styleId: action.style,
        type: action.type,
        ...(action.list !== undefined ? { list: action.list } : {}),
      })
      if (action.style !== undefined) {
        if (action.style === 'Normal') {
          delete g.styleId
          if (action.type === undefined) g.type = 'paragraph'
        } else g.styleId = action.style
      }
      if (action.list !== undefined) {
        if (action.list === null) { delete g.list; if (g.type === 'listItem') g.type = 'paragraph' }
        else {
          if (!['bullet', 'ordered'].includes(action.list.kind)) throw new Error('invalid list kind')
          g.type = 'listItem'
          g.list = action.list
          if (!doc.numbering?.get(String(action.list.numId))) {
            options.numbering = options.numbering ?? {}
            options.numbering.newDefs = [...(options.numbering.newDefs ?? []), { numId: String(action.list.numId), kind: action.list.kind }]
          }
        }
      }
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
      break
    }
    case 'replaceTableCellRuns': {
      // Rich runs inside one cell paragraph; other cells untouched. Patched in
      // place on the table original XML so table bytes survive.
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.type !== 'table' || !block.table) throw new Error('not a table')
      const row = Number(action.row), col = Number(action.col)
      const cell = block.table.rows?.[row]?.[col]
      if (!cell) throw new Error('cell not found')
      const paras = action.paras
      if (!Array.isArray(paras) || !paras.length || paras.length > 20) throw new Error('paras 1..20')
      const formatParas = paras.map(para => {
        if (!Array.isArray(para?.runs) || !para.runs.length || para.runs.length > MAX_RUNS) throw new Error('para.runs 1..' + MAX_RUNS)
        for (const run of para.runs) requirePlain(run.text ?? '', 'run')
        return para
      })
      const original = cell.richParas?.[0]
      const format = original?.format
      const styleId = original?.styleId
      const patches = []
      for (let r = 0; r < block.table.rows.length; r++) {
        const rowPatches = []
        for (let c = 0; c < (block.table.rows[r]?.length ?? 0); c++) {
          if (r === row && c === col) {
            rowPatches.push(formatParas.map(para => ({
              runs: backfillRawRPr((block.table.rows?.[row]?.[col]?.richParas ?? []).flatMap(p => p.runs ?? []), para.runs).map(styleRun),
              ...(para.styleId !== undefined ? { styleId: para.styleId } : styleId ? { styleId } : {}),
              ...(format ? { format, original: format } : {}),
            })))
          } else rowPatches.push(null)
        }
        patches.push(rowPatches)
      }
      const rebuilt = engine.patchTableCellTexts(block.originalXml, patches, block.table)
      if (!rebuilt || rebuilt === block.originalXml) throw new Error('table patch produced no change')
      edits[String(idx)] = { kind: 'xml', xml: rebuilt, docxIndex: idx }
      break
    }
    case 'tableEdit': {
      // Row/column structural edits: rebuild only the targeted table XML from
      // its parsed TableModel (other top-level blocks stay original bytes).
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.type !== 'table' || !block.table) throw new Error('not a table')
      const model = JSON.parse(JSON.stringify(block.table))
      const rows = model.rows
      const rowCount = rows.length
      const colCount = Math.max(0, ...rows.map(r => r.length))
      const makeCell = () => ({ paras: [''], richParas: [{ runs: [{ text: '' }] }] })
      const cloneCell = (c) => {
        const copy = JSON.parse(JSON.stringify(c))
        if (!Array.isArray(copy.paras) || !copy.paras.length) copy.paras = ['']
        return copy
      }
      const edit = action.edit
      const index = Number(action.index ?? 0)
      if (edit === 'insert_row') {
        if (index < 0 || index > rowCount) throw new Error('row index out of range')
        rows.splice(index, 0, Array.from({ length: Math.max(1, colCount) }, makeCell))
        if (Array.isArray(model.repeatHeaderRows)) model.repeatHeaderRows.splice(index, 0, null)
        if (Array.isArray(model.rowHeightsTwips)) model.rowHeightsTwips.splice(index, 0, null)
        if (Array.isArray(model.rowHeightRules)) model.rowHeightRules.splice(index, 0, null)
        if (Array.isArray(model.rawTrPrs)) model.rawTrPrs.splice(index, 0, null)
        if (Array.isArray(model.rowRevisions)) model.rowRevisions.splice(index, 0, null)
      } else if (edit === 'delete_row') {
        if (rowCount <= 1) throw new Error('cannot delete the only row')
        if (index < 0 || index >= rowCount) throw new Error('row index out of range')
        rows.splice(index, 1)
        if (Array.isArray(model.repeatHeaderRows)) model.repeatHeaderRows.splice(index, 1)
        if (Array.isArray(model.rowHeightsTwips)) model.rowHeightsTwips.splice(index, 1)
        if (Array.isArray(model.rowHeightRules)) model.rowHeightRules.splice(index, 1)
        if (Array.isArray(model.rawTrPrs)) model.rawTrPrs.splice(index, 1)
        if (Array.isArray(model.rowRevisions)) model.rowRevisions.splice(index, 1)
      } else if (edit === 'insert_column') {
        if (index < 0 || index > colCount) throw new Error('col index out of range')
        for (const row of rows) row.splice(index, 0, makeCell())
        if (Array.isArray(model.colWidthsPct) && model.colWidthsPct.length === colCount) {
          const total = model.colWidthsPct.reduce((a, b) => a + b, 0) || 100
          model.colWidthsPct.splice(index, 0, total / Math.max(1, colCount))
          const sum = model.colWidthsPct.reduce((a, b) => a + b, 0)
          model.colWidthsPct = model.colWidthsPct.map(v => v * total / sum)
        }
        if (Array.isArray(model.colWidthsTwips) && model.colWidthsTwips.length === colCount) {
          const avg = Math.round(model.colWidthsTwips.reduce((a, b) => a + b, 0) / Math.max(1, colCount))
          model.colWidthsTwips.splice(index, 0, avg)
        }
      } else if (edit === 'delete_column') {
        if (colCount <= 1) throw new Error('cannot delete the only column')
        if (index < 0 || index >= colCount) throw new Error('col index out of range')
        for (const row of rows) if (index < row.length) row.splice(index, 1)
        if (Array.isArray(model.colWidthsPct) && model.colWidthsPct.length === colCount) model.colWidthsPct.splice(index, 1)
        if (Array.isArray(model.colWidthsTwips) && model.colWidthsTwips.length === colCount) model.colWidthsTwips.splice(index, 1)
      } else throw new Error('unknown table edit ' + edit)
      model.rows = rows
      const rebuilt = engine.generateTableModelXml(model, block.originalXml)
      if (!rebuilt || rebuilt === block.originalXml) throw new Error('table edit produced no change')
      edits[String(idx)] = { kind: 'xml', xml: rebuilt, docxIndex: idx }
      break
    }
    case 'setList': {
      const idx = Number(action.docxIndex)
      const block = originalBlock(doc, idx)
      if (block.hidden || !['paragraph', 'heading', 'listItem'].includes(block.type) || hardProtected(block)) throw new Error('protected block')
      let list = null
      if (action.kind) {
        if (!['bullet', 'ordered'].includes(action.kind)) throw new Error('invalid list kind')
        const numId = String(action.numId ?? '')
        if (!/^[A-Za-z0-9]{1,20}$/.test(numId)) throw new Error('invalid numId')
        list = { kind: action.kind, numId, ilvl: Number(action.ilvl ?? 0) }
        // Ensure the numbering definition exists (append-only).
        const existing = doc.numbering?.get(numId)
        if (!existing) {
          options.numbering = options.numbering ?? {}
          options.numbering.newDefs = [...(options.numbering.newDefs ?? []), { numId, kind: action.kind }]
        }
      }
      const g = generatedParagraph(doc, block, block.runs?.length ? block.runs : [{ text: '' }], {
        list,
        type: list ? 'listItem' : 'paragraph',
      })
      if (list) {
        g.type = 'listItem'
        g.list = list
      } else {
        delete g.list
        if (g.type === 'listItem') g.type = 'paragraph'
      }
      edits[String(idx)] = { kind: 'generated', docxIndex: idx, block: g }
      break
    }
    default:
      throw new Error(`unsupported docx action ${action.action}`)
  }

  const plan = buildSavePlan(doc, { edits, insertions, deletions })
  const out = await engine.saveDocx(doc, plan, options)
  return {
    bytes: out,
    meta: {
      blocks: blocks.length,
      plan: plan.length,
      generated: plan.filter(p => p.kind !== 'original').length,
      original: plan.filter(p => p.kind === 'original').length,
    },
  }
}

async function readStdin() {
  const chunks = []
  let total = 0
  for await (const chunk of process.stdin) {
    total += chunk.length
    if (total > MAX_INPUT_BYTES + 4 * 1024 * 1024) throw new Error('request too large')
    chunks.push(chunk)
  }
  return Buffer.concat(chunks)
}

async function main() {
  const [action, input, output] = process.argv.slice(2)
  const bytes = fs.readFileSync(input)
  if (!bytes.length || bytes.length > MAX_INPUT_BYTES) throw new Error('input size out of range')
  if (action === 'parse') {
    const view = await parseCommand(bytes)
    fs.writeFileSync(output, JSON.stringify(view), { flag: 'wx' })
    return { ok: true, blocks: view.blocks.length, schema: view.schema }
  }
  if (action === 'apply') {
    const request = JSON.parse((await readStdin()).toString('utf8') || '{}')
    const result = await applyAction(bytes, request)
    if (result.bytes.length > MAX_OUTPUT_BYTES) throw new Error('output exceeds limit')
    fs.writeFileSync(output, result.bytes, { flag: 'wx' })
    return { ok: true, meta: result.meta }
  }
  throw new Error(`Unknown docx command ${action}`)
}

module.exports = { parseCommand, applyAction, buildSavePlan }
if (require.main === module) {
  main().then(value => process.stdout.write(JSON.stringify(value))).catch(error => {
    process.stderr.write(String(error && error.stack ? error.stack : error).slice(0, 4096))
    process.exitCode = 1
  })
}
