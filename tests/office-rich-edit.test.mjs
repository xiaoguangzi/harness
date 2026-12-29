import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import test from "node:test"
import { desktop } from "./support/desktop.mjs"

function zipFixture(cwd, name, entries) {
  const script = `
import json, sys, zipfile
name = sys.argv[1]
entries = json.loads(sys.argv[2])
with zipfile.ZipFile(name, "w") as z:
    for part, xml in entries.items():
        z.writestr(part, xml)
`
  execFileSync("python3", ["-c", script, name, JSON.stringify(entries)], { cwd })
}

async function waitFor(fn, timeout = 8000, interval = 80) {
  const start = Date.now()
  let last
  while (Date.now() - start < timeout) {
    try {
      const value = await fn()
      if (value) return value
    } catch (e) { last = e }
    await new Promise(resolve => setTimeout(resolve, interval))
  }
  throw last ?? new Error("waitFor timed out")
}

function inspectFiles(cwd, names) {
  return JSON.parse(execFileSync("python3", ["-c", `
import json, sys, zipfile, xml.etree.ElementTree as ET
out = {}
for name in sys.argv[1:]:
    with zipfile.ZipFile(name) as z:
        parts = {}
        for part in z.namelist():
            raw = z.read(part)
            if part.endswith(".xml") or part.endswith(".rels"):
                ET.fromstring(raw)
                parts[part] = raw.decode()
        out[name] = parts
print(json.dumps(out))
`, ...names], { cwd }).toString())
}

const xlsxSheets = {
  "xl/workbook.xml": '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Locked" sheetId="2" r:id="rId2"/></sheets><calcPr calcId="1"/></workbook>',
  "xl/_rels/workbook.xml.rels": '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>',
  "xl/worksheets/sheet1.xml": '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D1"/><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1" t="str"><f>1+1</f><v>2</v></c><c r="C1"><v>3</v></c><c r="D1"/></row></sheetData></worksheet>',
  "xl/worksheets/sheet2.xml": '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetProtection sheet="1" objects="1" scenarios="1"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>locked</t></is></c></row></sheetData></worksheet>',
  "xl/styles.xml": "<style>keep</style>",
}

