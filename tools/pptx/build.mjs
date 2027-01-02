// npm ci --ignore-scripts && npm run build -- /path/to/genoffice
import { build } from 'esbuild'
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync, readdirSync, existsSync } from 'node:fs'
import { resolve, dirname, join } from 'node:path'

const root = resolve(process.argv[2])
const commit = '690a9710a6edd97536476c8cb89598fdbc6caa80'
const git = (...args) => execFileSync('git',args,{cwd:root, encoding:'utf8'}).trim()
if (git('rev-parse','HEAD') !== commit || git('status','--porcelain','--','packages')) throw Error('Use a clean checkout of '+commit)
const dest = '../../crates/core/src/tools/office_author/kit/harness_office/'
const result = await build({
  stdin:{contents:`
    export { expandDeckLayout, parseDeckSpec, buildDeckPptx, auditDeck, auditSlideFindings } from '@genoffice/pipelines/slides'
    export { openPptx, savePptx } from '@genoffice/pptx-engine'
    export { runTxn } from '@genoffice/pptx-ops'
    export { buildRenderSlide } from '@genoffice/pptx-render'
  `,resolveDir:root},
  alias: Object.fromEntries(['pipelines','pptx-engine','pptx-render','zip-gate','pptx-ops','docx-engine','agent-core'].flatMap(name=>{
    const dir=join(root,'packages',name)
    return Object.entries(JSON.parse(readFileSync(join(dir,'package.json'))).exports)
      .filter(([key,value])=>!key.includes('*') && typeof value==='string')
      .map(([key,value])=>['@genoffice/'+name+key.slice(1),join(dir,value)])
  })),
  nodePaths:[resolve('node_modules')], platform:'node', target:'node20', format:'cjs',
  loader:{'.md':'text'}, bundle:true, minify:true, metafile:true, legalComments:'inline',
  banner:{js:'// GenOffice '+commit+' + dependencies. See genoffice.NOTICE. Rebuild with tools/pptx/build.mjs.'},
  outfile:dest+'genoffice.cjs'
})
let notice = 'GenOffice sources and modifications (selected exports bundled and minified)\nhttps://github.com/genspark-ai/genoffice/tree/'+commit+'\n'
for (const path of ['LICENSE','NOTICE','packages/pptx-engine/src/vendor/mtx/LICENSE','packages/docx-engine/src/vendor/emf-converter/LICENSE']) notice+='\n'+readFileSync(join(root,path),'utf8')
const seen = new Set()
for (const input of Object.keys(result.metafile.inputs).sort()) {
  if(!input.includes('node_modules/')) continue
  let dir=dirname(input)
  while(dir!==dirname(dir) && !existsSync(join(dir,'package.json'))) dir=dirname(dir)
  if(seen.has(dir)) continue
  seen.add(dir)
  const license = readdirSync(dir).find(n=>/^licen[cs]e(\.|$)/i.test(n))
  if (!license) {
    if (dir.endsWith('/@nodable/entities')) {
      notice+='\n@nodable/entities — Copyright Amit Gupta, MIT\n'+readFileSync('node_modules/isarray/README.md','utf8').split('Permission is hereby').map((s,i)=>i?'Permission is hereby'+s:'').join('')
    } else {
      const readme=readFileSync(join(dir,'README.md'),'utf8')
      if (!readme.includes('Permission is hereby')) throw Error('Missing license '+dir)
      notice+='\n'+dir+'\n'+readme.slice(readme.lastIndexOf('Copyright',readme.indexOf('Permission is hereby')))
    }
    continue
  }
  notice+='\n'+dir+'\n'+readFileSync(join(dir,license),'utf8')
}
writeFileSync(dest+'genoffice.NOTICE',notice)
