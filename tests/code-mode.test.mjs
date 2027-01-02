import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { createInterface } from "node:readline"
import { test } from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { respond, serve } from "./support/desktop.mjs"
import { makeTempDir } from "./support/temp.mjs"

const reply = text => ({ type: "message", role: "assistant", content: [{ type: "output_text", text }] })
const script = (id, code) => ({ type: "function_call", name: "code", call_id: id, arguments: JSON.stringify({ code }) })
const call = (id, name, input) => ({ type: "function_call", name, call_id: id, arguments: JSON.stringify(input) })
const results = request => request.input.filter(item => item.type === "function_call_output").map(item => item.output)

// Exercise the actual desktop registry and provider wire format with a local model fixture.
async function harness(t, answer, { providers = {}, advisor_model } = {}) {
  const home = await makeTempDir(t, "code-")
  const cwd = join(home, "repo")
  await mkdir(cwd)
  await mkdir(join(home, ".harness"))
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    const message = JSON.parse(raw)
    // Auto-naming is a separate request, outside the scripted tool turns.
    const output = [!message.tools?.length && raw.includes("为会话生成一个简短标题")
      ? reply("代码测试") : answer(message)]
    res.writeHead(200, { "content-type": "text/event-stream" })
    res.end("data: " + JSON.stringify({ type: "response.completed", response: { output } }) + "\n\n")
  })
  await writeFile(join(home, ".harness/settings.json"), JSON.stringify({
    model: "local/test", advisor_model, providers: { ...providers, local: { protocol: "openai-responses", base_url, api_key: "fixture" } },
    desktop: { full_access: true, subagents: true },
    deepseek: { api_key: "fixture" }, permissions: { deny: ["Bash(touch forbidden)", "Edit(locked)"] },
    shell: { snapshot: false },
  }))
  const child = spawn(resolve("target/debug/harness"), ["--desktop"], {
    // Nested script dispatch needs extra worker stack in unoptimized builds.
    cwd, env: { HOME: home, PATH: process.env.PATH, RUST_MIN_STACK: "8388608" }, stdio: ["ignore", "pipe", "inherit"],
  })
  const exited = once(child, "exit")
  t.after(async () => {
    child.kill("SIGINT")
    await exited
    await rm(home, { recursive: true, force: true })
  })
  const [line] = await once(createInterface({ input: child.stdout }), "line")
  const { url, token } = JSON.parse(line)
  async function api(path, body) {
    const res = await fetch(url + "/api/tasks" + path, {
      method: body ? "POST" : "GET", body: JSON.stringify(body),
      headers: { Origin: "app://harness", Authorization: "Bearer " + token, "Content-Type": "application/json", "X-Harness": "1" },
    })
    const data = await res.json()
    assert.ok(res.ok, JSON.stringify(data))
    return data
  }
  async function turn(prompt, id) {
    let task = await api(id ? "/" + id + "/messages" : "", { prompt })
    for (let n = 0; n < 250 && task.active; n++) {
      await delay(20)
      task = await api("/" + task.id)
    }
    assert.equal(task.status, "idle", JSON.stringify(task))
    return task.id
  }
  return { cwd, turn, api }
}

