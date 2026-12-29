import assert from "node:assert/strict"
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, serve, respond } from "./support/desktop.mjs"
import { makeTempDir } from "./support/temp.mjs"

function toolUse(res, index, name, input) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "d" + index, name, input: {} } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 100, output_tokens: 10 } })
  emit({ type: "message_stop" })
  res.end()
}

function resultsIn(message) {
  return message.messages
    .flatMap(entry => (Array.isArray(entry.content) ? entry.content : []))
    .filter(block => block.type === "tool_result")
    .map(block => ({ value: block.content, isError: block.is_error === true }))
}

function parseResult(result) {
  return JSON.parse(String(result.value))
}

test("agent doc_* tools share sessions, guard direct writes, record actor and feed changes/diff", { timeout: 120000 }, async t => {
  const homeRoot = await makeTempDir(t, "agent-documents-config-")

  let docId
  let viewRevision
  let appliedRevision

  const gatewayUrl = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (!message.tools?.length) return respond(res, "文档协同")
    const results = resultsIn(message)

    if (results.length === 0) {
      const names = message.tools.map(tool => tool.name)
      for (const name of ["doc_open", "doc_list", "doc_read", "doc_apply", "doc_save", "doc_save_as", "doc_reload"]) {
        assert.ok(names.includes(name), `missing ${name}: ${names}`)
      }
      assert.ok(!names.includes("doc_discard"))
      assert.ok(!names.includes("doc_resolve"))
      return toolUse(res, 1, "doc_open", { path: "note.txt" })
    }
    if (results.length === 1) {
      assert.equal(results[0].isError, false, String(results[0].value))
      const opened = parseResult(results[0])
      docId = opened.doc_id
      viewRevision = opened.view_revision
      assert.equal(opened.format, "text")
      assert.match(opened.text_preview, /hello/)
      return toolUse(res, 2, "write", { path: "note.txt", content: "direct write" })
    }
    if (results.length === 2) {
      assert.equal(results[1].isError, true, String(results[1].value))
      assert.match(String(results[1].value), /doc_read|doc_apply|document session/)
      return toolUse(res, 3, "edit", { path: "note.txt", old_string: "hello", new_string: "nope" })
    }
    if (results.length === 3) {
      assert.equal(results[2].isError, true, String(results[2].value))
      assert.match(String(results[2].value), /doc_/)
      return toolUse(res, 4, "office", { action: "run", runtime: "python", code: "print('x')", output_path: "note.txt" })
    }
    if (results.length === 4) {
      assert.equal(results[3].isError, true, String(results[3].value))
      assert.match(String(results[3].value), /doc_/)
      return toolUse(res, 5, "office", { action: "pack", input_dir: ".", output_path: "note.txt" })
    }
    if (results.length === 5) {
      assert.equal(results[4].isError, true, String(results[4].value))
      assert.match(String(results[4].value), /doc_/)
      return toolUse(res, 6, "doc_apply", {
        doc_id: docId,
        base_revision: viewRevision,
        ops: [{ op_id: "agent-op-1", kind: "replace_text", text: "agent text" }],
      })
    }
    if (results.length === 6) {
      assert.equal(results[5].isError, false, String(results[5].value))
      const applied = parseResult(results[5])
      assert.equal(applied.dirty, true)
      assert.equal(applied.staged_ops, 1)
      appliedRevision = applied.view_revision
      assert.notEqual(appliedRevision, viewRevision)
      return toolUse(res, 7, "doc_read", { doc_id: docId })
    }
    if (results.length === 7) {
      assert.equal(results[6].isError, false, String(results[6].value))
      const read = parseResult(results[6])
      assert.equal(read.text, "agent text")
      const op = read.staged_ops_detail[0]
      assert.equal(op.actor.type, "agent")
      assert.equal(typeof op.actor.task, "number")
      assert.ok(op.actor.turn)
      assert.ok(op.timestamp > 0)
      // Replaying the same op_id is idempotent.
      return toolUse(res, 8, "doc_apply", {
        doc_id: docId,
        base_revision: viewRevision,
        ops: [{ op_id: "agent-op-1", kind: "replace_text", text: "ignored" }],
      })
    }
    if (results.length === 8) {
      assert.equal(results[7].isError, false, String(results[7].value))
      assert.equal(parseResult(results[7]).view_revision, appliedRevision)
      return toolUse(res, 9, "doc_save", { doc_id: docId })
    }
    if (results.length === 9) {
      assert.equal(results[8].isError, false, String(results[8].value))
      const saved = parseResult(results[8])
      assert.equal(saved.dirty, false)
      return toolUse(res, 10, "doc_save_as", { doc_id: docId, path: "existing.txt" })
    }
    if (results.length === 10) {
      assert.equal(results[9].isError, true, String(results[9].value))
      assert.equal(parseResult(results[9]).code, "exists")
      return toolUse(res, 11, "doc_save_as", { doc_id: docId, path: "copy.txt" })
    }
    if (results.length === 11) {
      assert.equal(results[10].isError, false, String(results[10].value))
      const copy = parseResult(results[10])
      assert.equal(copy.path, "copy.txt")
      assert.notEqual(copy.doc_id, docId)
      return toolUse(res, 12, "doc_list", {})
    }
    if (results.length === 12) {
      assert.equal(results[11].isError, false, String(results[11].value))
      const docs = parseResult(results[11]).documents
      assert.deepEqual(docs.map(doc => doc.path), ["copy.txt"])
      return respond(res, "文档协同完成")
    }
    return respond(res, "文档协同完成")
  })

  const settings = {
    model: "local/test",
    code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: gatewayUrl, api_key: "fixture-only", models: { test: {} } } },
    desktop: { tool_mode: "full", full_access: true, subagents: false },
  }
  const { home, start } = await desktop(t, "agent-documents", homeRoot)
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(home, ".harness", "settings.json"), JSON.stringify(settings))
  const project = join(home, "project")
  await mkdir(project)
  await writeFile(join(project, "note.txt"), "hello")
  await writeFile(join(project, "existing.txt"), "keep")

  const { page } = await start(project)
  await page.getByText("今天想完成什么？").waitFor()
  await page.locator(".composer textarea").fill("文档协同测试")
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".answer").getByText("文档协同完成", { exact: true }).first().waitFor({ timeout: 60000 })
  await page.getByLabel("发送", { exact: true }).waitFor()

  assert.equal(await readFile(join(project, "note.txt"), "utf8"), "agent text")
  assert.equal(await readFile(join(project, "existing.txt"), "utf8"), "keep")
  assert.equal(await readFile(join(project, "copy.txt"), "utf8"), "agent text")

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

  const changes = await call("GET", "changes")
  assert.equal(changes.status, 200, JSON.stringify(changes.body))
  assert.equal(changes.body.tracked["note.txt"], "editor")
  assert.equal(changes.body.tracked["copy.txt"], "editor")
  const diff = await call("GET", "files/diff?path=note.txt")
  assert.equal(diff.status, 200, JSON.stringify(diff.body))
  assert.match(diff.body.diff, /-hello/)
  assert.match(diff.body.diff, /\+agent text/)

  const listed = await call("GET", "documents")
  assert.equal(listed.status, 200)
  const copy = listed.body.find(doc => doc.path === "copy.txt")
  assert.ok(copy, JSON.stringify(listed.body))
  const closed = await call("POST", `documents/${copy.doc_id}/close`, {})
  assert.equal(closed.status, 200, JSON.stringify(closed.body))
  assert.equal((await call("GET", "documents")).body.length, 0)
})
