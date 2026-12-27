import assert from "node:assert/strict"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop } from "./support/desktop.mjs"

test("Appearance → 深色 / 浅色 / 跟随系统 switch the palette, persist and sync across reloads", { timeout: 60000 }, async t => {
  const { home, start } = await desktop(t, "appearance")
  await mkdir(join(home, "project"))
  let app, page
  const launch = async () => {
    ;({ app, page } = await start(join(home, "project"), "zh_CN.UTF-8"))
    await page.getByText("今天想完成什么？").waitFor()
  }
  const theme = () => page.evaluate(() => document.documentElement.dataset.theme)
  const background = () => page.evaluate(() => getComputedStyle(document.documentElement).backgroundColor)
  const storedMode = async () => {
    for (let attempt = 0; attempt < 40; attempt++) {
      try { return JSON.parse(await readFile(join(home, "app", "appearance.json"), "utf8")).mode }
      catch { await new Promise(accept => setTimeout(accept, 50)) }
    }
    return undefined
  }
  try {
    await launch()
    // The system preference decides a fresh launch; this fixture has no stored mode.
    const initial = await theme()
    assert.ok(initial === "dark" || initial === "light", `unexpected initial theme ${initial}`)

    await page.getByRole("button", { name: "设置", exact: true }).click()
    const search = page.getByRole("searchbox", { name: "搜索设置" })
    await search.fill("mcp")
    assert.equal(await page.locator(".settings-nav").getByRole("button", { name: "插件", exact: true }).count(), 1)
    assert.equal(await page.getByRole("button", { name: "外观", exact: true }).count(), 0)
    await search.press("Escape")
    assert.equal(await search.inputValue(), "")
    await search.fill("主题")
    await page.getByRole("button", { name: "外观", exact: true }).click()
    assert.equal(await search.inputValue(), "")
    await page.getByRole("group", { name: "外观模式" }).waitFor()
    const systemPressed = await page.getByRole("button", { name: /跟随系统/ }).getAttribute("aria-pressed")
    assert.equal(systemPressed, "true")

    await page.getByTitle("浅色", { exact: true }).click()
    assert.equal(await page.getByRole("button", { name: /浅色/ }).getAttribute("aria-pressed"), "true")
    assert.equal(await theme(), "light")
    assert.equal(await page.evaluate(() => document.documentElement.style.colorScheme), "light")
    assert.deepEqual(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--canvas").trim()), "#fff")
    assert.match(await background(), /255, 255, 255/)

    // Stored locally, outside the project settings.
    assert.equal(await storedMode(), "light")
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), "light")

    await page.getByTitle("深色", { exact: true }).click()
    assert.deepEqual(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--canvas").trim()), "#181818")

    await page.getByTitle("浅色", { exact: true }).click()
    assert.equal(await theme(), "light")
    await page.getByLabel("关闭设置").click()
    assert.equal(await theme(), "light")
    assert.equal(await storedMode(), "light")

    // A new launch paints the stored light palette before the page script runs.
    await app.close()
    await launch()
    assert.equal(await theme(), "light")
    assert.match(await background(), /255, 255, 255/)

    await page.getByRole("button", { name: "设置", exact: true }).click()
    await page.getByRole("button", { name: "外观", exact: true }).click()
    await page.getByTitle("跟随系统", { exact: true }).click()
    assert.ok(["dark", "light"].includes(await theme()))
    assert.equal(await storedMode(), "system")

    // The shell rejects an unknown mode and keeps the current one.
    const invalid = await page.evaluate(async () => {
      const response = await fetch("/desktop/appearance", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ mode: "midnight" }) })
      return { status: response.status, body: await response.json() }
    })
    assert.equal(invalid.status, 400)
    assert.equal(await storedMode(), "system")
  } catch (error) {
    if (page && !page.isClosed()) console.error(await page.locator("body").innerText())
    throw error
  }
})