test("Code Mode preserves variables, applies exact edits and enforces permission and overwrite checks", { timeout: 15000 }, async t => {
  const requests = []
  const { cwd, turn } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("first", `
        const saved = await views(["a", ["b", 1, 1]])
        await tools.bash({command:"cat a | head -1"})
        await tools.bash({command:"printf 'second\\\\n' >> a"})
        await tools.edit({path:"a", old_string:"first", new_string:"changed"})
        await tools.edit({path:"a", old_string:"changed", new_string:"done"})
        await tools.edit({path:"c", old_string:"only", new_string:"direct"})
        ALL_TOOLS.map(t=>t.name)
      `)
      case 3: return script("next", `
        print(saved)
        for (const op of [
          () => tools.write({path:"a",content:"stale"}),
          () => tools.write({path:"b",content:"partial"}),
          () => tools.bash({command:"touch forbidden"}),
          () => tools.edit({path:"locked",old_string:"lock",new_string:"bad"})
        ]) { try { await op() } catch (e) { print(e.message) } }
        await view("b",2,1)
        await tools.write({path:"b",content:"pages"})
        print((await tools.fork_session({})).session_id)
      `)
      default: return reply("done")
    }
  })
  for (const [name, value] of Object.entries({ a: "first\n", b: "one\ntwo\n", c: "only", locked: "lock" }))
    await writeFile(join(cwd, name), value)
  const id = await turn("edit")
  assert.equal(requests.length, 2)
  const inventory = results(requests[1]).at(-1)
  assert.doesNotMatch(inventory, /^Error/)
  const names = JSON.parse(inventory)
  const direct = requests[0].tools.map(t => t.name)
  assert.ok(direct.includes("code") && direct.includes("bash") && !direct.includes("read"))
  assert.ok(!names.includes("code"))
  for (const name of ["read", "glob", "grep", "bash", "edit", "ask_user_question", "deepseek_search", "deepseek_fetch", "browser", "fork_session"])
    assert.ok(names.includes(name), name)
  // Subagents are started and waited for with direct calls only.
  for (const name of ["agent", "message_agent", "stop_agent", "wait_tasks"])
    assert.ok(direct.includes(name) && !names.includes(name), name)
  await turn("continue", id)
  const result = results(requests.at(-1)).at(-1)
  assert.doesNotMatch(result, /^Error/)
  assert.match(result, /first/)
  assert.equal(result.match(/only partly read/g)?.length, 2)
  assert.equal(result.match(/denies this call/g)?.length, 2)
  for (const [name, value] of Object.entries({ a: "done\nsecond\n", b: "pages", c: "direct", locked: "lock" }))
    assert.equal(await readFile(join(cwd, name), "utf8"), value)
})

test("Subagents and forks are started directly, and the explorer gets no write tools", { timeout: 15000 }, async t => {
  const requests = []
  const { cwd, turn } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return call("explore", "agent", { agent_type: "explore", description: "Trace a caller", prompt: "inspect" })
      case 2: return script("inspect", "print(ALL_TOOLS.map(t=>t.name)); await view('file')")
      case 3: return reply("explored")
      case 4: return call("fork", "agent", { agent_type: "fork", description: "Check a detail", prompt: "review" })
      case 5: return reply("forked")
      default: return reply("done")
    }
  })
  await writeFile(join(cwd, "file"), "data")
  await turn("delegate")
  assert.equal(requests.length, 6, JSON.stringify(requests.map(results)))
  const child = results(requests[2]).at(-1)
  assert.match(child, /data/)
  assert.doesNotMatch(child, /"bash"|"edit"|"agent"|"write"/)
  assert.match(results(requests[3]).at(-1), /explored[\s\S]*agent_id: explore-1/)
  assert.match(results(requests[4]).at(-1), /You are a fork/)
  assert.match(results(requests[5]).at(-1), /forked[\s\S]*agent_id: fork-1/)
})

test("The tools offered stay the same when a script fails", { timeout: 15000 }, async t => {
  const requests = []
  const { turn } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("bad", "await tools.no_such_tool({})")
      case 2: return script("broken", "const = 1")
      case 4: return script("restricted", "ALL_TOOLS.map(t => t.name)")
      default: return reply("done")
    }
  })
  const id = await turn("failed")
  await turn("new turn", id)
  assert.match(results(requests[1]).at(-1), /no tool named no_such_tool/)
  assert.match(results(requests[2]).at(-1), /SyntaxError[\s\S]*line 1[\s\S]*Nothing in the script ran/)
  // Other definitions would cost the whole conversation's prompt cache.
  for (const n of [1, 2]) {
    assert.equal(JSON.stringify(requests[n].tools), JSON.stringify(requests[0].tools))
    assert.equal(requests[n].instructions, requests[0].instructions)
    // Each request goes on from the last one, unchanged.
    assert.deepEqual(requests[n].input.slice(0, requests[n - 1].input.length), requests[n - 1].input)
  }
  assert.equal(requests.length, 5, JSON.stringify(requests.map(results)))
  for (const n of [3, 4]) assert.deepEqual(requests[n].tools, requests[0].tools)
  const names = JSON.parse(results(requests[4]).at(-1))
  assert.ok(!names.includes("agent") && !names.includes("ssh") && names.includes("deepseek_fetch"))
  const direct = requests[4].tools.map(t => t.name)
  assert.ok(direct.includes("code") && direct.includes("bash"))
})

