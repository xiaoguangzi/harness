import assert from "node:assert/strict"
import { test } from "node:test"
import { conversationRows, empty, reduceEvents } from "../apps/web/src/transcript.ts"
import { groupTurns, emptyTurnCache } from "../apps/web/src/turns.ts"
import { deliveries } from "../apps/web/src/deliveries.ts"

const user = (text, turn) => ({ type: "user", text, turn })
const reply = text => [{ type: "text", text }, { type: "text_end" }]
const call = id => ({ type: "tool_call", id, name: "read", input: { path: id } })
const result = (id, content) => ({ type: "tool_result", id, name: "read", content, is_error: false })

function cardsOf(views) {
  const cards = new Map()
  for (const view of views) for (const [key, files] of view.cards) cards.set(key, files)
  return cards
}

test("Grouped turns render the same rows and delivery cards as the flat transcript", () => {
  const artifact = { id: "a", path: "out/deck.pptx", title: "deck", version: 1, size: 10, session_id: "s", workspace_id: "w", created_at: 1, run_id: "r", mime_type: "application/octet-stream" }
  const cases = [
    [user("一", 0), { type: "thinking", text: "想" }, call("a"), result("a", "ok"), ...reply("进度"), ...reply("正文"), ...reply("附录"),
      user("二", 1), ...reply("回复二")],
    // Steering inside a running prompt stays part of the same numbered turn.
    [user("一", 0), call("a"), result("a", "ok"), user("补充"), ...reply("回复一"), user("二", 1), ...reply("回复二")],
    // Steering that became its own prompt, and a local command between prompts.
    [user("一", 0), ...reply("回复一"), user("补充"), ...reply("回复补充"), user("二", 2), ...reply("回复二")],
    [user("一", 0), ...reply("回复一"), user("/help"), { type: "note", text: "帮助" }, user("二", 1)],
    // A failed prompt reused after a retry, and a stopped turn without a reply.
    [user("一", 0), ...reply("回复一"), user("二", 1), ...reply("半截"), { type: "error", message: "断开" }, user("二", 1), ...reply("回复二")],
    [user("一", 0), ...reply("进度"), call("a"), result("a", "ok"), { type: "cancelled" }],
    // Artifacts, deliveries and a publicised workspace original.
    [user("一", 0), call("w"), { type: "tool_result", id: "w", name: "write", content: "ok", is_error: false, input: { path: "notes/report.docx" } },
      { type: "artifact.published", artifact }, ...reply("已生成 报告.docx 和 deck.pptx"), user("二", 1), ...reply("第二")],
  ]
  for (const events of cases) {
    for (const running of [false, true]) {
      const rows = reduceEvents(empty, events).rows
      const views = groupTurns(rows, running, false, "/project", emptyTurnCache())
      assert.deepEqual(views.flatMap(view => view.items), conversationRows(rows, running))
      assert.deepEqual(Object.fromEntries(cardsOf(views)), Object.fromEntries(deliveries(rows, running, "/project")))
    }
  }
})

test("Streaming a reply only regroups its own turn", () => {
  const cache = emptyTurnCache()
  const base = reduceEvents(empty, [user("一", 0), ...reply("第一轮"), user("二", 1), { type: "text", text: "开始" }])
  const first = groupTurns(base.rows, true, true, "", cache)
  assert.equal(first.length, 2)
  assert.equal(first[0].live, false)
  assert.equal(first[1].live, true)

  const next = reduceEvents(base, [{ type: "text", text: "继续" }])
  const second = groupTurns(next.rows, true, true, "", cache)
  assert.equal(second[0], first[0], "a finished turn keeps its grouped rows while another streams")
  assert.equal(second[0].items, first[0].items)
  assert.notEqual(second[1], first[1], "the streaming turn is regrouped")
  assert.equal(second[1].items.find(item => item.type === "text").text, "开始继续")

  // text_end without a timestamp leaves the rows array untouched; the open turn
  // still has to regroup so its answer stops rendering as streaming.
  const ended = reduceEvents(next, [{ type: "text_end" }])
  assert.equal(ended.rows, next.rows)
  const third = groupTurns(ended.rows, true, false, "", cache)
  assert.equal(third[0], second[0])
  assert.notEqual(third[1], second[1])
})

test("Late tool results, interruptions and resets invalidate only what they change", () => {
  const cache = emptyTurnCache()
  const running = reduceEvents(empty, [user("一", 0), ...reply("第一轮"), call("a"), user("二", 1), { type: "text", text: "第二" }])
  const first = groupTurns(running.rows, true, true, "", cache)
  assert.equal(first[0].items.at(-1).rows.at(-1).steps[0].output, undefined)

  // A result backfilled into an earlier turn replaces that turn's row object.
  const backfilled = reduceEvents(running, [result("a", "ok")])
  const second = groupTurns(backfilled.rows, true, true, "", cache)
  assert.notEqual(second[0], first[0])
  assert.equal(second[1], first[1], "the streaming turn is reused when an older turn changes")
  assert.equal(second[0].items.at(-1).rows.at(-1).steps[0].output, "ok")

  // A reset starts a new key generation, so no earlier view can be reused.
  const reset = reduceEvents(backfilled, [{ type: "reset" }, user("新的", 0), { type: "text", text: "新回答" }])
  const fresh = groupTurns(reset.rows, true, true, "", cache)
  assert.equal(fresh.length, 1)
  assert.notEqual(fresh[0], second[1])
  assert.notEqual(fresh[0].key, second[1].key)

  // Stopping a run rewrites only the turn with the unfinished call; a turn whose
  // rows and boundary facts are untouched keeps its grouped view.
  const stoppedRun = reduceEvents(empty, [user("一", 0), ...reply("第一轮"), user("二", 1), call("b")])
  const stoppedCache = emptyTurnCache()
  const runningViews = groupTurns(stoppedRun.rows, true, true, "", stoppedCache)
  const stopped = reduceEvents(stoppedRun, [{ type: "cancelled" }])
  const stoppedViews = groupTurns(stopped.rows, false, false, "", stoppedCache)
  assert.equal(stoppedViews[0], runningViews[0], "the finished turn is reused after the run stops")
  assert.notEqual(stoppedViews[1], runningViews[1])
  assert.equal(stoppedViews[1].items.find(item => item.type === "trace").rows.at(-1).steps[0].interrupted, true)
})
