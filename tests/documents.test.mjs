import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdir, readdir, readFile, stat, writeFile } from "node:fs/promises"
import { createRequire } from "node:module"
import { join } from "node:path"
import test from "node:test"
import { desktop } from "./support/desktop.mjs"

const digest = bytes => createHash("sha256").update(bytes).digest("hex")

test("desktop proxy allowlist covers document routes without PATCH/PUT", () => {
  const require = createRequire(import.meta.url)
  const { allowedProxyRequest } = require("../apps/desktop/dist/proxyRules.js")
  const docId = "a".repeat(32)
  assert.equal(allowedProxyRequest("GET", "/api/workspaces/ws1/documents", "documents"), true)
  assert.equal(allowedProxyRequest("GET", "/api/workspaces/ws1/documents/drafts", "documents/drafts"), true)
  assert.equal(allowedProxyRequest("GET", "/api/workspaces/ws1/documents/inspect", "documents/inspect"), true)
  assert.equal(allowedProxyRequest("GET", "/api/workspaces/ws1/documents/diagnose", "documents/diagnose"), true)
  assert.equal(allowedProxyRequest("GET", "/api/info", ""), true)
  for (const action of ["ops", "save", "reload", "resolve", "discard", "close", "restore", "lease", "inspect", "txn", "prepare", "commit", "reject", "undo", "backend"]) {
    assert.equal(allowedProxyRequest("POST", `/api/workspaces/ws1/documents/${docId}/${action}`, `documents/${docId}/${action}`), true, action)
  }
  assert.equal(allowedProxyRequest("PUT", `/api/workspaces/ws1/documents/${docId}/save`, `documents/${docId}/save`), false)
  assert.equal(allowedProxyRequest("PATCH", `/api/workspaces/ws1/documents/${docId}/ops`, `documents/${docId}/ops`), false)
  assert.equal(allowedProxyRequest("PATCH", `/api/workspaces/ws1/documents/${docId}/lease`, `documents/${docId}/lease`), false)
  assert.equal(allowedProxyRequest("DELETE", `/api/workspaces/ws1/documents/${docId}`, `documents/${docId}`), false)
  assert.equal(allowedProxyRequest("POST", `/api/workspaces/ws1/documents/../evil/ops`, "documents/../evil/ops"), false)
})

