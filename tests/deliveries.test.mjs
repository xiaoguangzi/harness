import assert from "node:assert/strict"
import { test } from "node:test"
import { mkdir, writeFile } from "node:fs/promises"
import { execFileSync } from "node:child_process"
import { join } from "node:path"
import { deliveries } from "../apps/web/src/deliveries.ts"
import { desktop, configure, respond, serve, respondToTitle } from "./support/desktop.mjs"

test("delivery candidates respect turn boundaries, publication and workspace paths", () => {
  const rows = [
    { type: "user", key: "1" },
    { type: "tools", steps: [
      { name: "office", input: { action: "run", output_path: "native.xlsx" }, output: "ok" },
      { name: "office_run", input: { output_path: "out/报告.docx" }, output: "ok" },
      { name: "office_pack", input: { output_path: "bad.docx" }, failed: true, output: "error" },
    ] },
    { type: "turn_changes", files: [{ path: "out/报告.docx" }, { path: "deck.pptx" }] },
    { type: "artifact.published", artifact: { path: "deck.pptx" } },
    { type: "text", text: "报告.docx、deck.pptx、../secret.pdf、/other/data.xlsx" },
    { type: "user", key: "2" },
    { type: "text", text: "[查看](/project/out/财务%20分析.xlsx)" },
  ]
  assert.deepEqual([...deliveries(rows, true, "/project")], [["2", ["native.xlsx", "out/报告.docx"]]])
  assert.deepEqual(deliveries(rows, false, "/project").get("end"), ["out/财务 分析.xlsx"])
})

test("unpublished file survives replay, opens the original and supports inline editing", async t => {
  const { home, start } = await desktop(t, "delivery")
  const project = join(home, "project")
  await mkdir(project)
  execFileSync("python3", ["-c", `
import zipfile
with zipfile.ZipFile("报告.docx","w") as z:
    z.writestr("word/document.xml",'<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>before</w:t></w:r></w:p></w:body></w:document>')
`], { cwd: project })
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    if (!respondToTitle(res, JSON.parse(body))) respond(res, "已生成 [报告](报告.docx)，`报告.docx`")
  })
  const { page, app } = await start(project)
  await configure(page, gateway)
  await page.locator(".composer textarea").fill("生成交付报告")
  await page.getByLabel("发送").click()
  const card = page.locator(".log .delivery")
  await card.waitFor()
  await page.getByRole("button", { name: "新建任务", exact: true }).click()
  await page.locator("nav").getByText(/生成交付报告/).click()
  await card.locator(".artifact-card").click()
  await page.locator(".office-viewer").waitFor()
  await app.evaluate(({ shell, dialog }) => {
    dialog.showMessageBox = async () => ({ response: 1 })
    shell.openPath = async path => { globalThis.opened = path; return "" }
  })
  await card.getByText("打开", { exact: true }).click()
  await card.getByText("编辑", { exact: true }).click()
  const field = page.locator(".docx-prosemirror")
  await field.waitFor({ timeout: 20000 })
  await field.click()
  await page.keyboard.press("End")
  await page.keyboard.type(" after")
  assert.equal(await app.evaluate(() => globalThis.opened), join(project, "报告.docx"))
  const saveBtns = page.getByRole("button", { name: "保存", exact: true })
  await saveBtns.first().click()
  await page.waitForFunction(() => document.querySelector(".office-edit-bar")?.textContent?.includes("已保存"), undefined, { timeout: 20000 })
  assert.match(execFileSync("unzip", ["-p", join(project, "报告.docx"), "word/document.xml"], { encoding: "utf8" }), /after/)
})

test("continuous PDF preview renders later pages on demand and zooms", async t => {
  const { home, start } = await desktop(t, "paper")
  const project = join(home, "project")
  await mkdir(project)
  const { page, app } = await start(project)
  const pdf = await app.evaluate(async ({ BrowserWindow }) => {
    const source = new BrowserWindow({ show: false })
    try {
      await source.loadURL("data:text/html," + encodeURIComponent("<div style='break-after:page'>page</div>".repeat(10)))
      return (await source.webContents.printToPDF({})).toString("base64")
    } finally { source.destroy() }
  })
  await writeFile(join(project, "long.pdf"), Buffer.from(pdf, "base64"))
  await page.getByLabel("工作空间").click()
  await page.locator(".tree").getByText("long.pdf").click()
  const papers = page.locator(".pdf-stage .paper")
  await papers.first().locator("canvas").waitFor()
  assert.equal(await papers.count(), 10)
  assert.ok(await papers.locator("canvas").count() < 10)
  await papers.last().scrollIntoViewIfNeeded()
  await papers.last().locator("canvas").waitFor()
  const width = (await papers.last().boundingBox()).width
  await page.locator(".preview-body").getByLabel("放大").click()
  assert.ok((await papers.last().boundingBox()).width > width)
})
