// Model-request consistency across the legacy snapshot and the incremental
// per-message subagent persistence. A real scripted conversation supplies the
// saved data; one copy is exported to the legacy `subagent_messages` table
// (with a compacted history), the other is kept in the new
// `subagent_message_items` format. Resuming each copy and continuing the
// subagent must produce the same model request (system, tools, messages,
// reasoning, tool calls/results, media and compaction context).
import assert from "node:assert/strict"
import { copyFile, mkdir, readdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { DatabaseSync } from "node:sqlite"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond, serve } from "./support/desktop.mjs"
import { backend, call } from "./support/runtime.mjs"
import { makeTempDir, removeTempDir } from "./support/temp.mjs"

const PIXEL_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/p9sAAAAASUVORK5CYII="
const OTHER_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const SUMMARY_PREFIX =
  "This conversation was compacted to fit the context window. The summary below was written by the model that did the work so far, and replaces the earlier turns; the user's messages from them are above. Build on the work already done and avoid repeating it."
const SUMMARY = `${SUMMARY_PREFIX}\n\n<summary>\ncondensed history for the consistency check\n</summary>`

function settings(baseUrl) {
  return JSON.stringify({
    model: "local/test",
    code_mode: false,
    providers: { local: { protocol: "anthropic", base_url: baseUrl, api_key: "fixture-only", models: { test: {} } } },
    shell: { snapshot: false },
    desktop: { full_access: true, subagents: true },
  })
}

function begin(res) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  return event => res.write("data: " + JSON.stringify(event) + "\n\n")
}

function thinkingRead(res, id, thinking, signature, filePath) {
  const emit = begin(res)
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "content_block_start", index: 1, content_block: { type: "tool_use", id, name: "read", input: {} } })
  emit({ type: "content_block_delta", index: 1, delta: { type: "input_json_delta", partial_json: JSON.stringify({ file_path: filePath }) } })
  emit({ type: "content_block_stop", index: 1 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 10, output_tokens: 1 } })
  emit({ type: "message_stop" })
  res.end()
}

function collectMediaDigests(value, out = new Set()) {
  if (Array.isArray(value)) {
    for (const item of value) collectMediaDigests(item, out)
  } else if (value && typeof value === "object") {
    const keys = Object.keys(value)
    if (keys.length === 1 && keys[0] === "harness_media" && typeof value.harness_media === "string") {
      out.add(value.harness_media)
      return out
    }
    for (const item of Object.values(value)) collectMediaDigests(item, out)
  }
  return out
}

async function waitIdle(host, id, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    const task = await host.api("tasks/" + id)
    if (["idle", "error", "cancelled"].includes(task.status)) return task
    await delay(40)
  }
  throw new Error("task did not become idle")
}

function convertToLegacy(db, sessionId, position) {
  const items = db.prepare(
    "SELECT message_position, body FROM subagent_message_items WHERE session_id=? AND subagent_position=? ORDER BY message_position",
  ).all(sessionId, position)
  assert.ok(items.length >= 6, "fixture saved enough subagent messages")
  items.forEach((item, index) => assert.equal(Number(item.message_position), index))
  const messages = items.map(item => JSON.parse(item.body))
  // Archive the first round behind a compacted summary while keeping the
  // second round (reasoning, tool call/result, image) in the active context.
  messages.splice(3, 0, {
    role: "user",
    content: [{ type: "text", text: SUMMARY }],
  })
  const body = "[" + messages.map(message => JSON.stringify(message)).join(",") + "]"
  const digests = db.prepare(
    "SELECT DISTINCT digest FROM subagent_message_media WHERE session_id=? AND subagent_position=?",
  ).all(sessionId, position).map(row => row.digest)
  for (const digest of digests) {
    db.prepare("INSERT OR IGNORE INTO session_media_links(session_id,kind,position,digest) VALUES (?,?,?,?)")
      .run(sessionId, "child", position, digest)
  }
  db.prepare("INSERT INTO subagent_messages(session_id,position,body) VALUES (?,?,?)")
    .run(sessionId, position, body)
  db.prepare("DELETE FROM subagent_message_state WHERE session_id=? AND position=?").run(sessionId, position)
  db.prepare("DELETE FROM subagent_message_items WHERE session_id=? AND subagent_position=?").run(sessionId, position)
}

