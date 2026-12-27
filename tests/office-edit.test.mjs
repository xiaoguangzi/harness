import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, writeFile, readFile } from "node:fs/promises"
import { join } from "node:path"
import test from "node:test"
import { desktop } from "./support/desktop.mjs"

test("sidebar edits Office originals and reopens saved content", async t => {
  const { home, start } = await desktop(t, "office-edit")
  const project = join(home, "project")
  await mkdir(project)
  execFileSync("python3", ["-c", `
import zipfile
def fixture(ext, part, xml):
    with zipfile.ZipFile("test."+ext, "w") as z:
        z.writestr(part,xml)
fixture("docx","word/document.xml",'<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>')
fixture("pptx","ppt/slides/slide1.xml",'<a:p xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:r><a:t>old</a:t></a:r></a:p>')
fixture("xlsx","xl/worksheets/sheet1.xml",'<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>old</t></is></c><c r="B1"><f>1+1</f><v>2</v></c><c r="C1"><v>42</v></c></row></sheetData></worksheet>')
`], { cwd: project })
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    for (const ext of ["docx", "xlsx", "pptx"]) {
      if (ext !== "docx") await page.locator(".ws-tabs").getByText("文件").click()
      await page.locator(".tree").getByText("test." + ext, { exact: true }).first().click()
      const edit = page.locator(".office-mode-bar").getByText("编辑")
      await edit.click()
      const fields = page.locator(".office-fields textarea")
      assert.equal(await fields.first().inputValue(), "old")
      if (ext === "xlsx") assert.equal(await fields.nth(1).isEditable(), false)
      if (ext === "xlsx") await fields.nth(2).fill("13.5")
      await fields.first().fill("中文 & <new>")
      await page.getByRole("button", { name: "保存", exact: true }).click()
      await edit.click()
      assert.equal(await fields.first().inputValue(), "中文 & <new>")
      if (ext === "xlsx") {
        assert.equal(await fields.nth(2).inputValue(), "13.5")
        execFileSync("python3", ["-c", `
import zipfile
with zipfile.ZipFile("test.xlsx") as z:
    xml = z.read("xl/worksheets/sheet1.xml")
    assert b"<v>13.5</v>" in xml and b"<f>1+1</f>" in xml
`], { cwd: project })
      }
      if (ext === "pptx") {
        await fields.first().fill("unsaved")
        const path = join(project, "test.pptx")
        await writeFile(path, "external change")
        await page.getByRole("button", { name: "保存", exact: true }).click()
        await page.getByText(/磁盘文件已更新/).waitFor()
        assert.equal(await readFile(path, "utf8"), "external change")
        assert.equal(await fields.first().inputValue(), "unsaved")
        page.once("dialog", dialog => dialog.accept())
      }
      await page.getByRole("button", { name: "取消", exact: true }).click()
    }
  } catch (e) {
    console.error((await page.locator("body").innerText()).slice(-750))
    throw e
  }
})