test("P4b XLSX rich editing: formula/value types, protected sheet error retention, reload", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "office-rich-xlsx")
  const project = join(home, "project")
  await mkdir(project)
  zipFixture(project, "book.xlsx", xlsxSheets)
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("book.xlsx", { exact: true }).first().click()
    await page.locator(".office-mode-bar").getByText("编辑").click()
    await page.locator(".office-fields textarea").first().waitFor()
    await page.getByLabel("自动保存").uncheck()

    // Sheet tabs and initial values.
    const dataTab = page.locator(".sheet-tabs").getByRole("tab", { name: /Data/ })
    const lockedTab = page.locator(".sheet-tabs").getByRole("tab", { name: /Locked/ })
    assert.match(await dataTab.innerText(), /Data/)
    const rowOf = cell => page.locator(".xlsx-table tbody tr").filter({ has: page.locator("td code", { hasText: cell }) })
    assert.equal(await rowOf("A1").locator("textarea").inputValue(), "1")
    const formulaRow = rowOf("B1")
    assert.equal(await formulaRow.locator("textarea").isEditable(), false, "formula is locked until 编辑公式")
    assert.match(await formulaRow.innerText(), /公式：=1\+1/)

    // Invalid formula: client validation keeps the text, blocks saving, and never touches disk.
    await formulaRow.getByRole("button", { name: "编辑公式" }).click()
    const formulaBox = formulaRow.locator("textarea")
    assert.equal(await formulaBox.isEditable(), true)
    await formulaBox.fill("=SUM(")
    await formulaRow.locator(".field-error").waitFor()
    assert.match(await formulaRow.locator(".field-error").innerText(), /括号不匹配/)
    const before = await readFile(join(project, "book.xlsx"))
    await page.getByRole("button", { name: "保存", exact: true }).click()
    await page.locator(".office-editor").waitFor()
    assert.equal(await formulaBox.inputValue(), "=SUM(")
    assert.deepEqual(await readFile(join(project, "book.xlsx")), before, "invalid formula must not overwrite disk")
    assert.match(await page.locator(".office-editor").innerText(), /未通过校验|括号不匹配/)

    // Protected sheet: server rejects write, draft survives sheet switches and reload discards it.
    await lockedTab.click()
    const lockedRow = rowOf("A1")
    const lockedBox = lockedRow.locator("textarea")
    assert.equal(await lockedBox.inputValue(), "locked")
    assert.match(await lockedRow.innerText(), /只读/)
    await lockedBox.fill("locked edit")
    await waitFor(async () => /只读|受保护/.test(await lockedRow.locator(".field-error").innerText()))
    assert.equal(await lockedBox.inputValue(), "locked edit")
    const beforeLockedSave = await readFile(join(project, "book.xlsx"))
    await page.getByRole("button", { name: "保存", exact: true }).click()
    await page.locator(".office-editor").waitFor()
    assert.equal(await lockedBox.inputValue(), "locked edit")
    assert.deepEqual(await readFile(join(project, "book.xlsx")), beforeLockedSave)

    // Drafts survive switching sheets and back.
    await dataTab.click()
    await rowOf("C1").locator("select").selectOption("string")
    await rowOf("C1").locator("textarea").fill("00123")
    await lockedTab.click()
    assert.equal(await lockedBox.inputValue(), "locked edit")
    await dataTab.click()
    assert.equal(await rowOf("C1").locator("textarea").inputValue(), "00123", "per-doc draft survives sheet switch")
    await lockedTab.click()

    // Reload (confirm) discards all local drafts including the failed protected-sheet input.
    await page.once("dialog", dialog => dialog.accept())
    await page.getByRole("button", { name: "重新加载", exact: true }).click()
    await waitFor(async () => (await lockedBox.inputValue()) === "locked")
    assert.equal(await lockedRow.locator(".field-error").count(), 0)
    await dataTab.click()
    assert.equal(await rowOf("C1").locator("textarea").inputValue(), "3", "reload discards drafts")
    assert.equal(await rowOf("B1").locator("textarea").inputValue(), "=1+1")

    // Fix formula and exercise explicit types (string keeps 00123; bool writes t="b"; auto keeps numbers numeric).
    const formulaRow2 = rowOf("B1")
    const unlock = formulaRow2.getByRole("button", { name: "编辑公式" })
    if (await unlock.count()) await unlock.click()
    const formulaBox2 = formulaRow2.locator("textarea")
    await formulaBox2.fill("=SUM(A1,C1)")
    const rowA1 = rowOf("A1")
    await rowA1.locator("textarea").fill("10")
    const rowC1 = rowOf("C1")
    await rowC1.locator("select").selectOption("string")
    await rowC1.locator("textarea").fill("00123")
    const rowD1 = rowOf("D1")
    await rowD1.locator("select").selectOption("boolean")
    await rowD1.locator("textarea").fill("true")
    await page.getByRole("button", { name: "保存", exact: true }).click()
    await page.locator(".office-mode-bar").waitFor()

    const parts = inspectFiles(project, ["book.xlsx"])["book.xlsx"]
    const sheet = parts["xl/worksheets/sheet1.xml"]
    assert.ok(/<c r="A1"><v>10<\/v><\/c>/.test(sheet), sheet)
    assert.ok(sheet.includes("<f>SUM(A1,C1)</f>"), sheet)
    assert.ok(!sheet.includes("<v>2</v>"), "stale cached formula value removed")
    assert.ok(sheet.includes('t="inlineStr"') && sheet.includes(">00123<"), sheet)
    assert.ok(sheet.includes('t="b"') && sheet.includes(">1<"), sheet)
    assert.ok(parts["xl/workbook.xml"].includes('fullCalcOnLoad="1"'), parts["xl/workbook.xml"])
    assert.equal(parts["xl/worksheets/sheet2.xml"].includes("locked edit"), false)
    assert.equal(parts["xl/styles.xml"], "<style>keep</style>")
  } catch (e) {
    console.error((await page.locator("body").innerText().catch(() => "")).slice(-1200))
    throw e
  }
})