function convertToItems(db, sessionId, position) {
  const legacy = db.prepare(
    "SELECT body FROM subagent_messages WHERE session_id=? AND position=?",
  ).get(sessionId, position)
  const messages = JSON.parse(legacy.body)
  messages.forEach((message, index) => {
    db.prepare("INSERT INTO subagent_message_items(session_id,subagent_position,message_position,body) VALUES (?,?,?,?)")
      .run(sessionId, position, index, JSON.stringify(message))
    for (const digest of collectMediaDigests(message)) {
      db.prepare("INSERT OR IGNORE INTO subagent_message_media(session_id,subagent_position,message_position,digest) VALUES (?,?,?,?)")
        .run(sessionId, position, index, digest)
    }
  })
  db.prepare("INSERT INTO subagent_message_state(session_id,position,version,messages,generation) VALUES (?,?,2,?,3)")
    .run(sessionId, position, messages.length)
  db.prepare("DELETE FROM subagent_messages WHERE session_id=? AND position=?").run(sessionId, position)
}

async function copyDatabase(sourceHome, targetHome) {
  await mkdir(join(targetHome, ".harness"), { recursive: true })
  const dir = join(sourceHome, ".harness")
  for (const name of await readdir(dir)) {
    if (!name.startsWith("data.db")) continue
    await copyFile(join(dir, name), join(targetHome, ".harness", name))
  }
}

function restoreMedia(value, payloads) {
  if (Array.isArray(value)) return value.map(item => restoreMedia(item, payloads))
  if (value && typeof value === "object") {
    const keys = Object.keys(value)
    if (keys.length === 1 && keys[0] === "harness_media") return payloads.get(value.harness_media) ?? value
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, restoreMedia(item, payloads)]))
  }
  return value
}

// Puts a subagent's transcript back the way a client that predates the
// per-entry table saved it: inline in the record, with its images inline.
function convertTranscriptToLegacy(db, sessionId, position) {
  const items = db.prepare(
    "SELECT entry_position, body FROM subagent_transcript_items WHERE session_id=? AND subagent_position=? ORDER BY entry_position",
  ).all(sessionId, position)
  assert.ok(items.length >= 3, "the fixture saved a transcript")
  items.forEach((item, index) => assert.equal(Number(item.entry_position), index))
  const payloads = new Map(
    db.prepare("SELECT digest, payload FROM session_media WHERE session_id=?").all(sessionId)
      .map(row => [row.digest, row.payload]),
  )
  const entries = items.map(item => restoreMedia(JSON.parse(item.body), payloads))
  const record = JSON.parse(
    db.prepare("SELECT body FROM subagents WHERE session_id=? AND position=?").get(sessionId, position).body,
  )
  record.transcript = entries
  db.prepare("UPDATE subagents SET body=? WHERE session_id=? AND position=?")
    .run(JSON.stringify(record), sessionId, position)
  db.prepare("DELETE FROM subagent_transcript_state WHERE session_id=? AND position=?").run(sessionId, position)
  db.prepare("DELETE FROM subagent_transcript_items WHERE session_id=? AND subagent_position=?").run(sessionId, position)
  assert.equal(db.prepare("SELECT COUNT(*) n FROM subagent_transcript_media WHERE session_id=?").get(sessionId).n, 0)
  return entries
}