test("documents API: text and Office ops, structured conflicts, resolve and discard", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "documents")
  const project = join(home, "project")
  await mkdir(project)
  await writeFile(join(project, "note.txt"), "hello")
  execFileSync("python3", ["-c", `
import zipfile
def fixture(ext, parts):
    with zipfile.ZipFile("test."+ext, "w") as z:
        for name, xml in parts:
            z.writestr(name, xml)
fixture("docx", [("word/document.xml", '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>')])
fixture("xlsx", [("xl/worksheets/sheet1.xml", '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>old</t></is></c><c r="C1"><v>42</v></c></row></sheetData></worksheet>')])
with zipfile.ZipFile("evil.docx", "w") as z:
    z.writestr("../evil.xml", "<x/>")
`], { cwd: project })
  const { page } = await start(project)
  try {
    await page.waitForFunction(async () => {
      try { return (await fetch("/api/info", { headers: { "X-Harness": "1" } })).ok } catch { return false }
    }, null, { timeout: 15000 })
    const workspaceId = await page.evaluate(async () => (await (await fetch("/api/info", { headers: { "X-Harness": "1" } })).json()).workspace_id)
    const call = (method, suffix, body) => page.evaluate(async ({ method, suffix, body, workspaceId }) => {
      const response = await fetch("/api/workspaces/" + workspaceId + "/" + suffix, {
        method, headers: { "X-Harness": "1", "Content-Type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
      })
      let parsed
      try { parsed = await response.json() } catch { parsed = undefined }
      return { status: response.status, body: parsed }
    }, { method, suffix, body, workspaceId })

    // Opening the same normalized path is stable and can be listed.
    const opened = await call("GET", "documents?path=note.txt")
    assert.equal(opened.status, 200, JSON.stringify(opened.body))
    assert.equal(opened.body.format, "text")
    assert.equal(opened.body.text, "hello")
    assert.equal(opened.body.dirty, false)
    const docId = opened.body.doc_id
    assert.equal((await call("GET", "documents?path=note.txt")).body.doc_id, docId)
    const listed = await call("GET", "documents")
    assert.equal(listed.status, 200)
    assert.ok(listed.body.some(doc => doc.doc_id === docId))
    assert.equal((await call("PUT", `documents/${docId}/save`, {})).status, 403)

    // Stale base_revision is rejected without changing the session.
    const stale = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "stale", base_revision: "wrong", kind: "replace_text", text: "nope" }],
    })
    assert.equal(stale.status, 409)
    assert.equal(stale.body.code, "revision_mismatch")
    assert.equal(stale.body.doc_id, docId)

    // A multi-op batch with a later failure is atomic: no staged op, no draft,
    // no op log file, and the session revision stays unchanged.
    const atomicFail = await call("POST", `documents/${docId}/ops`, {
      ops: [
        { op_id: "atomic-a", base_revision: opened.body.view_revision, kind: "replace_text", text: "partial" },
        { op_id: "atomic-b", base_revision: "wrong", kind: "replace_text", text: "never" },
      ],
    })
    assert.equal(atomicFail.status, 409)
    assert.equal(atomicFail.body.code, "revision_mismatch")
    const afterFail = await call("GET", "documents?path=note.txt")
    assert.equal(afterFail.body.view_revision, opened.body.view_revision)
    assert.equal(afterFail.body.dirty, false)
    assert.deepEqual(afterFail.body.staged_ops, [])
    const atomicLog = join(home, ".harness", "document-ops", workspaceId, docId + ".json")
    assert.equal(await stat(atomicLog).catch(() => null), null, "failed batch must not write op log")
    assert.equal(await stat(join(home, ".harness", "document-drafts", workspaceId, docId + ".draft")).catch(() => null), null)

    const applied = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-1", base_revision: opened.body.view_revision, actor: { type: "user" }, kind: "replace_text", text: "hello world" }],
    })
    assert.equal(applied.status, 200, JSON.stringify(applied.body))
    assert.equal(applied.body.dirty, true)
    assert.notEqual(applied.body.view_revision, opened.body.view_revision)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "hello")
    const replay = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-1", base_revision: "unused", kind: "replace_text", text: "ignored" }],
    })
    assert.equal(replay.status, 200)
    assert.equal(replay.body.view_revision, applied.body.view_revision)

    const saved = await call("POST", `documents/${docId}/save`, {})
    assert.equal(saved.status, 200, JSON.stringify(saved.body))
    assert.equal(saved.body.dirty, false)
    assert.equal(saved.body.disk_revision, saved.body.view_revision)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "hello world")
    assert.equal(saved.body.disk_revision, digest(await readFile(join(project, "note.txt"))))

    // External write causes a structured 409 without overwriting disk.
    const draft = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-2", base_revision: saved.body.view_revision, kind: "replace_text", text: "draft" }],
    })
    assert.equal(draft.status, 200)
    await writeFile(join(project, "note.txt"), "external")
    const conflict = await call("POST", `documents/${docId}/save`, {})
    assert.equal(conflict.status, 409)
    assert.equal(conflict.body.code, "conflict")
    assert.equal(conflict.body.doc_id, docId)
    assert.match(conflict.body.error, /磁盘文件已更新/)
    assert.equal(conflict.body.base_revision, saved.body.disk_revision)
    assert.equal(conflict.body.disk_revision, digest("external"))
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "external")
    const conflicted = await call("GET", "documents?path=note.txt")
    assert.equal(conflicted.body.save_state, "conflict")
    assert.equal(conflicted.body.conflict.disk_revision, digest("external"))

    const reloaded = await call("POST", `documents/${docId}/reload`, {})
    assert.equal(reloaded.status, 200)
    assert.equal(reloaded.body.text, "external")
    assert.equal(reloaded.body.dirty, false)
    assert.equal(reloaded.body.disk_revision, conflict.body.disk_revision)

    // Discard drops staged edits without writing disk.
    const staged = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-3", base_revision: reloaded.body.view_revision, kind: "replace_text", text: "throwaway" }],
    })
    assert.equal(staged.body.dirty, true)
    const discarded = await call("POST", `documents/${docId}/discard`, {})
    assert.equal(discarded.status, 200)
    assert.equal(discarded.body.text, "external")
    assert.equal(discarded.body.dirty, false)
    assert.equal(discarded.body.view_revision, reloaded.body.disk_revision)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "external")

    // Overwrite backs up the external disk version and writes the draft.
    const staged2 = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-4", base_revision: discarded.body.view_revision, kind: "replace_text", text: "overwritten" }],
    })
    await writeFile(join(project, "note.txt"), "external-2")
    assert.equal((await call("POST", `documents/${docId}/save`, {})).status, 409)
    const overwritten = await call("POST", `documents/${docId}/resolve`, { action: "overwrite" })
    assert.equal(overwritten.status, 200, JSON.stringify(overwritten.body))
    assert.equal(overwritten.body.dirty, false)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "overwritten")
    assert.match(overwritten.body.conflict_copy, /note\.conflict-\d{8}-\d{6}\.txt$/)
    assert.equal(await readFile(join(project, overwritten.body.conflict_copy), "utf8"), "external-2")
    assert.equal(overwritten.body.disk_revision, digest("overwritten"))

    // save_as refuses existing files and otherwise opens a new document.
    assert.equal((await call("POST", `documents/${docId}/resolve`, { action: "save_as", path: "note.txt" })).status, 400)
    await writeFile(join(project, "existing.txt"), "keep")
    const exists = await call("POST", `documents/${docId}/resolve`, { action: "save_as", path: "existing.txt" })
    assert.equal(exists.status, 409)
    assert.equal(exists.body.code, "exists")
    assert.equal(await readFile(join(project, "existing.txt"), "utf8"), "keep")
    const copyStaged = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "op-5", base_revision: overwritten.body.view_revision, kind: "replace_text", text: "saved copy" }],
    })
    assert.equal(copyStaged.status, 200)
    const savedAs = await call("POST", `documents/${docId}/resolve`, { action: "save_as", path: "note-copy.txt" })
    assert.equal(savedAs.status, 200, JSON.stringify(savedAs.body))
    assert.equal(savedAs.body.path, "note-copy.txt")
    assert.notEqual(savedAs.body.doc_id, docId)
    assert.equal(savedAs.body.disk_revision, digest("saved copy"))
    assert.equal(await readFile(join(project, "note-copy.txt"), "utf8"), "saved copy")
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "overwritten")

    // Office: open, block edit through op, save, and verify the package + digest.
    const docx = await call("GET", "documents?path=test.docx")
    assert.equal(docx.status, 200, JSON.stringify(docx.body))
    assert.equal(docx.body.format, "docx")
    assert.equal(docx.body.blocks[0].text, "old")
    const docxEdit = await call("POST", `documents/${docx.body.doc_id}/ops`, {
      ops: [{ op_id: "d1", base_revision: docx.body.view_revision, kind: "replace_office_blocks", edits: [{ id: 0, text: "中文 & <new>" }] }],
    })
    assert.equal(docxEdit.status, 200, JSON.stringify(docxEdit.body))
    assert.equal(docxEdit.body.blocks[0].text, "中文 & <new>")
    const docxSaved = await call("POST", `documents/${docx.body.doc_id}/save`, {})
    assert.equal(docxSaved.status, 200, JSON.stringify(docxSaved.body))
    assert.equal(docxSaved.body.disk_revision, digest(await readFile(join(project, "test.docx"))))
    const docxXml = execFileSync("python3", ["-c", `
import zipfile, sys
with zipfile.ZipFile("test.docx") as z:
    sys.stdout.write(z.read("word/document.xml").decode())
`], { cwd: project }).toString()
    assert.match(docxXml, /中文 &amp; &lt;new&gt;/)

    const xlsx = await call("GET", "documents?path=test.xlsx")
    assert.equal(xlsx.status, 200, JSON.stringify(xlsx.body))
    assert.equal(xlsx.body.format, "xlsx")
    assert.equal(xlsx.body.blocks.length, 2)
    assert.equal(xlsx.body.blocks[0].text, "old")
    const xlsxEdit = await call("POST", `documents/${xlsx.body.doc_id}/ops`, {
      ops: [{ op_id: "x1", base_revision: xlsx.body.view_revision, kind: "replace_office_blocks", edits: [{ id: 0, text: "new" }, { id: 1, text: "13.5" }] }],
    })
    assert.equal(xlsxEdit.status, 200, JSON.stringify(xlsxEdit.body))
    const xlsxSaved = await call("POST", `documents/${xlsx.body.doc_id}/save`, {})
    assert.equal(xlsxSaved.status, 200, JSON.stringify(xlsxSaved.body))
    assert.equal(xlsxSaved.body.disk_revision, digest(await readFile(join(project, "test.xlsx"))))
    const xlsxXml = execFileSync("python3", ["-c", `
import zipfile, sys
with zipfile.ZipFile("test.xlsx") as z:
    sys.stdout.write(z.read("xl/worksheets/sheet1.xml").decode())
`], { cwd: project }).toString()
    assert.match(xlsxXml, /<v>13\.5<\/v>/)
    assert.match(xlsxXml, />new</)

    // Malicious zip names are rejected on open.
    const evil = await call("GET", "documents?path=evil.docx")
    assert.equal(evil.status, 400)
    assert.equal(evil.body.code, "invalid_input")
    assert.match(evil.body.error, /路径越界/)

    // Moving a document with unsaved edits is rejected with a structured 409.
    const copyDraft = await call("POST", `documents/${savedAs.body.doc_id}/ops`, {
      ops: [{ op_id: "op-6", base_revision: savedAs.body.view_revision, kind: "replace_text", text: "unsaved copy" }],
    })
    assert.equal(copyDraft.status, 200)
    const move = await call("POST", "files/move", { from: "note-copy.txt", to: "moved.txt" })
    assert.equal(move.status, 409)
    assert.equal(move.body.code, "unsaved_changes")
    assert.equal(await readFile(join(project, "note-copy.txt"), "utf8"), "saved copy")
  } finally {
    if (process.env.SCREENSHOT) await page.screenshot({ path: process.env.SCREENSHOT, scale: "css" }).catch(() => {})
  }
})