test("P4b DOCX rich editing: paragraphs, styles, run format, insert/delete, table cells", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "office-rich-docx")
  const project = join(home, "project")
  await mkdir(project)
  zipFixture(project, "doc.docx", {
    "word/document.xml": '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>First</w:t></w:r></w:p><w:p><w:r><w:t>Remove me</w:t></w:r></w:p><w:tbl><w:tblGrid><w:gridCol/></w:tblGrid><w:tr><w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Cell old</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:sectPr/></w:body></w:document>',
  })
  zipFixture(project, "solo.docx", {
    "word/document.xml": '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Solo</w:t></w:r></w:p><w:sectPr/></w:body></w:document>',
  })
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("doc.docx", { exact: true }).first().click()
    await page.locator(".office-mode-bar").getByText("编辑").click()
    await page.locator(".office-fields textarea").first().waitFor()
    await page.getByLabel("自动保存").uncheck()
    const blocks = page.locator(".docx-block")
    const first = blocks.nth(0)
    assert.equal(await first.locator("textarea").inputValue(), "First")
    assert.match(await first.innerText(), /p-/)

    // Style + bold/italic/color on the first paragraph.
    await first.locator('select[aria-label*="样式"]').selectOption("Heading1")
    await first.getByRole("button", { name: "加粗", exact: true }).click()
    await first.getByRole("button", { name: "斜体", exact: true }).click()
    await first.locator('input[type="color"]').fill("#ff0000")
    await waitFor(async () => /颜色 #FF0000/.test(await first.innerText()))

    // Insert a Heading2 paragraph after the first.
    await first.getByRole("button", { name: "下方插入", exact: true }).click()
    const form = page.locator(".insert-form")
    await form.locator('select[aria-label="新段落样式"]').selectOption("Heading2")
    await form.locator('textarea[aria-label="新段落内容"]').fill("Inserted 中文 & <x>")
    await form.getByRole("button", { name: "在下方插入段落", exact: true }).click()
    await waitFor(async () => (await blocks.nth(1).locator("textarea").inputValue()) === "Inserted 中文 & <x>")
    assert.match(await blocks.nth(1).innerText(), /Heading2/)

    // Delete the second original paragraph (confirm dialog).
    page.once("dialog", dialog => dialog.accept())
    await blocks.nth(2).getByRole("button", { name: "删除段落", exact: true }).click()
    await waitFor(async () => (await blocks.count()) === 2)

    // Edit the table cell and save.
    const tableCell = page.locator(".docx-tables textarea").first()
    assert.equal(await tableCell.inputValue(), "Cell old")
    await tableCell.fill("New cell")
    await page.getByRole("button", { name: "保存", exact: true }).click()
    await page.locator(".office-mode-bar").waitFor()

    const parts = inspectFiles(project, ["doc.docx"])["doc.docx"]
    const document = parts["word/document.xml"]
    assert.ok(document.includes('w:val="Heading1"'), document)
    assert.ok(document.includes('w:val="Heading2"'), document)
    assert.ok(document.includes("<w:b/>") && document.includes("<w:i/>"), document)
    assert.ok(document.includes('w:val="FF0000"'), document)
    assert.ok(document.includes("Inserted 中文 &amp; &lt;x&gt;"), document)
    assert.ok(document.includes("New cell") && !document.includes("Cell old"), document)
    assert.equal(document.includes("Remove me"), false, document)
    assert.ok(document.includes("sectPr"), document)

    // Backend rejects deleting the only paragraph; error is shown and text is kept.
    await page.locator(".ws-tabs").getByText("文件").click()
    await page.locator(".tree").getByText("solo.docx", { exact: true }).first().click()
    await page.locator(".office-mode-bar").getByText("编辑").click()
    const solo = page.locator(".docx-block").first()
    await solo.locator("textarea").waitFor()
    assert.equal(await solo.locator("textarea").inputValue(), "Solo")
    page.once("dialog", dialog => dialog.accept())
    await solo.getByRole("button", { name: "删除段落", exact: true }).click()
    await page.getByText(/不能删除文档最后一个段落/).first().waitFor()
    assert.equal(await page.locator(".docx-block").count(), 1)
    assert.equal(await solo.locator("textarea").inputValue(), "Solo")
  } catch (e) {
    console.error((await page.locator("body").innerText().catch(() => "")).slice(-1200))
    throw e
  }
})

