import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { access, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { createInterface } from "node:readline"
import { describe, test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond, serve } from "./support/desktop.mjs"

const ANNOUNCED = "<message-while-working>"

function begin(res) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  return event => res.write("data: " + JSON.stringify(event) + "\n\n")
}

function call(res, id, name, input) {
  const emit = begin(res)
  emit({ type: "message_start", message: { content: [] } })
  emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id, name, input: {} } })
  emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
  emit({ type: "content_block_stop", index: 0 })
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 10, output_tokens: 1 } })
  emit({ type: "message_stop" })
  res.end()
}

// The desktop's server with a scripted model: `steps[n]` answers the n-th request of the conversation.
async function server(t, steps) {
  const home = await mkdtemp(join(tmpdir(), "harness-steering-"))
  const cwd = join(home, "repo")
  await mkdir(cwd)
  await mkdir(join(home, ".harness"))
  const requests = []
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (!message.tools?.length) return respond(res, "标题")
    requests.push(message)
    const step = steps[requests.length - 1]
    if (step) step(res, message)
    else respond(res, "多余的请求")
  })
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/test", providers: { local: { protocol: "anthropic", base_url, api_key: "fixture" } },
    desktop: { tool_mode: "full", full_access: true }, shell: { snapshot: false },
  }))
  const child = spawn(resolve("target/debug/harness"), ["--desktop"], {
    cwd, env: { HOME: home, PATH: process.env.PATH }, stdio: ["ignore", "pipe", "inherit"],
  })
  const exited = once(child, "exit")
  t.after(async () => {
    child.kill("SIGINT")
    await exited
    await rm(home, { recursive: true, force: true })
  })
  const [line] = await once(createInterface({ input: child.stdout }), "line")
  const { url, token } = JSON.parse(line)
  const headers = { Origin: "app://harness", Authorization: "Bearer " + token, "Content-Type": "application/json", "X-Harness": "1" }
  const call = async (path, body) => {
    const res = await fetch(url + "/api/" + path, { method: body ? "POST" : "GET", body: JSON.stringify(body), headers })
    return { status: res.status, body: await res.json() }
  }
  const api = async (path, body) => {
    const { status, body: data } = await call(path, body)
    assert.equal(status, 200, JSON.stringify(data))
    return data
  }
  const until = async (what, ready, seconds = 25) => {
    for (const end = Date.now() + seconds * 1000; Date.now() < end; await delay(50)) {
      const found = await ready()
      if (found) return found
    }
    assert.fail("timed out waiting for " + what)
  }
  const exists = file => access(join(cwd, file)).then(() => true, () => false)
  const trajectory = async session => (await api(`sessions/${session}/trajectory`)).events
  return { api, call, until, requests, exists, trajectory }
}

const texts = message => message.content.filter(block => block.type === "text").map(block => block.text)
const result = message => JSON.stringify(message.content.find(block => block.type === "tool_result"))

describe("messages sent while a turn runs", { concurrency: true }, () => {
  test("a message frees a long command, is announced last, and is brought up until it is answered", { timeout: 60000 }, async t => {
    const { api, until, requests, exists, trajectory } = await server(t, [
      res => call(res, "a", "bash", { command: "echo started; touch running; sleep 9; touch finished" }),
      res => call(res, "b", "bash", { command: "echo silent", resource: "other" }),
      res => respond(res, "快好了，测试还在后台跑。"),
      res => respond(res, "全部完成。"),
    ])
    const task = await api("tasks", { prompt: "跑测试" })
    await until("the command", () => exists("running"))
    const sent = await api(`tasks/${task.id}/messages`, { prompt: "怎么还没好" })
    assert.deepEqual(sent.queued.map(item => item.text), ["怎么还没好"])
    await until("the message to be read", () => requests.length >= 2)
    assert.equal(await exists("finished"), false, "the message must not wait for the command")
    const read = requests[1].messages.at(-1)
    assert.match(result(read), /moved to the background as shell_1.*started/s)
    assert.ok(texts(read).at(-2).startsWith(ANNOUNCED))
    assert.equal(texts(read).at(-1), "怎么还没好")
    assert.deepEqual((await api(`tasks/${task.id}`)).queued, [])

    await until("the reminder", () => requests.length >= 3)
    assert.match(texts(requests[2].messages.at(-1)).at(-1), /have not replied.*怎么还没好/s)
    // The command was not killed, and its end still starts a turn.
    await until("its report", () => requests.length >= 4)
    assert.equal(await exists("finished"), true)
    const last = JSON.stringify(requests[3].messages.at(-1))
    assert.match(last, /shell_1.*exited with code 0/s)
    assert.doesNotMatch(last, /have not replied/)
    await until("the end", async () => (await api(`tasks/${task.id}`)).status === "idle")

    // The message shows where the model read it, not where it was sent.
    const events = await trajectory(task.session_id)
    const kinds = events.filter(e => ["user", "tool_result"].includes(e.type)).map(e => e.type === "user" ? e.text : e.id)
    assert.deepEqual(kinds, ["跑测试", "a", "怎么还没好", "b"])
  })

  test("a message ends a script at the command it waits for", { timeout: 60000 }, async t => {
    const { api, until, requests, exists } = await server(t, [
      res => call(res, "a", "code", { code: "await bash('touch running; sleep 12'); await bash('touch later')" }),
      res => respond(res, "好的，先停下。"),
    ])
    const task = await api("tasks", { prompt: "跑脚本" })
    await until("the script", () => exists("running"))
    await api(`tasks/${task.id}/messages`, { prompt: "先停一下" })
    await until("the message to be read", () => requests.length >= 2)
    assert.match(result(requests[1].messages.at(-1)), /moved to the background as shell_1/)
    assert.equal(texts(requests[1].messages.at(-1)).at(-1), "先停一下")
    assert.equal(await exists("later"), false)
    await api(`tasks/${task.id}/cancel`, {})
  })

  test("a message interrupts endless reasoning, and one taken back is never read", { timeout: 60000 }, async t => {
    let closed = false
    const { api, call, until, requests } = await server(t, [
      res => {
        const emit = begin(res)
        emit({ type: "message_start", message: { content: [] } })
        emit({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } })
        const timer = setInterval(() => emit({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "想…" } }), 100)
        res.on("close", () => { clearInterval(timer); closed = true })
      },
      res => respond(res, "换好了。"),
    ])
    const task = await api("tasks", { prompt: "设计方案" })
    await until("the first request", () => requests.length === 1)
    await api(`tasks/${task.id}/messages`, { prompt: "换个方向" })
    const { queued } = await api(`tasks/${task.id}/messages`, { prompt: "这条不要" })
    assert.deepEqual(queued.map(item => item.text), ["换个方向", "这条不要"])
    const back = await api(`tasks/${task.id}/messages/${queued[1].id}/withdraw`, {})
    assert.equal(back.text, "这条不要")
    assert.deepEqual(back.task.queued.map(item => item.text), ["换个方向"])
    await until("the message to be read", () => requests.length >= 2)
    assert.ok(closed)
    const sent = JSON.stringify(requests[1].messages)
    assert.match(sent, /设计方案.*换个方向/s)
    assert.doesNotMatch(sent, /这条不要/)
    assert.equal((await call(`tasks/${task.id}/messages/${queued[0].id}/withdraw`, {})).status, 409)
    await until("the end", async () => (await api(`tasks/${task.id}`)).status === "idle")
  })
})