async function waitForNode(check, timeout = 6000, interval = 40) {
  const until = Date.now() + timeout
  let last
  while (Date.now() < until) {
    try {
      const value = await check()
      if (value) return value
    } catch (error) { last = error }
    await new Promise(resolve => setTimeout(resolve, interval))
  }
  throw last || new Error("等待超时")
}

async function openWorkspaceCalls(page) {
  await page.waitForFunction(async () => {
    try { return (await fetch("/api/info", { headers: { "X-Harness": "1" } })).ok } catch { return false }
  }, null, { timeout: 15000 })
  const workspaceId = await page.evaluate(async () => (await (await fetch("/api/info", { headers: { "X-Harness": "1" } })).json()).workspace_id)
  const call = (method, suffix, body) => page.evaluate(async ({ method, suffix, body, workspaceId }) => {
    const response = await fetch("/api/workspaces/" + workspaceId + "/" + suffix, {
      method, headers: { "X-Harness": "1", "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    let parsed
    try { parsed = await response.json() } catch { parsed = undefined }
    return { status: response.status, body: parsed }
  }, { method, suffix, body, workspaceId })
  return { workspaceId, call }
}

test("P1 lease routes, drafts store, SSE document events and watcher stability", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "documents-p1")
  const project = join(home, "project")
  await mkdir(project)
  await writeFile(join(project, "note.txt"), "hello")
  const { page } = await start(project)
  const { workspaceId, call } = await openWorkspaceCalls(page)
  await page.evaluate(async workspaceId => {
    window.__events = []
    const response = await fetch("/api/workspaces/" + workspaceId + "/events")
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
    ;(async () => {
      let buffer = ""
      for (;;) {
        const { value, done } = await reader.read()
        if (done) break
        buffer += value
        const lines = buffer.split("\n")
        buffer = lines.pop()
        for (const line of lines) {
          if (!line.startsWith("data:")) continue
          try { window.__events.push(JSON.parse(line.slice(5))) } catch {}
        }
      }
    })().catch(() => {})
  }, workspaceId)
  const events = () => page.evaluate(() => window.__events)
  const clearEvents = () => page.evaluate(() => { window.__events = [] })
  const waitEvent = (predicate, description, timeout = 5000) => waitForNode(async () => {
    const list = await events()
    return list.find(event => predicate(event))
  }, timeout).catch(() => { throw new Error("等待 SSE 超时: " + description) })

  // Lease acquire / renew / conflict / takeover / release, all through POST.
  const opened = await call("GET", "documents?path=note.txt&client_id=client-a")
  assert.equal(opened.status, 200, JSON.stringify(opened.body))
  const docId = opened.body.doc_id
  assert.equal(opened.body.owner?.client_id, "client-a")
  const acquired = await call("POST", `documents/${docId}/lease`, { client_id: "client-a", action: "acquire" })
  assert.equal(acquired.status, 200, JSON.stringify(acquired.body))
  assert.equal(acquired.body.owner.client_id, "client-a")
  const renewed = await call("POST", `documents/${docId}/lease`, { client_id: "client-a", action: "renew" })
  assert.equal(renewed.status, 200, JSON.stringify(renewed.body))
  assert.ok(renewed.body.owner.expires_at >= acquired.body.owner.expires_at)
  const blocked = await call("POST", `documents/${docId}/ops`, {
    client_id: "client-b",
    ops: [{ op_id: "b-op", base_revision: renewed.body.view_revision, kind: "replace_text", text: "nope" }],
  })
  assert.equal(blocked.status, 409)
  assert.equal(blocked.body.code, "lease_conflict")
  const otherLease = await call("POST", `documents/${docId}/lease`, { client_id: "client-b", action: "acquire" })
  assert.equal(otherLease.status, 409)
  assert.equal(otherLease.body.code, "lease_conflict")
  const taken = await call("POST", `documents/${docId}/lease`, { client_id: "client-b", action: "takeover" })
  assert.equal(taken.status, 200, JSON.stringify(taken.body))
  assert.equal(taken.body.owner.client_id, "client-b")
  assert.equal((await call("GET", "documents?path=note.txt&client_id=client-a")).body.read_only, true)
  const released = await call("POST", `documents/${docId}/lease`, { client_id: "client-b", action: "release" })
  assert.equal(released.status, 200)
  assert.equal(released.body.owner, null)
  assert.equal((await call("POST", `documents/${docId}/lease`, { client_id: "client-a", action: "acquire" })).status, 200)

  // Staged edits persist a 0600 draft until the document saves.
  const draftOp = await call("POST", `documents/${docId}/ops`, {
    client_id: "client-a",
    ops: [{ op_id: "p1-op", base_revision: released.body.view_revision, kind: "replace_text", text: "draft-value" }],
  })
  assert.equal(draftOp.status, 200, JSON.stringify(draftOp.body))
  const draftFile = join(home, ".harness", "document-drafts", workspaceId, docId + ".draft")
  await waitForNode(async () => (await stat(draftFile)).isFile())
  assert.equal((await stat(draftFile)).mode & 0o777, 0o600)
  const opLogFile = join(home, ".harness", "document-ops", workspaceId, docId + ".json")
  await waitForNode(async () => (await stat(opLogFile)).isFile())
  assert.equal((await stat(opLogFile)).mode & 0o777, 0o600)
  assert.deepEqual((await call("GET", "documents/drafts")).body, [], "open sessions are not recovery prompts")

  // Saving broadcasts workspace.document_changed with origin and revisions.
  await clearEvents()
  const saved = await call("POST", `documents/${docId}/save`, { client_id: "client-a" })
  assert.equal(saved.status, 200, JSON.stringify(saved.body))
  assert.equal(await readFile(join(project, "note.txt"), "utf8"), "draft-value")
  // Op history survives save: replaying the committed op_id is idempotent and
  // the log file is not cleared on save.
  assert.equal((await stat(opLogFile)).isFile(), true)
  const crossReplay = await call("POST", `documents/${docId}/ops`, {
    client_id: "client-a",
    ops: [{ op_id: "p1-op", base_revision: "stale", kind: "replace_text", text: "ignored-after-save" }],
  })
  assert.equal(crossReplay.status, 200, JSON.stringify(crossReplay.body))
  assert.equal(crossReplay.body.view_revision, saved.body.view_revision)
  assert.equal(crossReplay.body.dirty, false)
  const changed = await waitEvent(event => event.type === "workspace.document_changed" && event.doc_id === docId && event.origin === "client-a", "document_changed")
  assert.equal(changed.path, "note.txt")
  assert.equal(changed.disk_revision, digest("draft-value"))
  assert.equal(changed.view_revision, saved.body.view_revision)
  assert.equal(await stat(draftFile).catch(() => null), null)
  assert.equal((await call("POST", `documents/${docId}/lease`, { client_id: "client-a", action: "release" })).status, 200)
  // The watcher sees our own write but must not report a conflict.
  await new Promise(resolve => setTimeout(resolve, 900))
  assert.equal((await events()).some(event => event.type === "workspace.document_conflict" && event.doc_id === docId), false, "self save must not conflict")

  // A clean session syncs to external disk writes and emits document_changed(origin=external).
  await clearEvents()
  await writeFile(join(project, "note.txt"), "external-clean")
  const external = await waitEvent(event => event.type === "workspace.document_changed" && event.path === "note.txt" && event.origin === "external", "external document_changed")
  assert.equal(external.disk_revision, digest("external-clean"))
  assert.ok((await events()).some(event => event.type === "workspace.file_changed" && event.path === "note.txt"), "workspace.file_changed is preserved")

  // A dirty session enters Conflict on an external write and emits document_conflict.
  const fresh = await call("GET", "documents?path=note.txt&client_id=client-b")
  const dirty = await call("POST", `documents/${docId}/ops`, {
    client_id: "client-b",
    ops: [{ op_id: "p1-dirty", base_revision: fresh.body.view_revision, kind: "replace_text", text: "local dirty" }],
  })
  assert.equal(dirty.status, 200, JSON.stringify(dirty.body))
  await clearEvents()
  await writeFile(join(project, "note.txt"), "external-conflict")
  const conflict = await waitEvent(event => event.type === "workspace.document_conflict" && event.doc_id === docId, "document_conflict")
  assert.equal(conflict.path, "note.txt")
  assert.equal(conflict.disk_revision, digest("external-conflict"))
  assert.equal(conflict.origin, "external")
  assert.equal(conflict.view_revision, dirty.body.view_revision)
  const conflicted = await call("GET", "documents?path=note.txt&client_id=client-b")
  assert.equal(conflicted.body.save_state, "conflict")
  assert.equal(conflicted.body.staged_ops.length, 1)
  assert.equal(conflicted.body.text, "local dirty")
  assert.equal(await readFile(join(project, "note.txt"), "utf8"), "external-conflict")

  // Rapid external writes coalesce into a bounded number of watcher events.
  await clearEvents()
  await writeFile(join(project, "note.txt"), "burst-1")
  await writeFile(join(project, "note.txt"), "burst-2")
  await writeFile(join(project, "note.txt"), "burst-3")
  await new Promise(resolve => setTimeout(resolve, 900))
  const bursts = (await events()).filter(event => event.path === "note.txt" && event.kind === undefined)
  const fileChanges = bursts.filter(event => event.type === "workspace.file_changed")
  assert.ok(fileChanges.length >= 1 && fileChanges.length <= 2, "file_changed should be coalesced, got " + fileChanges.length)
})

test("P1 UI autosave, conflict resolution and recovery draft prompt", { timeout: 120000 }, async t => {
  const { home, start } = await desktop(t, "documents-ui-p1")
  const project = join(home, "project")
  await mkdir(project)
  await writeFile(join(project, "note.txt"), "hello")
  const first = await start(project)
  let page = first.page
  try {
    await page.getByLabel("工作空间").click()
    await page.locator(".tree").getByText("note.txt", { exact: true }).first().click()
    const preview = page.locator(".preview-body")
    await preview.locator(".cm-content").waitFor()
    await page.getByRole("button", { name: "编辑", exact: true }).click()
    await preview.locator(".cm-content").waitFor()
    await preview.locator(".cm-content").click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("自动保存一次")
    await waitForNode(async () => (await readFile(join(project, "note.txt"), "utf8")) === "自动保存一次", 4000)
    const settled = await stat(join(project, "note.txt"))
    await new Promise(resolve => setTimeout(resolve, 700))
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "自动保存一次")
    assert.equal((await stat(join(project, "note.txt"))).mtimeMs, settled.mtimeMs, "debounced autosave writes once")
    assert.equal(await page.locator(".conflict-bar").count(), 0, "self autosave must not raise a conflict")

    // Local dirty edits + external write: autosave pauses and the conflict bar appears.
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("本地草稿")
    await writeFile(join(project, "note.txt"), "外部版本")
    await page.locator(".conflict-bar").getByText("文件已被其他程序修改").waitFor({ timeout: 6000 })
    assert.match(await preview.innerText(), /本地草稿/)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "外部版本")
    await page.keyboard.insertText(" 续写")
    await new Promise(resolve => setTimeout(resolve, 1000))
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "外部版本", "autosave stays paused during conflict")
    assert.match(await preview.innerText(), /本地草稿 续写/)

    // Overwrite backups the external version and writes the draft.
    page.once("dialog", dialog => dialog.accept())
    await page.getByRole("button", { name: "覆盖磁盘", exact: true }).click()
    await waitForNode(async () => (await readFile(join(project, "note.txt"), "utf8")) === "本地草稿 续写", 4000)
    await page.locator(".conflict-bar").waitFor({ state: "detached" })
    const backup = (await readdir(project)).find(name => /^note\.conflict-\d{8}-\d{6}\.txt$/.test(name))
    assert.ok(backup, "overwrite creates a conflict backup")
    assert.equal(await readFile(join(project, backup), "utf8"), "外部版本")

    // Reload discards the draft after confirmation and shows the disk version.
    await preview.locator(".cm-content").click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("再次草稿")
    await writeFile(join(project, "note.txt"), "外部二")
    await page.locator(".conflict-bar").getByText("文件已被其他程序修改").waitFor({ timeout: 6000 })
    page.once("dialog", dialog => dialog.accept())
    await page.locator(".conflict-bar").getByRole("button", { name: "重新加载", exact: true }).click()
    await waitForNode(async () => /外部二/.test(await preview.innerText()), 4000)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "外部二")
    await page.getByRole("button", { name: "取消", exact: true }).click()
    await page.getByRole("button", { name: "编辑", exact: true }).waitFor({ timeout: 4000 })

    // Staying dirty and leaving the app persists a draft; restart prompts instead of replaying.
    await page.getByRole("button", { name: "编辑", exact: true }).click()
    await preview.locator(".cm-content").click()
    await page.keyboard.press("ControlOrMeta+a")
    await page.keyboard.insertText("恢复草稿内容")
    const draftsRoot = join(home, ".harness", "document-drafts")
    const draftPath = await waitForNode(async () => {
      const dirs = await readdir(draftsRoot, { withFileTypes: true }).catch(() => [])
      for (const dir of dirs) {
        if (!dir.isDirectory()) continue
        const files = await readdir(join(draftsRoot, dir.name)).catch(() => [])
        const match = files.find(file => file.endsWith(".draft"))
        if (match) return join(draftsRoot, dir.name, match)
      }
      return null
    }, 4000)
    assert.equal((await stat(draftPath)).mode & 0o777, 0o600)
    await first.app.evaluate(({ app }) => app.exit(0))
    await new Promise(resolve => setTimeout(resolve, 500))
    await writeFile(join(project, "note.txt"), "关机期间外部改动")

    const second = await start(project)
    page = second.page
    await page.getByLabel("工作空间").click()
    await page.locator(".ws-tabs").getByText("预览").click()
    await page.getByText(/发现 1 份未保存的草稿/).waitFor({ timeout: 8000 })
    assert.match(await page.locator(".draft-banner").innerText(), /磁盘已变化/)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "关机期间外部改动")
    await page.getByRole("button", { name: "恢复草稿", exact: true }).click()
    await page.locator(".conflict-bar").getByText("文件已被其他程序修改").waitFor({ timeout: 6000 })
    assert.match(await page.locator(".preview-body").innerText(), /恢复草稿内容/)
    assert.equal(await readFile(join(project, "note.txt"), "utf8"), "关机期间外部改动", "restore does not replay silently")
    page.once("dialog", dialog => dialog.accept())
    await page.getByRole("button", { name: "覆盖磁盘", exact: true }).click()
    await waitForNode(async () => (await readFile(join(project, "note.txt"), "utf8")) === "恢复草稿内容", 4000)
    const backup2 = (await readdir(project)).filter(name => /^note\.conflict-\d{8}-\d{6}\.txt$/.test(name))
    assert.ok(backup2.length >= 2)
  } catch (error) {
    console.error("P1 UI test failed:", error)
    console.error((await page.locator("body").innerText().catch(() => "")).slice(-1200))
    throw error
  }
})

