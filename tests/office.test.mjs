import test from "node:test";
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { makeTempDirSync } from "./support/temp.mjs";

const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
const harnessBin = path.join(repoRoot, "target", "debug", "harness");

function startMcp(cwd) {
  const proc = spawn(harnessBin, ["office-mcp"], { cwd, stdio: ["pipe", "pipe", "pipe"] });
  const rl = readline.createInterface({ input: proc.stdout });
  const pending = new Map();
  let nextId = 1;
  rl.on("line", (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    const cb = pending.get(msg.id);
    if (cb) {
      pending.delete(msg.id);
      cb(msg);
    }
  });
  const call = (method, params = {}) =>
    new Promise((resolve) => {
      const id = nextId++;
      pending.set(id, resolve);
      proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  const callTool = async (name, args) => {
    const res = await call("tools/call", { name, arguments: args });
    assert.equal(res.error, undefined, `${name} returned RPC error: ${JSON.stringify(res.error)}`);
    return res.result;
  };
  const close = () => {
    proc.stdin.end();
    proc.kill();
  };
  return { call, callTool, close };
}

test("harness office CLI help and project skill installation", (t) => {
  const tmp = makeTempDirSync(t, "office-cli-");
  try {
    const help = spawnSync(harnessBin, ["office", "help"], { cwd: tmp, encoding: "utf8" });
    assert.equal(help.status, 0);
    assert.match(help.stdout, /harness office-mcp/);

    const inst = spawnSync(harnessBin, ["office", "install-skills", "--project"], { cwd: tmp, encoding: "utf8" });
    assert.equal(inst.status, 0, inst.stderr);
    for (const fmt of ["docx", "pptx", "xlsx", "pdf"]) {
      assert.ok(existsSync(path.join(tmp, ".harness", "skills", fmt, "SKILL.md")), `missing ${fmt}/SKILL.md`);
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("harness office-mcp guides, authoring, OOXML round-trip, and XLSX error gate", { timeout: 120000 }, async () => {
  const tmp = makeTempDirSync(t, "office-mcp-");
  const mcp = startMcp(tmp);
  try {
    const init = await mcp.call("initialize", {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "test", version: "1.0" },
    });
    assert.equal(init.result.serverInfo.name, "harness-office");

    const listed = await mcp.call("tools/list");
    const names = listed.result.tools.map((t) => t.name);
    for (const expected of ["office_guide", "office_status", "office_setup", "office_run", "office_verify", "office_render", "office_unpack", "office_pack"]) {
      assert.ok(names.includes(expected), `missing tool ${expected}`);
    }

    for (const fmt of ["docx", "pptx", "xlsx", "pdf"]) {
      const guide = await mcp.callTool("office_guide", { format: fmt });
      assert.equal(guide.isError, false);
      assert.match(guide.content[0].text, /Bounded Workflow/);
    }

    const statusRes = await mcp.callTool("office_status", {});
    assert.equal(statusRes.isError, false);
    const status = JSON.parse(statusRes.content[0].text);

    // DOCX authoring + unpack/pack + verify (when python-docx installed)
    if (status.python_packages?.docx) {
      const docxRun = await mcp.callTool("office_run", {
        runtime: "python",
        output_path: "memo.docx",
        code: [
          "from harness_office.docx_helpers import create_document, add_title_block, add_body, add_styled_table",
          "doc = create_document()",
          "add_title_block(doc, '测试报告', subtitle='自动化校验')",
          "add_body(doc, '这是一份用于验证中文排版与 OOXML 完整性的测试文档。')",
          "add_styled_table(doc, ['指标', '数值'], [['营收', '42.6']], numeric_cols={1})",
          "doc.save('memo.docx')",
        ].join("\n"),
      });
      assert.equal(docxRun.isError, false, docxRun.content[0].text);

      const unp = await mcp.callTool("office_unpack", { path: "memo.docx", output_dir: "unpacked" });
      assert.equal(unp.isError, false, unp.content[0].text);
      const pck = await mcp.callTool("office_pack", { input_dir: "unpacked", output_path: "memo_repacked.docx" });
      assert.equal(pck.isError, false, pck.content[0].text);

      const ver = await mcp.callTool("office_verify", { path: "memo_repacked.docx", render: false });
      assert.equal(ver.isError, false, ver.content[0].text);
      const report = JSON.parse(ver.content[0].text);
      assert.equal(report.ok, true);
      assert.deepEqual(report.errors, []);
    }

    // PPTX Node ESM authoring + verify (when pptxgenjs + python-pptx installed)
    if (status.node_packages?.pptxgenjs && status.python_packages?.pptx) {
      const pptxRun = await mcp.callTool("office_run", {
        runtime: "node",
        output_path: "slides.pptx",
        code: [
          "import { createDeck, addCover, addHeader, addKpiStrip, addFooter, saveDeck } from 'harness_office/pptx_helpers.js';",
          "const { pptx, palette, font } = createDeck({ title: '测试演示' });",
          "addCover(pptx, { title: '季度复盘演示', subtitle: '自动化测试', palette, font });",
          "const s2 = pptx.addSlide();",
          "addHeader(s2, { title: '核心指标达成预期', palette, font });",
          "addKpiStrip(s2, [{ value: '$42.6M', label: '营收' }, { value: '74.8%', label: '毛利率' }], { palette, font });",
          "addFooter(s2, { source: 'Test', page: 2, total: 2, palette, font });",
          "await saveDeck(pptx, 'slides.pptx', font);",
        ].join("\n"),
      });
      assert.equal(pptxRun.isError, false, pptxRun.content[0].text);
      const ver = await mcp.callTool("office_verify", { path: "slides.pptx", render: false });
      assert.equal(ver.isError, false, ver.content[0].text);
      const report = JSON.parse(ver.content[0].text);
      assert.equal(report.ok, true);
      assert.deepEqual(report.warnings, []);
    }

    // XLSX formula recalculation & error detection gate (when openpyxl + soffice available)
    if (status.python_packages?.openpyxl && status.binaries?.soffice) {
      const badRun = await mcp.callTool("office_run", {
        runtime: "python",
        output_path: "broken.xlsx",
        code: [
          "import openpyxl",
          "wb = openpyxl.Workbook()",
          "ws = wb.active",
          "ws['A1'] = 10; ws['A2'] = 0; ws['A3'] = '=A1/A2'",
          "wb.save('broken.xlsx')",
        ].join("\n"),
      });
      assert.equal(badRun.isError, false);
      const badVer = await mcp.callTool("office_verify", { path: "broken.xlsx", recalc: true, render: false });
      assert.equal(badVer.isError, true, "expected #DIV/0! to fail verify gate");
      assert.match(badVer.content[0].text, /#DIV\/0!/);

      const goodRun = await mcp.callTool("office_run", {
        runtime: "python",
        output_path: "good.xlsx",
        code: [
          "import openpyxl",
          "from harness_office.xlsx_helpers import autofit_columns",
          "wb = openpyxl.Workbook()",
          "ws = wb.active",
          "ws['A1'] = 'Item'; ws['B1'] = 'Value'",
          "ws['A2'] = 'Q1'; ws['B2'] = 100",
          "ws['A3'] = 'Q2'; ws['B3'] = 150",
          "ws['A4'] = 'Total'; ws['B4'] = '=SUM(B2:B3)'",
          "autofit_columns(ws)",
          "wb.save('good.xlsx')",
        ].join("\n"),
      });
      assert.equal(goodRun.isError, false);
      const goodVer = await mcp.callTool("office_verify", { path: "good.xlsx", recalc: true, render: false });
      assert.equal(goodVer.isError, false, goodVer.content[0].text);
      const rep = JSON.parse(goodVer.content[0].text);
      assert.equal(rep.stats.recalculated, true);
      assert.equal(rep.stats.formula_count, 1);
      assert.equal(rep.stats.formula_errors, 0);
    }
  } finally {
    mcp.close();
    rmSync(tmp, { recursive: true, force: true });
  }
});


test("Desktop Office preview: docx PDF/text toggle, artifact external button, xlsx table/PDF, and reveal path handling", { timeout: 60000 }, async (t) => {
  const { desktop } = await import("./support/desktop.mjs");
  const { mkdir, writeFile } = await import("node:fs/promises");
  const { join } = await import("node:path");
  const { execFileSync } = await import("node:child_process");

  const { home, start } = await desktop(t, "office-preview");
  const project = join(home, "project");
  await mkdir(project, { recursive: true });

  // Build minimal valid OOXML .docx and .xlsx without external dependencies
  const docRoot = join(home, "docx_src");
  await mkdir(join(docRoot, "_rels"), { recursive: true });
  await mkdir(join(docRoot, "word"), { recursive: true });
  await writeFile(join(docRoot, "[Content_Types].xml"),
    '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
    '<Default Extension="xml" ContentType="application/xml"/>' +
    '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>');
  await writeFile(join(docRoot, "_rels/.rels"),
    '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>');
  await writeFile(join(docRoot, "word/document.xml"),
    '<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>' +
    '<w:p><w:r><w:t>季度汇报正文 2026</w:t></w:r></w:p></w:body></w:document>');
  execFileSync("zip", ["-q", "-r", join(project, "报告_cafe\u0301.docx"), "[Content_Types].xml", "_rels", "word"], { cwd: docRoot });

  const xlRoot = join(home, "xlsx_src");
  await mkdir(join(xlRoot, "xl/worksheets"), { recursive: true });
  await writeFile(join(xlRoot, "xl/workbook.xml"), "<workbook/>");
  await writeFile(join(xlRoot, "xl/worksheets/sheet1.xml"),
    '<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>指标</t></is></c><c r="B1"><v>512</v></c></row></sheetData></worksheet>');
  execFileSync("zip", ["-q", "-r", join(project, "sheet.xlsx"), "xl"], { cwd: xlRoot });

  const { app, page } = await start(project);
  try {
    await page.getByLabel("工作空间").click();
    await page.locator(".tree").getByText(/报告_/).click();
    await page.locator(".docx-editor").waitFor();
    await page.locator(".office-mode-bar").getByText("排版预览").click();
    // Should render either PDF canvas (when LibreOffice installed) or formatted report text
    await page.locator(".preview-body canvas.pdf-page, .preview-body .report").first().waitFor({ timeout: 20000 });

    // Switch to text view and verify extracted docx content renders
    await page.locator(".office-mode-bar").getByText("文本视图").click();
    await page.locator(".preview-body .report").getByText("季度汇报正文 2026").waitFor({ timeout: 10000 });

    // Publish as artifact -> external open button must remain visible for artifacts
    await page.getByText("发布成果", { exact: true }).click();
    await page.locator(".path-bar").getByText(/v1/).waitFor();
    assert.equal(await page.locator(".path-bar").getByTitle("用外部应用打开此版本").count(), 1);

    // Reveal with NFC vs NFD and case-variant must not falsely fail with "文件超出工作区"
    const revealRes = await page.evaluate(async () => {
      const r = await fetch("/desktop/reveal?path=" + encodeURIComponent("报告_caf\u00e9.docx"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      return { status: r.status, text: await r.text() };
    });
    assert.equal(revealRes.status, 200, revealRes.text);

    // Open xlsx -> interactive Workbook table view renders immediately with mode toggle
    await page.locator(".ws-tabs").getByText("文件").click();
    await page.locator(".tree").getByText("sheet.xlsx").click();
    await page.locator(".cell-grid textarea").first().waitFor();
    assert.ok(await page.locator(".cell-grid textarea").evaluateAll(els=>els.some(el=>el.value==="512")));
    assert.equal(await page.locator(".office-mode-bar").getByText("排版预览").count(), 1);
  } finally {
    await app.close();
  }
});
