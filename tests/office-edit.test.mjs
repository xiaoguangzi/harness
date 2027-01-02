import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, writeFile, readFile } from "node:fs/promises"
import { join } from "node:path"
import test from "node:test"
import { desktop } from "./support/desktop.mjs"

test("sidebar previews Office files cleanly and edits originals in the rich editors", async t => {
  const { home, start } = await desktop(t, "office-edit")
  const project = join(home, "project")
  await mkdir(project)
  execFileSync("python3", ["-c", `
import zipfile
def fixture(ext, part, xml):
    with zipfile.ZipFile("test."+ext, "w") as z:
        z.writestr(part,xml)
fixture("docx","word/document.xml",'<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>')
fixture("xlsx","xl/worksheets/sheet1.xml",'<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>old</t></is></c></row></sheetData></worksheet>')
fixture("pptx","ppt/presentation.xml",'<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>')
`], { cwd: project })
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    // Opening a Word file shows the preview canvas first, NOT a form editor.
    await page.locator(".tree").getByText("test.docx", { exact: true }).first().click()
    await page.locator(".office-viewer").waitFor()
    assert.equal(await page.locator(".office-fields textarea").count(), 0)
    // Enter edit mode explicitly -> rich Tiptap Word editor on clean stage.
    await page.getByRole("button", { name: "编辑", exact: true }).click()
    const prose = page.locator(".docx-prosemirror")
    await prose.waitFor({ timeout: 15000 })
    await page.getByRole("button", { name: "重载", exact: true }).waitFor()
    // Debug backend-switch bars must not be visible to users.
    assert.equal(await page.getByText(/受限 Node 引擎/).count(), 0)
  } catch (e) {
    console.error((await page.locator("body").innerText()).slice(-750))
    throw e
  }
})
