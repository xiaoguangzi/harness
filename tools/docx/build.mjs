// npm ci --ignore-scripts && npm run build -- /path/to/genoffice
// Builds the pinned GenOffice docx-engine subset (parseDocx / saveDocx /
// buildBlankDocx / fragment helpers) into an offline CommonJS bundle embedded
// in the Rust kit. Runtime never fetches from npm or the network.
import { build } from 'esbuild'
import { execFileSync } from 'node:child_process'
import { mkdirSync, writeFileSync, readFileSync, readdirSync, existsSync } from 'node:fs'
import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const root = resolve(process.argv[2])
const commit = '690a9710a6edd97536476c8cb89598fdbc6caa80'
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim()
if (git('rev-parse', 'HEAD') !== commit || git('status', '--porcelain', '--', 'packages')) {
  throw Error('Use a clean checkout of ' + commit)
}
const dest = join(here, '../../crates/core/src/tools/office_author/kit/harness_office') + '/'
const pkg = name => JSON.parse(readFileSync(join(root, 'packages', name, 'package.json'), 'utf8'))
const alias = {
  '@genoffice/docx-engine': join(root, 'packages/docx-engine/src/index.ts'),
  ...Object.fromEntries(
    Object.entries(pkg('docx-engine').exports)
      .filter(([key, value]) => key !== '.' && !key.includes('*') && typeof value === 'string')
      .map(([key, value]) => ['@genoffice/docx-engine' + key.slice(1), join(root, 'packages/docx-engine', value)]),
  ),
  ...Object.fromEntries(
    ['pptx-engine', 'zip-gate', 'agent-core'].flatMap(name => {
      const dir = join(root, 'packages', name)
      return Object.entries(pkg(name).exports)
        .filter(([key, value]) => !key.includes('*') && typeof value === 'string')
        .map(([key, value]) => ['@genoffice/' + name + key.slice(1), join(dir, value)])
    }),
  ),
}
const result = await build({
  stdin: {
    contents: `
      export {
        parseDocx, saveDocx, buildBlankDocx, scanBody, assertZipWithinLimits,
        generateParagraphXml, generateTableModelXml, mergeRPrModel, patchTableCellTexts,
        patchDrawingExtent,
      } from '@genoffice/docx-engine'
    `,
    resolveDir: root,
    loader: 'ts',
  },
  alias,
  nodePaths: [join(here, 'node_modules')],
  platform: 'node', target: 'node20', format: 'cjs',
  loader: { '.md': 'text' },
  bundle: true, minify: true, metafile: true, legalComments: 'inline',
  banner: { js: '// GenOffice ' + commit + ' docx-engine + dependencies. See genoffice.NOTICE. Rebuild with tools/docx/build.mjs.' },
  outfile: dest + 'docx_engine.cjs',
})
mkdirSync(dest, { recursive: true })
const noticePath = dest + 'docx_engine.NOTICE'
let notice = 'GenOffice docx-engine ' + commit + ' — selected sources bundled and minified\nhttps://github.com/genspark-ai/genoffice/tree/' + commit + '\n'
const existing = existsSync(dest + 'genoffice.NOTICE') ? readFileSync(dest + 'genoffice.NOTICE', 'utf8') : ''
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
  const body = license
    ? readFileSync(join(dir, license), 'utf8')
    : existsSync(join(dir, 'README.md')) ? readFileSync(join(dir, 'README.md'), 'utf8') : ''
  if (!body) continue
  notice += '\n' + pkgName + '\n' + body
}
writeFileSync(noticePath, notice)
console.log('built docx_engine.cjs', (await import('node:fs')).statSync(dest + 'docx_engine.cjs').size)
