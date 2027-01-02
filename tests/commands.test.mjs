import assert from "node:assert/strict"
import { test } from "node:test"
import { chat, api } from "./support/desktop.mjs"

test("Desktop slash commands run in the UI instead of failing as unknown skills", { timeout: 60000 }, async t => {
  const page = await chat(t, "commands", { cache_read_input_tokens: 900 })

  const box = page.locator("textarea")
  const send = async text => { await box.fill(text); await page.getByLabel("发送").click() }
  const note = text => page.locator(".note").filter({ hasText: text }).waitFor()

  await send("/help")
  await note("可用命令：")
  assert.equal(await box.inputValue(), "")

  await send("/skills")
  await page.getByLabel("加载技能", { exact: true }).waitFor()
  await page.getByLabel("关闭设置").click()
  await send("/mcp")
  await page.getByLabel("加载MCP 连接器").waitFor()
  await page.getByLabel("关闭设置").click()
  await send("/reload-plugins")
  await note("已重新加载 Skills、命令和插件")

  await send("/model")
  await note("当前模型：local/test")
  await send("/model local/test")
  await note("模型已切换为 local/test")
  await send("/model nope/missing")
  await page.getByRole("alert").filter({ hasText: "未找到模型 nope/missing" }).waitFor()
  assert.equal(await box.inputValue(), "/model nope/missing")

  await send("/effort")
  await note("当前思考强度：")
  await send("/effort low")
  await note("思考强度已设置为 low")
  await send("/sandbox")
  await note("完全访问：")
  await send("/agents")
  await page.locator(".note").filter({ hasText: /可用子代理：|当前没有可用的子代理类型/ }).waitFor()
  await send("/nope")
  await page.getByRole("alert").filter({ hasText: "未知命令 /nope" }).waitFor()

  // Create a task, then run commands that need its session.
  await box.fill("你好")
  await page.getByLabel("发送").click()
  await page.locator(".answer").getByText("完成", { exact: true }).waitFor()

  await send("/permissions default")
  await note("权限模式已切换为 default")
  const tasks = (await api(page, "tasks")).body
  assert.equal(tasks[0].permission_mode, "default")
  await send("/permissions rules")
  await note("当前权限模式：default")
  await send("/usage")
  await note("上下文占用：")
  await send("/tools")
  await note("可用工具：")
  await send("/tasks")
  await note("当前没有正在运行的子代理或后台任务")
  await send("/rewind")
  await note("可回退到之前的提示")
  await send("/rewind 1 conversation")
  await page.getByRole("status").filter({ hasText: "原提示已放回输入框" }).waitFor()
  await page.waitForFunction(() => document.querySelector("textarea")?.value === "你好")
  await page.getByLabel("发送").click()
  await page.locator(".answer").getByText("完成", { exact: true }).last().waitFor()
  await send("/compact")
  await page.locator(".note").filter({ hasText: /上下文已压缩|会话已压缩/ }).waitFor()
  await note(/摘要输入 .*缓存命中 900（90.0%）.*输出 10/)
  await send("/plugins")
  await page.getByRole("dialog", { name: "Harness 设置" }).getByRole("heading", { name: "插件", exact: true }).waitFor()
  await page.getByLabel("关闭设置").click()

  await send("/browser")
  await note("已打开 Harness 内置浏览器")
  await page.getByLabel("网址").waitFor()
  assert.equal((await api(page, "tasks")).body[0].browser_mode, "auto")
  await send("/chrome")
  await note("extension: not installed")
  await send("/chrome 打开账号主页")
  await page.getByRole("alert").filter({ hasText: "Chrome extension is not installed" }).waitFor()
})

test("Desktop offers a single project initialization command", { timeout: 60000 }, async t => {
  const page = await chat(t, "instructions")
  const send = async text => {
    await page.locator("textarea").fill(text)
    await page.getByLabel("发送", { exact: true }).click()
  }
  await send("/help")
  const help = await page.locator(".note").filter({ hasText: "可用命令：" }).innerText()
  assert.match(help, /\/init .*AGENTS\.md/)
  assert.doesNotMatch(help, /\/instructions|--preview|--deep|--check/)
  await send("/init")
  await page.locator(".answer").getByText("完成", { exact: true }).waitFor()
})