test("P4b PPTX rich editing: slide/shape text, multiline, autosave", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "office-rich-pptx")
  const project = join(home, "project")
  await mkdir(project)
  const shape = (id, name, text) =>
    `<p:sp><p:nvSpPr><p:cNvPr id="${id}" name="${name}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="en-US"/><a:t>${text}</a:t></a:r></a:p></p:txBody></p:sp>`
  const slide = shapes => `<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>${shapes}</p:spTree></p:cSld></p:sld>`
  zipFixture(project, "deck.pptx", {
    "ppt/slides/slide1.xml": slide(shape(2, "Title 1", "Old title") + shape(3, "Body 2", "Body text")),
    "ppt/slides/slide2.xml": slide(shape(4, "Title 1", "Second slide")),
  })
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("deck.pptx", { exact: true }).first().click()
    await page.locator(".office-mode-bar").getByText("编辑").click()
    const tabs = page.locator(".sheet-tabs")
    await tabs.getByRole("tab", { name: /幻灯片 1/ }).waitFor()
    assert.ok(await tabs.getByRole("tab", { name: /幻灯片 2/ }).count())

    const title = page.getByLabel("幻灯片 1 形状 Title 1 文本")
    assert.equal(await title.inputValue(), "Old title")
    const body = page.getByLabel("幻灯片 1 形状 Body 2 文本")
    assert.equal(await body.inputValue(), "Body text")
    const shapeCard = page.locator(".pptx-shape").filter({ has: title })
    assert.match(await shapeCard.innerText(), /Title 1/)
    assert.match(await shapeCard.innerText(), /#2/)

    // Multiline shape text goes through set_shape_text and autosaves once after the debounce.
    await title.fill("Line one\nLine two & <x>")
    await waitFor(async () => {
      const xml = await readFile(join(project, "deck.pptx")).then(() => inspectFiles(project, ["deck.pptx"])["deck.pptx"]["ppt/slides/slide1.xml"]).catch(() => "")
      return xml.includes("Line one") && xml.includes("Line two &amp; &lt;x&gt;")
    }, 8000, 150)

    // Drafts survive switching slides (after autosave the server snapshot has the new text).
    await tabs.getByRole("tab", { name: /幻灯片 2/ }).click()
    const second = page.getByLabel("幻灯片 2 形状 Title 1 文本")
    assert.equal(await second.inputValue(), "Second slide")
    await second.fill("Second saved")
    await tabs.getByRole("tab", { name: /幻灯片 1/ }).click()
    assert.equal(await page.getByLabel("幻灯片 1 形状 Title 1 文本").inputValue(), "Line one\nLine two & <x>")
    await page.getByRole("button", { name: "保存", exact: true }).click()
    await page.locator(".office-mode-bar").waitFor()

    const parts = inspectFiles(project, ["deck.pptx"])["deck.pptx"]
    const first = parts["ppt/slides/slide1.xml"]
    assert.ok(first.includes("Line one") && first.includes("Line two &amp; &lt;x&gt;"), first)
    assert.ok(first.split("<a:p").length - 1 >= 2, "multiline text becomes multiple paragraphs")
    assert.ok(first.includes('algn="ctr"') === false) // original fixture had no pPr; sanity only
    const secondXml = parts["ppt/slides/slide2.xml"]
    assert.ok(secondXml.includes("Second saved"), secondXml)
  } catch (e) {
    console.error((await page.locator("body").innerText().catch(() => "")).slice(-1200))
    throw e
  }
})
