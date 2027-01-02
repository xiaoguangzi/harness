// Harness interface to the pinned GenOffice xlsx-gateway bundle.
//
// P3 Excel engine: byte-level candidate output through applyCellEditsToXlsx
// (write / clear / style with writeValue=false / formula cache refresh), the
// gateway's assertOnlyTouchedEntriesChanged plus Harness' own independent
// allowed-change list, a workbook model for the grid (sheets, dimensions,
// row heights, column widths, freeze panes, merges, protection, styles,
// number formats, formulas + cached values) and an interactive formula
// evaluator with explicit trust states.
//
// No paths, scripts or network addresses are ever accepted from callers: the
// process only receives bytes and validated JSON actions on stdin/stdout.
const fs = require('node:fs')
const crypto = require('node:crypto')
const zipLib = require('./xlsx_gateway.cjs')

const MAX_INPUT_BYTES = 32 * 1024 * 1024
const MAX_OUTPUT_BYTES = 32 * 1024 * 1024
const MAX_EDITS = 2000
const MAX_CELLS_PER_AREA = 5000
const MAX_MODEL_CELLS = 100000
const MAX_MODEL_ROWS = 100000
const MAX_FORMULA_LENGTH = 8192
const MAX_VALUE_TEXT = 32767
const MAX_SHEET_NAME = 128
const HEX_COLOR = /^#[0-9A-Fa-f]{6}$/
const CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/

function sha256(bytes) {
  return crypto.createHash('sha256').update(bytes).digest('hex')
}

function escapeXmlText(text) {
  // Numeric character references for non-ASCII keep the XML small and safe
  // (the gateway decodes them back).
  let out = ''
  for (const ch of String(text)) {
    const code = ch.codePointAt(0)
    if (ch === '&') out += '&amp;'
    else if (ch === '<') out += '&lt;'
    else if (ch === '>') out += '&gt;'
    else if (code > 0x7f) out += `&#${code};`
    else out += ch
  }
  return out
}

function decodeXmlText(text) {
  return String(text)
    .replace(/&#x([0-9a-fA-F]+);/g, (_, hex) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, dec) => String.fromCodePoint(Number(dec)))
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&amp;/g, '&')
}

function decodeAttr(text) {
  return decodeXmlText(text).replace(/\s+/g, ' ')
}

function attr(attrs, name) {
  const m = new RegExp(`(?:^|\\s)${name}="([^"]*)"`).exec(attrs || '')
  return m ? decodeAttr(m[1]) : undefined
}

function parseA1(address) {
  const m = /^\$?([A-Za-z]{1,3})\$?([1-9][0-9]{0,6})$/.exec(String(address || '').trim())
  if (!m) return null
  let col = 0
  for (const ch of m[1].toUpperCase()) col = col * 26 + ch.charCodeAt(0) - 64
  const row = Number(m[2])
  if (col < 1 || col > 16384 || row < 1 || row > 1048576) return null
  return { row, col }
}

function toA1(row, col) {
  let name = ''
  let c = col
  while (c > 0) {
    const rem = (c - 1) % 26
    name = String.fromCharCode(65 + rem) + name
    c = Math.floor((c - 1) / 26)
  }
  return name + row
}

function parseRangeRef(range) {
  const text = String(range || '').trim().replace(/\$/g, '').toUpperCase()
  const [left, right] = text.split(':')
  const a = parseA1(left)
  const b = right === undefined ? a : parseA1(right)
  if (!a || !b) return null
  return {
    r1: Math.min(a.row, b.row),
    c1: Math.min(a.col, b.col),
    r2: Math.max(a.row, b.row),
    c2: Math.max(a.col, b.col),
  }
}

function rangeContains(box, cell) {
  return cell.row >= box.r1 && cell.row <= box.r2 && cell.col >= box.c1 && cell.col <= box.c2
}

// ---------- workbook model ----------

/** Resolve sheet name → { part, relId } from workbook.xml + rels. */
async function sheetParts(zip) {
  const workbookXml = await zip.file('xl/workbook.xml').async('text')
  const relsXml = zip.file('xl/_rels/workbook.xml.rels')
    ? await zip.file('xl/_rels/workbook.xml.rels').async('text')
    : ''
  const rels = new Map()
  for (const m of relsXml.matchAll(/<Relationship\b([^>]*?)\/?>/g)) {
    const id = attr(m[1], 'Id')
    const target = attr(m[1], 'Target')
    if (id && target) rels.set(id, target)
  }
  const resolveTarget = target => {
    if (target.startsWith('/')) return target.slice(1)
    const parts = ['xl']
    for (const part of target.split('/')) {
      if (!part || part === '.') continue
      if (part === '..') parts.pop()
      else parts.push(part)
    }
    return parts.join('/')
  }
  const sheets = []
  for (const m of workbookXml.matchAll(/<sheet\b([^>]*?)\/?>/g)) {
    const name = attr(m[1], 'name')
    const sheetId = attr(m[1], 'sheetId')
    const rid = attr(m[1], 'r:id') ?? attr(m[1], 'id')
    const target = rid ? rels.get(rid) : undefined
    if (!name || !target) continue
    sheets.push({
      name: decodeXmlText(name),
      sheetId: sheetId ? Number(sheetId) : sheets.length + 1,
      part: resolveTarget(target),
      state: attr(m[1], 'state') || 'visible',
    })
  }
  return { workbookXml, sheets }
}

function parseStyles(stylesXml) {
  const fonts = []
  if (stylesXml) {
    for (const m of stylesXml.matchAll(/<font\b[^>]*>([\s\S]*?)<\/font>/g)) {
      const body = m[1]
      const color = /<color\b([^>]*?)\/?>/.exec(body)
      let rgb
      if (color) {
        const rgbAttr = attr(color[1], 'rgb')
        if (rgbAttr) rgb = rgbAttr.length === 8 ? rgbAttr.slice(2).toUpperCase() : rgbAttr.toUpperCase()
      }
      fonts.push({
        bold: /<b\b/.test(body) && !/<b\s+val="(?:0|false)"/.test(body),
        italic: /<i\b/.test(body) && !/<i\s+val="(?:0|false)"/.test(body),
        underline: /<u\b/.test(body) && !/<u\s+val="none"/.test(body),
        strike: /<strike\b/.test(body),
        size: (() => { const s = /<sz\b[^>]*val="([^"]+)"/.exec(body); return s ? Number(s[1]) : undefined })(),
        name: (() => { const n = /<name\b[^>]*val="([^"]+)"/.exec(body); return n ? decodeAttr(n[1]) : undefined })(),
        color: rgb ? '#' + rgb : undefined,
      })
    }
  }
  const fills = []
  if (stylesXml) {
    for (const m of stylesXml.matchAll(/<fill\b[^>]*>([\s\S]*?)<\/fill>/g)) {
      const body = m[1]
      let color
      const fg = /<fgColor\b([^>]*?)\/>/.exec(body)
      if (fg) {
        const rgb = attr(fg[1], 'rgb')
        const theme = attr(fg[1], 'theme')
        if (rgb) color = '#' + (rgb.length === 8 ? rgb.slice(2) : rgb).toUpperCase()
        else if (theme !== undefined) color = `theme:${theme}`
      }
      fills.push(color)
    }
  }
  const borders = []
  if (stylesXml) {
    for (const m of stylesXml.matchAll(/<border\b[^>]*>([\s\S]*?)<\/border>/g)) {
      const body = m[1]
      const side = tag => {
        const el = new RegExp(`<${tag}\\b([^>]*?)(?:/>|>([\\s\\S]*?)</${tag}>)`).exec(body)
        if (!el) return undefined
        const style = attr(el[1], 'style')
        if (!style) return undefined
        const colorEl = /<color\b([^>]*?)\/?>/.exec(el[2] || '')
        const rgb = colorEl ? attr(colorEl[1], 'rgb') : undefined
        return { style, color: rgb ? '#' + (rgb.length === 8 ? rgb.slice(2) : rgb).toUpperCase() : undefined }
      }
      const border = { top: side('top'), bottom: side('bottom'), left: side('left'), right: side('right') }
      borders.push(border)
    }
  }
  const customFormats = new Map()
  if (stylesXml) {
    const numFmts = /<numFmts\b[^>]*>([\s\S]*?)<\/numFmts>/.exec(stylesXml)
    if (numFmts) {
      for (const m of numFmts[1].matchAll(/<numFmt\b([^>]*?)\/?>/g)) {
        const id = Number(attr(m[1], 'numFmtId'))
        const code = attr(m[1], 'formatCode')
        if (Number.isFinite(id) && code !== undefined) customFormats.set(id, code)
      }
    }
  }
  const xfs = []
  if (stylesXml) {
    const cellXfs = /<cellXfs\b[^>]*>([\s\S]*?)<\/cellXfs>/.exec(stylesXml)
    if (cellXfs) {
      for (const m of cellXfs[1].matchAll(/<xf\b([^>]*?)(?:\/>|>([\s\S]*?)<\/xf>)/g)) {
        const attrs = m[1]
        const align = /<alignment\b([^>]*?)\/?>/.exec(m[2] || '')
        const numFmtId = Number(attr(attrs, 'numFmtId') ?? 0)
        xfs.push({
          numFmtId,
          numFmtCode: customFormats.get(numFmtId),
          fontId: Number(attr(attrs, 'fontId') ?? 0),
          fillId: Number(attr(attrs, 'fillId') ?? 0),
          borderId: Number(attr(attrs, 'borderId') ?? 0),
          horizontal: align ? attr(align[1], 'horizontal') : undefined,
          vertical: align ? attr(align[1], 'vertical') : undefined,
          wrapText: align ? attr(align[1], 'wrapText') === '1' : undefined,
          locked: /<protection\b[^>]*locked="0"/.test(m[2] || '') ? false : undefined,
        })
      }
    }
  }
  return { fonts, fills, borders, xfs }
}

