import assert from "node:assert/strict"
import { test } from "node:test"
import { chat, api as request } from "./support/desktop.mjs"

test("Settings → archived sessions list, restore and batch delete", { timeout: 60000 }, async t => {
  const page = await chat(t, "archived")

  for (const prompt of ["已归档会话一", "已归档会话二"]) {
    await page.getByRole("button", { name: "新建任务", exact: true }).click()
    await page.locator(".composer textarea").fill(prompt)
    await page.getByLabel("发送", { exact: true }).click()
    await page.locator(".answer").getByText("完成", { exact: true }).waitFor()
    await page.getByLabel("发送", { exact: true }).waitFor()
  }
  const sessions = (await request(page, "sessions")).body
  assert.equal(sessions.length, 2)
  for (const session of sessions) {
    assert.equal((await request(page, `sessions/${session.id}/archive`, "POST", { archived: true })).status, 200)
  }
  // Archiving from another view is picked up on reload, as the sidebar polls nothing here.
  await page.reload()
  await page.getByText("今天想完成什么？").waitFor()
  assert.equal(await page.locator(".session-list").getByRole("button", { name: "已归档会话一", exact: true }).count(), 0)

  await page.getByRole("button", { name: "设置" }).click()
  await page.getByRole("dialog", { name: "Harness 设置" }).getByRole("button", { name: "已归档会话", exact: true }).click()
  await page.locator(".archived-session-row").first().waitFor()
  assert.equal(await page.locator(".archived-session-row").count(), 2)
  assert.equal(await page.locator(".archived-session-copy strong").allInnerTexts().then(texts => texts.sort().join(",")), "已归档会话一,已归档会话二")

  // Restore one: it leaves the archived list and comes back to the sidebar.
  await page.locator(".archived-session-row").filter({ hasText: "已归档会话一" }).getByRole("button", { name: "取消归档", exact: true }).click()
  await page.locator(".archived-session-row").filter({ hasText: "已归档会话一" }).waitFor({ state: "detached" })
  assert.equal(await page.locator(".archived-session-row").count(), 1)
  assert.equal((await request(page, "sessions")).body.find(session => session.title === "已归档会话一").archived, false)

  // Archive it again, then batch delete both with 全选.
  for (const session of (await request(page, "sessions")).body) {
    if (!session.archived) await request(page, `sessions/${session.id}/archive`, "POST", { archived: true })
  }
  await page.locator(".archived-session-row").nth(1).waitFor()
  await page.getByRole("button", { name: "全选", exact: true }).click()
  assert.match(await page.locator(".settings-section-heading").innerText(), /已选择 2 个/)
  page.once("dialog", dialog => dialog.accept())
  await page.getByRole("button", { name: "删除所选", exact: true }).click()
  await page.getByText("已删除 2 个会话", { exact: false }).waitFor()
  await page.getByText("暂无已归档会话。", { exact: true }).waitFor()
  assert.deepEqual((await request(page, "sessions/all")).body, [])
})
