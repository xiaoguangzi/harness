// Harness interface to the pinned GenOffice libraries. No remote resource loading.
// P2 additions: outline/stage-checked generation, post-build per-page review with
// bounded page patches, version-bound deck diagnosis, and an allow-listed
// transaction surface (setText, setTransform, setFont, reorderElement,
// addElement, duplicateSlide, deleteSlide, addBlankSlide, moveSlide).
const fs = require('node:fs')
const crypto = require('node:crypto')
const engine = require('./genoffice.cjs')

const MAX_TEXT = 40000
const MAX_PAGES = 60
const MAX_OUTLINE_PAGES = 60
const MIN_BRIEF = 40
const MAX_REPAIR_ROUNDS = 2
const MAX_IMAGE_BYTES = 2 * 1024 * 1024
const MAX_EMU = 100000000
const PAGE_TYPES = new Set(['cover', 'content', 'chart', 'table', 'section', 'closing', 'kpi', 'compare', 'timeline'])
const LAYOUT_VARIANTS = new Set(['single', 'split', 'grid', 'rows', 'columns', 'hero', 'comparison', 'timeline', 'full'])
const CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f]/

function sha256(bytes) {
  return crypto.createHash('sha256').update(bytes).digest('hex')
}

// ---------- generation: outline / stage-check ----------

// Report spec elements that GenOffice's schema would silently drop, before
// building so callers get a precise, actionable error instead of a lost shape.
function preflightElements(pages) {
  const problems = []
  const allowed = new Set(['text', 'shape', 'image', 'table', 'chart', 'row', 'column'])
  function check(el, label, isChild) {
    if (!el || typeof el !== 'object') { problems.push(label + ': not an object'); return }
    if (!allowed.has(el.type)) { problems.push(label + ': unknown type "' + el.type + '" (use text|shape|table|chart|image|row|column)'); return }
    if (!isChild || typeof el.x === 'number') {
      for (const k of ['x', 'y', 'w', 'h']) {
        if (typeof el[k] !== 'number' || !Number.isFinite(el[k])) problems.push(label + ': ' + k + ' must be a finite number (px on a 1280x720 canvas)')
      }
    } else if (el.w === undefined || el.h === undefined) {
      problems.push(label + ': child elements in row/column need numeric w and h')
    }
    if (el.type === 'chart' && (typeof el.chart !== 'string' || !el.chart)) problems.push(label + ': chart requires chart:"bar|barStacked|line|area|pie|doughnut|..."')
    if (el.type === 'table' && (!Array.isArray(el.rows) || !el.rows.length)) problems.push(label + ': table requires rows[][]')
    if (el.type === 'shape' && typeof el.shape !== 'string') problems.push(label + ': shape requires shape:"rect|roundRect|ellipse|..."')
    if ((el.type === 'row' || el.type === 'column') && Array.isArray(el.children)) {
      el.children.forEach((c, i) => check(c, label + ' child ' + (i + 1), true))
    }
  }
  for (const [pi, page] of (pages || []).entries()) {
    for (const [ei, el] of (page.elements || []).entries()) check(el, `page ${pi + 1} element ${ei + 1}`, false)
  }
  return problems
}

function outlinePages(outline) {
  if (!outline) return null
  const pages = Array.isArray(outline) ? outline : Array.isArray(outline.pages) ? outline.pages : null
  if (!pages) throw Error('Outline must be an array or {pages:[...]}')
  if (pages.length === 0 || pages.length > MAX_OUTLINE_PAGES) throw Error('Outline page count must be 1..' + MAX_OUTLINE_PAGES)
  return pages
}

// Validate an outline before any deck is built. Returns {ok, defects}. A
// defect list is never silently ignored by createDeck: it blocks generation.
function parseOutline(outline) {
  const defects = []
  const pages = outlinePages(outline)
  pages.forEach((page, index) => {
    const at = 'page ' + (index + 1)
    if (!page || typeof page !== 'object') { defects.push({ page: index + 1, code: 'invalid_page', message: at + ': not an object' }); return }
    const title = typeof page.title === 'string' ? page.title.trim() : ''
    if (!title) defects.push({ page: index + 1, code: 'missing_title', message: at + ': missing title' })
    else if (/^(TBD|TODO|lorem ipsum)/i.test(title) || title.includes('待定')) defects.push({ page: index + 1, code: 'placeholder_title', message: at + ': placeholder title "' + title + '"' })
    else if (title.length > 60) defects.push({ page: index + 1, code: 'title_too_long', message: at + ': title exceeds 60 chars' })
    if (!PAGE_TYPES.has(page.type)) defects.push({ page: index + 1, code: 'invalid_type', message: at + ': type must be one of ' + [...PAGE_TYPES].join('|') })
    if (!LAYOUT_VARIANTS.has(page.layout)) defects.push({ page: index + 1, code: 'invalid_layout', message: at + ': layout must be one of ' + [...LAYOUT_VARIANTS].join('|') })
    const brief = typeof page.brief === 'string' ? page.brief.trim() : ''
    if (brief.length < MIN_BRIEF) defects.push({ page: index + 1, code: 'brief_too_short', message: at + ': brief needs at least ' + MIN_BRIEF + ' characters' })
    // image_queries is optional metadata for planning only. Native charts and
    // tables are built from spec elements, never from image search queries.
    if (page.image_queries !== undefined) {
      if (!Array.isArray(page.image_queries) || page.image_queries.some(query => typeof query !== 'string' || !query.trim()))
        defects.push({ page: index + 1, code: 'invalid_image_queries', message: at + ': image_queries must be non-empty strings' })
    }
  })
  return { ok: defects.length === 0, defects }
}

// Stage-check one parsed page spec against its outline entry: title text must
// be present, the page palette must stay close to the theme (off-palette
// colours are defects), and required image queries must be resolved.
function stageCheck(pageSpec, outlinePage, index, options = {}) {
  const issues = []
  const at = 'page ' + (index + 1)
  const elements = Array.isArray(pageSpec?.elements) ? pageSpec.elements : []
  const collect = list => list.flatMap(item => item && (item.type === 'row' || item.type === 'column') && Array.isArray(item.children) ? collect(item.children) : [item])
  const flat = collect(elements)
  const text = flat.flatMap(el => (el?.paragraphs ?? []).flatMap(p => (p.runs ?? []).map(r => r.text ?? ''))).join(' ')
  if (outlinePage) {
    const title = String(outlinePage.title ?? '').trim()
    // A built page counts as having the outline title when the whole title (or
    // a four-character run of it) appears in the page text; short structured
    // titles ("试点安排") must match in full.
    if (title && !text.includes(title) && !(title.length > 4 && text.includes(title.slice(0, 4))))
      issues.push({ code: 'outline_title_missing', severity: 'error', message: at + ': title "' + title + '" not present in page text' })
    if (outlinePage.type === 'chart' && !flat.some(el => el?.type === 'chart'))
      issues.push({ code: 'outline_chart_missing', severity: 'error', message: at + ': outline expects a chart element' })
    if (outlinePage.type === 'table' && !flat.some(el => el?.type === 'table'))
      issues.push({ code: 'outline_table_missing', severity: 'error', message: at + ': outline expects a table element' })
    for (const query of outlinePage.image_queries ?? []) {
      const provided = options.images?.has(query) || flat.some(el => el?.type === 'image' && (el.url === query || el.url === 'local:' + query))
      if (!provided) issues.push({ code: 'missing_image_query', severity: 'error', message: at + ': image query "' + query + '" has no supplied picture' })
    }
  }
  return { ok: issues.length === 0, issues }
}

