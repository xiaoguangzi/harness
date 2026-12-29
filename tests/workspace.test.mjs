import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, readdir, readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, configure, respondToTitle } from "./support/desktop.mjs"

test("Workspace → CSV attachment → approved chart and report → snapshots, review and PTY", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "ws")
  const project = join(home, "project")
  await mkdir(project)
  const calls = []
  const gateway = await serve(t, async (req, res) => {
    let body = ""
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    calls.push(message)
    // Derive the fixture report from the actual CSV that reached the provider.
    const entries = [...JSON.stringify(calls[0].messages).matchAll(/(East|West),(\d+)/g)]
      .map(([, region, amount]) => ({ region, value: Number(amount) }))
    const total = entries.reduce((sum, entry) => sum + entry.value, 0)
    const bars = entries.map(({ region, value }, i) =>
      `<g transform="translate(0,${i * 52 + 28})">
        <text x="20" y="17">${region}</text>
        <rect x="76" width="234" height="24" rx="5" fill="#e4ece6"/>
        <rect x="76" width="${value * 4}" height="24" rx="5" fill="${i ? "#21715a" : "#85b3a3"}"/>
        <text x="352" y="17" text-anchor="end" font-weight="bold">${value}</text>
      </g>`).join("")
    const chart = `<svg xmlns="http://www.w3.org/2000/svg" width="374" height="132"
        font-family="system-ui" font-size="14" fill="#254135">
      <rect width="374" height="132" fill="#f5f8f4" rx="12"/>${bars}</svg>`
    const report = `# 区域销售报告\n\n合计 ${total}\n\n![销售图表](chart.svg)\n\n来源 · sales.csv`
    const step = [
      ["write", { path: "outputs/chart.svg", content: chart }],
      ["write", { path: "outputs/report.md", content: report }],
      ["artifact_publish", { path: "outputs/report.md", title: "区域销售报告" }],
      null,
      ["write", { path: "denied.txt", content: "should never be written" }],
    ][calls.length - 1]
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: step
      ? { type: "tool_use", id: "call_" + calls.length, name: step[0], input: {} }
      : { type: "text", text: "" } })
    emit({ type: "content_block_delta", index: 0, delta: step
      ? { type: "input_json_delta", partial_json: JSON.stringify(step[1]) }
      : { type: "text_delta", text: calls.length === 4 ? "已生成图表和报告" : "已取消写入" } })
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: step ? "tool_use" : "end_turn" }, usage: { input_tokens: 100, output_tokens: 10 } })
    emit({ type: "message_stop" })
    res.end()
  })
  const { app, page } = await start(project)
  const errors = []
  page.on("console", msg => { if (msg.type() === "error") errors.push(msg.text()) })
  const tab = name => page.locator(".ws-tabs").getByText(name).click()
  const tree = name => page.locator(".tree").getByText(name, { exact: true }).first()
  const preview = page.locator(".preview-body")
  const chat = page.locator(".composer textarea")
  try {
    await configure(page, gateway)
    await page.getByLabel("工作空间").click()
    await page.getByText("空文件夹").waitFor()
    await chat.fill("分析销售数据并生成图表和报告")
    await chat.evaluate(el => {
      const dataTransfer = new DataTransfer()
      dataTransfer.items.add(new File(["Region,Sales\nEast,32\nWest,55\n"], "sales.csv"))
      el.dispatchEvent(new DragEvent("drop", { bubbles: true, dataTransfer }))
    })
    await page.getByTitle("上传并预览 sales.csv").waitFor()
    assert.equal(await tree("sales.csv").count(), 0)
    await page.getByTitle("上传并预览 sales.csv").click()
    await preview.getByText("West").waitFor()
    assert.match(await chat.inputValue(), /@"sales.csv"/)
    await page.getByLabel("发送").click()
    for (const name of ["chart.svg", "report.md", "artifact_publish"]) {
      const decision = page.locator(".decision").filter({ hasText: name })
      await decision.getByText("允许一次").click()
    }
    await page.getByText("已生成图表和报告", { exact: true }).waitFor()
    assert.equal(calls.length, 4)
    assert.match(JSON.stringify(calls[0].messages), /East,32/)
    assert.match(await readFile(join(project, "outputs/report.md"), "utf8"), /合计 87/)
    await page.locator(".path-bar").getByText(/report.md.*v1/).waitFor()
    await page.locator(".log .artifact-card").click()
    await preview.getByText("合计 87").waitFor()
    await page.waitForFunction(() => document.querySelector(".report img")?.naturalWidth === 374)
    if (process.env.SCREENSHOT) await page.screenshot({ path: process.env.SCREENSHOT, scale: "css" })
    await tab("变更")
    await page.locator(".stack").filter({ hasText: "outputs/report.md" }).filter({ hasText: "Agent" }).click()
    await page.locator(".patch .added").filter({ hasText: "合计 87" }).waitFor()
    await tab("预览")
    await page.getByText("查看原件").click()
    await preview.getByText("合计 87").waitFor()
    await writeFile(join(project, "outputs/report.md"), "# 第二版\n")
    await preview.getByText("第二版").waitFor()
    await page.getByLabel("跟随 Agent").check()
    await tab("文件")
    // Returning to this task replays the publication event. Following only
    // applies to fresh events, so the historical card must not take focus.
    await page.getByRole("button", { name: "新建任务", exact: true }).click()
    await page.locator("nav").getByText(/分析销售数据/).click()
    await page.locator(".log .artifact-card").waitFor()
    await tree("sales.csv").waitFor()
    await tab("预览")
    await page.getByText("发布成果", { exact: true }).click()
    await page.locator(".path-bar").getByText(/v2/).waitFor()
    await rm(join(project, "outputs/chart.svg"))
    await tab("成果")
    await page.locator(".panel .artifact-card").filter({ hasText: "v1" }).click()
    await preview.getByText("合计 87").waitFor()
    await page.waitForFunction(() => document.querySelector(".report img")?.naturalWidth === 374)
    await page.getByText("查看原件").click()
    await page.getByText("编辑", { exact: true }).click()
    await preview.locator(".cm-content").click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("# 第三版")
    await page.getByText("保存", { exact: true }).click()
    await preview.locator(".report").getByText("第三版").waitFor()
    assert.match(await readFile(join(project, "outputs/report.md"), "utf8"), /第三版/)
    await page.getByText("编辑", { exact: true }).click()
    await preview.locator(".cm-content").click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("# 保留草稿")
    await page.getByText("预览 *").waitFor()
    await writeFile(join(project, "outputs/report.md"), "# 磁盘版本")
    await page.getByText("文件已被其他程序修改").waitFor()
    await page.getByText("保存", { exact: true }).click()
    await page.getByText(/磁盘文件已更新/).waitFor()
    assert.match(await preview.innerText(), /保留草稿/)
    assert.equal(await readFile(join(project, "outputs/report.md"), "utf8"), "# 磁盘版本")
    await page.getByText("取消", { exact: true }).click()
    await preview.locator(".report").getByText("磁盘版本").waitFor()
    await chat.fill("测试拒绝写入")
    await page.getByLabel("发送").click()
    await page.locator(".decision").filter({ hasText: "denied.txt" }).getByText("拒绝").click()
    await page.getByText("已取消写入", { exact: true }).waitFor()
    assert.equal(calls.at(-1).messages.at(-1).content[0].is_error, true)
    await tab("终端")
    await page.getByText("启动终端").click()
    await page.waitForFunction(() => document.activeElement?.classList.contains("xterm-helper-textarea"))
    await page.keyboard.type("printf hello > terminal.txt")
    await page.keyboard.press("Enter")
    await tab("文件")
    await tree("terminal.txt").waitFor()
    assert.equal(await readFile(join(project, "terminal.txt"), "utf8"), "hello")
    assert.deepEqual((await readdir(project)).sort(), ["outputs", "sales.csv", "terminal.txt"])
    const search = page.locator(".panel input[placeholder]")
    await search.fill("磁盘版本")
    await page.locator(".stack").filter({ hasText: "outputs/report.md:1" }).click()
    await preview.locator(".report").getByText("磁盘版本").waitFor()
    await page.getByTitle("移动或重命名").click()
    await page.locator('input[name="path"]').fill("outputs/moved.md")
    await page.getByText("确认移动").click()
    await page.locator(".path-bar").getByText("outputs/moved.md").waitFor()
    assert.equal(await readFile(join(project, "outputs/moved.md"), "utf8"), "# 磁盘版本")
    const next = app.waitForEvent("window", { timeout: 10000 })
    await page.getByText("临时空间").click()
    const temp = await next
    await temp.waitForURL("app://harness/")
    temp.setDefaultTimeout(5000)
    await temp.getByLabel("工作空间").click()
    for (const name of ["inputs", "work", "outputs"]) await temp.locator(".tree").getByText(name).waitFor()
    assert.equal(await temp.locator(".tree").getByText("sales.csv").count(), 0)
    await temp.locator('input[type="file"]').setInputFiles(join(project, "sales.csv"))
    await temp.getByTitle("上传并预览 sales.csv").click()
    // The upload opens Preview asynchronously. Wait for the uploaded data
    // before switching away, just like the original workspace above.
    await temp.locator(".preview-body").getByText("West", { exact: true }).waitFor()
    await temp.locator(".ws-tabs").getByText("文件").click()
    await temp.locator(".tree").getByText("inputs").click()
    await temp.locator(".tree").getByText("sales.csv").first().waitFor()
    assert.match(await temp.locator(".composer textarea").inputValue(), /@"inputs\/sales.csv"/)
    await writeFile(join(project, "info.json"), JSON.stringify({ revenue: { east: 32 } }))
    await tab("文件")
    await search.fill("info.json")
    await search.press("Enter")
    await preview.getByText(/revenue/).click()
    await preview.getByText("east").waitFor()
    const xl = join(home, "xl")
    await mkdir(join(xl, "worksheets"), { recursive: true })
    await writeFile(join(xl, "workbook.xml"), "<workbook/>")
    await writeFile(join(xl, "worksheets/sheet1.xml"),
      '<worksheet><sheetData><row r="2"><c r="B2"><v>218</v></c></row></sheetData></worksheet>')
    execFileSync("zip", ["-q", "-r", join(project, "book.xlsx"), "xl"], { cwd: home })
    await tab("文件")
    await search.fill("book.xlsx")
    await search.press("Enter")
    await preview.locator("td", { hasText: "218" }).waitFor()
    const pdf = Buffer.from(await app.evaluate(async ({ BrowserWindow }) =>
      (await BrowserWindow.getAllWindows()[0].webContents.printToPDF({})).toString("base64")), "base64")
    await writeFile(join(project, "outputs/test.pdf"), pdf)
    await tab("文件")
    await search.fill("outputs/test.pdf")
    await search.press("Enter")
    await preview.locator("canvas").waitFor()
    await page.waitForFunction(() => document.querySelector(".preview-body canvas")?.width > 300)
    await page.locator(".recents .recent-tab").filter({ hasText: "book.xlsx" }).getByTitle("关闭文件").click()
    await preview.locator("canvas").waitFor()
    while (await page.locator(".path-bar").count()) await page.locator(".path-bar").getByTitle("关闭文件").click()
    await page.getByText("从文件树或成果列表选择文件。").waitFor()
  } catch (error) {
    console.error(errors, await page.locator("body").innerText(), calls.length, JSON.stringify(calls.at(-1)?.messages.at(-1))?.slice(0, 500))
    throw error
  }
})