function styleForCell(model, styleIndex) {
  const xf = model.styles.xfs[styleIndex]
  if (!xf) return undefined
  const font = model.styles.fonts[xf.fontId] || {}
  const fill = model.styles.fills[xf.fillId]
  const border = model.styles.borders[xf.borderId]
  const out = {}
  if (font.bold) out.bold = true
  if (font.italic) out.italic = true
  if (font.underline) out.underline = true
  if (font.strike) out.strike = true
  if (font.size !== undefined) out.fontSize = font.size
  if (font.color) out.fontColor = font.color
  if (font.name) out.fontFamily = font.name
  if (fill && fill.startsWith('#')) out.fillColor = fill
  if (border && border.top) out.borderTop = border.top
  if (border && border.bottom) out.borderBottom = border.bottom
  if (border && border.left) out.borderLeft = border.left
  if (border && border.right) out.borderRight = border.right
  if (xf.horizontal) out.horizontalAlign = xf.horizontal
  if (xf.vertical) out.verticalAlign = xf.vertical
  if (xf.wrapText) out.wrapText = true
  if (xf.numFmtId !== 0 || xf.numFmtCode) {
    out.numberFormat = xf.numFmtCode || builtinFormat(xf.numFmtId)
  }
  if (xf.locked === false) out.locked = false
  return Object.keys(out).length ? out : undefined
}

const BUILTIN_FORMATS = {
  0: 'General', 1: '0', 2: '0.00', 3: '#,##0', 4: '#,##0.00', 9: '0%', 10: '0.00%',
  11: '0.00E+00', 12: '# ?/?', 13: '# ??/??', 14: 'm/d/yyyy', 15: 'd-mmm-yy', 16: 'd-mmm',
  17: 'mmm-yy', 18: 'h:mm AM/PM', 19: 'h:mm:ss AM/PM', 20: 'h:mm', 21: 'h:mm:ss',
  22: 'm/d/yyyy h:mm', 37: '#,##0 ;(#,##0)', 38: '#,##0 ;[Red](#,##0)', 39: '#,##0.00;(#,##0.00)',
  40: '#,##0.00;[Red](#,##0.00)', 45: 'mm:ss', 46: '[h]:mm:ss', 47: 'mmss.0', 48: '##0.0E+0', 49: '@',
  44: '#,##0.00;[Red](#,##0.00)',
}
function builtinFormat(id) {
  return BUILTIN_FORMATS[id]
}

/** Parse one worksheet XML into the model the grid consumes. */
function parseSheet(sheet, xml, model) {
  const cells = {}
  let truncated = false
  let cellCount = 0
  const rows = {}
  const merges = []
  let maxRow = 1
  let maxCol = 1
  const rowRe = /<row\b([^>]*?)(?:\/>|>([\s\S]*?)<\/row>)/g
  for (const rm of xml.matchAll(rowRe)) {
    const rowAttrs = rm[1]
    const r = Number(attr(rowAttrs, 'r'))
    if (!r) continue
    const height = attr(rowAttrs, 'ht')
    if (height !== undefined) rows[r] = { height: Number(height) }
    if (r > maxRow) maxRow = r
    if (attr(rowAttrs, 'hidden') === '1') (rows[r] = rows[r] || {}).hidden = true
    if (!rm[2]) continue
    for (const cm of rm[2].matchAll(/<c\b([^>]*?)(?:\/>|>([\s\S]*?)<\/c>)/g)) {
      const address = attr(cm[1], 'r')
      const pos = parseA1(address)
      if (!pos) continue
      if (pos.row > maxRow) maxRow = pos.row
      if (pos.col > maxCol) maxCol = pos.col
      cellCount++
      if (cellCount > MAX_MODEL_CELLS || r > MAX_MODEL_ROWS) { truncated = true; continue }
      const body = cm[2] || ''
      const type = attr(cm[1], 't')
      const styleIndex = Number(attr(cm[1], 's') ?? 0)
      const formulaEl = /<f\b([^>]*?)(?:\/>|>([\s\S]*?)<\/f>)/.exec(body)
      const valueEl = /<v(?:\s[^>]*)?>([\s\S]*?)<\/v>/.exec(body)
      const cell = { address: address.toUpperCase(), row: pos.row, col: pos.col }
      if (styleIndex > 0) cell.styleIndex = styleIndex
      if (formulaEl) {
        const fAttrs = formulaEl[1] || ''
        const fText = formulaEl[2] === undefined ? '' : decodeXmlText(formulaEl[2]).trim()
        cell.formula = '=' + fText
        cell.formulaType = attr(fAttrs, 't') || 'normal'
        cell.formulaRef = attr(fAttrs, 'ref')
        cell.formulaSharedIndex = attr(fAttrs, 'si')
        if (cell.formulaRef) {
          const box = parseRangeRef(cell.formulaRef)
          if (box) { maxRow = Math.max(maxRow, box.r2); maxCol = Math.max(maxCol, box.c2) }
        }
        if (type === 'e' || (valueEl && valueEl[1] && cell.formulaType === 'normal' && attr(fAttrs, 't') === 'dataTable')) {
          cell.cached = valueEl ? decodeXmlText(valueEl[1]) : undefined
        }
        if (cell.formulaType === 'shared' && !fText && cell.formulaSharedIndex !== undefined) cell.sharedFollower = true
        if (type !== undefined) cell.cachedType = type
        if (valueEl) cell.cachedRaw = decodeXmlText(valueEl[1])
        if (type === 'e') cell.cached = cell.cachedRaw
        else if (type === 'b') cell.cached = cell.cachedRaw === '1' || String(cell.cachedRaw).toLowerCase() === 'true'
        else if (type === 'str') cell.cached = cell.cachedRaw
        else if (cell.cachedRaw !== undefined && cell.cachedRaw !== '') cell.cached = Number.isFinite(Number(cell.cachedRaw)) ? Number(cell.cachedRaw) : cell.cachedRaw
      } else if (type === 'inlineStr') {
        const parts = []
        for (const tm of body.matchAll(/<t(?:\s[^>]*)?>([\s\S]*?)<\/t>/g)) parts.push(decodeXmlText(tm[1]))
        cell.value = parts.join('')
        cell.type = 'string'
      } else if (type === 's') {
        const idx = Number(valueEl ? valueEl[1] : '')
        cell.value = model.sharedStrings[idx] ?? ''
        cell.type = 'string'
      } else if (type === 'b') {
        cell.value = valueEl && (valueEl[1] === '1' || String(valueEl[1]).toLowerCase() === 'true')
        cell.type = 'boolean'
      } else if (type === 'str') {
        cell.value = valueEl ? decodeXmlText(valueEl[1]) : ''
        cell.type = 'string'
      } else if (type === 'e') {
        cell.value = valueEl ? decodeXmlText(valueEl[1]) : undefined
        cell.type = 'error'
      } else if (valueEl) {
        const raw = decodeXmlText(valueEl[1])
        const num = Number(raw)
        if (raw !== '' && Number.isFinite(num)) { cell.value = num; cell.type = 'number' }
        else { cell.value = raw; cell.type = 'string' }
      } else {
        cell.value = null
        cell.type = cell.formula ? 'empty' : 'empty'
      }
      const style = styleForCell(model, styleIndex)
      if (style) cell.style = style
      if (cell.formula) {
        // Explicit cached value type from t="e" / t="b" / t="str" / numeric default.
        if (type === 'e') cell.cached = String(cell.cachedRaw ?? '')
        if (cell.cached === '' && (type === undefined || type === 'n')) cell.cached = undefined
      } else {
        cell.display = formatCellDisplay(cell.value, cell.type, cell.style && cell.style.numberFormat, model.date1904)
      }
      cells[address.toUpperCase()] = cell
    }
  }
  for (const mm of xml.matchAll(/<mergeCell\b([^>]*?)\/?>/g)) {
    const ref = attr(mm[1], 'ref')
    if (ref) merges.push(ref.toUpperCase())
  }
  const pane = /<pane\b([^>]*?)\/?>/.exec(xml)
  const freeze = pane ? {
    xSplit: Number(attr(pane[1], 'xSplit') ?? 0) || 0,
    ySplit: Number(attr(pane[1], 'ySplit') ?? 0) || 0,
    topLeftCell: attr(pane[1], 'topLeftCell'),
    state: attr(pane[1], 'state') || 'frozen',
  } : undefined
  const cols = []
  for (const cm of xml.matchAll(/<col\b([^>]*?)\/?>/g)) {
    const min = Number(attr(cm[1], 'min'))
    const max = Number(attr(cm[1], 'max'))
    const width = attr(cm[1], 'width')
    if (!min || !max || width === undefined) continue
    cols.push({ min, max, width: Number(width), hidden: attr(cm[1], 'hidden') === '1' })
  }
  const protection = zipLib.readSheetProtection(xml)
  const protectedRanges = []
  for (const pm of xml.matchAll(/<protectedRange\b([^>]*?)\/?>/g)) {
    const sqref = attr(pm[1], 'sqref')
    if (sqref) protectedRanges.push({ sqref: sqref.toUpperCase(), name: attr(pm[1], 'name') })
  }
  const validation = []
  for (const dm of xml.matchAll(/<dataValidation\b([^>]*?)(?:\/>|>([\s\S]*?)<\/dataValidation>)/g)) {
    const sqref = attr(dm[1], 'sqref')
    if (sqref) validation.push(sqref.toUpperCase())
  }
  const extLinks = []
  for (const m of model.workbookXml.matchAll(/<externalReference\b[^>]*r:id="([^"]+)"/g)) extLinks.push(m[1])
  const definedNames = []
  for (const m of model.workbookXml.matchAll(/<definedName\b([^>]*?)>([\s\S]*?)<\/definedName>/g)) {
    definedNames.push({
      name: attr(m[1], 'name'),
      value: decodeXmlText(m[2]).trim(),
      localSheetId: attr(m[1], 'localSheetId'),
      hidden: attr(m[1], 'hidden') === '1',
    })
  }
  const calcPr = /<calcPr\b([^>]*?)\/?>/.exec(model.workbookXml)
  const workbookPr = /<workbookPr\b([^>]*?)\/?>/.exec(model.workbookXml)
  const date1904 = workbookPr ? attr(workbookPr[1], 'date1904') === '1' || attr(workbookPr[1], 'date1904') === 'true' : false
  const calcMode = calcPr ? (attr(calcPr[1], 'calcMode') || 'auto') : 'auto'
  const fullCalcOnLoad = calcPr ? attr(calcPr[1], 'fullCalcOnLoad') === '1' : false
  const dimension = (() => {
    const d = /<dimension\b[^>]*ref="([^"]+)"/.exec(xml)
    if (!d) return undefined
    const box = parseRangeRef(d[1])
    return box ? toA1(box.r1, box.c1) + ':' + toA1(box.r2, box.c2) : undefined
  })()
  const sheetEvents = []
  if (xml.includes('t="array"')) sheetEvents.push('array_formula')
  if (xml.includes('t="shared"')) sheetEvents.push('shared_formula')
  if (xml.includes('t="dataTable"')) sheetEvents.push('data_table')
  if (/<hyperlink\b/.test(xml)) sheetEvents.push('hyperlink')
  if (/<tablePart\b/.test(xml)) sheetEvents.push('table')
  if (xml.includes('_xlfn.')) sheetEvents.push('dynamic_array_function')
  const view = {
    name: sheet.name,
    sheetId: sheet.sheetId,
    part: sheet.part,
    state: sheet.state,
    rows,
    cols,
    merges,
    freeze,
    protection: protection ? { sheet: protection.sheet } : undefined,
    protectedRanges,
    validation,
    dimension,
    features: sheetEvents,
    maxRow,
    maxCol,
    truncated,
    loadedRange: truncated ? undefined : { maxRow, maxCol },
    cellCount,
  }
  return { cells, view }
}