async function continueSubagent(t, home, cwd, sessionId, subagentId, options = {}) {
  const message = options.message ?? "Continue after compaction."
  const requests = []
  let childRequest = null
  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const request = JSON.parse(raw)
    if (!request.tools?.length) return respond(res, "标题")
    requests.push(request)
    const child = !request.tools.some(tool => tool.name === "agent")
    if (child) {
      childRequest ??= request
      return respond(res, "continued child report")
    }
    const results = request.messages.flatMap(item =>
      Array.isArray(item.content) ? item.content.filter(block => block.type === "tool_result") : [])
    if (results.some(block => block.tool_use_id === "continue-agent")) {
      return respond(res, "resumed parent done")
    }
    return call(res, "continue-agent", "message_agent", {
      agent_id: subagentId,
      message,
    })
  })
  await writeFile(join(home, ".harness", "settings.json"), settings(gateway))
  const host = await backend(t, home, cwd, { cleanup: false })
  try {
    const resumed = await host.api("sessions/" + sessionId + "/resume", {})
    if (options.onResume) await options.onResume(host, resumed)
    await host.api("tasks/" + resumed.id + "/messages", { prompt: "continue parent" })
    await host.until("resumed child request", () => childRequest, 25)
    await waitIdle(host, resumed.id)
    assert.ok(childRequest, "the continued subagent issued a model request")
    return childRequest
  } finally {
    host.child.kill("SIGINT")
    await host.exited.catch(() => {})
  }
}

/// What a reopened session reports of one subagent, as its detail view reads
/// it: the record plus the transcript the store assembled.
async function describeSubagent(t, home, cwd, sessionId, subagentId) {
  const host = await backend(t, home, cwd, { cleanup: false })
  try {
    const resumed = await host.api("sessions/" + sessionId + "/resume", {})
    return await host.api("tasks/" + resumed.id + "/subagents/" + subagentId)
  } finally {
    host.child.kill("SIGINT")
    await host.exited.catch(() => {})
  }
}

