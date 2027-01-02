// P2 end-to-end hull over the real server: baseline 青禾 deck, hand edit on
// page 4, selection hand-off with a fixed action (no live model), diff,
// reject/accept, undo AI without reverting the hand edit, save/reopen, and
// version-bound diagnosis. No real Microsoft Office or live model is involved.
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { mkdir, readFile, copyFile } from "node:fs/promises"
import { createInterface } from "node:readline"
import { join, resolve } from "node:path"
import test from "node:test"
import { createRequire } from "node:module"
import { desktop } from "./support/desktop.mjs"
import { makeTempDir, makeTempDirSync, removeTempDir, removeTempDirSync } from "./support/temp.mjs"

const require = createRequire(import.meta.url)
const slides = require("../crates/core/src/tools/office_author/kit/harness_office/slides.cjs")
const BASELINE = resolve("tests/fixtures/office-p0/baseline/青禾图书馆延时开放试点.pptx")
const TITLE_CID = "{C99A0914-B80A-462E-9E99-2E53640C9E66}"

async function server(t) {
  const home = await makeTempDir(t, "p2-")
  const project = join(home, "project")
  await mkdir(project)
  await copyFile(BASELINE, join(project, "deck.pptx"))
  const env = { ...process.env, HOME: home, PATH: process.env.PATH }
  delete env.HARNESS_DESKTOP_PARENT_PID
  const child = spawn(resolve("target/debug/harness"), ["--desktop"], { cwd: project, env, stdio: ["ignore", "pipe", "inherit"] })
  const exited = new Promise(done => child.on("exit", done))
  t.after(async () => {
    child.kill("SIGINT")
    await exited
    await removeTempDir(home).catch(() => {})
  })
  const line = await new Promise(done => createInterface({ input: child.stdout }).once("line", done))
  const { url, token, workspace_id } = JSON.parse(line)
  const call = async (method, suffix, body) => {
    const response = await fetch(url + "/api/workspaces/" + workspace_id + "/" + suffix, {
      method, headers: { Origin: "app://harness", Authorization: "Bearer " + token, "X-Harness": "1", "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    let parsed
    try { parsed = await response.json() } catch { parsed = undefined }
    return { status: response.status, body: parsed }
  }
  return { home, project, call }
}

test("P2 closure: hand edit, selection hand-off only shortens the target paragraph, diff/reject/accept/undo/save", { timeout: 120000 }, async t => {
  const { project, call } = await server(t)
  const opened = await call("GET", "documents?path=deck.pptx")
  assert.equal(opened.status, 200, JSON.stringify(opened.body))
  const docId = opened.body.doc_id
  const original = opened.body.blocks
  // Page 4 target is the "人力成本" text box (creationId C99A0914…, shape id 6).
  const target = original.find(b => b.slide === 4 && b.creation_id?.toUpperCase().includes("C99A0914"))
  assert.equal(target.text, "人力成本")
  assert.equal(target.shape_id, 6)

  // Restrict the session to the Node engine; capabilities list the allow-list.
  const backend = await call("POST", `documents/${docId}/backend`, { backend: "node" })
  assert.equal(backend.status, 200, JSON.stringify(backend.body))
  const inspect = await call("POST", `documents/${docId}/inspect`, {})
  assert.equal(inspect.body.engine.available, true, JSON.stringify(inspect.body.engine))
  assert.ok(inspect.body.capabilities.allowed_ops.includes("set_transform"))

  // 1. Manual edit of the page-4 title (a different text object).
  const title = original.find(b => b.slide === 4 && b.text.startsWith("四周后"))
  const handBase = inspect.body.view_revision
  const hand = await call("POST", `documents/${docId}/txn`, {
    ops: [{ op_id: "hand-title", base_revision: handBase, kind: "set_shape_text",
      slide: 4, shape: title.shape, shape_id: title.shape_id, creation_id: title.creation_id, text: "四周后，如何决定是否继续延时？" }],
  })
  assert.equal(hand.status, 200, JSON.stringify(hand.body))
  const afterHand = hand.body.snapshot.view_revision
  assert.equal(hand.body.snapshot.blocks.find(b => b.slide === 4 && b.shape_id === title.shape_id).text, "四周后，如何决定是否继续延时？")

  // 2. Selection hand-off to AI (fixed action replay): creationId identity wins.
  const selection = { unit: "shape", slide: 4, shape: target.shape, shape_id: target.shape_id, creation_id: TITLE_CID }
  const stale = await call("POST", `documents/${docId}/prepare`, {
    source: "agent", base_revision: afterHand, selection, expected_digest: "过期内容",
    allowed_ops: ["set_text"], actions: [{ op: "set_text", text: "人力", op_id: "ai-stale" }],
  })
  assert.equal(stale.status, 400, JSON.stringify(stale.body))
  assert.equal(stale.body.code, "scope_out_of_range")

  const prepared = await call("POST", `documents/${docId}/prepare`, {
    source: "agent", base_revision: afterHand, selection, expected_digest: "人力成本",
    allowed_ops: ["set_text"], actions: [{ op: "set_text", text: "人力", op_id: "ai-shorten-1" }],
  })
  assert.equal(prepared.status, 200, JSON.stringify(prepared.body))
  const candidate = prepared.body.candidate
  assert.equal(candidate.backend, "node")
  assert.equal(candidate.affected.length, 1)
  assert.equal(candidate.affected[0].before, "人力成本")
  assert.equal(candidate.affected[0].after, "人力")
  assert.deepEqual(candidate.diff.parts.map(p => p.part), ["ppt/slides/slide4.xml"])
  assert.equal(prepared.body.snapshot.view_revision, afterHand, "candidate must not write the view")

  // 3. Reject: nothing changes, the hand edit stays.
  const rejected = await call("POST", `documents/${docId}/reject`, { op_id: "ai-shorten-1" })
  assert.equal(rejected.status, 200)
  assert.equal(rejected.body.view_revision, afterHand)
  assert.equal((await call("POST", `documents/${docId}/inspect`, {})).body.pending.length, 0)

  // 4. Prepare again and accept.
  const again = await call("POST", `documents/${docId}/prepare`, {
    source: "agent", base_revision: afterHand, selection, expected_digest: "人力成本",
    allowed_ops: ["set_text"], actions: [{ op: "set_text", text: "人力", op_id: "ai-shorten-2" }],
  })
  assert.equal(again.status, 200, JSON.stringify(again.body))
  const committed = await call("POST", `documents/${docId}/commit`, { op_id: "ai-shorten-2" })
  assert.equal(committed.status, 200, JSON.stringify(committed.body))
  const afterAi = committed.body.snapshot
  assert.equal(afterAi.blocks.find(b => b.slide === 4 && b.shape_id === 6).text, "人力")
  assert.equal(afterAi.blocks.find(b => b.slide === 4 && b.shape_id === title.shape_id).text, "四周后，如何决定是否继续延时？")
  // Unselected pages, theme and masters unchanged (only slide4.xml differs from the hand-edited bytes).
  assert.deepEqual(committed.body.result.diff.parts.map(p => p.part), ["ppt/slides/slide4.xml"])
  assert.equal(committed.body.result.candidate_revision, afterAi.view_revision)

  // 5. Undo only the AI change: hand edit remains, page 4 title is still the hand edit.
  const undone = await call("POST", `documents/${docId}/undo`, {})
  assert.equal(undone.status, 200, JSON.stringify(undone.body))
  assert.equal(undone.body.snapshot.blocks.find(b => b.slide === 4 && b.shape_id === 6).text, "人力成本")
  assert.equal(undone.body.snapshot.blocks.find(b => b.slide === 4 && b.shape_id === title.shape_id).text, "四周后，如何决定是否继续延时？")
  // A second undo is refused because the remaining version is a manual edit.
  const secondUndo = await call("POST", `documents/${docId}/undo`, {})
  assert.equal(secondUndo.status, 400, JSON.stringify(secondUndo.body))

  // 6. Save, close, reopen: the hand edit is on disk, the AI edit was undone.
  assert.equal((await call("POST", `documents/${docId}/save`, {})).status, 200)
  assert.equal((await call("POST", `documents/${docId}/close`, {})).status, 200)
  const disk = await readFile(join(project, "deck.pptx"))
  const pages = await slides.preview(disk)
  const textOf = page => page.nodes.map(n => n.layout?.text ?? n.runs.map(r => r.text).join(""))
  assert.equal(textOf(pages[3])[0], "四周后，如何决定是否继续延时？")
  assert.equal(textOf(pages[3])[3], "人力成本")
  // Unselected pages untouched vs the baseline.
  const before = await slides.preview(await readFile(BASELINE))
  assert.deepEqual(pages[0], before[0]); assert.deepEqual(pages[1], before[1]); assert.deepEqual(pages[2], before[2])
  const reopened = await call("GET", "documents?path=deck.pptx")
  assert.equal(reopened.body.blocks.find(b => b.slide === 4 && b.shape_id === title.shape_id).text, "四周后，如何决定是否继续延时？")
})


test("P2 diagnosis route: version-bound, stale reports never overwrite a newer revision", { timeout: 120000 }, async t => {
  const { call } = await server(t)
  const opened = await call("GET", "documents?path=deck.pptx")
  const docId = opened.body.doc_id
  const base = opened.body.view_revision

  // Baseline: structurally clean, font check explicitly "unchecked" without a list,
  // and requesting another revision is reported stale with no findings.
  const clean = await call("GET", `documents/diagnose?doc=${docId}&revision=${base}`)
  assert.equal(clean.status, 200, JSON.stringify(clean.body))
  assert.equal(clean.body.revision, base)
  assert.equal(clean.body.stale, false)
  assert.equal(clean.body.structure.ok, true)
  assert.equal(clean.body.fonts.status, "unchecked")
  assert.equal(clean.body.base_compared, false)
  assert.equal(clean.body.pages.flatMap(p => p.findings).length, 0, JSON.stringify(clean.body.pages))
  const stale = await call("GET", `documents/diagnose?doc=${docId}&revision=deadbeef`)
  assert.equal(stale.status, 200)
  assert.equal(stale.body.stale, true)
  assert.equal(stale.body.pages.length, 0)
  assert.equal(stale.body.revision, base)
  const withFonts = await call("GET", `documents/diagnose?doc=${docId}&revision=${base}&fonts=Arial`)
  assert.equal(withFonts.body.fonts.status, "missing")

  // Move the "人力成本" box off the page (Node action): introduced finding,
  // page/object located, severity error, origin introduced.
  assert.equal((await call("POST", `documents/${docId}/backend`, { backend: "node" })).status, 200)
  const moved = await call("POST", `documents/${docId}/txn`, {
    source: "agent", base_revision: base,
    selection: { unit: "shape", slide: 4, shape_id: 6, creation_id: TITLE_CID },
    actions: [{ op: "set_transform", box: { x: 11800000, y: 3857625, cx: 2857500, cy: 609600 }, op_id: "move-off" }],
  })
  assert.equal(moved.status, 200, JSON.stringify(moved.body))
  const next = moved.body.snapshot.view_revision
  assert.notEqual(next, base)
  const after = await call("GET", `documents/diagnose?doc=${docId}&revision=${next}`)
  assert.equal(after.status, 200, JSON.stringify(after.body))
  assert.equal(after.body.revision, next)
  assert.equal(after.body.base_compared, true)
  const findings = after.body.pages.flatMap(p => p.findings)
  const off = findings.filter(f => f.code === "out_of_bounds" || f.code === "off_slide")
  assert.ok(off.length > 0, JSON.stringify(findings))
  assert.equal(off[0].page, 4)
  assert.equal(off[0].el, "e_c99a0914")
  assert.equal(off[0].severity, "error")
  assert.equal(off[0].origin, "introduced")
  // The old revision's report is stale against the new view and never claims it.
  const oldAgain = await call("GET", `documents/diagnose?doc=${docId}&revision=${base}`)
  assert.equal(oldAgain.body.stale, true)
  assert.equal(oldAgain.body.revision, next)
  assert.equal(oldAgain.body.pages.length, 0)
})

test("P2 desktop canvas: rich text, alignment, z-order, slide structure and diagnosis panel", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "p2-canvas")
  const project = join(home, "project")
  await mkdir(project)
  await copyFile(BASELINE, join(project, "deck.pptx"))
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("deck.pptx", { exact: true }).first().click()
    await page.getByRole("button", { name: "编辑", exact: true }).click()
    await page.getByLabel("第 4 张幻灯片").click()
    await page.locator(".slide-stage .slide-target").nth(3).waitFor()
    // Node rich-write engine is enabled automatically on entering edit mode.
    await page.waitForFunction(() => document.querySelector(".slide-stage .slide-target") !== null)
    // Select the "人力成本" object (4th target on page 4).
    const stage = page.locator(".slide-stage")
    const target = stage.locator(".slide-target").nth(3)
    await target.click()
    // Italic via set_shape_runs, then size via set_font.
    await page.getByRole("button", { name: "斜体" }).click()
    await page.waitForFunction(() => {
      const fields = [...document.querySelectorAll(".slide-stage textarea")]
      return fields.some(f => f.value === "人力成本" && getComputedStyle(f).fontStyle === "italic")
    })
    await page.getByLabel("字号").selectOption("40")
    await page.waitForFunction(() => {
      const f = [...document.querySelectorAll(".slide-stage textarea")].find(x => x.value === "人力成本")
      return f && parseFloat(getComputedStyle(f).fontSize) > 50
    })
    // Insert a text box (addElement textbox).
    await page.getByRole("button", { name: "插入文本框" }).click()
    await page.waitForFunction(() => {
      const f = [...document.querySelectorAll(".slide-stage textarea")].find(x => x.value === "新文本框")
      return !!f && parseFloat(getComputedStyle(f).fontSize) < 40
    })
    // Slide structure: duplicate from the toolbar.
    const before = await page.locator(".slide-ticks button").count()
    await page.getByRole("button", { name: "复制幻灯片" }).click()
    await page.waitForFunction(n => document.querySelectorAll(".slide-ticks button").length === n + 1, before)
    // Diagnosis panel: version-bound report; fonts say "未检查" without a list.
    await page.getByRole("button", { name: "诊断" }).click()
    await page.locator(".slide-diagnosis").waitFor()
    const panel = await page.locator(".slide-diagnosis").innerText()
    assert.match(panel, /未检查/)
    assert.match(panel, /版本/)
    await page.locator(".office-editor").getByRole("button", { name: "保存", exact: true }).click()
    await page.waitForFunction(() => !document.querySelector(".slide-tools")?.textContent?.includes("保存中"))
    await page.waitForTimeout(800)
  } catch (error) {
    console.error("DEBUG", await page.evaluate(() => ({
      bar: document.querySelector(".office-editor")?.textContent?.slice(0, 600),
      targets: document.querySelectorAll(".slide-target").length,
      selected: document.querySelectorAll(".slide-target.selected").length,
      error: document.querySelector(".error")?.textContent,
      hint: [...document.querySelectorAll(".hint")].map(h => h.textContent),
      fields: [...document.querySelectorAll(".slide-stage textarea")].map(f => [f.value, getComputedStyle(f).fontStyle, getComputedStyle(f).fontSize]),
    })))
    throw error
  }
  const savedBytes = await readFile(join(project, "deck.pptx"))
  const saved = await slides.preview(savedBytes)
  assert.equal(saved.length, 5)
  const page4 = saved[3]
  const box = page4.nodes.find(n => n.durableId === "e_c99a0914")
  assert.equal(box.runs[0].italic, true)
  assert.ok(page4.nodes.some(n => n.runs.map(r => r.text).join("").includes("新文本框")))
  // Only the edited slide part and presentation structure changed; theme,
  // masters, layouts and media stay byte-identical to the baseline.
  const baseline = await readFile(BASELINE)
  const changed = partDiff(baseline, savedBytes)
  for (const name of changed) {
    assert.ok(/^(ppt\/slides\/slide4\.xml|ppt\/slides\/slide5\.xml|ppt\/slides\/_rels\/slide5\.xml\.rels|ppt\/presentation\.xml|ppt\/_rels\/presentation\.xml\.rels|\[Content_Types\]\.xml)$/.test(name), name)
  }
  assert.ok(changed.includes("ppt/slides/slide4.xml"))
  const unchanged = ["ppt/slides/slide1.xml", "ppt/slides/slide2.xml", "ppt/slides/slide3.xml",
    "ppt/theme/theme1.xml", "ppt/slideMasters/slideMaster1.xml", "ppt/slideLayouts/slideLayout1.xml"]
  for (const name of unchanged) assert.equal(changed.includes(name), false, name)
})

