import assert from "node:assert/strict"
import { test } from "node:test"
import { chat, api as request } from "./support/desktop.mjs"

test("Sessions carry a project_id that can be set, grouped and cleared", { timeout: 60000 }, async t => {
  const page = await chat(t, "session-projects")

  await page.locator(".composer textarea").fill("项目归属测试")
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".answer").getByText("完成", { exact: true }).waitFor()
  await page.getByLabel("发送", { exact: true }).waitFor()

  const [session] = (await request(page, "sessions")).body
  assert.equal(session.project_id, null)
  const sid = session.id

  const assigned = await request(page, `sessions/${sid}/project`, "POST", { project_id: "proj-alpha" })
  assert.equal(assigned.status, 200, "assigned: " + JSON.stringify(assigned))
  assert.equal(assigned.body.project_id, "proj-alpha")

  const groups = (await request(page, "sessions/projects")).body
  // The endpoint may return every group (empty ones included), so find ours.
  const alpha = groups.find(group => group.project_id === "proj-alpha")
  assert.ok(alpha, "proj-alpha group exists: " + JSON.stringify(groups))
  assert.deepEqual(alpha.sessions.map(entry => entry.id), [sid])
  assert.equal(alpha.sessions[0].project_id, "proj-alpha")

  // Setting a project also shows up on the session list.
  const listed = (await request(page, "sessions")).body.find(entry => entry.id === sid)
  assert.equal(listed.project_id, "proj-alpha")

  const cleared = await request(page, `sessions/${sid}/project`, "POST", { project_id: null })
  assert.equal(cleared.status, 200)
  assert.equal(cleared.body.project_id, null)

  const after = (await request(page, "sessions/projects")).body
  const unassigned = after.find(group => group.project_id === null)
  assert.ok(unassigned, "null group exists: " + JSON.stringify(after))
  assert.deepEqual(unassigned.sessions.map(entry => entry.id), [sid])
  assert.equal(after.some(group => group.project_id === "proj-alpha" && group.sessions.some(entry => entry.id === sid)), false)
})

test("Move a chat into an existing project and back without duplicating it in the sidebar", { timeout: 30000 }, async t => {
  const page = await chat(t, "project-move")
  const create = await request(page, "tasks", "POST", {
    prompt: "准备发布", title: "桌面发布", model: "local/test", orchestrator: true,
  })
  assert.equal(create.status, 200)
  await page.getByLabel("消息", { exact: true }).fill("确认发布日期")
  await page.getByLabel("发送", { exact: true }).click()
  await page.locator(".answer").getByText("完成", { exact: true }).waitFor()
  const session = page.locator(".session-list .session").getByText("确认发布日期")
  await session.waitFor()
  await page.locator(".project-group-title").getByText("桌面发布").waitFor()
  const move = async name => {
    await page.getByLabel("会话菜单").click()
    await page.getByText("移动到项目…", { exact: true }).click()
    await page.getByRole("dialog", { name: "移动到项目" }).getByText(name, { exact: true }).click()
  }
  await move("桌面发布")
  await page.locator(".thread-item").getByText("确认发布日期").waitFor()
  assert.equal(await session.count(), 0)
  await move("移出项目")
  await session.waitFor()
  assert.equal(await page.locator(".thread-item").count(), 0)
  assert.equal((await request(page, "sessions")).body.find(s => s.title === "确认发布日期").project_id, null)
})