test("legacy snapshot and incremental items produce the same model request after restore", { timeout: 90000 }, async t => {
  const root = await makeTempDir(t, "subagent-consistency-")
  const cwd = join(root, "workspace")
  const home = join(root, "source")
  await mkdir(cwd, { recursive: true })
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(cwd, "pixel.png"), Buffer.from(PIXEL_PNG, "base64"))
  await writeFile(join(cwd, "other.png"), Buffer.from(OTHER_PNG, "base64"))

  const generated = []
  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (!message.tools?.length) return respond(res, "标题")
    generated.push(message)
    const parent = message.tools.some(tool => tool.name === "agent")
    const assistants = message.messages.filter(item => item.role === "assistant").length
    if (parent) {
      if (assistants === 0) {
        return call(res, "spawn-1", "agent", {
          agent_type: "general-purpose",
          description: "consistency worker",
          prompt: "[CONSISTENCY] read the image twice then report",
        })
      }
      return respond(res, "parent finished")
    }
    if (assistants === 0) return thinkingRead(res, "c-img-1", "first thought", "sig-1", "pixel.png")
    if (assistants === 1) return thinkingRead(res, "c-img-2", "second thought", "sig-2", "other.png")
    return respond(res, "child report")
  })
  await writeFile(join(home, ".harness", "settings.json"), settings(gateway))

  const source = await backend(t, home, cwd, { cleanup: false })
  const task = await source.api("tasks", { prompt: "build the consistency fixture" })
  const finished = await waitIdle(source, task.id)
  assert.equal(finished.status, "idle")
  const sessionId = task.session_id
  source.child.kill("SIGINT")
  await source.exited

  const dataPath = join(home, ".harness", "data.db")
  let subagentId
  let position
  {
    const db = new DatabaseSync(dataPath)
    try {
      const record = db.prepare("SELECT position, body FROM subagents WHERE session_id=? ORDER BY position LIMIT 1").get(sessionId)
      assert.ok(record, "the fixture persisted a subagent")
      position = Number(record.position)
      subagentId = JSON.parse(record.body).id
      convertToLegacy(db, sessionId, position)
      assert.equal(db.prepare("SELECT COUNT(*) n FROM subagent_messages WHERE session_id=?").get(sessionId).n, 1)
      assert.equal(db.prepare("SELECT COUNT(*) n FROM subagent_message_items WHERE session_id=?").get(sessionId).n, 0)
    } finally {
      db.close()
    }
  }
  const homeLegacy = join(root, "legacy")
  const homeItems = join(root, "items")
  await copyDatabase(home, homeLegacy)
  await copyDatabase(home, homeItems)
  {
    const db = new DatabaseSync(join(homeItems, ".harness", "data.db"))
    try {
      convertToItems(db, sessionId, position)
      assert.equal(db.prepare("SELECT COUNT(*) n FROM subagent_messages WHERE session_id=?").get(sessionId).n, 0)
      const state = db.prepare("SELECT version, messages FROM subagent_message_state WHERE session_id=? AND position=?").get(sessionId, position)
      assert.equal(state.version, 2)
      assert.equal(db.prepare("SELECT COUNT(*) n FROM subagent_message_items WHERE session_id=?").get(sessionId).n, Number(state.messages))
    } finally {
      db.close()
    }
  }

  const legacyRequest = await continueSubagent(t, homeLegacy, cwd, sessionId, subagentId)
  const itemsRequest = await continueSubagent(t, homeItems, cwd, sessionId, subagentId)

  // Sanity-check that the request actually carries what we compare.
  const text = JSON.stringify(itemsRequest.messages)
  assert.match(text, /condensed history for the consistency check/, "compacted context present")
  assert.match(text, /second thought/, "reasoning content present")
  assert.match(text, /sig-2/, "reasoning signature present")
  assert.ok(text.includes("c-img-2"), "active tool call id present")
  assert.ok(!text.includes("c-img-1"), "archived pre-compaction tool call is not sent")
  assert.ok(text.includes(OTHER_PNG), "image base64 is restored from media")
  // Exclude timestamps (and any per-request metadata) that legitimately vary
  // between the two runs; everything else must be semantically identical.
  const scrub = value => {
    if (typeof value === "string") {
      return value.replace(/<timestamp>[^<]*<\/timestamp>/g, "<timestamp>normalized</timestamp>")
    }
    if (Array.isArray(value)) return value.map(scrub)
    if (value && typeof value === "object") {
      return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, scrub(item)]))
    }
    return value
  }
  const normalize = request => {
    const copy = structuredClone(request)
    delete copy.metadata
    delete copy.request_id
    return scrub(copy)
  }
  const legacyNormalized = normalize(legacyRequest)
  const itemsNormalized = normalize(itemsRequest)
  assert.equal(JSON.stringify(itemsNormalized.system), JSON.stringify(legacyNormalized.system), "system prompt and cache prefix match")
  assert.deepEqual(itemsNormalized.tools, legacyNormalized.tools, "tool definitions match")
  assert.deepEqual(itemsNormalized.messages, legacyNormalized.messages, "messages, tool calls/results, reasoning, media and compaction context match")
  assert.deepEqual(itemsNormalized, legacyNormalized, "complete model request matches")
  assert.ok(generated.length >= 4)
  await removeTempDir(root).catch(() => {})
})