test("P2 desktop closure: hand edit + AI candidate diff/reject/accept/undo in the canvas, IME composition blocks hand-off", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "p2-closure")
  const project = join(home, "project")
  await mkdir(project)
  await copyFile(BASELINE, join(project, "deck.pptx"))
  const { page } = await start(project)
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("deck.pptx", { exact: true }).first().click()
    await page.getByRole("button", { name: "编辑", exact: true }).click()
    await page.getByLabel("第 4 张幻灯片").click()
    await page.locator(".slide-stage .slide-target").nth(3).waitFor()
    // Lock to Node backend via the backend bar.
    await page.getByRole("button", { name: "使用受限 Node 引擎" }).click()
    await page.waitForFunction(() => document.querySelector(".slide-tools") && [...document.querySelectorAll(".hint")].length >= 0)

    // 1. Hand edit the page-4 title (first object).
    const first = page.locator(".slide-stage .slide-target").first()
    await first.click()
    await first.dblclick()
    const field = page.locator(".slide-stage textarea").first()
    await page.waitForFunction(() => {
      const f = document.querySelector(".slide-stage textarea")
      return f && !f.readOnly
    })
    await field.focus()
    await field.fill("四周后，如何决定是否继续延时？")
    await field.blur()
    await page.waitForFunction(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "四周后，如何决定是否继续延时？"))

    // 2. IME composition in progress blocks the hand-off to AI.
    await page.locator(".slide-stage .slide-target").nth(3).dblclick()
    const target = page.locator(".slide-stage textarea").nth(3)
    await page.waitForFunction(() => document.activeElement === document.querySelector(".slide-stage textarea") || document.activeElement?.value === "人力成本")
    await target.dispatchEvent("compositionstart")
    const aiButton = page.getByRole("button", { name: "将选区交给 AI" })
    assert.equal(await aiButton.isDisabled(), true, "composing must disable AI hand-off")
    await target.dispatchEvent("compositionend")
    await page.waitForFunction(() => !document.querySelector('button[aria-label="将选区交给 AI"]')?.disabled)
    // Leave typing mode without changing text.
    await target.blur()
    await page.waitForFunction(() => document.activeElement !== document.querySelector(".slide-stage textarea"))
    await page.locator(".slide-stage .slide-target").nth(3).click()

    // 3. AI candidate (fixed action replay): only the "人力成本" text changes to "人力".
    await page.getByRole("button", { name: "将选区交给 AI" }).click()
    await page.locator(".slide-candidate").waitFor()
    const diff = await page.locator(".slide-candidate").innerText()
    assert.match(diff, /第 4 页/)
    assert.match(diff, /人力成本/)
    assert.match(diff, /人力/)
    assert.match(await page.locator(".slide-candidate del").first().innerText(), /人力成本/)
    assert.equal((await page.locator(".slide-candidate ins").first().innerText()).trim(), "人力")

    // 4. Reject: the deck keeps both the hand edit and "人力成本".
    await page.getByRole("button", { name: "拒绝" }).click()
    await page.waitForFunction(() => document.querySelector(".slide-candidate") === null)
    assert.ok(await page.evaluate(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "四周后，如何决定是否继续延时？")))
    assert.ok(await page.evaluate(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "人力成本")))

    // 5. Prepare again and accept: the title text becomes "人力", hand edit stays.
    await page.locator(".slide-stage .slide-target").nth(3).click()
    await page.getByRole("button", { name: "将选区交给 AI" }).click()
    await page.locator(".slide-candidate").waitFor()
    await page.getByRole("button", { name: "接受" }).click()
    await page.waitForFunction(() => document.querySelector(".slide-candidate") === null)
    await page.waitForFunction(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "人力"))
    assert.ok(await page.evaluate(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "四周后，如何决定是否继续延时？")))

    // 6. Undo the AI change only: title goes back to "人力成本", hand edit remains.
    await page.getByRole("button", { name: "撤销 AI 修改" }).click()
    await page.waitForFunction(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "人力成本"))
    assert.ok(await page.evaluate(() => [...document.querySelectorAll(".slide-stage textarea")].some(f => f.value === "四周后，如何决定是否继续延时？")))

    // 7. Save and reopen: the hand edit persisted; unselected pages unchanged.
    await page.locator(".office-editor").getByRole("button", { name: "保存", exact: true }).click()
    await page.waitForTimeout(700)
  } catch (error) {
    console.error("DEBUG", await page.evaluate(() => ({
      bar: document.querySelector(".office-editor")?.textContent?.slice(0, 500),
      error: document.querySelector(".error")?.textContent,
      hint: [...document.querySelectorAll(".hint")].map(h => h.textContent),
      fields: [...document.querySelectorAll(".slide-stage textarea")].map(f => f.value),
    })))
    throw error
  }
  const saved = await readFile(join(project, "deck.pptx"))
  const pages = await slides.preview(saved)
  const textOf = p => p.nodes.map(n => n.layout?.text ?? n.runs.map(r => r.text).join(""))
  assert.equal(textOf(pages[3])[0], "四周后，如何决定是否继续延时？")
  assert.equal(textOf(pages[3])[3], "人力成本")
  const before = await slides.preview(await readFile(BASELINE))
  assert.deepEqual(pages[0], before[0]); assert.deepEqual(pages[1], before[1]); assert.deepEqual(pages[2], before[2])
})

