import assert from "node:assert/strict"
import { describe, test } from "node:test"
import { respond } from "./support/desktop.mjs"
import { begin, call, result, server, texts } from "./support/runtime.mjs"

const ANNOUNCED = "<message-while-working>"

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

test("steering a partial tool call retains visible text once without executing the incomplete call", { timeout: 15000 }, async t => {
  let closed = false
  const { api, until, requests, exists, trajectory } = await server(t, [
    res => {
      const emit = begin(res)
      emit({ type: "message_start", message: { content: [] } })
      emit({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } })
      emit({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "正在准备调用" } })
      emit({ type: "content_block_stop", index: 0 })
      emit({ type: "content_block_start", index: 1, content_block: { type: "tool_use", id: "incomplete", name: "bash", input: {} } })
      emit({ type: "content_block_delta", index: 1, delta: { type: "input_json_delta", partial_json: '{"command":"touch forbidden"' } })
      res.on("close", () => { closed = true })
    },
    res => respond(res, "好的，暂停。"),
  ])
  const task = await api("tasks", { prompt: "开始处理" })
  await until("the first request", () => requests.length === 1)
  await api(`tasks/${task.id}/messages`, { prompt: "先别调用" })
  await until("the stream to close", () => closed && requests.length >= 2, 4)
  const history = requests[1].messages
  assert.deepEqual(texts(history.at(-2)), ["正在准备调用"])
  assert.equal(history.at(-2).role, "assistant")
  assert.equal(texts(history.at(-1)).at(-1), "先别调用")
  assert.doesNotMatch(JSON.stringify(history), /incomplete|forbidden|tool_result/)
  assert.equal(await exists("forbidden"), false)
  const events = await trajectory(task.session_id)
  assert.equal(events.some(e => e.type === "tool_call" && e.id === "incomplete"), false)
})
