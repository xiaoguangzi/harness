import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { access, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { createInterface } from "node:readline"
import { setTimeout as delay } from "node:timers/promises"
import { respond, serve } from "./desktop.mjs"

export function begin(res) {
  res.writeHead(200, { "content-type": "text/event-stream" })
  return event => res.write("data: " + JSON.stringify(event) + "\n\n")
}

export function call(res, id, name, input) {
  batch(res, [[id, name, input]])
}

export function batch(res, calls) {
  const emit = begin(res)
  emit({ type: "message_start", message: { content: [] } })
  for (const [index, [id, name, input]] of calls.entries()) {
    emit({ type: "content_block_start", index, content_block: { type: "tool_use", id, name, input: {} } })
    emit({ type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input) } })
    emit({ type: "content_block_stop", index })
  }
  emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 10, output_tokens: 1 } })
  emit({ type: "message_stop" })
  res.end()
}

// The desktop's server with a scripted model: `steps[n]` answers the n-th request of the conversation.
export async function server(t, steps, init = async () => ({})) {
  const home = await mkdtemp(join(tmpdir(), "harness-steering-"))
  const cwd = join(home, "repo")
  await mkdir(cwd)
  await mkdir(join(home, ".harness"))
  const settings = await init({ home, cwd })
  const requests = []
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    if (!message.tools?.length) return respond(res, "标题")
    requests.push(message)
    const step = typeof steps === "function" ? steps : steps[requests.length - 1]
    if (step) await step(res, message)
    else respond(res, "多余的请求")
  })
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/test", providers: { local: { protocol: "anthropic", base_url, api_key: "fixture" } },
    shell: { snapshot: false }, ...settings,
    desktop: { tool_mode: "full", full_access: true, ...settings.desktop },
  }))
  return { ...await backend(t, home, cwd), requests }
}

export async function backend(t, home, cwd, { executable = resolve("target/debug/harness"), env = {}, cleanup = true } = {}) {
  const child = spawn(executable, ["--desktop"], {
    cwd, env: { HOME: home, PATH: join(home, "bin") + ":" + process.env.PATH, ...env }, stdio: ["ignore", "pipe", "inherit"],
  })
  const exited = once(child, "exit")
  t.after(async () => {
    child.kill("SIGINT")
    const timer = setTimeout(() => child.kill("SIGKILL"), 4000)
    try { await exited } finally { clearTimeout(timer) }
    if (cleanup) await rm(home, { recursive: true, force: true })
  })
  const [line] = await Promise.race([
    once(createInterface({ input: child.stdout }), "line"),
    exited.then(() => { throw new Error("desktop server exited before signalling readiness") }),
  ])
  const { url, token } = JSON.parse(line)
  const headers = { Origin: "app://harness", Authorization: "Bearer " + token, "Content-Type": "application/json", "X-Harness": "1" }
  const call = async (path, body) => {
    const res = await fetch(url + "/api/" + path, { method: body ? "POST" : "GET", body: JSON.stringify(body), headers, signal: AbortSignal.timeout(10000) })
    return { status: res.status, body: await res.json() }
  }
  const api = async (path, body) => {
    const { status, body: data } = await call(path, body)
    assert.equal(status, 200, JSON.stringify(data))
    return data
  }
  const until = async (what, ready, seconds = 25) => {
    for (const end = Date.now() + seconds * 1000; Date.now() < end; await delay(50)) {
      assert.equal(child.exitCode ?? child.signalCode, null, "server exited while waiting for " + what)
      const found = await ready()
      if (found) return found
    }
    assert.fail("timed out waiting for " + what)
  }
  const exists = file => access(join(cwd, file)).then(() => true, () => false)
  const trajectory = async session => (await api(`sessions/${session}/trajectory`)).events
  const events = (path, signal, extra = {}) => fetch(url + "/api/" + path, { headers: { ...headers, ...extra }, signal })
  return { api, call, until, events, child, exited, exists, trajectory, cwd, home }
}

export const texts = message => message.content.filter(block => block.type === "text").map(block => block.text)
export const result = message => JSON.stringify(message.content.find(block => block.type === "tool_result"))

export async function replay(events, path, until, headers = {}) {
  const abort = new AbortController()
  const stream = await events(path, AbortSignal.any([abort.signal, AbortSignal.timeout(6000)]), headers)
  assert.equal(stream.status, 200)
  const log = []
  let partial = ""
  try {
    for await (const chunk of stream.body.pipeThrough(new TextDecoderStream())) {
      const frames = (partial + chunk).split(/\r?\n\r?\n/)
      partial = frames.pop()
      for (const frame of frames) {
        const data = frame.match(/^data: *(.*)$/m)
        if (!data) continue
        const event = JSON.parse(data[1])
        assert.equal(event.v, 1)
        assert.equal(event.seq, Number(frame.match(/^id: *(\d+)$/m)[1]))
        assert.equal(typeof event.at, "number")
        assert.ok(event.session_id)
        if (event.task) {
          assert.match(event.task.id, /^t_[a-f0-9]{32}$/)
          assert.equal(event.task.seq, event.seq)
          assert.equal(event.task.session_id, event.session_id)
        }
        log.push(event)
        if (until(event, log)) return log
      }
    }
  } finally { abort.abort() }
  assert.fail("runtime stream ended before the requested cursor")
}