test("P1 Office autosave writes block edits once after the debounce", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "documents-office-autosave")
  const project = join(home, "project")
  await mkdir(project)
  execFileSync("python3", ["-c", `
import zipfile
with zipfile.ZipFile("test.docx", "w") as z:
    z.writestr("word/document.xml", '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>')
`], { cwd: project })
  const { page } = await start(project)
  await page.getByLabel("工作空间").click()
  await page.locator(".tree").getByText("test.docx", { exact: true }).first().click()
  await page.getByRole("button", { name: "编辑", exact: true }).click()
  const field = page.locator(".docx-prosemirror")
  await field.waitFor({ timeout: 20000 })
  await field.click()
  await page.keyboard.press("End")
  await page.keyboard.type(" 自动保存 Office")
  const xml = () => execFileSync("python3", ["-c", `
import zipfile, sys
with zipfile.ZipFile("test.docx") as z:
    sys.stdout.write(z.read("word/document.xml").decode())
`], { cwd: project }).toString()
  await waitForNode(async () => xml().includes("自动保存 Office"), 6000)
  const settled = await stat(join(project, "test.docx"))
  await new Promise(resolve => setTimeout(resolve, 900))
  assert.equal((await stat(join(project, "test.docx"))).mtimeMs, settled.mtimeMs, "office autosave writes once")
  assert.equal(await page.locator(".conflict-bar").count(), 0)
})