// The transcript is stored apart from the subagent's record. A session saved
// before that remains readable as it is; its first continued save moves the
// entries to their own rows, and reopening assembles the same transcript.
test("a legacy inline transcript migrates on the first continued save and reads back the same", { timeout: 120000 }, async t => {
  const root = await makeTempDir(t, "subagent-transcript-migration-")
  const cwd = join(root, "workspace")
  const home = join(root, "source")
  await mkdir(cwd, { recursive: true })
  await mkdir(join(home, ".harness"), { recursive: true })
  await writeFile(join(cwd, "pixel.png"), Buffer.from(PIXEL_PNG, "base64"))

  const gateway = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const request = JSON.parse(raw)
    if (!request.tools?.length) return respond(res, "标题")
    const parent = request.tools.some(tool => tool.name === "agent")
    const assistants = request.messages.filter(item => item.role === "assistant").length
    if (parent) {
      if (assistants === 0) {
        return call(res, "spawn-t", "agent", {
          agent_type: "general-purpose",
          description: "transcript worker",
          prompt: "[TRANSCRIPT] read the image then report",
        })
      }
      return respond(res, "parent finished")
    }
    if (assistants === 0) return thinkingRead(res, "t-img-1", "first thought", "sig-1", "pixel.png")
    return respond(res, "child report")
  })
  await writeFile(join(home, ".harness", "settings.json"), settings(gateway))

  const source = await backend(t, home, cwd, { cleanup: false })
  const task = await source.api("tasks", { prompt: "build the transcript fixture" })
  const finished = await waitIdle(source, task.id)
  assert.equal(finished.status, "idle")
  const sessionId = task.session_id
  source.child.kill("SIGINT")
  await source.exited

  let subagentId
  let position
  let legacy
  {
    const db = new DatabaseSync(join(home, ".harness", "data.db"))
    try {
      const record = db.prepare("SELECT position, body FROM subagents WHERE session_id=? ORDER BY position LIMIT 1").get(sessionId)
      assert.ok(record, "the fixture persisted a subagent")
      position = Number(record.position)
      subagentId = JSON.parse(record.body).id
      assert.equal(JSON.parse(record.body).transcript, undefined, "the record holds no transcript of its own")
      legacy = convertTranscriptToLegacy(db, sessionId, position)
      assert.ok(JSON.stringify(legacy).includes("t-img-1"), "the transcript holds the tool call")
      assert.ok(JSON.stringify(legacy).includes(PIXEL_PNG), "and its image inline again")
    } finally {
      db.close()
    }
  }
  // A record still holding its transcript inline reads whole.
  const before = await describeSubagent(t, home, cwd, sessionId, subagentId)
  assert.deepEqual(before.transcript, legacy, "a legacy record reads exactly as it was saved")

  let seen
  await continueSubagent(t, home, cwd, sessionId, subagentId, {
    message: "Continue after legacy transcript.",
    onResume: async (host, resumed) => {
      seen = await host.api("tasks/" + resumed.id + "/subagents/" + subagentId)
    },
  })
  assert.deepEqual(seen.transcript, legacy, "resuming a legacy subagent shows its whole transcript")
  {
    const db = new DatabaseSync(join(home, ".harness", "data.db"))
    try {
      const record = JSON.parse(
        db.prepare("SELECT body FROM subagents WHERE session_id=? AND position=?").get(sessionId, position).body,
      )
      assert.equal(record.transcript, undefined, "the first save moved the transcript to its own rows")
      assert.equal(record.id, subagentId)
      const state = db.prepare(
        "SELECT version, entries FROM subagent_transcript_state WHERE session_id=? AND position=?",
      ).get(sessionId, position)
      assert.equal(Number(state.version), 2)
      const rows = db.prepare(
        "SELECT COUNT(*) n FROM subagent_transcript_items WHERE session_id=? AND subagent_position=?",
      ).get(sessionId, position)
      assert.equal(Number(rows.n), Number(state.entries), "one row per transcribed entry")
      assert.ok(Number(state.entries) >= legacy.length + 2, "the continued run appended entries")
      assert.equal(
        Number(db.prepare("SELECT COUNT(*) n FROM subagent_messages WHERE session_id=?").get(sessionId).n),
        0,
        "the legacy conversation table stays empty",
      )
    } finally {
      db.close()
    }
  }
  // Reopening assembles the transcript from the rows it was migrated to.
  const after = await describeSubagent(t, home, cwd, sessionId, subagentId)
  assert.deepEqual(after.transcript.slice(0, legacy.length), legacy, "the migrated entries are unchanged")
  assert.deepEqual(after.transcript[legacy.length], { type: "user", text: "Continue after legacy transcript." })
  assert.deepEqual(after.transcript.at(-1), { type: "text", text: "continued child report" })
  assert.equal(after.transcript.length, legacy.length + 2)
  await removeTempDir(root).catch(() => {})
})