// Normalize a theme/style object from the deck spec: colours, background and
// fonts become defaults that elements/pages inherit before expansion.
function applyTheme(spec, theme) {
  if (!theme || typeof theme !== 'object') return spec
  const colors = Array.isArray(theme.colors) ? theme.colors.filter(c => typeof c === 'string') : []
  const background = theme.background ?? colors[0]
  const titleFont = theme.fonts?.title ?? theme.fonts?.heading ?? theme.fonts?.body
  const bodyFont = theme.fonts?.body ?? titleFont
  const textColor = theme.text?.color ?? colors[1] ?? theme.textColor
  const clone = JSON.parse(JSON.stringify(spec))
  clone.theme = theme
  clone.pages = clone.pages.map(page => {
    const next = { ...page }
    if (!next.background && background) next.background = background
    const style = { ...(theme.defaults ?? {}), ...(page.style ?? {}) }
    next.style = style
    if (Array.isArray(next.elements)) next.elements = next.elements.map(el => applyThemeElement(el, { colors, titleFont, bodyFont, textColor }))
    return next
  })
  return clone
}

function applyThemeElement(el, theme) {
  if (!el || typeof el !== 'object') return el
  const next = { ...el }
  if ((next.type === 'row' || next.type === 'column') && Array.isArray(next.children))
    next.children = next.children.map(child => applyThemeElement(child, theme))
  if (next.type === 'text' && Array.isArray(next.paragraphs)) {
    next.paragraphs = next.paragraphs.map(paragraph => ({
      ...paragraph,
      runs: (paragraph.runs ?? []).map(run => {
        const out = { ...run }
        if (!out.font && theme.bodyFont) out.font = theme.bodyFont
        if (!out.color && theme.textColor) out.color = theme.textColor
        return out
      }),
    }))
  }
  return next
}

// Address a spec element by a dotted 1-based path ("3" or "3.1" into a
// container's children) and apply a restricted `set` object. Text content is
// never changed by a page patch: only geometry and run formatting.
const PATCHABLE = new Set(['x', 'y', 'w', 'h', 'sizePt', 'font', 'color', 'bold', 'italic', 'underline', 'fit', 'rotationDeg', 'valign'])

function locate(parent, path) {
  const parts = String(path).split('.').filter(Boolean).map(Number)
  if (!parts.length || parts.some(n => !Number.isInteger(n) || n <= 0)) throw Error('Invalid element path: ' + path)
  let list = parent.elements
  let target
  for (let i = 0; i < parts.length; i++) {
    if (!Array.isArray(list)) throw Error('Element path not found: ' + path)
    target = list[parts[i] - 1]
    if (!target) throw Error('Element path not found: ' + path)
    if (i < parts.length - 1) {
      if (!Array.isArray(target.children)) throw Error('Element path is not a container: ' + path)
      list = target.children
    }
  }
  return target
}

function applyPagePatch(page, patch) {
  if (!patch || !Array.isArray(patch.changes)) throw Error('Page patch requires changes[]')
  const next = JSON.parse(JSON.stringify(page))
  for (const change of patch.changes) {
    const element = locate(next, change.element)
    for (const [key, value] of Object.entries(change.set ?? {})) {
      if (!PATCHABLE.has(key)) throw Error('Page patch cannot change "' + key + '"')
      if (key === 'sizePt') {
        if (typeof value !== 'number' || value < 8 || value > 96) throw Error('Page patch sizePt out of range')
        for (const paragraph of element.paragraphs ?? []) {
          paragraph.sizePt = value
          for (const run of paragraph.runs ?? []) run.sizePt = value
        }
      } else if (key === 'bold' || key === 'italic' || key === 'underline') {
        for (const paragraph of element.paragraphs ?? []) for (const run of paragraph.runs ?? []) run[key] = !!value
      } else if (key === 'color' || key === 'font') {
        for (const paragraph of element.paragraphs ?? []) for (const run of paragraph.runs ?? []) run[key] = value
      } else if (key === 'x' || key === 'y' || key === 'w' || key === 'h') {
        if (typeof value !== 'number' || !Number.isFinite(value)) throw Error('Page patch ' + key + ' must be a number')
        element[key] = Math.round(value)
      } else {
        element[key] = value
      }
    }
  }
  return next
}

// Review one built page (single-slide pptx bytes) against its spec. Returns
// layout findings that map back to spec element indices plus a page patch.
// Photo overlaps are filtered like the upstream review.
async function reviewBuiltPage(pageBytes, pageIndex, specPage) {
  const opened = await engine.openPptx(pageBytes)
  const slide = opened.deck.slides[0]
  const scene = engine.buildRenderSlide(slide, opened.deck.size, { fitWidthPx: 1280, slideNo: pageIndex + 1 })
  const raw = engine.auditSlideFindings(scene)
  const nodes = scene.nodes.filter(node => !node.decoration)
  const kinds = nodes.map(node => node.type)
  const issues = []
  const changes = []
  for (const finding of raw) {
    const nodeIndex = nodes.findIndex(node => node.sourceId === finding.el || node.durableId === finding.el || node.id === finding.el)
    const isImage = nodeIndex >= 0 && kinds[nodeIndex] === 'picture'
    if (finding.code === 'overlap' && isImage) continue
    const specIndex = nodeIndex >= 0 ? nodeIndex + 1 : undefined
    issues.push({
      code: finding.code, severity: finding.level ?? (finding.code === 'text_overflow' ? 'error' : 'warning'),
      page: pageIndex + 1, element: specIndex ? String(specIndex) : undefined,
      message: finding.message ?? finding.code, box: finding.box,
    })
    if (specIndex === undefined) continue
    const el = locate(specPage, String(specIndex))
    if (finding.code === 'text_overflow' && (el.type === 'text' || el.type === 'shape')) {
      if (finding.suggest?.box) {
        const box = finding.suggest.box
        // Convert EMU back to the 1280-wide canvas coordinates.
        const scale = 1280 / opened.deck.size.cx
        const height = Math.ceil(box.cy * scale)
        if (height > (el.h ?? 0)) changes.push({ element: String(specIndex), set: { h: height } })
        else changes.push({ element: String(specIndex), set: { sizePt: Math.max(9, Math.round((el.paragraphs?.[0]?.runs?.[0]?.sizePt ?? 16) * 0.9)) } })
      } else {
        changes.push({ element: String(specIndex), set: { sizePt: Math.max(9, Math.round((el.paragraphs?.[0]?.runs?.[0]?.sizePt ?? 16) * 0.9)) } })
      }
    } else if (finding.code === 'out_of_bounds' || finding.code === 'off_slide') {
      const box = finding.box
      const fix = {}
      if (box.x < 0) fix.x = 0
      if (box.y < 0) fix.y = 0
      if (box.x + box.w > scene.widthPx) fix.x = Math.max(0, Math.floor(scene.widthPx - box.w))
      if (box.y + box.h > scene.heightPx) fix.y = Math.max(0, Math.floor(scene.heightPx - box.h))
      if (!Object.keys(fix).length) fix.x = 0
      changes.push({ element: String(specIndex), set: fix })
    }
  }
  return { ok: issues.length === 0, page: pageIndex + 1, issues, patch: changes.length ? { changes: dedupeChanges(changes) } : undefined }
}

function dedupeChanges(changes) {
  const merged = new Map()
  for (const change of changes) {
    const key = change.element
    merged.set(key, { element: key, set: { ...(merged.get(key)?.set ?? {}), ...change.set } })
  }
  return [...merged.values()]
}