test("Foreground timeouts do not block retries or inject guidance", { timeout: 15000 }, async t => {
  const requests = []
  const { turn } = await harness(t, body => {
    requests.push(body)
    const n = requests.length
    return n <= 4 ? call("try" + n, "bash", {
      command: "sleep 0.2 && echo completed", timeout_ms: n <= 3 ? 40 : 2000,
    }) : reply("done")
  })
  await turn("retry")
  for (const request of requests.slice(1, 4)) {
    assert.match(results(request).at(-1), /^Error: Command timed out after 40 ms$/)
  }
  assert.match(results(requests[4]).at(-1), /completed/)
  assert.doesNotMatch(JSON.stringify(requests[4].input), /harness-progress/)
})

test("Short forms share the same dispatcher and large batches keep partial results", { timeout: 15000 }, async t => {
  const requests = []
  const { turn, cwd } = await harness(t, body => {
    requests.push(body)
    return requests.length === 1 ? script("batch", `
      const paths = await tools.glob("*.txt", ".", 100)
      const excerpts = await views([...paths, "missing"])
      const hits = await tools.search("value", ".", {context:0, glob:"*.txt", head_limit:32})
      print(paths.length, excerpts.at(-1).startsWith("missing: Error"), hits.split("\\n").length)
      print(await bash("cat sample0.txt"))
      print(await tools.read("sample0.txt", 1, 1))
      print(await tools.grep("unique", "sample0.txt"))
    `) : reply("done")
  })
  for (let i = 0; i < 24; i++) await writeFile(join(cwd, "sample" + i + ".txt"), "value " + i + (i ? "" : " unique"))
  await turn("inspect")
  const output = results(requests[1]).at(-1)
  assert.match(output, /^24 true 24/)
  assert.match(output, /value 0 unique[\s\S]*value 0 unique[\s\S]*sample0.txt/)
  assert.doesNotMatch(JSON.stringify(requests[1].input), /harness-progress/)
})

test("Nested tool errors keep Code Mode warm, and other spellings, $, replace_all, past-EOF read and literal grep fallback work", { timeout: 15000 }, async t => {
  const requests = []
  const { turn, cwd } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("tool-fail", `await bash("exit 2")`)
      case 2: return script("helpers", `
        const check = await $\`exit 3\`.nothrow()
        const [eof, aliasRead, lit] = await Promise.all([
          tools.read("notes.txt", 999, 50),
          tools.Read("notes.txt", 1, 10),
          tools.search("const [changing", "."),
        ])
        const edited = await tools.Edit({ path: "rep.txt", old_string: "foo", new_string: "bar", replace_all: true })
        print(JSON.stringify({
          ok: check.ok,
          hasExit: check.exitCode === 3,
          eofOk: eof.includes("past the end"),
          aliasOk: aliasRead.includes("const [changing"),
          litOk: lit.includes("notes.txt"),
          editedOk: edited.includes("Edited"),
          hasDesktopTools: ALL_TOOLS.some(t => t.name === "artifact_publish") && ALL_TOOLS.some(t => t.name === "memory_save"),
        }))
      `)
      default: return reply("done")
    }
  })
  await writeFile(join(cwd, "notes.txt"), "const [changing, setChanging] = useState(false)\n")
  await writeFile(join(cwd, "rep.txt"), "foo one foo two\n")
  await turn("resilience")
  assert.equal(requests.length, 3)
  const directRound1 = requests[0].tools.map(t => t.name)
  const directRound2 = requests[1].tools.map(t => t.name)
  assert.deepEqual(directRound2, directRound1)
  assert.ok(directRound2.includes("bash") && !directRound2.includes("read"))
  const summary = JSON.parse(results(requests[2]).at(-1))
  assert.deepEqual(summary, {
    ok: false,
    hasExit: true,
    eofOk: true,
    aliasOk: true,
    litOk: true,
    editedOk: true,
    hasDesktopTools: true,
  })
  assert.equal(await readFile(join(cwd, "rep.txt"), "utf8"), "bar one bar two\n")
})