/** Human-readable display text for a literal cell value given its number format. */
function formatCellDisplay(value, type, numberFormat, date1904) {
  if (value === undefined || value === null) return ''
  if (type === 'boolean' || typeof value === 'boolean') return value ? 'TRUE' : 'FALSE'
  if (type === 'error') return String(value)
  if (type === 'string' || typeof value === 'string') return String(value)
  if (typeof value !== 'number') return String(value)
  if (Number.isFinite(value) && numberFormat) {
    if (isDateFormat(numberFormat) && !/%/.test(numberFormat) && !/[#0]/.test(numberFormat.replace(/"[^"]*"/g, ''))) {
      return dateText(value, date1904)
    }
    if (isDateFormat(numberFormat) && !/[#0]/.test(numberFormat.replace(/"[^"]*"/g, ''))) {
      return dateText(value, date1904)
    }
    if (/%/.test(numberFormat.replace(/"[^"]*"/g, ''))) {
      const decimals = (() => { const m = /\.(0+)/.exec(numberFormat); return m ? m[1].length : 0 })()
      return (value * 100).toFixed(decimals) + '%'
    }
    const decimals = (() => { const m = /[0#]\.(0+)/.exec(numberFormat); return m ? m[1].length : null })()
    if (decimals !== null) {
      const grouped = numberFormat.includes(',')
      const fixed = value.toFixed(decimals)
      if (!grouped) return fixed
      const [intPart, frac] = fixed.split('.')
      const sign = intPart.startsWith('-') ? '-' : ''
      const digits = sign ? intPart.slice(1) : intPart
      return sign + digits.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (frac !== undefined ? '.' + frac : '')
    }
  }
  return String(value)
}

/**
 * Load the full workbook model (all sheets). This is the grid's data source;
 * it is read-only and never calls a write path.
 */
async function loadWorkbook(buffer) {
  if (!Buffer.isBuffer(buffer)) throw new Error('input must be bytes')
  if (buffer.length > MAX_INPUT_BYTES) throw new Error('workbook exceeds input limit')
  const zip = await zipLib.JSZip.loadAsync(buffer, { checkCRC32: false })
  const { workbookXml, sheets: sheetDefs } = await sheetParts(zip)
  let sharedStrings = []
  if (zip.file('xl/sharedStrings.xml')) {
    sharedStrings = zipLib.parseSharedStringsXml(await zip.file('xl/sharedStrings.xml').async('text'))
  }
  const styles = parseStyles(zip.file('xl/styles.xml') ? await zip.file('xl/styles.xml').async('text') : '')
  const calcPr = /<calcPr\b([^>]*?)\/?>/.exec(workbookXml)
  const workbookPr = /<workbookPr\b([^>]*?)\/?>/.exec(workbookXml)
  const model = {
    workbookXml,
    sharedStrings,
    styles,
    date1904: workbookPr ? ['1', 'true'].includes(attr(workbookPr[1], 'date1904')) : false,
    calcMode: calcPr ? (attr(calcPr[1], 'calcMode') || 'auto') : 'auto',
    fullCalcOnLoad: calcPr ? attr(calcPr[1], 'fullCalcOnLoad') === '1' : false,
    calcId: calcPr ? Number(attr(calcPr[1], 'calcId') ?? 0) : 0,
  }
  const sheets = []
  for (const sheet of sheetDefs) {
    const file = zip.file(sheet.part)
    if (!file) continue
    const xml = await file.async('text')
    const { cells, view } = parseSheet(sheet, xml, model)
    if (sheet.state !== 'visible') view.state = sheet.state
    sheets.push({ ...view, cells })
  }
  const definedNames = []
  for (const m of workbookXml.matchAll(/<definedName\b([^>]*?)>([\s\S]*?)<\/definedName>/g)) {
    definedNames.push({
      name: attr(m[1], 'name'),
      value: decodeXmlText(m[2]).trim(),
      localSheetId: attr(m[1], 'localSheetId') !== undefined ? Number(attr(m[1], 'localSheetId')) : undefined,
      hidden: attr(m[1], 'hidden') === '1',
    })
  }
  const externalLinks = []
  for (const m of workbookXml.matchAll(/<externalReference\b[^>]*r:id="([^"]+)"/g)) externalLinks.push(m[1])
  return {
    schema: 'harness-xlsx-model/1',
    date1904: model.date1904,
    calcMode: model.calcMode,
    fullCalcOnLoad: model.fullCalcOnLoad,
    calcId: model.calcId,
    sheets,
    definedNames,
    externalLinks,
    sharedStringsCount: sharedStrings.length,
  }
}

// ---------- formula evaluation ----------
//
// A strict, small evaluator for common spreadsheet formulas. Anything it does
// not understand raises UnsupportedFormula so the caller reports "待重算 /
// pending" — the evaluator never guesses a value for an unknown function.

const ERROR_CODES = ['#NULL!', '#DIV/0!', '#VALUE!', '#REF!', '#NAME?', '#NUM!', '#N/A', '#SPILL!', '#CALC!']

class UnsupportedFormula extends Error {}
class FormulaError extends Error {
  constructor(code) { super(code); this.code = code }
}

function isErrorValue(value) {
  return value !== null && typeof value === 'object' && typeof value.error === 'string'
}

function toNumberValue(value) {
  if (isErrorValue(value)) throw new FormulaError(value.error)
  if (value === undefined || value === null || value === '') return 0
  if (typeof value === 'boolean') return value ? 1 : 0
  if (typeof value === 'number') return value
  const trimmed = String(value).trim()
  if (trimmed && Number.isFinite(Number(trimmed))) return Number(trimmed)
  throw new FormulaError('#VALUE!')
}

function toText(value) {
  if (value === undefined || value === null) return ''
  if (typeof value === 'boolean') return value ? 'TRUE' : 'FALSE'
  if (isErrorValue(value)) throw new FormulaError(value.error)
  return String(value)
}

function toBoolean(value) {
  if (isErrorValue(value)) throw new FormulaError(value.error)
  if (typeof value === 'boolean') return value
  if (typeof value === 'number') return value !== 0
  if (typeof value === 'string') {
    const upper = value.toUpperCase()
    if (upper === 'TRUE') return true
    if (upper === 'FALSE') return false
  }
  if (value === undefined || value === null) return false
  throw new FormulaError('#VALUE!')
}

function compareValues(a, b, op) {
  if (isErrorValue(a)) throw new FormulaError(a.error)
  if (isErrorValue(b)) throw new FormulaError(b.error)
  let x = a === undefined ? null : a
  let y = b === undefined ? null : b
  // Excel coercion: an empty cell behaves as 0 / "" / FALSE against a typed operand.
  if (x === null && typeof y === 'number') x = 0
  if (y === null && typeof x === 'number') y = 0
  if (x === null && typeof y === 'string') x = ''
  if (y === null && typeof x === 'string') y = ''
  if (x === null && typeof y === 'boolean') x = false
  if (y === null && typeof x === 'boolean') y = false
  const rank = v => (typeof v === 'number' ? 1 : typeof v === 'string' ? 2 : typeof v === 'boolean' ? 3 : 0)
  const rx = rank(x), ry = rank(y)
  let cmp
  if (rx !== ry) cmp = rx - ry
  else if (typeof x === 'string') {
    const lx = x.toLowerCase(), ly = y.toLowerCase()
    cmp = lx < ly ? -1 : lx > ly ? 1 : 0
  } else cmp = x < y ? -1 : x > y ? 1 : 0
  switch (op) {
    case '=': return cmp === 0
    case '<>': return cmp !== 0
    case '<': return cmp < 0
    case '>': return cmp > 0
    case '<=': return cmp <= 0
    case '>=': return cmp >= 0
  }
  throw new UnsupportedFormula(`operator ${op}`)
}

function tokenize(source) {
  const tokens = []
  const s = String(source)
  let i = 0
  const readRef = () => {
    let ref = ''
    while (i < s.length && /[A-Za-z0-9_$.]/.test(s[i])) ref += s[i++]
    return ref
  }
  while (i < s.length) {
    const ch = s[i]
    if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') { i++; continue }
    if (ch === '"') {
      let out = ''
      i++
      let closed = false
      while (i < s.length) {
        if (s[i] === '"') {
          if (s[i + 1] === '"') { out += '"'; i += 2; continue }
          i++; closed = true; break
        }
        out += s[i++]
      }
      if (!closed) throw new UnsupportedFormula('unterminated string')
      tokens.push({ t: 'str', v: out })
      continue
    }
    if (ch === "'") {
      let name = ''
      i++
      let closed = false
      while (i < s.length) {
        if (s[i] === "'") {
          if (s[i + 1] === "'") { name += "'"; i += 2; continue }
          i++; closed = true; break
        }
        name += s[i++]
      }
      if (!closed || s[i] !== '!') throw new UnsupportedFormula('bad quoted sheet reference')
      i++
      tokens.push({ t: 'ref', v: name + '!' + readRef() })
      continue
    }
    if (/[0-9]/.test(ch) || (ch === '.' && /[0-9]/.test(s[i + 1] || ''))) {
      let num = ''
      while (i < s.length && /[0-9.]/.test(s[i])) num += s[i++]
      if (/[eE]/.test(s[i] || '') && /[0-9+-]/.test(s[i + 1] || '')) {
        num += s[i++]
        if (/[+-]/.test(s[i] || '')) num += s[i++]
        while (i < s.length && /[0-9]/.test(s[i])) num += s[i++]
      }
      const n = Number(num)
      if (!Number.isFinite(n)) throw new UnsupportedFormula('bad number')
      tokens.push({ t: 'num', v: n })
      continue
    }
    if (/[A-Za-z_$]/.test(ch)) {
      const word = readRef()
      if (s[i] === '!') {
        i++
        tokens.push({ t: 'ref', v: word + '!' + readRef() })
        continue
      }
      const upper = word.toUpperCase()
      if (s[i] === '(') { tokens.push({ t: 'func', v: upper }); i++; continue }
      if (upper === 'TRUE' || upper === 'FALSE') { tokens.push({ t: 'bool', v: upper === 'TRUE' }); continue }
      if (parseA1(word)) { tokens.push({ t: 'ref', v: upper }); continue }
      tokens.push({ t: 'name', v: word })
      continue
    }
    const two = s.slice(i, i + 2)
    if (['<=', '>=', '<>'].includes(two)) { tokens.push({ t: 'op', v: two }); i += 2; continue }
    if (',;'.includes(ch)) { tokens.push({ t: 'comma', v: ',' }); i++; continue }
    if ('+-*/^%&()<>=:'.includes(ch)) { tokens.push({ t: 'op', v: ch }); i++; continue }
    throw new UnsupportedFormula(`unexpected character ${ch}`)
  }
  return tokens
}

/** Parser/evaluator for one formula string against a workbook model. */
class FormulaParser {
  constructor(evaluator, tokens, sheet) {
    this.evaluator = evaluator
    this.tokens = tokens
    this.pos = 0
    this.sheet = sheet
  }
  peek(offset = 0) { return this.tokens[this.pos + offset] }
  next() { return this.tokens[this.pos++] }
  expect(v) {
    const token = this.next()
    if (!token || token.t !== 'op' || token.v !== v) throw new UnsupportedFormula(`expected ${v}`)
  }
  parseExpression() { return this.parseComparison() }
  parseComparison() {
    let left = this.parseConcat()
    while (true) {
      const token = this.peek()
      if (!token || token.t !== 'op' || !['=', '<>', '<', '>', '<=', '>='].includes(token.v)) break
      this.next()
      const right = this.parseConcat()
      left = { kind: 'scalar', value: compareValues(this.evaluator.scalarOf(left), this.evaluator.scalarOf(right), token.v) }
    }
    return left
  }
  parseConcat() {
    let left = this.parseAdditive()
    while (this.peek()?.t === 'op' && this.peek().v === '&') {
      this.next()
      const right = this.parseAdditive()
      left = { kind: 'scalar', value: toText(this.evaluator.scalarOf(left)) + toText(this.evaluator.scalarOf(right)) }
    }
    return left
  }
  parseAdditive() {
    let left = this.parseMultiplicative()
    while (this.peek()?.t === 'op' && ['+', '-'].includes(this.peek().v)) {
      const op = this.next().v
      const right = this.parseMultiplicative()
      const a = toNumberValue(this.evaluator.scalarOf(left))
      const b = toNumberValue(this.evaluator.scalarOf(right))
      left = { kind: 'scalar', value: op === '+' ? a + b : a - b }
    }
    return left
  }
  parseMultiplicative() {
    let left = this.parsePower()
    while (this.peek()?.t === 'op' && ['*', '/'].includes(this.peek().v)) {
      const op = this.next().v
      const right = this.parsePower()
      const a = toNumberValue(this.evaluator.scalarOf(left))
      const b = toNumberValue(this.evaluator.scalarOf(right))
      if (op === '/' && b === 0) left = { kind: 'scalar', value: { error: '#DIV/0!' } }
      else left = { kind: 'scalar', value: op === '*' ? a * b : a / b }
    }
    return left
  }
  parsePower() {
    let left = this.parseUnary()
    if (this.peek()?.t === 'op' && this.peek().v === '^') {
      this.next()
      const right = this.parsePower()
      const a = toNumberValue(this.evaluator.scalarOf(left))
      const b = toNumberValue(this.evaluator.scalarOf(right))
      const value = Math.pow(a, b)
      left = { kind: 'scalar', value: Number.isFinite(value) ? value : { error: '#NUM!' } }
    }
    return left
  }
  parseUnary() {
    if (this.peek()?.t === 'op' && ['+', '-'].includes(this.peek().v)) {
      const op = this.next().v
      const operand = this.parseUnary()
      const n = toNumberValue(this.evaluator.scalarOf(operand))
      return { kind: 'scalar', value: op === '-' ? -n : n }
    }
    return this.parsePercent()
  }
  parsePercent() {
    let value = this.parseAtom()
    while (this.peek()?.t === 'op' && this.peek().v === '%') {
      this.next()
      value = { kind: 'scalar', value: toNumberValue(this.evaluator.scalarOf(value)) / 100 }
    }
    return value
  }
  parseReference(spec) {
    let sheetName = this.sheet.name
    let ref = spec
    const bang = spec.indexOf('!')
    if (bang >= 0) {
      sheetName = spec.slice(0, bang)
      ref = spec.slice(bang + 1)
    }
    const sheet = this.evaluator.sheetByName(sheetName)
    const box = parseRangeRef(ref)
    if (!box) throw new UnsupportedFormula(`bad reference ${spec}`)
    return { kind: 'ref', sheet, box }
  }
  parseAtom() {
    const token = this.next()
    if (!token) throw new UnsupportedFormula('unexpected end of formula')
    if (token.t === 'num') return { kind: 'scalar', value: token.v }
    if (token.t === 'str') return { kind: 'scalar', value: token.v }
    if (token.t === 'bool') return { kind: 'scalar', value: token.v }
    if (token.t === 'name') {
      const defined = (this.evaluator.model.definedNames || []).find(d =>
        d.name.toLowerCase() === token.v.toLowerCase() &&
        (d.localSheetId === undefined || this.evaluator.model.sheets[d.localSheetId]?.name === this.sheet.name))
      if (!defined) throw new UnsupportedFormula(`unknown name ${token.v}`)
      if (/^.+!\$?[A-Za-z]{1,3}\$?\d+(?::\$?[A-Za-z]{1,3}\$?\d+)?$/.test(defined.value) || /^\$?[A-Za-z]{1,3}\$?\d+(?::\$?[A-Za-z]{1,3}\$?\d+)?$/.test(defined.value)) {
        return this.parseReference(defined.value.replace(/^=/, ''))
      }
      throw new UnsupportedFormula(`name ${token.v} is not a cell range`)
    }
    if (token.t === 'ref') {
      let spec = token.v
      if (this.peek()?.t === 'op' && this.peek().v === ':') {
        this.next()
        const second = this.next()
        if (!second || second.t !== 'ref') throw new UnsupportedFormula('bad range')
        spec = spec + ':' + second.v
      }
      return this.parseReference(spec)
    }
    if (token.t === 'func') return this.callFunction(token.v)
    if (token.t === 'op' && token.v === '(') {
      const inner = this.parseExpression()
      this.expect(')')
      return inner
    }
    throw new UnsupportedFormula(`unexpected token ${token.v}`)
  }
  parseArguments() {
    const args = []
    if (this.peek()?.t === 'op' && this.peek().v === ')') { this.next(); return args }
    while (true) {
      if (this.peek()?.t === 'comma') { args.push({ kind: 'scalar', value: undefined }); this.next(); continue }
      args.push(this.parseExpression())
      const token = this.next()
      if (!token) throw new UnsupportedFormula('unterminated call')
      if (token.t === 'comma') continue
      if (token.t === 'op' && token.v === ')') break
      throw new UnsupportedFormula(`unexpected token ${token.v} in call`)
    }
    return args
  }
  /** Skip tokens until the current argument ends (at ',' or matching ')'). */
  skipArgument() {
    let depth = 0
    while (this.pos < this.tokens.length) {
      const token = this.tokens[this.pos]
      if (token.t === 'op' && token.v === '(') { depth++; this.pos++; continue }
      if (token.t === 'op' && token.v === ')') {
        if (depth === 0) return
        depth--; this.pos++; continue
      }
      if (token.t === 'comma' && depth === 0) return
      this.pos++
    }
  }
  callFunction(name) {
    const ev = this.evaluator
    if (name === 'IF') {
      const cond = this.parseExpression()
      if (this.peek()?.t !== 'comma') { this.expect(')'); return cond }
      this.next()
      const truthy = toBoolean(ev.scalarOf(cond))
      if (truthy === true) {
        const thenValue = this.parseExpression()
        if (this.peek()?.t === 'comma') { this.next(); this.skipArgument() }
        this.expect(')')
        return thenValue
      }
      this.skipArgument()
      if (this.peek()?.t === 'comma') {
        this.next()
        const elseValue = this.parseExpression()
        this.expect(')')
        return elseValue
      }
      this.expect(')')
      return { kind: 'scalar', value: false }
    }
    if (name === 'IFERROR') {
      const value = this.parseExpression()
      if (this.peek()?.t !== 'comma') throw new UnsupportedFormula('IFERROR needs two arguments')
      this.next()
      let hasError = false
      try { const v = ev.scalarOf(value); hasError = isErrorValue(v) } catch (error) { if (error instanceof FormulaError) hasError = true; else throw error }
      if (hasError) {
        const fallback = this.parseExpression()
        this.expect(')')
        return fallback
      }
      this.skipArgument()
      this.expect(')')
      return value
    }
    const args = this.parseArguments()
    if (['SUM', 'AVERAGE', 'MIN', 'MAX', 'COUNT', 'COUNTA'].includes(name)) {
      const items = ev.flatten(args)
      const numbers = []
      let count = 0
      for (const item of items) {
        if (isErrorValue(item)) return { kind: 'scalar', value: item }
        if (item === undefined || item === null) continue
        count++
        if (typeof item === 'number') numbers.push(item)
        else if (typeof item === 'string' && item.trim() !== '' && Number.isFinite(Number(item)) && ev.isDirectArg(item)) numbers.push(Number(item))
      }
      if (name === 'COUNT') return { kind: 'scalar', value: numbers.length }
      if (name === 'COUNTA') return { kind: 'scalar', value: count }
      if (name === 'SUM') return { kind: 'scalar', value: numbers.reduce((a, b) => a + b, 0) }
      if (name === 'AVERAGE') {
        if (!numbers.length) return { kind: 'scalar', value: { error: '#DIV/0!' } }
        return { kind: 'scalar', value: numbers.reduce((a, b) => a + b, 0) / numbers.length }
      }
      if (name === 'MIN') return { kind: 'scalar', value: numbers.length ? Math.min(...numbers) : 0 }
      return { kind: 'scalar', value: numbers.length ? Math.max(...numbers) : 0 }
    }
    // Single-value functions resolve their reference arguments to scalars.
    const value = index => ev.scalarOf(args[index])
    const text = index => {
      const v = value(index)
      if (isErrorValue(v)) throw new FormulaError(v.error)
      return v === undefined || v === null ? '' : String(v)
    }
    const num = index => toNumberValue(value(index))
    switch (name) {
      case 'ROUND': return { kind: 'scalar', value: roundTo(num(0), num(1), 'half') }
      case 'ROUNDUP': return { kind: 'scalar', value: roundTo(num(0), num(1), 'up') }
      case 'ROUNDDOWN': return { kind: 'scalar', value: roundTo(num(0), num(1), 'down') }
      case 'INT': return { kind: 'scalar', value: Math.floor(num(0)) }
      case 'ABS': return { kind: 'scalar', value: Math.abs(num(0)) }
      case 'MOD': { const b = num(1); if (b === 0) return { kind: 'scalar', value: { error: '#DIV/0!' } }; const a = num(0); return { kind: 'scalar', value: a - b * Math.floor(a / b) } }
      case 'POWER': { const v = Math.pow(num(0), num(1)); return { kind: 'scalar', value: Number.isFinite(v) ? v : { error: '#NUM!' } } }
      case 'SQRT': { const n = num(0); return { kind: 'scalar', value: n < 0 ? { error: '#NUM!' } : Math.sqrt(n) } }
      case 'LEN': return { kind: 'scalar', value: text(0).length }
      case 'LEFT': { const n = args.length > 1 ? Math.max(0, num(1)) : 1; return { kind: 'scalar', value: text(0).slice(0, n) } }
      case 'RIGHT': { const t = text(0); const n = args.length > 1 ? Math.max(0, num(1)) : 1; return { kind: 'scalar', value: t.slice(Math.max(0, t.length - n)) } }
      case 'MID': { const t = text(0); const start = Math.max(0, num(1) - 1); const len = Math.max(0, num(2)); return { kind: 'scalar', value: t.slice(start, start + len) } }
      case 'CONCAT':
      case 'CONCATENATE': {
        const items = ev.flatten(args)
        let out = ''
        for (const item of items) {
          if (isErrorValue(item)) return { kind: 'scalar', value: item }
          out += toText(item)
        }
        return { kind: 'scalar', value: out }
      }
      case 'AND':
      case 'OR': {
        const items = ev.flatten(args)
        let result = name === 'AND'
        for (const item of items) {
          if (isErrorValue(item)) return { kind: 'scalar', value: item }
          if (item === undefined || item === null || typeof item === 'string') continue
          result = name === 'AND' ? result && Boolean(item) : result || Boolean(item)
        }
        return { kind: 'scalar', value: result }
      }
      case 'NOT': return { kind: 'scalar', value: !toBoolean(value(0)) }
      case 'ISBLANK': { const v = value(0); return { kind: 'scalar', value: v === undefined || v === null || v === '' } }
      case 'ISERROR': return { kind: 'scalar', value: isErrorValue(value(0)) }
      case 'ISNUMBER': return { kind: 'scalar', value: typeof value(0) === 'number' }
      case 'ISTEXT': return { kind: 'scalar', value: typeof value(0) === 'string' }
      case 'ERROR.TYPE': {
        const v = value(0)
        if (isErrorValue(v)) return { kind: 'scalar', value: ({ '#NULL!': 1, '#DIV/0!': 2, '#VALUE!': 3, '#REF!': 4, '#NAME?': 5, '#NUM!': 6, '#N/A': 7 })[v.error] || 0 }
        return { kind: 'scalar', value: { error: '#N/A' } }
      }
      default:
        throw new UnsupportedFormula(`function ${name} is not evaluated interactively`)
    }
  }
}

function roundTo(value, digits, mode) {
  const factor = Math.pow(10, digits)
  const scaled = value * factor
  const rounded = mode === 'up'
    ? (value >= 0 ? Math.ceil(scaled - 1e-9) : Math.floor(scaled + 1e-9))
    : mode === 'down'
      ? (value >= 0 ? Math.floor(scaled + 1e-9) : Math.ceil(scaled - 1e-9))
      : Math.round(scaled)
  return rounded / factor
}

class Evaluator {
  constructor(model, options = {}) {
    this.model = model
    this.options = options
    this.sheetsByIndex = model.sheets
    this.sheet = name => {
      const found = model.sheets.find(s => s.name === name)
      if (!found) throw new FormulaError('#REF!')
      return found
    }
    this.cache = new Map()
    this.visiting = new Set()
    this.currentArg = null
  }
  sheetByName(name) { return this.sheet(name) }

  readCell(sheet, row, col) {
    const numCells = (this.options.maxRangeCells || 200000)
    const key = sheet.name + '!' + row + ':' + col
    if (this.cache.has(key)) return this.cache.get(key)
    const address = toA1(row, col)
    const cell = sheet.cells[address]
    if (!cell) return { value: undefined, type: 'empty' }
    if (cell.formula) {
      if (this.visiting.has(key)) return { value: { error: '#REF!' }, type: 'error' }
      if (this.visiting.size > 200) throw new UnsupportedFormula('dependency depth too large')
      if (cell.formulaType === 'shared' && cell.sharedFollower) throw new UnsupportedFormula('shared formula follower')
      if (cell.formulaType === 'array' || cell.formulaType === 'dataTable') throw new UnsupportedFormula('array formula')
      this.visiting.add(key)
      let result
      try {
        result = this.evaluateFormula(cell.formula.slice(1), sheet)
      } catch (error) {
        this.visiting.delete(key)
        if (error instanceof UnsupportedFormula) throw error
        if (error instanceof FormulaError) result = { value: { error: error.code }, type: 'error' }
        else throw error
      }
      if (!this.visiting.has(key)) return result
      this.visiting.delete(key)
      this.cache.set(key, result)
      return result
    }
    if (cell.type === 'error') return { value: { error: String(cell.value ?? '#VALUE!') }, type: 'error' }
    if (cell.type === 'boolean') return { value: cell.value, type: 'boolean' }
    if (cell.type === 'number') return { value: cell.value, type: 'number' }
    if (cell.type === 'string') return { value: cell.value, type: 'string' }
    return { value: undefined, type: 'empty' }
  }

  evaluateFormula(source, sheet) {
    const tokens = tokenize(source)
    const parser = new FormulaParser(this, tokens, sheet)
    const result = parser.parseExpression()
    if (parser.pos < tokens.length) throw new UnsupportedFormula('trailing tokens')
    return this.scalarOf(result)
  }

  /** Resolve a parsed atom to a plain JS value (errors as {error}). */
  scalarOf(atom) {
    if (!atom) return undefined
    if (atom.kind === 'scalar') return atom.value
    if (atom.kind === 'ref') {
      if (atom.box.r1 !== atom.box.r2 || atom.box.c1 !== atom.box.c2) throw new UnsupportedFormula('range in scalar position')
      return this.readCell(atom.sheet, atom.box.r1, atom.box.c1).value
    }
    return undefined
  }

  /** Expand refs and scalars into plain values for aggregate functions. */
  flatten(args) {
    const out = []
    for (const arg of args) {
      if (!arg) continue
      if (arg.kind === 'ref') {
        const { box, sheet } = arg
        const count = (box.r2 - box.r1 + 1) * (box.c2 - box.c1 + 1)
        if (count > (this.options.maxRangeCells || 200000)) throw new UnsupportedFormula('range too large to evaluate')
        for (let r = box.r1; r <= box.r2; r++)
          for (let c = box.c1; c <= box.c2; c++) {
            const cell = this.readCell(sheet, r, c)
            out.push(cell.type === 'empty' ? undefined : cell.value)
          }
      } else out.push(arg.value)
    }
    return out
  }
  isDirectArg(item) {
    // Only direct numeric-text arguments (e.g. SUM("3",A1)) are coerced;
    // strings read from cells are ignored by Excel's SUM. Both arrive as plain
    // strings here; treating cell strings as ignored is handled by flatten
    // returning undefined for empty and strings otherwise. We accept numeric
    // strings only when they are not cell text — conservatively ignore them.
    return false
  }
}

function evaluateCell(model, sheetName, address) {
  const sheet = model.sheets.find(s => s.name === sheetName || String(s.sheetId) === String(sheetName))
  if (!sheet) return { state: 'error', error: '#REF!', message: '找不到工作表' }
  const pos = parseA1(address)
  if (!pos) return { state: 'error', error: '#REF!', message: '无效的单元格地址' }
  const key = toA1(pos.row, pos.col)
  const cell = sheet.cells[key]
  if (!cell) return { state: 'value', value: undefined, type: 'empty', source: 'empty' }
  if (!cell.formula) {
    if (cell.type === 'error') return { state: 'error', error: String(cell.value ?? '#VALUE!') }
    return { state: 'value', value: cell.value, type: cell.type, source: 'literal' }
  }
  if (cell.formulaType === 'shared' && cell.sharedFollower) return { state: 'pending', formula: cell.formula, message: '共享公式从属格，待重算' }
  if (cell.formulaType === 'array') return { state: 'pending', formula: cell.formula, message: '数组公式，未交互试算' }
  if (cell.formulaType === 'dataTable') return { state: 'pending', formula: cell.formula, message: '模拟运算表公式，未交互试算' }
  const body = cell.formula.slice(1)
  if (body.length > MAX_FORMULA_LENGTH) return { state: 'pending', formula: cell.formula, message: '公式过长' }
  const evaluator = new Evaluator(model, { maxRangeCells: 200000 })
  let result
  try {
    result = evaluator.evaluateFormula(body, sheet)
  } catch (error) {
    if (error instanceof UnsupportedFormula) return { state: 'pending', formula: cell.formula, message: error.message }
    if (error instanceof FormulaError) return { state: 'error', error: error.code, formula: cell.formula }
    return { state: 'pending', formula: cell.formula, message: String(error.message || error) }
  }
  if (isErrorValue(result)) return { state: 'error', error: result.error, formula: cell.formula }
  if (result === undefined) return { state: 'interactive', value: 0, type: 'number', formula: cell.formula }
  if (typeof result === 'number') {
    if (!Number.isFinite(result)) return { state: 'error', error: '#NUM!', formula: cell.formula }
    return { state: 'interactive', value: result, type: 'number', formula: cell.formula }
  }
  if (typeof result === 'boolean') return { state: 'interactive', value: result, type: 'boolean', formula: cell.formula }
  return { state: 'interactive', value: String(result), type: 'string', formula: cell.formula }
}

/** Date serial → ISO text for the 1900/1904 systems (read-only display). */
function dateText(serial, date1904) {
  return zipLib.serialDateText(serial, date1904)
}

function isDateFormat(code) {
  if (!code) return false
  const bare = String(code).replace(/"[^"]*"/g, '').replace(/\\./g, '').replace(/\[[^\]]*\]/g, '')
  if (/[#0?@]/.test(bare) && !/[ymdh]/i.test(bare)) return false
  return /[ymdh]/i.test(bare) || /s/.test(bare)
}

/** Dependencies a formula references (for UI cache invalidation). */
function formulaDependencies(cell, sheetName) {
  const out = []
  let tokens
  try { tokens = tokenize(cell.formula.slice(1)) } catch { return out }
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]
    if (token.t !== 'ref') continue
    let spec = token.v
    if (tokens[i + 1] && tokens[i + 1].t === 'op' && tokens[i + 1].v === ':' && tokens[i + 2] && tokens[i + 2].t === 'ref') {
      spec = spec + ':' + tokens[i + 2].v
      i += 2
    }
    const bang = spec.indexOf('!')
    const sheet = bang >= 0 ? spec.slice(0, bang) : sheetName
    const ref = (bang >= 0 ? spec.slice(bang + 1) : spec).replace(/\$/g, '').toUpperCase()
    out.push({ sheet, ref })
  }
  return out
}

/**
 * Evaluate every formula cell in the workbook. Reports per-cell state:
 * interactive (Harness computed), error, or pending (unknown function,
 * shared/array/dataTable formula, defined name that is not a cell range, or
 * any other construct the evaluator does not implement). A cached value from
 * the file is never reported as a trusted result here; callers compare it.
 */
async function evaluateWorkbook(buffer) {
  const model = await loadWorkbook(buffer)
  const formulas = {}
  for (const sheet of model.sheets) {
    for (const cell of Object.values(sheet.cells)) {
      if (!cell.formula) continue
      const result = evaluateCell(model, sheet.name, cell.address)
      const entry = { row: cell.row, col: cell.col, formula: cell.formula, formulaType: cell.formulaType || 'normal' }
      entry.deps = formulaDependencies(cell, sheet.name)
      if (result.state === 'interactive') {
        entry.value = result.value
        entry.type = result.type
        const numbersEqual = typeof cell.cached === 'number' && typeof result.value === 'number'
          ? Math.abs(cell.cached - result.value) < 1e-9
          : String(cell.cached) === String(result.value)
        if (cell.cached !== undefined && numbersEqual) {
          entry.state = 'trusted'
          entry.cached = cell.cached
        } else {
          entry.state = 'interactive'
          if (cell.cached !== undefined) entry.staleCache = true
        }
      } else if (result.state === 'error') {
        entry.state = 'error'
        entry.error = result.error
      } else {
        entry.state = 'pending'
        entry.message = result.message
      }
      if (cell.cached !== undefined && entry.state !== 'trusted') entry.cached = cell.cached
      formulas[sheet.name + '!' + cell.address] = entry
    }
  }
  return {
    schema: 'harness-xlsx-eval/1',
    date1904: model.date1904,
    calcMode: model.calcMode,
    fullCalcOnLoad: model.fullCalcOnLoad,
    formulas,
  }
}

// ---------- writes ----------

function assertNoControl(value, label) {
  if (typeof value !== 'string') throw new Error(`${label} must be a string`)
  if (value.length > MAX_VALUE_TEXT) throw new Error(`${label} is too long`)
  if (CONTROL.test(value)) throw new Error(`${label} contains control characters`)
}

function validateStyle(style) {
  if (style === undefined) return undefined
  if (!style || typeof style !== 'object' || Array.isArray(style)) throw new Error('style must be an object')
  const out = {}
  const bools = ['bold', 'italic', 'underline', 'strikethrough', 'wrapText']
  for (const key of bools) if (style[key] !== undefined) { if (typeof style[key] !== 'boolean') throw new Error(`style.${key} must be boolean`); out[key] = style[key] }
  if (style.fillColor !== undefined) {
    if (style.fillColor !== null && !HEX_COLOR.test(style.fillColor)) throw new Error('invalid fillColor')
    out.fillColor = style.fillColor
  }
  if (style.fontColor !== undefined) {
    if (style.fontColor !== null && !HEX_COLOR.test(style.fontColor)) throw new Error('invalid fontColor')
    out.fontColor = style.fontColor
  }
  if (style.fontFamily !== undefined) { if (typeof style.fontFamily !== 'string' || style.fontFamily.length > 128) throw new Error('invalid fontFamily'); out.fontFamily = style.fontFamily }
  if (style.fontSize !== undefined) { if (typeof style.fontSize !== 'number' || !(style.fontSize > 0 && style.fontSize <= 409)) throw new Error('invalid fontSize'); out.fontSize = style.fontSize }
  if (style.numberFormat !== undefined) { if (typeof style.numberFormat !== 'string' || style.numberFormat.length > 255) throw new Error('invalid numberFormat'); out.numberFormat = style.numberFormat }
  if (style.horizontalAlignment !== undefined) {
    if (!['general', 'left', 'center', 'right', 'justify', 'centerContinuous', 'distributed'].includes(style.horizontalAlignment)) throw new Error('invalid horizontalAlignment')
    out.horizontalAlignment = style.horizontalAlignment
  }
  for (const key of ['borderTop', 'borderBottom', 'borderLeft', 'borderRight']) {
    if (style[key] === undefined) continue
    if (style[key] === null) { out[key] = null; continue }
    const b = style[key]
    if (!b || typeof b !== 'object') throw new Error(`invalid ${key}`)
    if (!['thin', 'medium', 'thick', 'dashed', 'dotted', 'double', 'hair', 'dashDot', 'dashDotDot', 'mediumDashed', 'mediumDashDot', 'mediumDashDotDot', 'slantDashDot'].includes(b.style)) throw new Error(`invalid ${key}.style`)
    if (b.color !== undefined && !HEX_COLOR.test(b.color)) throw new Error(`invalid ${key}.color`)
    out[key] = { style: b.style, ...(b.color !== undefined ? { color: b.color } : {}) }
  }
  return out
}

const ALLOWED_EDIT_KEYS = new Set(['row', 'column', 'writeValue', 'value', 'kind', 'formula', 'style', 'styleReset'])

function validateEdit(raw, index) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new Error(`edit ${index} must be an object`)
  for (const key of Object.keys(raw)) if (!ALLOWED_EDIT_KEYS.has(key)) throw new Error(`edit ${index} has unknown field ${key}`)
  const row = raw.row
  const column = raw.column
  if (!Number.isInteger(row) || row < 0 || row > 1048575) throw new Error(`edit ${index} row out of range`)
  if (!Number.isInteger(column) || column < 0 || column > 16383) throw new Error(`edit ${index} column out of range`)
  const style = validateStyle(raw.style)
  if (raw.styleReset !== undefined && typeof raw.styleReset !== 'boolean') throw new Error(`edit ${index} styleReset must be boolean`)
  const writeValue = raw.writeValue === true
  if (raw.writeValue !== undefined && typeof raw.writeValue !== 'boolean') throw new Error(`edit ${index} writeValue must be boolean`)
  let cell
  if (!writeValue) {
    if (!style && raw.styleReset !== true) throw new Error(`edit ${index}: style-only edit needs style or styleReset`)
    cell = { value: null }
  } else {
    if (raw.kind === 'formula') {
      let formula = raw.formula
      if (typeof formula !== 'string') throw new Error(`edit ${index}: formula missing`)
      formula = formula.trim()
      if (formula.startsWith('=')) formula = formula.slice(1).trim()
      if (!formula) throw new Error(`edit ${index}: empty formula`)
      if (formula.length > MAX_FORMULA_LENGTH) throw new Error(`edit ${index}: formula too long`)
      if (CONTROL.test(formula)) throw new Error(`edit ${index}: invalid control characters in formula`)
      if (formula.startsWith('=')) throw new Error(`edit ${index}: formula may only start with one =`)
      cell = { value: null, formula: '=' + formula }
    } else if (raw.kind === 'blank' || raw.kind === 'clear') {
      cell = { value: null }
    } else {
      const value = raw.value
      if (value === null || value === undefined) cell = { value: null }
      else if (typeof value === 'boolean') cell = { value }
      else if (typeof value === 'number') {
        if (!Number.isFinite(value)) throw new Error(`edit ${index}: non-finite number`)
        cell = { value }
      } else if (typeof value === 'string') {
        assertNoControl(value, `edit ${index} value`)
        cell = { value }
      } else throw new Error(`edit ${index}: unsupported value type`)
    }
  }
  const edit = { row, column, writeValue, cell }
  if (style !== undefined) edit.style = style
  if (raw.styleReset === true) edit.styleReset = true
  return edit
}

/**
 * Full-range precheck before any byte is produced. Every check is done for
 * every cell first; the first failure aborts the whole batch (no partial
 * success). Limited to the cells explicitly named in the batch plus the
 * merged ranges and protection metadata they intersect.
 */
function precheck(model, sheetName, edits) {
  const sheet = model.sheets.find(s => s.name === sheetName)
  if (!sheet) throw new Error(`找不到工作表: ${sheetName}`)
  if (sheet.state && sheet.state !== 'visible') throw new Error(`工作表隐藏或非可见状态，不能编辑: ${sheetName}`)
  if (sheet.protection) throw new Error(`工作表受保护（sheetProtection），批量编辑已拒绝: ${sheetName}`)
  if (sheet.truncated || (typeof sheet.cellCount === 'number' && sheet.cellCount > MAX_MODEL_CELLS)) {
    throw new Error(`工作表内容超过加载上限（未加载区域），不允许写回: ${sheetName}`)
  }
  const fullProtected = sheet.protectedRanges
  if (fullProtected.length) {
    // A protected range that covers the whole sheet or any edited cell requires a password.
    for (const range of fullProtected) {
      const box = parseRangeRef(range.sqref)
      if (!box) continue
      for (const edit of edits) {
        const row = edit.row + 1, col = edit.column + 1
        if (rangeContains(box, { row, col })) throw new Error(`目标单元格位于受保护范围 ${range.sqref}，整批拒绝`)
      }
    }
  }
  for (const range of sheet.validation) {
    const box = parseRangeRef(range)
    if (!box) continue
    for (const edit of edits) {
      if (rangeContains(box, { row: edit.row + 1, col: edit.column + 1 }) && edit.writeValue) {
        // Data validation is advisory; allow but surface as warning elsewhere.
      }
    }
  }
  const mergeBoxes = sheet.merges.map(m => parseRangeRef(m)).filter(Boolean)
  const cells = edits.map(e => ({ row: e.row + 1, col: e.column + 1, edit: e }))
  const editedSet = new Set(cells.map(c => toA1(c.row, c.col)))
  for (const cell of cells) {
    for (const box of mergeBoxes) {
      if (!rangeContains(box, cell)) continue
      // Writing into a merged area is allowed only at the top-left anchor and
      // only when every cell of that merged range is part of this batch (or
      // the single anchor cell for a value-only edit of the whole merge).
      const anchor = toA1(box.r1, box.c1)
      if (toA1(cell.row, cell.col) !== anchor) throw new Error(`单元格 ${toA1(cell.row, cell.col)} 位于合并区域 ${toA1(box.r1, box.c1)}:${toA1(box.r2, box.c2)} 内部，整批拒绝`)
    }
    const address = toA1(cell.row, cell.col)
    const existing = sheet.cells[address]
    if (!existing) {
      // Empty top-left cell: create ok.
      if (mergeBoxes.length) {
        for (const box of mergeBoxes) {
          if (rangeContains(box, cell)) {
            const anchor = toA1(box.r1, box.c1)
            if (anchor === address) {
              // ensure no other cell in merge has content (otherwise unsupported)
              for (let r = box.r1; r <= box.r2; r++) for (let c = box.c1; c <= box.c2; c++) {
                const other = sheet.cells[toA1(r, c)]
                if (other && (other.value !== undefined && other.value !== null && other.value !== '') || other?.formula) {
                  if (toA1(r, c) !== address) throw new Error(`合并区域 ${toA1(box.r1, box.c1)}:${toA1(box.r2, box.c2)} 内含非空单元格，整批拒绝`)
                }
              }
            }
          }
        }
      }
      continue
    }
    if (existing.formula) {
      if (existing.formulaType === 'shared' && existing.sharedFollower) {
        throw new Error(`单元格 ${address} 是从属共享公式，整批拒绝`)
      }
      if (existing.formulaType === 'shared') {
        // Master of a shared formula group: writing would orphan followers; only reject if
        // the batch writes this cell (it does) — gateway materializes followers but we
        // refuse to be safe (P3 plan: shared formulas precheck rejects).
        if (cell.edit.writeValue) throw new Error(`单元格 ${address} 是共享公式主格，整批拒绝`)
      }
      if (existing.formulaType === 'array') throw new Error(`单元格 ${address} 是数组公式，整批拒绝`)
      if (existing.formulaType === 'dataTable') throw new Error(`单元格 ${address} 是模拟运算表公式，整批拒绝`)
    }
  }
  // Cross-cell collisions inside the batch itself.
  const seen = new Map()
  for (const edit of edits) {
    const address = toA1(edit.row + 1, edit.column + 1)
    if (seen.has(address)) {
      const prev = seen.get(address)
      if (prev.writeValue && edit.writeValue) throw new Error(`同一批中重复写入单元格 ${address}`)
      // style + value on same cell in one batch is allowed
    }
    const prev = seen.get(address)
    seen.set(address, { writeValue: prev?.writeValue || edit.writeValue })
  }
  return sheet
}

/** Independent allowed-change list (not derived from gateway's touched list). */
function allowedEntries(model, fileName, edits) {
  const sheet = model.sheets.find(s => s.name === fileName)
  const allowed = new Set()
  const removed = new Set()
  const added = new Set()
  const parts = new Set(model.parts || [])
  const hasValue = edits.some(e => e.writeValue)
  const hasStyle = edits.some(e => e.style || e.styleReset)
  const hasFormula = edits.some(e => e.writeValue && e.cell.formula)
  if (sheet) {
    allowed.add(sheet.part)
    if (hasValue) allowed.add('xl/sharedStrings.xml')
    if (hasFormula) {
      allowed.add('xl/workbook.xml')
      if (parts.has('xl/calcChain.xml')) {
        removed.add('xl/calcChain.xml')
        // the gateway removes the calcChain override/relationship alongside the part
        allowed.add('[Content_Types].xml')
        allowed.add('xl/_rels/workbook.xml.rels')
      }
    }
    const rels = sheet.part.replace(/^xl\/worksheets\//, 'xl/worksheets/_rels/') + '.rels'
    if (parts.has(rels)) allowed.add(rels)
  }
  if (hasStyle || hasFormula) {
    if (parts.has('xl/styles.xml')) allowed.add('xl/styles.xml')
    else {
      // first style edit creates xl/styles.xml and its package wiring
      added.add('xl/styles.xml')
      allowed.add('[Content_Types].xml')
      allowed.add('xl/_rels/workbook.xml.rels')
    }
  }
  return { allowed: [...allowed].sort(), removed: [...removed].sort(), added: [...added].sort() }
}

async function entryHashes(buffer) {
  const zip = await zipLib.JSZip.loadAsync(buffer, { checkCRC32: false })
  const entries = []
  for (const name of Object.keys(zip.files)) {
    const file = zip.files[name]
    if (file.dir) continue
    const bytes = await file.async('nodebuffer')
    entries.push({ path: name, size: bytes.length, sha256: sha256(bytes) })
  }
  entries.sort((a, b) => a.path.localeCompare(b.path))
  return entries
}

/**
 * Apply a validated batch of cell edits through xlsx-gateway and return the
 * candidate bytes + diff report. No file paths, no network.
 */
async function applyEdits(buffer, request) {
  if (!Buffer.isBuffer(buffer)) throw new Error('input must be bytes')
  if (buffer.length > MAX_INPUT_BYTES) throw new Error('workbook exceeds input limit')
  if (!request || typeof request !== 'object') throw new Error('invalid request')
  const allowedRequestKeys = new Set(['action', 'sheet', 'edits', 'expectedRevision', 'refreshFormulaValues'])
  for (const key of Object.keys(request)) if (!allowedRequestKeys.has(key)) throw new Error(`unknown request field ${key}`)
  if (request.action !== undefined && request.action !== 'applyCells') throw new Error('unknown action')
  if (typeof request.sheet !== 'string' || !request.sheet.trim() || request.sheet.length > MAX_SHEET_NAME) throw new Error('sheet name required')
  if (!Array.isArray(request.edits) || request.edits.length === 0) throw new Error('edits required')
  if (request.edits.length > MAX_EDITS) throw new Error('too many edits in one batch')
  const model = await loadWorkbook(buffer)
  model.parts = (await entryHashes(buffer)).map(e => e.path)
  const edits = request.edits.map((e, i) => validateEdit(e, i))
  // plan protection: total cells touched
  if (edits.length > MAX_CELLS_PER_AREA) throw new Error('batch too large')
  precheck(model, request.sheet, edits)
  const sheet = model.sheets.find(s => s.name === request.sheet)
  // Convert to gateway CellEdit (row/column are 0-based in both).
  const gatewayEdits = edits.map(e => {
    const out = {
      sheetName: request.sheet,
      row: e.row,
      column: e.column,
      writeValue: e.writeValue,
      cell: e.cell,
    }
    if (e.style) out.style = e.style
    if (e.styleReset) out.styleReset = true
    return out
  })
  // Interactive formula values for formula cells affected by the batch:
  // computed by Harness' own evaluator on the *post-edit* model, then written
  // as cached <v> by the gateway so the file carries a consistent result.
  let mutation
  try {
    // First apply without cached values to get the post-edit model.
    mutation = await zipLib.applyCellEditsToXlsx(buffer, gatewayEdits)
  } catch (error) {
    throw new Error(`xlsx-gateway 拒绝编辑: ${error.message}`)
  }
  // Evaluate post-edit workbook across all sheets (cross-sheet references are
  // resolved by the evaluator). Only formula caches on the edited sheet are
  // refreshed in the file; other sheets keep their bytes untouched and are
  // reported as interactive trial / pending / error so the grid never shows
  // an unknown formula as a definite value.
  const afterModel = await loadWorkbook(mutation.buffer)
  const cacheValues = []
  const formulas = {}
  for (const s of afterModel.sheets) {
    for (const cell of Object.values(s.cells)) {
      if (!cell.formula) continue
      const result = evaluateCell(afterModel, s.name, cell.address)
      const key = s.name + '!' + cell.address
      const entry = { row: cell.row, col: cell.col, formula: cell.formula, formulaType: cell.formulaType || 'normal', deps: formulaDependencies(cell, s.name) }
      if (result.state === 'interactive') {
        const same = typeof cell.cached === 'number' && typeof result.value === 'number'
          ? Math.abs(cell.cached - result.value) < 1e-9
          : String(cell.cached) === String(result.value)
        if (s.name === request.sheet && cell.cached !== undefined && same) {
          entry.state = 'trusted'
        } else if (s.name === request.sheet && result.value !== undefined) {
          entry.state = 'interactive'
        } else {
          entry.state = 'interactive'
        }
        entry.value = result.value
        entry.type = result.type
        if (cell.cached !== undefined) entry.cached = cell.cached
        if (s.name === request.sheet && dependsOnEdited(cell, edits, s) && request.refreshFormulaValues !== false) {
          cacheValues.push({ sheetName: s.name, row: cell.row - 1, column: cell.col - 1, value: result.value })
        }
      } else if (result.state === 'error') {
        entry.state = 'error'
        entry.error = result.error
        if (cell.cached !== undefined) entry.cached = cell.cached
        if (s.name === request.sheet && dependsOnEdited(cell, edits, s) && request.refreshFormulaValues !== false) {
          cacheValues.push({ sheetName: s.name, row: cell.row - 1, column: cell.col - 1, value: { error: result.error } })
        }
      } else {
        entry.state = 'pending'
        entry.message = result.message
        if (cell.cached !== undefined) entry.cached = cell.cached
      }
      formulas[key] = entry
    }
  }
  if (cacheValues.length) {
    const perSheet = new Map()
    for (const item of cacheValues) {
      if (!perSheet.has(item.sheetName)) perSheet.set(item.sheetName, [])
      perSheet.get(item.sheetName).push({ row: item.row, column: item.column, value: item.value })
    }
    const formulaValues = [...perSheet.entries()].map(([sheetName, cells]) => ({ sheetName, cells }))
    mutation = await zipLib.applyCellEditsToXlsx(
      buffer,
      gatewayEdits,
      ...Array(11).fill(undefined),
      formulaValues,
    )
  }
  // Gateway's own invariant + Harness' independent allow-list.
  zipLib.assertOnlyTouchedEntriesChanged(mutation)
  const before = new Map(mutation.beforeEntries.map(e => [e.path, e.sha256]))
  const after = new Map(mutation.afterEntries.map(e => [e.path, e.sha256]))
  const changed = []
  for (const entry of mutation.beforeEntries) {
    const next = after.get(entry.path)
    if (next === undefined) changed.push({ path: entry.path, status: 'removed' })
    else if (next !== entry.sha256) changed.push({ path: entry.path, status: 'modified' })
  }
  for (const entry of mutation.afterEntries) if (!before.has(entry.path)) changed.push({ path: entry.path, status: 'added' })
  const { allowed, removed, added } = allowedEntries({ ...afterModel, parts: model.parts, workbookXml: model.workbookXml }, request.sheet, edits)
  const allowedSet = new Set(allowed)
  const removedSet = new Set([...removed, ...mutation.removedEntries])
  const addedSet = new Set([...added, ...mutation.addedEntries])
  const unexpected = changed.filter(c => {
    if (allowedSet.has(c.path)) return false
    if (c.status === 'removed' && removedSet.has(c.path)) return false
    if (c.status === 'added' && addedSet.has(c.path)) return false
    return true
  }).map(c => c.path)
  if (unexpected.length) throw new Error(`候选修改了允许范围之外的部件: ${unexpected.join(', ')}`)
  // affected cells report
  const affected = edits.map(e => {
    const address = toA1(e.row + 1, e.column + 1)
    const before = sheet.cells[address]
    const beforeText = before ? (before.formula ? before.formula : (before.value === undefined || before.value === null ? '' : String(before.value))) : ''
    const afterText = e.writeValue
      ? (e.cell.formula ? e.cell.formula : (e.cell.value === null || e.cell.value === undefined ? '' : String(e.cell.value)))
      : beforeText
    return {
      sheet: request.sheet,
      cell: address,
      row: e.row + 1,
      column: e.column + 1,
      writeValue: e.writeValue,
      before: beforeText,
      after: afterText,
      changed: beforeText !== afterText,
    }
  })
  return {
    schema: 'harness-xlsx-apply/1',
    bytes: mutation.buffer,
    bytesLength: mutation.buffer.length,
    touchedEntries: [...mutation.touchedEntries],
    removedEntries: [...mutation.removedEntries],
    addedEntries: [...mutation.addedEntries],
    changed,
    allowed,
    allowedRemoved: removed,
    allowedAdded: added,
    unexpected,
    affected,
    formulas,
    gateway: 'genoffice-xlsx-gateway/690a9710',
  }
}

function dependsOnEdited(cell, edits, sheet) {
  // Conservative: a formula depends on the edit if its tokens reference any
  // edited cell or a range containing it (same sheet or any sheet reference is
  // treated as potentially affected for cross-sheet formulas).
  let tokens
  try { tokens = tokenize(cell.formula.slice(1)) } catch { return true }
  const editedCells = new Set(edits.map(e => toA1(e.row + 1, e.column + 1)))
  for (const token of tokens) {
    if (token.t !== 'ref') continue
    const spec = token.v
    const bang = spec.indexOf('!')
    const sheetName = bang >= 0 ? spec.slice(0, bang) : sheet.name
    const ref = bang >= 0 ? spec.slice(bang + 1) : spec
    if (sheetName !== sheet.name) return true
    if (spec.includes(':')) {
      const box = parseRangeRef(ref)
      if (!box) return true
      for (const edit of edits) {
        if (rangeContains(box, { row: edit.row + 1, col: edit.column + 1 })) return true
      }
    } else if (editedCells.has(ref.replace(/\$/g, '').toUpperCase())) return true
  }
  return false
}

/**
 * Read-only inspection of a workbook without producing bytes: capabilities,
 * sheet list and a dependency-free feature census (used to decide what the UI
 * may open, and to mark unsupported areas).
 */
async function inspect(buffer) {
  const model = await loadWorkbook(buffer)
  const parts = (await entryHashes(buffer)).map(e => e.path)
  return {
    schema: 'harness-xlsx-inspect/1',
    sheets: model.sheets.map(s => ({
      name: s.name,
      sheetId: s.sheetId,
      state: s.state,
      cells: Object.keys(s.cells).length,
      formulas: Object.values(s.cells).filter(c => c.formula).length,
      merges: s.merges.length,
      protected: !!s.protection,
      features: s.features,
      freeze: s.freeze,
    })),
    date1904: model.date1904,
    calcMode: model.calcMode,
    fullCalcOnLoad: model.fullCalcOnLoad,
    definedNames: model.definedNames.length,
    externalLinks: model.externalLinks.length,
    parts: parts.length,
    hasCalcChain: parts.includes('xl/calcChain.xml'),
  }
}

// ---------- CLI ----------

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
  if (action === 'model') {
    const model = await loadWorkbook(bytes)
    fs.writeFileSync(output, JSON.stringify(model), { flag: 'wx' })
    return { ok: true, sheets: model.sheets.map(s => ({ name: s.name, cells: Object.keys(s.cells).length })) }
  }
  if (action === 'inspect') return inspect(bytes)
  if (action === 'eval') {
    return evaluateWorkbook(bytes)
  }
  if (action === 'load') {
    const model = await loadWorkbook(bytes)
    const evaluation = await evaluateWorkbook(bytes)
    const payload = { schema: 'harness-xlsx-view/1', model, eval: evaluation }
    fs.writeFileSync(output, JSON.stringify(payload), { flag: 'wx' })
    return { ok: true, sheets: model.sheets.length, truncated: model.sheets.some(s => s.truncated), date1904: model.date1904, calcMode: model.calcMode }
  }
  if (action === 'apply') {
    const request = JSON.parse((await readStdin()).toString('utf8') || '{}')
    const result = await applyEdits(bytes, request)
    fs.writeFileSync(output, result.bytes, { flag: 'wx' })
    const { bytes: _bytes, ...meta } = result
    return meta
  }
  throw new Error(`Unknown xlsx command ${action}`)
}

module.exports = { loadWorkbook, evaluateCell, evaluateWorkbook, applyEdits, inspect, precheck, allowedEntries, dateText, formatCellDisplay, formulaDependencies }

if (require.main === module) {
  main().then(value => process.stdout.write(JSON.stringify(value))).catch(error => {
    process.stderr.write(String(error && error.message ? error.message : error).slice(0, 2048))
    process.exitCode = 1
  })
}