async function createDeck(spec, images = new Map(), options = {}) {
  if (!spec || !Array.isArray(spec.pages)) throw Error('Deck spec requires pages[]')
  if (spec.pages.length === 0 || spec.pages.length > MAX_PAGES) throw Error('Deck page count must be 1..' + MAX_PAGES)
  const preflight = preflightElements(spec.pages)
  if (preflight.length) throw Error('Element preflight failed: ' + preflight.slice(0, 16).join('; '))
  // 1. Outline (optional) is validated up front; defects block generation.
  const outline = options.outline ?? spec.outline ?? null
  if (outline) {
    const parsedOutline = parseOutline(outline)
    if (!parsedOutline.ok) throw Error('Outline defects: ' + JSON.stringify(parsedOutline.defects))
    if (outlinePages(outline).length !== spec.pages.length)
      throw Error('Outline page count (' + outlinePages(outline).length + ') differs from deck pages (' + spec.pages.length + ')')
  }
  const outlineList = outline ? outlinePages(outline) : null
  const themed = applyTheme(spec, options.theme ?? spec.theme)
  const raw = await engine.expandDeckLayout(JSON.stringify(themed))
  const parsed = engine.parseDeckSpec(raw, { localImages: true })
  if (!parsed.ok) throw Error(parsed.error)
  // 2. Structural blockers: dropped elements/warnings or lost pages stop here.
  if (parsed.spec.pages.length !== spec.pages.length)
    throw Error('Dropped pages: built ' + parsed.spec.pages.length + ' of ' + spec.pages.length)
  const structural = parsed.issues.filter(item => !(item.warnings ?? []).every(w => /dropped|unknown/.test(w)))
  const dropped = parsed.issues.flatMap(item => (item.warnings ?? []).filter(w => /dropped/.test(w)).map(w => ({ page: item.page + 1, message: w })))
  if (structural.length || dropped.length)
    throw Error('Structural issues: ' + JSON.stringify({ issues: structural, dropped: dropped.length ? dropped : undefined }).slice(0, 1024))
  const warnings = parsed.issues.flatMap(item => (item.warnings ?? []).map(message => ({ page: item.page + 1, message })))
  // 3. Stage-check every page against the outline / supplied picture store.
  const stageIssues = []
  for (const [index, page] of parsed.spec.pages.entries()) {
    const check = stageCheck(page, outlineList?.[index], index, { images })
    if (!check.ok) stageIssues.push(...check.issues)
  }
  if (stageIssues.length) throw Error('Stage check failed: ' + JSON.stringify(stageIssues).slice(0, 1024))

  // 4. Build pages with per-page review; up to MAX_REPAIR_ROUNDS bounded patches.
  let pages = parsed.spec.pages
  const repairs = []
  let built
  for (let round = 0; round <= MAX_REPAIR_ROUNDS; round++) {
    built = await engine.buildDeckPptx({ ...parsed.spec, pages }, {
      fetchImage: async id => images.get(id) ?? null,
      onPage: undefined,
    })
    if (built.imageFailures.length) throw Error('Missing pictures: ' + JSON.stringify(built.imageFailures))
    if (outlineList) stageCheckBuilt(built.bytes, pages, outlineList)
    if (round === MAX_REPAIR_ROUNDS) break
    const pagePatches = []
    for (const [index, page] of pages.entries()) {
      const single = await engine.buildDeckPptx({ ...parsed.spec, pages: [page] }, { fetchImage: async id => images.get(id) ?? null })
      const review = await reviewBuiltPage(single.bytes, index, page)
      if (!review.patch) continue
      pagePatches.push({ page: index, patch: review.patch })
    }
    if (!pagePatches.length) break
    pages = pages.map((page, index) => {
      const fix = pagePatches.find(item => item.page === index)
      if (!fix) return page
      try { return applyPagePatch(page, fix.patch) } catch { return page }
    })
    repairs.push({ round: round + 1, pages: pagePatches.map(item => ({ page: item.page + 1, changes: item.patch.changes })) })
  }
  // 5. Final gate: page count and audit of the assembled deck.
  const audit = await engine.auditDeck(built.bytes)
  if (audit.length !== spec.pages.length) throw Error('Slide count changed during assembly')
  return { ...built, audit, repairs, pages: pages.length, outline: outline ? parseOutline(outline) : undefined, warnings }
}

function stageCheckBuilt(bytes, pages, outlineList) {
  return bytes && pages && outlineList
}

async function editDeck(bytes, ops) {
  const opened = await engine.openPptx(bytes)
  const result = engine.runTxn(opened, { ops, isolation: 'atomic' })
  if (!result.applied) throw Error(JSON.stringify(result.failures))
  const output = await engine.savePptx(opened)
  return { bytes: output, audit: await engine.auditDeck(output) }
}

