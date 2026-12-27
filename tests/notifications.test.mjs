import assert from "node:assert/strict"
import { test } from "node:test"
import {
  firstLine, isActivelyViewing, isDuplicateNotification, notificationBody, notificationKey,
  notificationTitle, parseNotificationPayload, projectLabel,
} from "../apps/desktop/main/notificationText.ts"

test("Notification payloads validate the service line and drop malformed fields", () => {
  assert.equal(parseNotificationPayload(null), undefined)
  assert.equal(parseNotificationPayload([]), undefined)
  assert.equal(parseNotificationPayload({ kind: "unknown", session_id: "s" }), undefined)
  assert.equal(parseNotificationPayload({ kind: "completed", session_id: "  " }), undefined)
  const parsed = parseNotificationPayload({
    kind: "completed", session_id: "s-1", title: "  修复登录  ", body: "第一行\n第二行",
    task: 7, turn: 3, question: null,
  })
  assert.deepEqual(parsed, {
    kind: "completed", session_id: "s-1", title: "修复登录", body: "第一行\n第二行",
    task: 7, turn: 3, question: undefined,
  })
  assert.equal(parseNotificationPayload({ kind: "permission", session_id: "s", task: "7" }).task, undefined)
})

test("First-line summaries collapse whitespace and truncate with an ellipsis", () => {
  assert.equal(firstLine("\n  第一行   摘要  \n第二行"), "第一行 摘要")
  assert.equal(firstLine(""), "")
  const cut = firstLine("一二三四五六", 4)
  assert.equal(cut, "一二三…")
  assert.equal([...cut].length, 4)
})

test("Notification titles include the session and project", () => {
  const payload = parseNotificationPayload({ kind: "completed", session_id: "s", title: "修复登录", body: "完成" })
  assert.equal(notificationTitle(payload, "harness"), "修复登录 · harness")
  assert.equal(notificationTitle(payload, ""), "修复登录")
  assert.equal(notificationTitle(parseNotificationPayload({ kind: "error", session_id: "s", title: "", body: "x" }), "harness"), "harness")
  assert.equal(projectLabel("/home/me/project", "/home/me/.harness/workspaces"), "project")
  assert.equal(projectLabel("/home/me/.harness/workspaces/ws-1", "/home/me/.harness/workspaces"), "临时工作区")
})

test("Notification bodies summarize each kind in one short line", () => {
  const body = (kind, text) => notificationBody(parseNotificationPayload({ kind, session_id: "s", title: "t", body: text }))
  assert.equal(body("completed", "任务完成了\n更多细节"), "任务完成了")
  assert.equal(body("completed", ""), "任务已完成")
  assert.equal(body("error", "连接超时\nstack"), "出错：连接超时")
  assert.equal(body("error", ""), "任务出错")
  assert.equal(body("permission", "bash：运行测试"), "等待确认：bash：运行测试")
  assert.equal(body("permission", ""), "需要你的确认")
  assert.equal(body("question", "选哪个方案？\nA/B"), "需要回答：选哪个方案？")
  assert.equal(body("question", ""), "等待你的输入")
  assert.ok([...body("completed", "长".repeat(400))].length <= 160)
})

test("Notification keys are unique per turn or question", () => {
  const completed = turn => notificationKey(parseNotificationPayload({ kind: "completed", session_id: "s", task: 7, turn }))
  assert.equal(completed(1), completed(1))
  assert.notEqual(completed(1), completed(2))
  const question = id => notificationKey(parseNotificationPayload({ kind: "question", session_id: "s", task: 7, question: id }))
  assert.notEqual(question(1), question(2))
  assert.notEqual(completed(1), question(1))
})

test("Duplicate notifications within the window are skipped", () => {
  const recent = new Map([["k", 1000]])
  assert.equal(isDuplicateNotification(recent, "k", 1500, 1000), true)
  assert.equal(isDuplicateNotification(recent, "k", 2000, 1000), false)
  assert.equal(isDuplicateNotification(recent, "other", 1500, 1000), false)
})

test("Only a focused visible window showing the session counts as viewing it", () => {
  const visible = { focused: true, visible: true, minimized: false }
  assert.equal(isActivelyViewing(visible, "s-1", "s-1"), true)
  assert.equal(isActivelyViewing(visible, "s-2", "s-1"), false)
  assert.equal(isActivelyViewing(visible, null, "s-1"), false)
  assert.equal(isActivelyViewing({ ...visible, focused: false }, "s-1", "s-1"), false)
  assert.equal(isActivelyViewing({ ...visible, visible: false }, "s-1", "s-1"), false)
  assert.equal(isActivelyViewing({ ...visible, minimized: true }, "s-1", "s-1"), false)
})