test("P4a semantic Office ops: xlsx set_formula/set_cell, docx paragraphs/run format, pptx shape text", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "documents-semantic")
  const project = join(home, "project")
  await mkdir(project)
  execFileSync("python3", ["-c", `
import zipfile
with zipfile.ZipFile("book.xlsx", "w") as z:
    z.writestr("xl/workbook.xml", '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="1"/></workbook>')
    z.writestr("xl/_rels/workbook.xml.rels", '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>')
    z.writestr("xl/worksheets/sheet1.xml", '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C1"/><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1" t="str"><f>1+1</f><v>2</v></c><c r="C1"><v>3</v></c></row></sheetData></worksheet>')
    z.writestr("xl/styles.xml", "<style>keep</style>")
with zipfile.ZipFile("doc.docx", "w") as z:
    z.writestr("word/document.xml", '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p><w:sectPr/></w:body></w:document>')
with zipfile.ZipFile("deck.pptx", "w") as z:
    z.writestr("ppt/slides/slide1.xml", '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US"/><a:t>Old</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>')
`], { cwd: project })
  const { page } = await start(project)
  await page.waitForFunction(async () => {
    try { return (await fetch("/api/info", { headers: { "X-Harness": "1" } })).ok } catch { return false }
  }, null, { timeout: 15000 })
  const workspaceId = await page.evaluate(async () => (await (await fetch("/api/info", { headers: { "X-Harness": "1" } })).json()).workspace_id)
  const call = (method, suffix, body) => page.evaluate(async ({ method, suffix, body, workspaceId }) => {
    const response = await fetch("/api/workspaces/" + workspaceId + "/" + suffix, {
      method, headers: { "X-Harness": "1", "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    let parsed
    try { parsed = await response.json() } catch { parsed = undefined }
    return { status: response.status, body: parsed }
  }, { method, suffix, body, workspaceId })

  // XLSX: batch set_cell + set_formula, atomic multi-op, save.
  const book = await call("GET", "documents?path=book.xlsx")
  assert.equal(book.status, 200, JSON.stringify(book.body))
  const xlsxOps = await call("POST", "documents/" + book.body.doc_id + "/ops", {
    ops: [
      { op_id: "x1", base_revision: book.body.view_revision, kind: "set_cell", sheet: "Data", cell: "A1", value: 10 },
      { op_id: "x2", base_revision: "", kind: "set_formula", sheet: "Data", cell: "B1", formula: "SUM(A1,C1)" },
    ],
  })
  assert.equal(xlsxOps.status, 200, JSON.stringify(xlsxOps.body))
  assert.equal(xlsxOps.body.blocks[1].text, "=SUM(A1,C1)")
  assert.equal((await call("POST", "documents/" + book.body.doc_id + "/save", {})).status, 200)

  // DOCX: insert paragraph, format its run, delete the original paragraph.
  const doc = await call("GET", "documents?path=doc.docx")
  assert.equal(doc.status, 200, JSON.stringify(doc.body))
  const originalId = doc.body.blocks[0].block_id
  assert.ok(originalId, JSON.stringify(doc.body.blocks))
  const inserted = await call("POST", "documents/" + doc.body.doc_id + "/ops", {
    ops: [{
      op_id: "d1", base_revision: doc.body.view_revision, kind: "insert_paragraph",
      after_block_id: originalId, text: "New & <para>\nline2", style: "Heading1",
    }],
  })
  assert.equal(inserted.status, 200, JSON.stringify(inserted.body))
  const newId = inserted.body.blocks[1].block_id
  assert.ok(newId)
  const formatted = await call("POST", "documents/" + doc.body.doc_id + "/ops", {
    ops: [{ op_id: "d2", base_revision: inserted.body.view_revision, kind: "set_run_format", block_id: newId, bold: true, color: "FF0000" }],
  })
  assert.equal(formatted.status, 200, JSON.stringify(formatted.body))
  const deleted = await call("POST", "documents/" + doc.body.doc_id + "/ops", {
    ops: [{ op_id: "d3", base_revision: formatted.body.view_revision, kind: "delete_paragraph", block_id: originalId }],
  })
  assert.equal(deleted.status, 200, JSON.stringify(deleted.body))
  assert.equal((await call("POST", "documents/" + doc.body.doc_id + "/save", {})).status, 200)

  // PPTX: replace shape text via shape name.
  const deck = await call("GET", "documents?path=deck.pptx")
  assert.equal(deck.status, 200, JSON.stringify(deck.body))
  assert.equal(deck.body.blocks[0].shape, "Title 1")
  const shapeOps = await call("POST", "documents/" + deck.body.doc_id + "/ops", {
    ops: [{ op_id: "p1", base_revision: deck.body.view_revision, kind: "set_shape_text", slide: 1, shape: "Title 1", text: "Slide & text\nSecond" }],
  })
  assert.equal(shapeOps.status, 200, JSON.stringify(shapeOps.body))
  assert.equal((await call("POST", "documents/" + deck.body.doc_id + "/save", {})).status, 200)

  // Verify saved files with python zipfile + ElementTree well-formedness.
  const inspected = JSON.parse(execFileSync("python3", ["-c", `
import json, zipfile, xml.etree.ElementTree as ET
out = {}
for name in ["book.xlsx", "doc.docx", "deck.pptx"]:
    with zipfile.ZipFile(name) as z:
        parts = {}
        for part in z.namelist():
            raw = z.read(part)
            if part.endswith(".xml") or part.endswith(".rels"):
                ET.fromstring(raw)
                parts[part] = raw.decode()
        out[name] = parts
print(json.dumps(out))
`], { cwd: project }).toString())
  const sheet = inspected["book.xlsx"]["xl/worksheets/sheet1.xml"]
  assert.ok(sheet.includes('<c r="A1"><v>10</v></c>'), sheet)
  assert.ok(sheet.includes('<c r="B1"><f>SUM(A1,C1)</f></c>'), sheet)
  assert.ok(!sheet.includes("<v>2</v>"), sheet)
  assert.ok(inspected["book.xlsx"]["xl/workbook.xml"].includes('fullCalcOnLoad="1"'))
  assert.equal(inspected["book.xlsx"]["xl/styles.xml"], "<style>keep</style>")
  const document = inspected["doc.docx"]["word/document.xml"]
  assert.ok(document.includes('w:val="Heading1"'), document)
  assert.ok(document.includes("New &amp; &lt;para&gt;"), document)
  assert.ok(document.includes("<w:br/>"), document)
  assert.ok(document.includes("<w:b/>"), document)
  assert.ok(document.includes('w:val="FF0000"'), document)
  assert.ok(document.includes("sectPr"), document)
  assert.ok(!document.includes(">old<"), document)
  const slide = inspected["deck.pptx"]["ppt/slides/slide1.xml"]
  assert.ok(slide.includes("Slide &amp; text"), slide)
  assert.ok(slide.includes("Second"), slide)
  assert.ok(slide.includes('algn="ctr"'), slide)
  assert.equal(slide.split("<a:p>").length - 1 + slide.split("<a:p ").length - 1, 2, slide)
})

test("P1 controlled document transactions over HTTP and restricted GenOffice engine", { timeout: 120000 }, async () => {
  const { spawn } = await import("node:child_process")
  const { createInterface } = await import("node:readline")
  const { mkdtemp, rm } = await import("node:fs/promises")
  const { tmpdir } = await import("node:os")
  const { resolve } = await import("node:path")
  const slides = createRequire(import.meta.url)("../crates/core/src/tools/office_author/kit/harness_office/slides.cjs")
  const home = await mkdtemp(join(tmpdir(), "harness-p1-txn-"))
  const project = join(home, "project")
  await mkdir(project)
  const title = (text, y = 60) => ({
    type: "text", x: 80, y, w: 920, h: 104,
    paragraphs: [{ runs: [{ text, font: "PingFang SC", sizePt: 36, color: "#123443" }] }],
  })
  // Everything lives on one slide with unique text so a stale selection is
  // unambiguous (P2 diagnoses/locates by shape_id + creation_id on a page).
  const built = await slides.createDeck({ pages: [{ background: "#FFFFFF", elements: [title("青禾图书馆"), title("副标题", 300)] }] })
  await writeFile(join(project, "deck.pptx"), built.bytes)
  const env = { ...process.env, HOME: home, PATH: process.env.PATH }
  delete env.HARNESS_DESKTOP_PARENT_PID
  const child = spawn(resolve("target/debug/harness"), ["--desktop"], { cwd: project, env, stdio: ["ignore", "pipe", "inherit"] })
  const exited = new Promise(done => child.on("exit", done))
  try {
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

    // Inspect works before a session is opened and exposes capabilities + read-only reason.
    const inspect = await call("GET", "documents/inspect?path=deck.pptx")
    assert.equal(inspect.status, 200, JSON.stringify(inspect.body))
    assert.equal(inspect.body.backend, "rust")
    assert.ok(inspect.body.capabilities.allowed_ops.includes("set_text"))
    assert.ok(inspect.body.capabilities.unsupported_ops.some(item => item.op === "set_cell"))
    assert.equal(inspect.body.read_only, false)
    const readonly = await call("GET", "documents/inspect?path=macro.pptm")
    assert.equal(readonly.status, 200, JSON.stringify(readonly.body))
    assert.equal(readonly.body.read_only, true)
    assert.equal(readonly.body.read_only_reason.code, "unsupported_format")

    const opened = await call("GET", "documents?path=deck.pptx")
    assert.equal(opened.status, 200, JSON.stringify(opened.body))
    const docId = opened.body.doc_id
    const base = opened.body.view_revision
    const block = opened.body.blocks[0]
    assert.ok(Number.isInteger(block.shape_id))

    // Unsupported action is rejected explicitly against the capability table.
    const unsupported = await call("POST", `documents/${docId}/ops`, {
      ops: [{ op_id: "bad-cell", base_revision: base, kind: "set_cell", sheet: "Data", cell: "A1", value: "x" }],
    })
    assert.equal(unsupported.status, 400, JSON.stringify(unsupported.body))
    assert.equal(unsupported.body.code, "unsupported")

    // Prepare -> commit -> idempotent replay -> undo -> save -> reopen.
    const agentActor = { type: "agent", task: 1, turn: "t1" }
    const prepared = await call("POST", `documents/${docId}/prepare`, {
      source: "agent", base_revision: base,
      ops: [{ op_id: "ai-1", base_revision: base, actor: agentActor, kind: "set_shape_text", slide: 1, shape: block.shape, shape_id: block.shape_id, text: "AI 标题" }],
    })
    assert.equal(prepared.status, 200, JSON.stringify(prepared.body))
    assert.equal(prepared.body.candidate.op_id, "ai-1")
    assert.deepEqual(prepared.body.candidate.diff.parts.map(part => part.part), ["ppt/slides/slide1.xml"])
    assert.equal(prepared.body.candidate.affected[0].before, "青禾图书馆")
    assert.equal(prepared.body.candidate.affected[0].after, "AI 标题")
    const committed = await call("POST", `documents/${docId}/commit`, { op_id: "ai-1" })
    assert.equal(committed.status, 200, JSON.stringify(committed.body))
    assert.equal(committed.body.replayed, false)
    assert.equal(committed.body.snapshot.blocks[0].text, "AI 标题")
    const afterCommit = committed.body.snapshot.view_revision
    const replay = await call("POST", `documents/${docId}/commit`, { op_id: "ai-1" })
    assert.equal(replay.status, 200, JSON.stringify(replay.body))
    assert.equal(replay.body.replayed, true)
    assert.equal(replay.body.snapshot.view_revision, afterCommit)

    // A stale candidate (different base_revision) is rejected without touching the view.
    const stale = await call("POST", `documents/${docId}/prepare`, {
      base_revision: base,
      ops: [{ op_id: "stale-1", base_revision: base, kind: "set_shape_text", slide: 1, shape: block.shape, shape_id: block.shape_id, text: "过期" }],
    })
    assert.equal(stale.status, 409, JSON.stringify(stale.body))
    assert.equal(stale.body.code, "revision_mismatch")
    assert.equal((await call("POST", `documents/${docId}/inspect`, {})).body.view_revision, afterCommit)

    // Undo only reverts the AI version.
    const undone = await call("POST", `documents/${docId}/undo`, {})
    assert.equal(undone.status, 200, JSON.stringify(undone.body))
    assert.equal(undone.body.snapshot.blocks[0].text, "青禾图书馆")
    assert.equal(undone.body.result.source, "undo")
    assert.equal((await call("POST", `documents/${docId}/undo`, {})).status, 400, "nothing left to undo")
    assert.equal((await call("POST", `documents/${docId}/save`, {})).status, 200)
    assert.equal((await call("POST", `documents/${docId}/close`, {})).status, 200)

    // Reopen from disk: the undo result is what was saved.
    const reopened = await call("GET", "documents?path=deck.pptx")
    assert.equal(reopened.body.blocks[0].text, "青禾图书馆")

    // Restricted Node engine on a fresh session: set_text through GenOffice
    // dryRun/precheck + atomic + savePptx + reopen verification.
    const nodeDoc = reopened.body.doc_id
    const backend = await call("POST", `documents/${nodeDoc}/backend`, { backend: "node" })
    assert.equal(backend.status, 200, JSON.stringify(backend.body))
    const nodeInspect = await call("POST", `documents/${nodeDoc}/inspect`, {})
    assert.equal(nodeInspect.body.backend, "node")
    assert.deepEqual(nodeInspect.body.capabilities.allowed_ops, [
      "set_text", "set_transform", "set_font", "reorder_element", "add_element",
      "duplicate_slide", "delete_slide", "add_blank_slide", "move_slide",
    ])
    assert.equal(nodeInspect.body.engine.available, true, JSON.stringify(nodeInspect.body.engine))

    // A Node session refuses the legacy /ops path and unsupported actions.
    const legacyNode = await call("POST", `documents/${nodeDoc}/ops`, {
      ops: [{ op_id: "legacy-node", base_revision: reopened.body.view_revision, kind: "set_shape_text", slide: 1, shape: block.shape, shape_id: block.shape_id, text: "legacy" }],
    })
    assert.equal(legacyNode.status, 400, JSON.stringify(legacyNode.body))
    assert.equal(legacyNode.body.code, "unsupported")

    const nodeBase = reopened.body.view_revision
    const selection = { unit: "shape", slide: 1, shape: block.shape, shape_id: block.shape_id }
    const outOfRange = await call("POST", `documents/${nodeDoc}/prepare`, {
      source: "agent", base_revision: nodeBase, selection, expected_digest: "not-the-current-text", allowed_ops: ["set_text"],
      actions: [{ op: "set_text", text: "越界", op_id: "node-bad" }],
    })
    assert.equal(outOfRange.status, 400, JSON.stringify(outOfRange.body))
    assert.equal(outOfRange.body.code, "scope_out_of_range")
    assert.equal((await call("POST", `documents/${nodeDoc}/inspect`, {})).body.pending.length, 0)

    const nodePrepared = await call("POST", `documents/${nodeDoc}/prepare`, {
      source: "agent", base_revision: nodeBase, selection, expected_digest: reopened.body.blocks[0].text, allowed_ops: ["set_text"],
      actions: [{ op: "set_text", text: "Node 标题", op_id: "node-1" }],
    })
    assert.equal(nodePrepared.status, 200, JSON.stringify(nodePrepared.body))
    assert.equal(nodePrepared.body.candidate.backend, "node")
    assert.equal(nodePrepared.body.candidate.affected[0].before, "青禾图书馆")
    assert.equal(nodePrepared.body.candidate.affected[0].after, "Node 标题")
    // The generated candidate touches only slide1.xml.
    assert.deepEqual(nodePrepared.body.candidate.diff.parts.map(part => part.part), ["ppt/slides/slide1.xml"])
    const nodeCommit = await call("POST", `documents/${nodeDoc}/commit`, { op_id: "node-1" })
    assert.equal(nodeCommit.status, 200, JSON.stringify(nodeCommit.body))
    assert.equal(nodeCommit.body.snapshot.blocks[0].text, "Node 标题")
    assert.equal(nodeCommit.body.snapshot.blocks[1].text, "副标题")
    // Rejecting an unknown candidate is harmless; saving writes verified bytes to disk.
    assert.equal((await call("POST", `documents/${nodeDoc}/reject`, { op_id: "missing" })).status, 200)
    const nodeSaved = await call("POST", `documents/${nodeDoc}/save`, {})
    assert.equal(nodeSaved.status, 200, JSON.stringify(nodeSaved.body))
    const pages = await slides.preview(await readFile(join(project, "deck.pptx")))
    assert.deepEqual(pages[0].nodes.map(node => node.layout?.text ?? node.runs.map(r => r.text).join("")), ["Node 标题", "副标题"])
  } finally {
    child.kill("SIGINT")
    await exited
    await rm(home, { recursive: true, force: true }).catch(() => {})
  }
})