function partDiff(a, b) {
  const list = bytes => {
    const out = new Map()
    let i = 0
    while ((i = bytes.indexOf(Buffer.from("PK\x01\x02"), i)) >= 0) {
      const n = bytes.readUInt16LE(i + 28)
      out.set(bytes.slice(i + 46, i + 46 + n).toString(), bytes.readUInt32LE(i + 16))
      i += 46 + n
    }
    return out
  }
  // Compare by decompressed content via slides.cjs preview is expensive; use
  // python's zipfile through execFileSync for a byte-level part comparison.
  const { execFileSync } = require("node:child_process")
  const { writeFileSync } = require("node:fs")
  const dir = makeTempDirSync(null, "p2-diff-")
  try {
    writeFileSync(join(dir, "a.pptx"), a)
    writeFileSync(join(dir, "b.pptx"), b)
    const out = execFileSync("python3", ["-c", `
import zipfile, hashlib, json, sys
a, b = sys.argv[1], sys.argv[2]
za, zb = zipfile.ZipFile(a), zipfile.ZipFile(b)
na, nb = set(za.namelist()), set(zb.namelist())
changed = [n for n in sorted(na & nb) if hashlib.sha256(za.read(n)).digest() != hashlib.sha256(zb.read(n)).digest()]
changed += sorted(na ^ nb)
print(json.dumps(changed))
`, join(dir, "a.pptx"), join(dir, "b.pptx")]).toString()
    void list
    return JSON.parse(out)
  } finally {
    removeTempDirSync(dir)
  }
}
