import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { readFile, writeFile, mkdir } from "node:fs/promises"
import { join, resolve } from "node:path"
import test from "node:test"
import { desktop } from "./support/desktop.mjs"
import slides from "../crates/core/src/tools/office_author/kit/harness_office/slides.cjs"

const title = (text, y=60) => ({
  type:"text", x:80, y, w:920, h:104,
  paragraphs:[{runs:[{text, font:"PingFang SC", sizePt:36, color:"#123443"}]}],
})
const spec = { pages:[
  { background:"#FFFFFF", elements:[title("青禾图书馆")] },
  { background:"#FFFFFF", elements:[title("试点时间"),title("周三与周五",300)] },
  { background:"#FFFFFF", elements:[title("客流"),{type:"chart",chart:"bar",x:80,y:180,w:720,h:400,
    categories:["第一周","第二周"],series:[{name:"客流",values:[32,40]}],legend:"none"}] },
] }

test("GenOffice detects overlap, preserves pages and rejects invalid transactions", async () => {
  const {bytes,audit} = await slides.createDeck({pages:[...spec.pages,
    {elements:[title("标题"),title("重叠",90)]}]})
  assert.equal(audit.length,4)
  assert.ok(audit[3].findings.some(f=>f.code==="overlap"))
  assert.ok((await slides.preview(bytes))[2].nodes.some(n=>n.chart?.bars.length===2))
  const copy=await slides.editDeck(bytes,[{op:"duplicateSlide",target:{slide:0}}])
  assert.equal(copy.audit.length,5)
  await assert.rejects(slides.editDeck(bytes,[{op:"duplicateSlide",target:{slide:0}},{op:"invalid"}]))
  assert.equal((await slides.preview(bytes)).length,4)
})

test("PPTX loads only supplied image bytes and surfaces missing artwork", async () => {
  const spec = {pages:[{elements:[{type:"image",x:32,y:50,w:250,h:250,url:"local"}]}]}
  const bytes=Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/X5kAAAAASUVORK5CYII=","base64")
  const deck=await slides.createDeck(spec,new Map([["local",{bytes,ext:"png"}]]))
  const [page]=await slides.preview(deck.bytes)
  assert.equal(page.nodes[0].image,"data:image/png;base64,"+bytes.toString("base64"))
  await assert.rejects(slides.createDeck(spec),/Missing pictures/)
})

test("PPTX desktop canvas edits Chinese text, moves, undoes and saves a native slide", {timeout:90000}, async t=>{
  const {home,start}=await desktop(t,"slides-canvas")
  const project=join(home,"project")
  await mkdir(project)
  const path=join(project,"deck.pptx")
  const input=join(home,"deck.json")
  await writeFile(input,JSON.stringify(spec))
  const build=()=>execFileSync(resolve("target/debug/harness"),["office","slides",input,path],
    {env:{...process.env,HARNESS_OFFICE_DIR:join(home,"office")},stdio:"pipe"})
  const report=JSON.parse(build())
  assert.equal(report.audit.length,3)
  assert.throws(build)
  const before=await slides.preview(await readFile(path))
  const {page}=await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("deck.pptx",{exact:true}).first().click()
    await page.getByRole("button",{name:"编辑",exact:true}).click()
    await page.getByLabel("第 3 张幻灯片").click()
    await page.locator(".slide-stage svg text").filter({hasText:"第二周"}).waitFor()
    await page.getByLabel("第 2 张幻灯片").click()
    assert.equal(await page.locator(".office-mode-bar").count(),0)
    const stage=page.locator(".slide-stage")
    const first=stage.locator(".slide-target").first()
    const field=stage.locator("textarea").first()
    const appearance=()=>field.evaluate(el=>{
      const style=getComputedStyle(el)
      return [el.getBoundingClientRect().toJSON(),style.font,style.color,style.backgroundColor]
    })
    const idle=await appearance()
    assert.equal(idle[3],"rgba(0, 0, 0, 0)")
    assert.equal(await field.isEditable(),false)
    await first.dblclick()
    assert.ok(await field.isEditable())
    assert.deepEqual(await appearance(),idle)
    assert.equal(await field.inputValue(),"试点时间")
    await field.fill("延长开放时间")
    await field.blur()
    const rendered=()=>field.inputValue()
    await page.waitForFunction(()=>document.querySelector(".slide-stage textarea")?.value.includes("延长开放时间"))
    const box=await first.boundingBox()
    const move=async()=>{
      await page.mouse.move(box.x+10,box.y+10)
      await page.mouse.down()
      await page.mouse.move(box.x+28,box.y+19,{steps:4})
      await page.mouse.up()
    }
    await move()
    await page.waitForFunction(x=>document.querySelector(".slide-target")?.getBoundingClientRect().x>x+10,box.x)
    await page.getByRole("button",{name:"撤销",exact:true}).click()
    await page.waitForFunction(x=>Math.abs(document.querySelector(".slide-target")?.getBoundingClientRect().x-x)<1,box.x)
    assert.match(await rendered(),/延长开放时间/)
    await page.getByRole("button",{name:"重做",exact:true}).click()
    await page.waitForFunction(x=>document.querySelector(".slide-target")?.getBoundingClientRect().x>x+10,box.x)
    await first.click()
    const handle=await first.locator("i").boundingBox()
    await page.mouse.move(handle.x+4,handle.y+4)
    await page.mouse.down()
    await page.mouse.move(handle.x+32,handle.y+12,{steps:3})
    await page.mouse.up()
    await page.waitForFunction(w=>document.querySelector(".slide-target")?.getBoundingClientRect().width>w+10,box.width)
    await page.locator(".office-editor").getByRole("button",{name:"保存",exact:true}).click()
    await page.locator(".slide-tools").getByText("已保存",{exact:true}).waitFor()
    await page.waitForFunction(()=>document.querySelector(".slide-stage textarea")?.value.includes("延长开放时间"))
    const after=await slides.preview(await readFile(path))
    assert.equal(after[1].nodes[0].runs.map(r=>r.text).join(""),"延长开放时间")
    assert.ok(after[1].nodes[0].box.x>before[1].nodes[0].box.x)
    assert.ok(after[1].nodes[0].box.w>before[1].nodes[0].box.w)
    assert.deepEqual(after[0],before[0])
    assert.deepEqual(after[2],before[2])
  } catch(error) {
    console.error(await page.locator(".preview-body").innerText().catch(()=>""))
    throw error
  }
})
