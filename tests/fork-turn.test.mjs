import assert from "node:assert/strict"
import { test } from "node:test"
import { conversationRows, empty, reduceEvents } from "../apps/web/src/transcript.ts"
import { chat, api } from "./support/desktop.mjs"

const user = (text, turn) => ({ type: "user", text, turn })
const reply = text => [{ type: "text", text }, { type: "text_end" }]
const call = [
  { type: "tool_call", id: "t", name: "read", input: { path: "a" } },
  { type: "tool_result", id: "t", name: "read", content: "ok", is_error: false },
]
// The replies that offer a fork, with the prompt each cut keeps. null is the
// whole conversation.
function forks(events, running = false) {
  return conversationRows(reduceEvents(empty, events).rows, running)
    .filter(item => item.forkTurn !== undefined).map(item => [item.text, item.forkTurn])
}

test("Only the final reply of a finished turn offers a fork", () => {
  const events = [
    user("一", 0), ...reply("进度"), ...call, ...reply("正文"), ...reply("附录"),
    user("二", 1), ...reply("回复二"),
  ]
  assert.deepEqual(forks(events), [["附录", 0], ["回复二", null]])
  assert.deepEqual(forks(events, true), [["附录", 0]])
  // A turn stopped during its work has no reply to fork after.
  assert.deepEqual(forks([user("一", 0), ...reply("进度"), ...call, { type: "cancelled" }]), [])
})

test("Messages without a number never shift the fork position", () => {
  // Steering joined the running prompt, so the next one is still number 1.
  assert.deepEqual(forks([
    user("一", 0), ...call, user("补充"), ...reply("回复一"), user("二", 1), ...reply("回复二"),
  ]), [["回复一", 0], ["回复二", null]])
  // Steering became a prompt of its own (1), so the next one is number 2.
  assert.deepEqual(forks([
    user("一", 0), ...reply("回复一"), user("补充"), ...reply("回复补充"), user("二", 2), ...reply("回复二"),
  ]), [["回复补充", 1], ["回复二", null]])
  // Local commands leave the reply before them forkable.
  assert.deepEqual(forks([
    user("一", 0), ...reply("回复一"), user("/help"), { type: "note", text: "帮助" }, user("二", 1),
  ]), [["回复一", 0]])
  // A retry reuses the failed prompt's number.
  assert.deepEqual(forks([
    user("一", 0), ...reply("回复一"), user("二", 1), ...reply("半截"), { type: "error", message: "断开" },
    user("二", 1), ...reply("回复二"),
  ]), [["回复一", 0], ["回复二", null]])
})

test("Forking after a reply keeps that reply and drops later turns", { timeout: 60000 }, async t => {
  const page = await chat(t, "fork-turn")
  const box = page.locator(".composer textarea")
  const prompts = page.locator(".log .user p")
  const answers = page.locator(".log .answer")
  const forkButtons = page.getByRole("button", { name: "从此回复后分叉" })
  const send = async text => {
    const count = await answers.count()
    await box.fill(text)
    await page.getByLabel("发送", { exact: true }).click()
    await answers.nth(count).getByText("完成", { exact: true }).waitFor()
    await page.getByLabel("发送", { exact: true }).waitFor()
  }
  const sessions = async () => (await api(page, "sessions")).body
  await send("第一轮")
  await send("第二轮")
  await send("第三轮")

  // The action belongs to replies, never to user messages.
  assert.equal(await page.locator(".log .user button").count(), 0)
  assert.equal(await forkButtons.count(), 3)
  const source = (await sessions()).find(session => session.title === "第一轮")
  assert.equal(source.messages, 6)

  await answers.nth(1).hover()
  await answers.nth(1).getByRole("button", { name: "从此回复后分叉" }).click()
  await page.waitForFunction(() => document.querySelectorAll(".log .user").length === 2)
  assert.deepEqual(await prompts.allInnerTexts(), ["第一轮", "第二轮"])
  assert.equal(await answers.count(), 2)
  const forked = (await sessions()).find(session => session.title === "第一轮 (fork)")
  assert.equal(forked.messages, 4)

  // The fork continues on its own; its replies, replayed or live, fork too.
  await send("新方向")
  assert.deepEqual(await prompts.allInnerTexts(), ["第一轮", "第二轮", "新方向"])
  assert.equal((await sessions()).find(session => session.id === source.id).messages, 6)
  await answers.nth(0).hover()
  await answers.nth(0).getByRole("button", { name: "从此回复后分叉" }).click()
  await page.waitForFunction(() => document.querySelectorAll(".log .user").length === 1)
  assert.equal(await answers.count(), 1)

  // The last reply keeps everything, as does /fork.
  await answers.nth(0).hover()
  await forkButtons.click()
  await page.waitForFunction(() => document.querySelectorAll(".session-row").length === 4)
  await box.fill("/fork")
  await page.getByLabel("发送", { exact: true }).click()
  await page.waitForFunction(() => document.querySelectorAll(".session-row").length === 5)
  assert.deepEqual((await sessions()).map(session => session.messages).sort(), [2, 2, 2, 6, 6])

  // A position past the source's prompts is rejected, not silently ignored.
  const bad = await api(page, `sessions/${source.id}/fork`, "POST", { turn: 99 })
  assert.equal(bad.status, 400)
})
