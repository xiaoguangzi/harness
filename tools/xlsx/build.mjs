// npm install --ignore-scripts && npm run build -- /path/to/genoffice
import { build } from 'esbuild'
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync, readdirSync, existsSync } from 'node:fs'
import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
const here = dirname(fileURLToPath(import.meta.url))

const root = resolve(process.argv[2])
const commit = '690a9710a6edd97536476c8cb89598fdbc6caa80'
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim()
if (git('rev-parse', 'HEAD') !== commit || git('status', '--porcelain', '--', 'packages')) throw Error('Use a clean checkout of ' + commit)
const dest = join(here, '../../crates/core/src/tools/office_author/kit/harness_office') + '/'
const result = await build({
  stdin: { contents: `
    export {
      readBasicWorkbook, readSheetRows, applyCellEditsToXlsx, applyPlanToXlsx,
      assertOnlyTouchedEntriesChanged, inventoryXlsx, planCellEditsToXlsx,
      createBufferEntrySource, assembleWithJsZip, parseSharedStringsXml, sha256,
      toA1Address, isDateFormatCode, dateStyleIndexes, serialDateText, isGridCellAddress,
    } from '@genoffice/xlsx-gateway/gateway/xlsx-gateway'
    export { blankXlsxBuffer } from '@genoffice/xlsx-gateway/gateway/csv-import-xlsx'
    export { parseStylesheetFormats } from '@genoffice/xlsx-gateway/gateway/xlsx-style-read'
    export { readSheetProtection, parseSheetProtectionElement } from '@genoffice/xlsx-gateway/gateway/xlsx-protection'
    export { parseSheetElements } from '@genoffice/xlsx-gateway/gateway/xlsx-sheets'
    export { parseAddress, parseRange, formatAddress, columnLabel } from '@genoffice/xlsx-gateway/domain/cell-address'
    export { default as JSZip } from 'jszip'
  `, resolveDir: root },
  alias: Object.fromEntries([
    ['@genoffice/zip-gate', join(root, 'packages/zip-gate/src/index.ts')],
    ...['gateway/xlsx-gateway', 'gateway/csv-import-xlsx', 'gateway/xlsx-style-read',
      'gateway/xlsx-protection', 'gateway/xlsx-sheets', 'domain/cell-address',
    ].map(part => ['@genoffice/xlsx-gateway/' + part, join(root, 'packages/xlsx-gateway/src', part + '.ts')]),
  ]),
  nodePaths: [join(here, 'node_modules')], platform: 'node', target: 'node20', format: 'cjs',
  bundle: true, minify: true, metafile: true, legalComments: 'inline',
  banner: { js: '// GenOffice ' + commit + ' xlsx-gateway + dependencies. See genoffice.NOTICE. Rebuild with tools/xlsx/build.mjs.' },
  outfile: dest + 'xlsx_gateway.cjs',
})
// xlsx-gateway third-party notices (dependencies not already in genoffice.NOTICE).
const noticePath = dest + 'xlsx_gateway.NOTICE'
let notice = 'GenOffice xlsx-gateway ' + commit + ' — selected sources bundled and minified\nhttps://github.com/genspark-ai/genoffice/tree/' + commit + '\n'
const existing = readFileSync(dest + 'genoffice.NOTICE', 'utf8')
const seen = new Set()
for (const input of Object.keys(result.metafile.inputs).sort()) {
  if (!input.includes('node_modules/')) continue
  const after = input.slice(input.lastIndexOf('node_modules/') + 'node_modules/'.length)
  const parts = after.split('/')
  const pkgName = parts[0].startsWith('@') ? parts.slice(0, 2).join('/') : parts[0]
  const dir = input.slice(0, input.lastIndexOf('node_modules/') + 'node_modules/'.length) + pkgName
  if (seen.has(dir)) continue
  seen.add(dir)
  if (existing.includes('\n' + pkgName + '\n')) continue
  const license = readdirSync(dir).find(n => /^licen[cs]e(\.|$)/i.test(n))
  const body = license ? readFileSync(join(dir, license), 'utf8') : (existsSync(join(dir, 'README.md')) ? readFileSync(join(dir, 'README.md'), 'utf8') : '')
  if (!body) continue
  notice += '\n' + pkgName + '\n' + body
}
writeFileSync(noticePath, notice)
console.log('built xlsx_gateway.cjs', readFileSync(dest + 'xlsx_gateway.cjs').length)