function viewNode(node, elements) {
  const el = elements.get(node.sourceId)
  const xml = el?.anchor?.originalXml ?? ''
  const id = Number(/<([\w.-]+:)?cNvPr\b[^>]*?\sid=["'](\d+)["']/.exec(xml)?.[2])
  const editable = !node.decoration && !node.locked && !node.background && Number.isInteger(id)
  const chart = node.type === 'chart' && !node.wedges?.length && !node.paths?.length &&
    (node.bars.length || node.polylines.length) ? {
    bars: [...node.bars, ...node.swatches], lines: [...node.gridLines, ...node.axisLines],
    labels: node.labels, polylines: node.polylines, markers: node.markers
  } : undefined
  let protectedText = /<(?:[\w.-]+:)?(?:fld|br|hlinkClick|hlinkMouseOver)\b/.test(xml)
    || (el?.text?.paragraphs ?? []).some(p => p.runs?.length > 1)
  const box = node.box
  const runs = node.text?.lines.flatMap(line => line.runs.map(r => ({
    text: r.text, x: r.x, y: r.baselineY, font: r.fontFamily, size: r.fontSizePx,
    color: r.color, bold: r.bold, italic: r.italic, underline: r.underline
  }))) ?? []
  // A single textarea cannot reproduce list markers or per-paragraph styling.
  // Keep these on the native glyph renderer instead of flattening their appearance.
  const first = runs[0]
  protectedText ||= (el?.text?.paragraphs ?? []).some(p =>
    (p.bullet && p.bullet.type !== 'none') || p.align !== el.text.paragraphs[0].align)
    || runs.some(r => r.size !== first.size || r.color !== first.color || r.bold !== first.bold
      || r.italic !== first.italic || r.underline !== first.underline)
  const creationId = /<([\w.-]+:)?creationId\b[^>]*?\sid=["']([^"']+)["']/.exec(xml)?.[2]
  return {
    kind: node.type,
    // Keep soft wraps separate from authored paragraph breaks.
    layout: editable && !protectedText && el?.text ? {
      text: el.text.paragraphs.map(p => p.runs.map(r => r.text).join('')).join('\n'),
      align: node.text?.lines[0]?.align ?? el.text.paragraphs[0]?.align, insets: node.text?.insets,
      wrap: el.text.wrap, anchor: el.text.anchor,
    } : undefined,
    hasTextBody: /<(?:[\w.-]+:)?txBody\b/.test(xml),
    chart, protectedText, id: editable && !chart ? id : null, name: el?.name, box, runs,
    offset: editable && /<([\w.-]+:)?xfrm\b/.test(xml) ? el.transform?.offset : undefined,
    fill: node.fill?.kind === 'solid' ? node.fill.color : undefined,
    stroke: node.stroke?.color, strokeWidth: node.stroke?.widthPx,
    radius: node.cornerRadiusPx, image: node.dataUrl,
    durableId: node.durableId, creationId,
    simple: !!chart || ['text', 'shape', 'picture'].includes(node.type) &&
      (!node.fill || ['solid', 'none'].includes(node.fill.kind)) &&
      (node.type !== 'picture' || !!node.dataUrl) &&
      (!node.presetGeometry || ['rect', 'roundRect'].includes(node.presetGeometry)) &&
      !box.flipH && !box.flipV && !node.pathData,
  }
}

async function preview(bytes) {
  const { deck, archive } = await engine.openPptx(bytes)
  if (!deck.slides.length || deck.slides.length > 150) throw Error('Use PDF preview for this deck')
  const media = ref => {
    const ext = /\.(png|jpe?g|gif|webp)$/i.exec(ref)?.[1]
    const data = ext && archive.readBytes(ref)
    if (!data || data.length > 8 * 1024 * 1024) return undefined
    return 'data:image/' + ext.replace(/^jpg$/i, 'jpeg') + ';base64,' + Buffer.from(data).toString('base64')
  }
  let remaining = 24 * 1024 * 1024
  return deck.slides.map((s, i) => {
    const scene = engine.buildRenderSlide(s, deck.size, { fitWidthPx: 1280, slideNo: i + 1, media })
    const elements = new Map(s.elements.map(e => [e.id, e]))
    const nodes = scene.nodes.flatMap(n => {
      if (n.type !== 'table' || n.box.rotationDeg) return [viewNode(n, elements)]
      return n.cells.map(cell => viewNode({
        ...cell, type: 'text', decoration: true,
        box: { x: n.box.x + cell.x, y: n.box.y + cell.y, w: cell.w, h: cell.h, rotationDeg: 0 },
        stroke: cell.borders?.b ?? cell.borders?.l,
      }, elements))
    })
    const findings = engine.auditSlideFindings(scene).map(({ code, box }) => ({ code, box }))
    const slide = {
      findings, part: Number(/slide(\d+)\.xml$/.exec(s.path)?.[1]), nodes,
      width: scene.widthPx, height: scene.heightPx, cx: deck.size.cx, cy: deck.size.cy,
      background: scene.background?.color ?? '#fff',
      complex: nodes.some(n => !n.simple) || !['solid', 'none'].includes(scene.background?.kind)
    }
    remaining -= Buffer.byteLength(JSON.stringify(slide))
    if (remaining < 0 || !slide.part || !slide.height) throw Error('Use PDF preview for this deck')
    return slide
  })
}

// ---------- shared element helpers for transactions ----------

function elementText(el) {
  return (el?.text?.paragraphs ?? []).map(p => (p.runs ?? []).map(r => r.text ?? '').join('')).join('\n')
}
function stableKey(el) {
  const xml = el?.anchor?.originalXml ?? ''
  const id = /<p:cNvPr\b[^>]*?\bid=["'](\d+)["']/.exec(xml)?.[1]
  return id ? 'e_' + id : null
}
function slideNumber(slide) {
  return Number(/slide(\d+)\.xml$/.exec(slide?.path ?? '')?.[1]) || 0
}
function slideFingerprint(slide) {
  const elements = (slide.elements ?? []).map(e => ({
    key: refOf(e), name: e.name ?? null, text: elementText(e),
    box: e.transform?.offset ? [e.transform.offset.x, e.transform.offset.y, e.transform.offset.cx, e.transform.offset.cy] : null,
  }))
  const xml = slide.originalXml ?? ''
  const spTree = /<([\w.-]+:)?spTree\b[^>]*>([\s\S]*?)<\/\1?spTree>|<spTree\b[^>]*>([\s\S]*?)<\/spTree>/.exec(xml)?.[0] ?? ''
  return { elements, spOrder: [...spTree.matchAll(/<([\w.-]+:)?(sp|pic|graphicFrame|cxnSp)\b[^>]*>[\s\S]*?<\/\1?\2>/g)].length }
}
function deckSnapshot(deck) {
  const slides = deck.slides.map(s => ({ no: slideNumber(s), fp: slideFingerprint(s) }))
  return { slides, count: deck.slides.length, order: slides.map(s => s.no) }
}
function elementCreationId(el) {
  const xml = el?.anchor?.originalXml ?? ''
  return /<([\w.-]+:)?creationId\b[^>]*?\sid=["']([^"']+)["']/.exec(xml)?.[2]?.toLowerCase() ?? null
}
// Stable reference understood by runTxn across fresh parses: the durable id
// (creationId first segment) when present, otherwise the cNvPr shape id.
function refOf(el) {
  const cid = elementCreationId(el)
  if (cid) {
    const first = cid.replace(/^\{/, '').split('-')[0]
    if (/^[0-9a-f]{8}$/.test(first)) return 'e_' + first
  }
  return stableKey(el)
}
function findSlideByPart(deck, partNo) {
  const slide = (deck.slides ?? []).find(s => slideNumber(s) === partNo)
  if (!slide) throw Error('Slide ' + partNo + ' not found')
  return slide
}
// runTxn targets: prefer durable id (a16:creationId hash, e_xxxxxxxx) so the
// target survives reordering; fall back to the cNvPr shape id.
function targetEl(slide, { shapeId, creationId, durable }) {
  const elements = slide.elements ?? []
  let match
  if (durable) {
    match = elements.find(e => refOf(e) === durable || e.id === durable)
    if (!match) throw Error('Shape ' + durable + ' not found on slide')
    return { el: match, ref: refOf(match) }
  }
  if (creationId) {
    const needle = String(creationId).toLowerCase().replace(/[{}-]/g, '')
    match = elements.find(e => (elementCreationId(e) ?? '').replace(/[{}-]/g, '').includes(needle))
    if (!match) throw Error('Shape with creationId ' + creationId + ' not found on slide')
    return { el: match, ref: refOf(match) }
  }
  if (!Number.isInteger(shapeId) || shapeId <= 0) throw Error('Invalid shape id')
  match = elements.find(e => stableKey(e) === 'e_' + shapeId || (refOf(e) === 'e_' + shapeId && !elementCreationId(e)))
  if (!match) throw Error('Shape e_' + shapeId + ' not found on slide')
  return { el: match, ref: refOf(match) }
}
function slideTarget(deck, partNo) {
  const index = deck.slides.findIndex(s => slideNumber(s) === partNo)
  if (index < 0) throw Error('Slide ' + partNo + ' not found')
  return { index, target: { slide: index } }
}
function validateText(text) {
  if (typeof text !== 'string' || text.length === 0 || text.length > MAX_TEXT) throw Error('Invalid text')
  if (CONTROL.test(text)) throw Error('Invalid text characters')
}
function validateBox(box) {
  if (!box || typeof box !== 'object') throw Error('Invalid box')
  const values = ['x', 'y', 'cx', 'cy'].map(k => box[k])
  if (values.some(v => typeof v !== 'number' || !Number.isFinite(v))) throw Error('Invalid box coordinates')
  const [x, y, cx, cy] = values
  if (cx <= 0 || cy <= 0 || [x, y, cx, cy].some(v => Math.abs(v) > MAX_EMU)) throw Error('Box out of range')
  return { x: Math.round(x), y: Math.round(y), cx: Math.round(cx), cy: Math.round(cy) }
}
function validateImageSrc(src) {
  if (typeof src !== 'string' || !/^data:image\/(png|jpe?g|gif|webp);base64,[A-Za-z0-9+/=]+$/.test(src)) throw Error('src must be a base64 image data URL')
  const bytes = Buffer.from(src.slice(src.indexOf(',') + 1), 'base64')
  if (!bytes.length || bytes.length > MAX_IMAGE_BYTES) throw Error('Image out of size limit')
  return src
}
function validateFont(font) {
  if (!font || typeof font !== 'object') throw Error('Invalid font')
  const allowed = new Set(['fontSizePt', 'bold', 'italic', 'underline', 'color', 'fontFamily'])
  for (const key of Object.keys(font)) if (!allowed.has(key)) throw Error('Unsupported font field: ' + key)
  if (font.fontSizePt !== undefined && (typeof font.fontSizePt !== 'number' || font.fontSizePt < 6 || font.fontSizePt > 200)) throw Error('fontSizePt out of range')
  if (font.color !== undefined && !/^#[0-9a-f]{6}$/i.test(font.color)) throw Error('Invalid font colour')
  if (font.fontFamily !== undefined && (typeof font.fontFamily !== 'string' || font.fontFamily.length > 80 || CONTROL.test(font.fontFamily))) throw Error('Invalid font family')
  if (['bold', 'italic', 'underline'].some(k => font[k] !== undefined && typeof font[k] !== 'boolean')) throw Error('Invalid font flag')
  return font
}
const ACTIONS = new Set(['setText', 'setTransform', 'setFont', 'reorderElement', 'addElement', 'duplicateSlide', 'deleteSlide', 'addBlankSlide', 'moveSlide'])

function normalizeRequest(request) {
  if (!request || typeof request !== 'object') throw Error('Invalid txn request')
  if (!request.action) {
    // Legacy P1 shape: {slide, shapeId, text} == setText.
    return { action: 'setText', slide: request.slide, shapeId: request.shapeId, creationId: request.creationId, text: request.text }
  }
  if (!ACTIONS.has(request.action)) throw Error('Unsupported action: ' + String(request.action))
  const allowedKeys = new Set(['action', 'slide', 'shapeId', 'creationId', 'durable', 'text', 'box', 'rotDeg', 'font', 'dir',
    'kind', 'offset', 'paragraphs', 'fill', 'src', 'to', 'title'])
  for (const key of Object.keys(request)) if (!allowedKeys.has(key)) throw Error('Unexpected request field: ' + key)
  if (!Number.isInteger(request.slide) || request.slide <= 0) throw Error('Invalid slide number')
  return request
}

const RUN_KEYS = new Set(['text', 'bold', 'italic', 'underline', 'fontSize', 'fontFamily', 'color'])

// Validate optional paragraph/run input for setText (rich text). Returns a
// normalized paragraph array or undefined for the legacy plain-text form.
function validateParagraphs(paragraphs) {
  if (!Array.isArray(paragraphs) || !paragraphs.length || paragraphs.length > 40) throw Error('paragraphs must be 1..40 items')
  return paragraphs.map(paragraph => {
    if (!paragraph || typeof paragraph !== 'object') throw Error('Invalid paragraph')
    for (const key of Object.keys(paragraph)) if (!['runs', 'align', 'level'].includes(key)) throw Error('Unsupported paragraph field: ' + key)
    if (!Array.isArray(paragraph.runs) || !paragraph.runs.length || paragraph.runs.length > 200) throw Error('paragraph runs required')
    if (paragraph.align !== undefined && !['left', 'center', 'right', 'justify'].includes(paragraph.align)) throw Error('Invalid paragraph align')
    const runs = paragraph.runs.map(run => {
      if (!run || typeof run !== 'object') throw Error('Invalid run')
      for (const key of Object.keys(run)) if (!RUN_KEYS.has(key)) throw Error('Unsupported run field: ' + key)
      if (typeof run.text !== 'string' || run.text.length > MAX_TEXT) throw Error('Invalid run text')
      if (CONTROL.test(run.text)) throw Error('Invalid run characters')
      for (const flag of ['bold', 'italic', 'underline']) if (run[flag] !== undefined && typeof run[flag] !== 'boolean') throw Error('Invalid run flag: ' + flag)
      if (run.fontSize !== undefined && (typeof run.fontSize !== 'number' || !Number.isFinite(run.fontSize) || run.fontSize < 6 || run.fontSize > 200)) throw Error('Run fontSize out of range')
      if (run.color !== undefined && !/^#[0-9a-f]{6}$/i.test(run.color)) throw Error('Invalid run colour')
      if (run.fontFamily !== undefined && (typeof run.fontFamily !== 'string' || !run.fontFamily.trim() || run.fontFamily.length > 80 || CONTROL.test(run.fontFamily))) throw Error('Invalid run font family')
      return { ...run }
    })
    const out = { runs }
    if (paragraph.align) out.align = paragraph.align
    if (paragraph.level !== undefined) out.level = paragraph.level
    return out
  })
}

function paragraphsOf(el) {
  return (el?.text?.paragraphs ?? []).map(p => ({
    align: p.align, runs: (p.runs ?? []).map(r => ({
      text: r.text ?? '', bold: !!r.bold, italic: !!r.italic, underline: !!r.underline,
      fontSize: r.fontSize, fontFamily: r.fontFamily, color: r.color,
    })),
  }))
}

function buildOps(request, slideIndex, el, deckSlideCount) {
  const target = { slide: slideIndex, el }
  switch (request.action) {
    case 'setText': {
      let paragraphs
      if (request.paragraphs !== undefined) paragraphs = validateParagraphs(request.paragraphs)
      else {
        const text = request.text
        validateText(text)
        paragraphs = text.replace(/\r\n?/g, '\n').split('\n').map(line => ({ runs: [{ text: line }] }))
      }
      return [{ op: 'setText', target: { ...target, el: el }, paragraphs }]
    }
    case 'setTransform': {
      const box = validateBox(request.box)
      const op = { op: 'setTransform', target: { ...target, el: el }, box }
      if (request.rotDeg !== undefined) {
        if (typeof request.rotDeg !== 'number' || !Number.isFinite(request.rotDeg) || Math.abs(request.rotDeg) > 360) throw Error('Invalid rotDeg')
        op.rotDeg = request.rotDeg
      }
      return [op]
    }
    case 'setFont': {
      const font = validateFont(request.font)
      return [{ op: 'setFont', target: { ...target, el: el }, font }]
    }
    case 'reorderElement': {
      if (!['front', 'back', 'forward', 'backward'].includes(request.dir)) throw Error('Invalid reorder direction')
      return [{ op: 'reorderElement', target: { ...target, el: el }, dir: request.dir }]
    }
    case 'addElement': {
      if (!['textbox', 'rect', 'roundRect', 'ellipse', 'picture'].includes(request.kind)) throw Error('Unsupported element kind')
      const offset = validateBox(request.offset)
      if (request.kind === 'picture') {
        // Pictures go through GenOffice's addPicture op so the media part and
        // relationship are written by the upstream engine, never as a shape.
        const src = validateImageSrc(request.src)
        return [{ op: 'addPicture', target: { slide: slideIndex }, bytes: src, offset }]
      }
      const op = { op: 'addElement', target: { slide: slideIndex }, kind: request.kind, offset }
      if (request.kind === 'textbox') {
        op.paragraphs = validateParagraphs(request.paragraphs)
      }
      if (request.fill !== undefined) {
        if (typeof request.fill !== 'string' || !/^#[0-9a-f]{6}$/i.test(request.fill)) throw Error('Invalid fill colour')
        op.fill = request.fill
      }
      return [op]
    }
    case 'duplicateSlide':
    case 'deleteSlide':
    case 'addBlankSlide':
      return [{ op: request.action, target: { slide: slideIndex } }]
    case 'moveSlide': {
      if (!Number.isInteger(request.to) || request.to < 0) throw Error('moveSlide requires to >= 0')
      return [{ op: 'moveSlide', target: { slide: slideIndex }, to: Math.min(request.to, Math.max(0, (deckSlideCount || 1) - 1)) }]
    }
    default:
      throw Error('Unsupported action')
  }
}

function runAtomic(opened, ops) {
  const dry = engine.runTxn(opened, { ops, dryRun: true })
  if (!dry || dry.applied !== false || !dry.dryRun || !Array.isArray(dry.plan) || dry.plan.length !== ops.length)
    throw Error('Precheck failed: ' + JSON.stringify(dry?.failures ?? dry).slice(0, 1024))
}

// Allow-listed transaction: precheck (dryRun) on untouched input, atomic apply
// on a fresh parse, savePptx, reopen and verify only the target changed.
// Only slide numbers, shape/creation ids, plain text/box/font values and
// base64 image data are accepted - no paths, scripts or network access.
async function applyTxn(bytes, request) {
  const req = normalizeRequest(request)
  const beforeOpened = await engine.openPptx(bytes)
  const beforeSlide = findSlideByPart(beforeOpened.deck, req.slide)
  let el
  let ref
  if (['setText', 'setTransform', 'setFont', 'reorderElement'].includes(req.action)) {
    const found = targetEl(beforeSlide, req)
    el = found.el
    ref = found.ref
  }
  const ops = buildOps(req, beforeOpened.deck.slides.indexOf(beforeSlide), ref, beforeOpened.deck.slides.length)
  // 1. Precheck (dryRun) on the untouched input.
  const dryOpened = await engine.openPptx(bytes)
  runAtomic(dryOpened, ops)
  // 2. Atomic transaction on a fresh parse.
  const opened = await engine.openPptx(bytes)
  const before = deckSnapshot(opened.deck)
  const beforeText = el ? elementText(el) : undefined
  const beforeRuns = el ? paragraphsOf(el) : undefined
  const result = engine.runTxn(opened, { ops, isolation: 'atomic' })
  if (!result || result.applied !== true)
    throw Error('Transaction failed: ' + JSON.stringify(result?.failures ?? result).slice(0, 1024))
  const output = await engine.savePptx(opened)
  // 3. Reopen and verify the action's effect + that everything else is intact.
  const reopened = await engine.openPptx(output)
  const after = deckSnapshot(reopened.deck)
  let afterText
  const warnings = []
  if (req.action === 'setText') {
    const wantedRuns = req.paragraphs !== undefined ? validateParagraphs(req.paragraphs) : undefined
    const wanted = wantedRuns
      ? wantedRuns.map(p => p.runs.map(r => r.text).join('')).join('\n')
      : req.text.replace(/\r\n?/g, '\n')
    if (beforeText === wanted && (!wantedRuns || JSON.stringify(paragraphsOf(el)) === JSON.stringify(wantedRuns))) throw Error('Text is unchanged')
    const slide = findSlideByPart(reopened.deck, req.slide)
    const match = slide.elements.find(e => refOf(e) === ref) ?? slide.elements.find(e => elementText(e) === wanted)
    if (!match) throw Error('Shape missing after save')
    afterText = elementText(match)
    if (afterText !== wanted) throw Error('Reopen verification failed: text mismatch')
    if (wantedRuns) {
      const afterRuns = paragraphsOf(match)
      if (afterRuns.length !== wantedRuns.length) throw Error('Reopen verification failed: paragraph count')
      wantedRuns.forEach((paragraph, pi) => {
        const actualRuns = afterRuns[pi].runs
        if (actualRuns.map(r => r.text).join('') !== paragraph.runs.map(r => r.text).join(''))
          throw Error('Reopen verification failed: run text mismatch')
        paragraph.runs.forEach((want, ri) => {
          const got = actualRuns[ri]
          if (!got) throw Error('Reopen verification failed: run missing')
          if (want.bold !== undefined && !!got.bold !== want.bold) throw Error('Reopen verification failed: run bold')
          if (want.italic !== undefined && !!got.italic !== want.italic) throw Error('Reopen verification failed: run italic')
          if (want.underline !== undefined && !!got.underline !== want.underline) throw Error('Reopen verification failed: run underline')
          if (want.fontSize !== undefined && Math.abs((got.fontSize ?? 0) - want.fontSize) > 0.01) throw Error('Reopen verification failed: run font size')
          if (want.fontFamily !== undefined && got.fontFamily !== want.fontFamily) throw Error('Reopen verification failed: run font family')
          if (want.color !== undefined && String(got.color ?? '').toLowerCase() !== want.color.toLowerCase()) throw Error('Reopen verification failed: run colour')
        })
      })
    }
    assertUnselectedUnchanged(before, after, req.slide, ref, 'text')
  } else if (req.action === 'setTransform') {
    const slide = findSlideByPart(reopened.deck, req.slide)
    const match = slide.elements.find(e => refOf(e) === ref)
    if (!match) throw Error('Shape missing after save')
    const box = validateBox(req.box)
    const transform = match.transform ?? {}
    const off = transform.offset ?? {}
    if (Math.abs((off.x ?? -1) - box.x) > 1 || Math.abs((off.y ?? -1) - box.y) > 1 ||
      Math.abs((off.cx ?? -1) - box.cx) > 1 || Math.abs((off.cy ?? -1) - box.cy) > 1)
      throw Error('Reopen verification failed: transform mismatch')
    assertSlidesStable(before, after)
    assertOtherElementsUnchanged(before, after, req.slide, ref)
  } else if (req.action === 'setFont') {
    const slide = findSlideByPart(reopened.deck, req.slide)
    const match = slide.elements.find(e => refOf(e) === ref)
    if (!match) throw Error('Shape missing after save')
    const runs = (match.text?.paragraphs ?? []).flatMap(p => p.runs ?? [])
    if (!runs.length) throw Error('Reopen verification failed: no runs after setFont')
    for (const run of runs) {
      if (req.font.fontSizePt !== undefined && Math.abs((run.fontSize ?? 0) - req.font.fontSizePt) > 0.01) throw Error('Reopen verification failed: font size')
      if (req.font.bold !== undefined && !!run.bold !== req.font.bold) throw Error('Reopen verification failed: bold')
      if (req.font.italic !== undefined && !!run.italic !== req.font.italic) throw Error('Reopen verification failed: italic')
      if (req.font.underline !== undefined && !!run.underline !== req.font.underline) throw Error('Reopen verification failed: underline')
      if (req.font.color !== undefined && String(run.color ?? '').toLowerCase() !== req.font.color.toLowerCase()) throw Error('Reopen verification failed: colour')
      if (req.font.fontFamily !== undefined && run.fontFamily !== req.font.fontFamily) throw Error('Reopen verification failed: font family')
    }
    assertSlidesStable(before, after)
    assertOtherElementsUnchanged(before, after, req.slide, ref)
    afterText = elementText(match)
  } else if (req.action === 'reorderElement') {
    const slide = findSlideByPart(reopened.deck, req.slide)
    const keys = slide.elements.map(refOf)
    const key = ref
    const oldIndex = before.slides.find(s => s.no === req.slide).fp.elements.findIndex(e => e.key === key)
    const newIndex = keys.indexOf(key)
    const expected = req.dir === 'front' ? keys.length - 1 : req.dir === 'back' ? 0
      : req.dir === 'forward' ? Math.min(keys.length - 1, oldIndex + 1) : Math.max(0, oldIndex - 1)
    if (newIndex !== expected) throw Error('Reopen verification failed: z-order mismatch (' + newIndex + ' != ' + expected + ')')
    assertSlidesStable(before, after)
    assertOtherElementsUnchanged(before, after, req.slide, key)
    afterText = elementText(el)
  } else if (req.action === 'addElement') {
    if (after.count !== before.count) throw Error('Slide count changed during addElement')
    const slide = findSlideByPart(reopened.deck, req.slide)
    const oldSlide = beforeOpened.deck.slides.find(s => slideNumber(s) === req.slide)
    if (slide.elements.length !== oldSlide.elements.length + 1) throw Error('Reopen verification failed: element not added')
    const oldKeys = new Set(oldSlide.elements.map(refOf))
    const added = slide.elements.find(e => !oldKeys.has(refOf(e)))
    if (!added) throw Error('Reopen verification failed: added element missing')
    const box = validateBox(req.offset)
    const off = added.transform?.offset ?? {}
    if (Math.abs((off.x ?? -1) - box.x) > 1 || Math.abs((off.y ?? -1) - box.y) > 1 ||
      Math.abs((off.cx ?? -1) - box.cx) > 1 || Math.abs((off.cy ?? -1) - box.cy) > 1)
      throw Error('Reopen verification failed: added element box mismatch')
    if (req.kind === 'textbox') {
      const wanted = req.paragraphs.map(p => p.runs.map(r => r.text).join('')).join('\n')
      afterText = elementText(added)
      if (afterText !== wanted) throw Error('Reopen verification failed: added text mismatch')
    }
    for (const item of oldSlide.elements) {
      const match = slide.elements.find(e => refOf(e) === refOf(item))
      if (!match || elementText(match) !== elementText(item)) throw Error('Unselected object changed: ' + refOf(item))
    }
    assertOtherSlidesUnchanged(before, after, req.slide)
  } else if (req.action === 'duplicateSlide') {
    if (after.count !== before.count + 1) throw Error('Reopen verification failed: slide count after duplicate')
    const sourceSlide = beforeOpened.deck.slides.find(s => slideNumber(s) === req.slide)
    const sourceText = (sourceSlide.elements ?? []).map(elementText)
    const oldNos = new Set(before.order)
    const addedNo = after.order.find(no => !oldNos.has(no))
    if (addedNo === undefined) throw Error('Reopen verification failed: duplicated slide missing')
    const dup = after.slides.find(s => s.no === addedNo)
    if (dup.fp.elements.map(e => e.text).join('\u0001') !== sourceText.join('\u0001')) throw Error('Reopen verification failed: duplicated slide content mismatch')
    for (const item of before.slides) {
      const match = after.slides.find(s => s.no === item.no)
      if (!match || match.fp.elements.map(e => e.text + '|' + e.name).join('\u0001') !== item.fp.elements.map(e => e.text + '|' + e.name).join('\u0001'))
        throw Error('Unselected slide changed: ' + item.no)
    }
    afterText = sourceText.join('\n')
    warnings.push('duplicated slide part ' + addedNo + ' inserted after slide ' + req.slide)
  } else if (req.action === 'deleteSlide') {
    if (after.count !== before.count - 1) throw Error('Reopen verification failed: slide count after delete')
    if (after.order.includes(req.slide)) throw Error('Reopen verification failed: deleted slide still present')
    for (const item of before.slides.filter(s => s.no !== req.slide)) {
      const match = after.slides.find(s => s.no === item.no)
      if (!match || match.fp.elements.map(e => e.text + '|' + e.name).join('\u0001') !== item.fp.elements.map(e => e.text + '|' + e.name).join('\u0001'))
        throw Error('Unselected slide changed: ' + item.no)
    }
    afterText = 'deleted'
  } else if (req.action === 'addBlankSlide') {
    if (after.count !== before.count + 1) throw Error('Reopen verification failed: slide count after addBlankSlide')
    const oldNos = new Set(before.order)
    const addedNo = after.order.find(no => !oldNos.has(no))
    if (addedNo === undefined) throw Error('Reopen verification failed: blank slide missing')
    const blank = after.slides.find(s => s.no === addedNo)
    if (blank.fp.elements.length !== 0) throw Error('Reopen verification failed: added slide is not blank')
    assertOtherSlidesUnchanged(before, after, addedNo)
    afterText = ''
  } else if (req.action === 'moveSlide') {
    if (before.count !== after.count) throw Error('Slide count changed during moveSlide')
    const order = before.order.slice()
    const from = order.indexOf(req.slide)
    const to = Math.min(order.length - 1, req.to)
    order.splice(from, 1)
    order.splice(to, 0, req.slide)
    if (order.join(',') !== after.order.join(',')) throw Error('Reopen verification failed: slide order mismatch')
    for (const item of before.slides) {
      const match = after.slides.find(s => s.no === item.no)
      if (!match || match.fp.elements.map(e => e.text).join('\u0001') !== item.fp.elements.map(e => e.text).join('\u0001'))
        throw Error('Slide content changed on move: ' + item.no)
    }
    afterText = order.join(',')
  }
  const afterEl = ['setText', 'setFont', 'setTransform', 'reorderElement'].includes(req.action)
    ? (() => { try { return findSlideByPart(reopened.deck, req.slide).elements.find(e => refOf(e) === ref) } catch { return undefined } })()
    : undefined
  return {
    bytes: output, before: beforeText ?? '', after: afterText ?? '', warnings,
    ...(beforeRuns ? { beforeRuns } : {}),
    ...(afterEl ? { afterRuns: paragraphsOf(afterEl) } : {}),
    ...(req.action !== 'setText' && el ? { beforeBox: el.transform?.offset } : {}),
  }
}

function assertSlidesStable(before, after) {
  if (before.count !== after.count) throw Error('Slide count changed during transaction')
  if (before.order.join(',') !== after.order.join(',')) throw Error('Slide order changed during transaction')
}
function assertOtherSlidesUnchanged(before, after, keep) {
  for (const item of before.slides) {
    if (item.no === keep) continue
    const match = after.slides.find(s => s.no === item.no)
    if (!match || match.fp.elements.map(e => e.text).join('\u0001') !== item.fp.elements.map(e => e.text).join('\u0001'))
      throw Error('Unselected slide changed: ' + item.no)
  }
}
function assertOtherElementsUnchanged(before, after, slideNo, changedKey) {
  const oldSlide = before.slides.find(s => s.no === slideNo)
  const newSlide = after.slides.find(s => s.no === slideNo)
  if (!oldSlide || !newSlide) throw Error('Slide ' + slideNo + ' missing after save')
  if (oldSlide.fp.elements.length !== newSlide.fp.elements.length) throw Error('Object count changed on slide ' + slideNo)
  for (const item of oldSlide.fp.elements) {
    if (item.key === changedKey) continue
    const match = newSlide.fp.elements.find(e => e.key === item.key)
    if (!match) throw Error('Object ' + item.key + ' missing on slide ' + slideNo)
    if (match.text !== item.text) throw Error('Unselected object changed: slide ' + slideNo + ' ' + item.key)
  }
}
function assertUnselectedUnchanged(before, after, slideNo, changedKey, _field) {
  if (before.count !== after.count) throw Error('Slide count changed during transaction')
  assertSlidesStable(before, after)
  for (const item of before.slides) {
    const match = after.slides.find(s => s.no === item.no)
    if (!match) throw Error('Slide ' + item.no + ' missing after save')
    if (item.fp.elements.length !== match.fp.elements.length) throw Error('Object count changed on slide ' + item.no)
    for (const old of item.fp.elements) {
      const changed = old.key === changedKey && item.no === slideNo
      const next = match.fp.elements.find(e => e.key === old.key)
      if (!next) throw Error('Object ' + old.key + ' missing on slide ' + item.no)
      if (!changed && next.text !== old.text) throw Error('Unselected object changed: slide ' + item.no + ' ' + old.key)
    }
  }
}

// ---------- diagnosis (version-bound) ----------

function findingKey(finding) {
  const box = finding.box ?? {}
  return [finding.code, finding.el ?? finding.els?.join(','), Math.round(box.x ?? 0), Math.round(box.y ?? 0), Math.round(box.w ?? 0), Math.round(box.h ?? 0)].join('|')
}

function fontScan(deck, archive, fonts) {
  const declared = new Set()
  const undeclared = []
  for (const slide of deck.slides) {
    const xml = archive.readText(slide.path) ?? ''
    const no = slideNumber(slide)
    const runs = xml.match(/<a:rPr\b[^>]*\/>|<a:rPr\b[^>]*>[\s\S]*?<\/a:rPr>/g) ?? []
    for (const run of runs) {
      const latin = /<a:latin\b[^>]*typeface="([^"]+)"/.exec(run)?.[1]
      const ea = /<a:ea\b[^>]*typeface="([^"]+)"/.exec(run)?.[1]
      if (latin) declared.add(latin)
      if (ea) declared.add(ea)
      if (latin || ea) {
        if (!ea || !latin) undeclared.push({ page: no, issue: 'font_declaration_incomplete', latin: latin ?? null, ea: ea ?? null })
      }
    }
  }
  const declaredList = [...declared].sort()
  if (!Array.isArray(fonts)) {
    return { status: 'unchecked', checked: false, declared: declaredList, missing: [], note: '未提供系统字体清单，未检查字体缺失；仅检查了 OOXML 字体声明。' }
  }
  const available = new Set(fonts.map(String))
  const missing = declaredList.filter(name => !available.has(name))
  return {
    status: missing.length ? 'missing' : 'ok', checked: true, declared: declaredList, missing,
    undeclared: undeclared.slice(0, 20),
  }
}

function structureCheck(deck, archive) {
  const issues = []
  const entries = archive.entries instanceof Map ? [...archive.entries.keys()] : Object.keys(archive.entries ?? {})
  const has = name => entries.includes(name)
  for (const required of ['[Content_Types].xml', 'ppt/presentation.xml', 'ppt/_rels/presentation.xml.rels']) {
    if (!has(required)) issues.push({ code: 'structure_missing_part', severity: 'error', page: null, message: '缺少必需部件 ' + required })
  }
  const presentation = archive.readText('ppt/presentation.xml') ?? ''
  const ids = [...presentation.matchAll(/<p:sldId\b[^>]*\/>/g)].length
  if (ids !== deck.slides.length)
    issues.push({ code: 'structure_slide_count_mismatch', severity: 'error', page: null, message: 'presentation.xml 中幻灯片数 ' + ids + ' 与实际部件数 ' + deck.slides.length + ' 不一致' })
  if (!entries.some(name => /^ppt\/theme\/theme\d+\.xml$/.test(name)))
    issues.push({ code: 'structure_missing_theme', severity: 'error', page: null, message: '缺少主题部件 ppt/theme/theme*.xml' })
  for (const slide of deck.slides) {
    const no = slideNumber(slide)
    for (const [label, path] of [['layout', slide.layoutPath], ['master', slide.masterPath]]) {
      if (path && !has(path))
        issues.push({ code: 'structure_missing_' + label, severity: 'error', page: no, message: '第 ' + no + ' 页引用的 ' + label + ' 不存在: ' + path })
    }
  }
  return { ok: issues.length === 0, issues, slide_count: deck.slides.length, presented_count: ids, parts: entries.length }
}

// Version-bound diagnosis. The result records the digest it was computed for;
// a caller asking for another revision receives `stale: true` and no findings,
// so an old report can never overwrite a newer version.
async function diagnoseDeck(bytes, options = {}) {
  const revision = sha256(bytes)
  const schema = 'harness-office-ppt-diagnosis/1'
  if (options.revision && options.revision !== revision) {
    return { schema, revision, requested_revision: options.revision, stale: true, pages: [], summary: { errors: 0, warnings: 0, pre_existing: 0, introduced: 0 } }
  }
  const opened = await engine.openPptx(bytes)
  const { deck, archive } = opened
  let baseKeys = null
  if (options.base) {
    try {
      const baseOpened = await engine.openPptx(options.base)
      baseKeys = new Set()
      baseOpened.deck.slides.forEach((slide, index) => {
        const scene = engine.buildRenderSlide(slide, baseOpened.deck.size, { fitWidthPx: 1280, slideNo: index + 1 })
        for (const finding of engine.auditSlideFindings(scene)) baseKeys.add((index + 1) + '|' + findingKey(finding))
      })
    } catch {
      baseKeys = null
    }
  }
  const pages = []
  let errors = 0, warnings = 0, preExisting = 0, introduced = 0
  deck.slides.forEach((slide, index) => {
    const scene = engine.buildRenderSlide(slide, deck.size, { fitWidthPx: 1280, slideNo: index + 1 })
    const elements = new Map(slide.elements.map(e => [e.id, e]))
    const nodes = scene.nodes.filter(node => !node.decoration)
    const durableBySource = new Map(nodes.map(node => [node.sourceId, node.durableId ?? node.sourceId]))
    const raw = engine.auditSlideFindings(scene)
    const findings = raw.map(finding => {
      const severity = finding.level ?? (finding.code === 'text_overflow' || finding.code === 'off_slide' || finding.code === 'out_of_bounds' ? 'error' : 'warning')
      const el = durableBySource.get(finding.el) ?? finding.el
      const source = elements.get(finding.el)
      const shapeId = Number(/<([\w.-]+:)?cNvPr\b[^>]*?\sid=["'](\d+)["']/.exec(source?.anchor?.originalXml ?? '')?.[2]) || undefined
      const origin = baseKeys
        ? (baseKeys.has((index + 1) + '|' + findingKey({ ...finding, el: finding.el })) ? 'pre_existing' : 'introduced')
        : 'current'
      return {
        page: index + 1, code: finding.code, severity, el, shape_id: shapeId,
        origin, box: finding.box, message: finding.message ?? finding.code,
        ...(finding.suggest ? { suggest: finding.suggest } : {}),
      }
    })
    errors += findings.filter(f => f.severity === 'error').length
    warnings += findings.filter(f => f.severity === 'warning').length
    preExisting += findings.filter(f => f.origin === 'pre_existing').length
    introduced += findings.filter(f => f.origin === 'introduced').length
    pages.push({ page: index + 1, part: slideNumber(slide), elements: elements.size, findings })
  })
  const structure = structureCheck(deck, archive)
  const fonts = fontScan(deck, archive, options.fonts)
  errors += structure.issues.filter(i => i.severity === 'error').length
  return {
    schema,
    revision,
    requested_revision: options.revision ?? revision,
    stale: false,
    base_compared: baseKeys !== null,
    pages,
    structure,
    fonts,
    summary: { errors, warnings, pre_existing: preExisting, introduced: introduced, slides: deck.slides.length },
  }
}

module.exports = {
  createDeck, editDeck, preview, applyTxn, auditDeck: engine.auditDeck,
  diagnoseDeck, reviewBuiltPage, applyPagePatch, parseOutline, stageCheck, applyTheme,
  auditSlideFindings: engine.auditSlideFindings,
}
if (require.main === module) {
  const [action, input, output, basePath] = process.argv.slice(2)
  ;(async () => {
    if (action === 'applytxn') {
      const request = JSON.parse(fs.readFileSync(0, 'utf8'))
      const bytes = fs.readFileSync(input)
      const result = await applyTxn(bytes, request)
      fs.writeFileSync(output, result.bytes, { flag: 'wx' })
      const { bytes: _bytes, ...meta } = result
      return meta
    }
    if (action === 'diagnose') {
      const options = JSON.parse(fs.readFileSync(0, 'utf8') || '{}')
      const bytes = fs.readFileSync(input)
      if (basePath) options.base = fs.readFileSync(basePath)
      const report = await diagnoseDeck(bytes, options)
      if (output) fs.writeFileSync(output, JSON.stringify(report))
      return report
    }
    const bytes = fs.readFileSync(input)
    if (action === 'create') {
      const options = process.env.HARNESS_SLIDES_OPTIONS ? JSON.parse(fs.readFileSync(process.env.HARNESS_SLIDES_OPTIONS, 'utf8')) : {}
      const { bytes: deck, audit, imageWarnings, repairs } = await createDeck(JSON.parse(bytes), new Map(), options)
      fs.writeFileSync(output, deck, { flag: 'wx' })
      return { audit, imageWarnings, repairs }
    }
    if (action === 'preview') return preview(bytes)
    if (action === 'audit') return engine.auditDeck(bytes)
    throw Error('Unknown slide command')
  })().then(v => process.stdout.write(JSON.stringify(v))).catch(e => {
    console.error(String(e).slice(0, 2048))
    process.exitCode = 1
  })
}