test("Parallel commands and disjoint edits work without reminders on repeated reads", { timeout: 15000 }, async t => {
  const requests = []
  const { turn, cwd } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("parallel", `
        const [r1, r2, e1, e2] = await Promise.all([
          bash("pwd"),
          bash("pwd"),
          tools.edit({ path: "f1.txt", old_string: "a", new_string: "A" }),
          tools.edit({ path: "f2.txt", old_string: "b", new_string: "B" }),
        ])
        print(Boolean(r1.trim()), Boolean(r2.trim()), e1.includes("Edited"), e2.includes("Edited"))
      `)
      case 2: return script("repeat", `await view("f1.txt", 1, 5)`)
      case 3: return script("repeat2", `await view("f1.txt", 1, 5)`)
      case 4: return script("next", `await view("f2.txt", 1, 5)`)
      case 5: return script("last", `await view("f1.txt", 1, 1)`)
      default: return reply("done")
    }
  })
  await writeFile(join(cwd, "f1.txt"), "a\n")
  await writeFile(join(cwd, "f2.txt"), "b\n")
  await turn("concurrency-and-loop")
  assert.equal(requests.length, 6)
  assert.match(results(requests[1]).at(-1), /true true true true/)
  assert.equal(await readFile(join(cwd, "f1.txt"), "utf8"), "A\n")
  assert.equal(await readFile(join(cwd, "f2.txt"), "utf8"), "B\n")
  assert.doesNotMatch(JSON.stringify(requests[5].input), /harness-progress/)
})

test("Shell values stay data, cut listings and partial failures are told", { timeout: 15000 }, async t => {
  const requests = []
  const { turn, cwd } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("shell", `
        const name = "it's $(touch pwned) \\"x\\".txt"
        await tools.write({path: name, content: "hidden text"})
        const all = await tools.glob({pattern: "*.log", head_limit: 2})
        print(all.length);
        ({body: $\`cat \${name}\`.text(), quiet: await tools.bash("true") === "", both: $\`echo out; echo err >&2; exit 4\`.nothrow()})
      `)
      case 2: return script("partial", `
        await tools.edit({path: "a.log", old_string: "a", new_string: "A"})
        await tools.edit({path: "b.log", old_string: "missing", new_string: "B"})
      `)
      default: return reply("done")
    }
  })
  for (const name of ["a", "b", "c"]) await writeFile(join(cwd, name + ".log"), name)
  await turn("shell")
  const [shell, partial] = results(requests[2])
  assert.match(shell, /^2\nbody: hidden text\nquiet: true\nboth:\nout\n\n?\[stderr\]\nerr\n\n?\[exit code 4\]/)
  assert.match(shell, /2 of 3 paths/)
  assert.match(partial, /was not found in b\.log[\s\S]*already succeeded[\s\S]*- edit a\.log/)
  assert.doesNotMatch(partial, /- edit b\.log/)
  await assert.rejects(readFile(join(cwd, "pwned")))
})

test("Code Mode can consult across providers, accounts for usage and isolates failures", { timeout: 15000 }, async t => {
  const calls = [], requests = []
  const base_url = await serve(t, async (req, res) => {
    let raw = ""
    for await (const chunk of req) raw += chunk
    calls.push({ body: JSON.parse(raw), key: req.headers["x-api-key"] })
    if (calls.length === 1) return respond(res, "review note", { input_tokens: 117, output_tokens: 23 })
    res.writeHead(403, { "content-type": "application/json" })
    res.end(JSON.stringify({ error: { message: "private provider error" } }))
  })
  const { turn, api } = await harness(t, body => {
    requests.push(body)
    switch (requests.length) {
      case 1: return script("ask", 'await tools.advisor({question:"first opinion"})')
      case 2: return call("bad", "advisor", { question: " " })
      case 3: return call("fail", "advisor", { question: "second opinion" })
      default: return reply("done")
    }
  }, {
    advisor_model: "other/critic",
    providers: { other: { protocol: "anthropic", api_key: "separate", base_url,
      models: { critic: { extra_body: { tools: [{ name: "unexpected" }] } } } } },
  })
  const id = await turn("private user task")
  assert.equal(calls.length, 2)
  assert.equal(calls[0].key, "separate")
  assert.equal(calls[0].body.model, "critic")
  assert.equal(calls[0].body.tools?.length ?? 0, 0)
  assert.doesNotMatch(JSON.stringify(calls), /private user task/)
  assert.match(results(requests[1]).at(-1), /review note/)
  assert.match(results(requests[2]).at(-1), /must not be empty/)
  assert.match(results(requests[3]).at(-1), /HTTP 403/)
  assert.doesNotMatch(JSON.stringify(requests), /private provider error/)
  const task = await api("/" + id)
  assert.equal(task.usage.input_tokens, 117)
  assert.equal(task.usage.output_tokens, 23)
})
