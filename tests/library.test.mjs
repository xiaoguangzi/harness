import assert from "node:assert/strict"
import { mkdir, writeFile, readFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, api } from "./support/desktop.mjs"

const skill = "---\nname: notes\ndescription: Organize review notes\n---\nReview $ARGUMENTS\n"

async function open(t) {
  const { home, start } = await desktop(t, "library")
  const { page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  const see = text => page.getByText(text, { exact: true }).waitFor()
  const item = text => page.locator(".library-installed .library-item").filter({ hasText: text })
  const enable = async label => {
    await page.getByLabel("加载" + label, { exact: true }).check()
    await see("已开启" + label + "加载")
  }
  await button("设置").click()
  await button("插件").click()
  await page.locator(".library-sources .switch-row").first().waitFor()
  return { home, page, button, see, item, enable }
}

test("Plugin switches and marketplaces stay in full-width rows at desktop and mobile widths", async t => {
  const { page } = await open(t)
  const markets = page.getByRole("button", { name: /内置市场/ })
  await markets.first().waitFor()
  for (const width of [1464, 390]) {
    await page.setViewportSize({ width, height: 856 })
    const contentWidth = await page.locator(".library-body").evaluate(el => el.clientWidth)
    for (const rows of [page.locator(".library-sources .switch-row"), markets]) {
      assert.ok(await rows.evaluateAll((elements, expected) => elements.length > 0 && elements.every(el =>
        el.offsetWidth === expected && getComputedStyle(el).borderInlineWidth === "0px"
      ), contentWidth))
    }
    assert.ok(await page.locator(".settings-scroll").evaluate(el => el.scrollWidth <= el.clientWidth))
  }
})

test("Desktop library applies skill and MCP changes without reopening the workspace", { timeout: 45000 }, async t => {
  const { home, page, button, see, item, enable } = await open(t)
  const tools = async () => (await api(page, "tools")).body.map(tool => tool.name)
  const launches = join(home, "launches")
  const script = join(home, "server.cjs")
  await writeFile(script, `
    require("fs").appendFileSync(process.argv[2], "x")
    require("readline").createInterface({input: process.stdin}).on("line", line => {
      const {id, method, params} = JSON.parse(line)
      if (id === undefined) return
      const result = method === "initialize" ?
        {protocolVersion: params.protocolVersion, capabilities:{tools:{}}, serverInfo:{name:"fixture",version:"1"}} :
        {tools:[{name:"lookup",inputSchema:{type:"object",properties:{}}}]}
      console.log(JSON.stringify({jsonrpc:"2.0", id, result}))
    })
  `)
  await button("技能").click()
  await enable("技能")
  await button("添加技能").click()
  await page.getByLabel("SKILL.md 内容").fill(skill)
  await button("保存技能").click()
  await item("/notes").click()
  await button("停用技能").click()
  await item("已停用").waitFor()
  assert.deepEqual((await api(page, "info")).body.skills, [])
  assert.equal((await api(page, "extensions/skills", "POST", { text: skill })).status, 400)
  await item("/notes").click()
  await button("启用技能").click()
  await see("已启用技能")
  assert.equal((await api(page, "info")).body.skills[0].name, "notes")
  await button("MCP 连接器").click()
  await button("导入 JSON").click()
  const input = { mcpServers: { local: { command: process.execPath, args: [script, launches], tools: { lookup: { approval_mode: "prompt" } } } } }
  await page.getByLabel("粘贴 JSON 配置").fill(JSON.stringify(input))
  await button("导入并保存").click()
  await item("MCP 已关闭").waitFor()
  await enable("MCP 连接器")
  await item("已连接 · 1 个工具").click()
  await see("mcp__local__lookup")
  assert.ok((await tools()).includes("mcp__local__lookup"))
  await button("编辑").click()
  await button("保存 MCP 配置").click()
  await see("已保存 MCP 配置")
  assert.deepEqual((await api(page, "mcp-servers")).body.servers[0].config.tools, input.mcpServers.local.tools)
  await button("重新加载扩展").click()
  await see("已重新加载扩展")
  assert.equal(await readFile(launches, "utf8"), "x")
  await button("全部").click()
  await page.setViewportSize({ width: 780, height: 650 })
  const search = page.getByLabel("搜索我的插件")
  await search.fill("lookup")
  assert.equal(await item("/notes").count(), 0)
  assert.equal(await item("local").count(), 1)
  await search.fill("")
  assert.equal(await page.locator(".settings-scroll").evaluate(el => el.scrollWidth <= el.clientWidth), true)
  await item("local").click()
  await button("停用服务").click()
  await see("已停用服务")
  assert.ok(!(await tools()).includes("mcp__local__lookup"))
  await item("local").click()
  await button("启用服务").click()
  await item("已连接 · 1 个工具").click()
  await button("删除服务").click()
  await button("确认删除服务").click()
  await see("已删除服务")
  assert.equal((await api(page, "mcp-servers")).body.servers.length, 0)
  assert.ok(!(await tools()).includes("mcp__local__lookup"))
})

test("Desktop plugin discovery, typed settings, secret retention and removal from a local marketplace", { timeout: 45000 }, async t => {
  const { home, page, button, see, item, enable } = await open(t)
  const market = join(home, "market")
  for (const dir of [".claude-plugin", "review/.claude-plugin", "review/skills/notes"]) await mkdir(join(market, dir), {recursive:true})
  await writeFile(join(market, ".claude-plugin/marketplace.json"), JSON.stringify({
    name:"team", plugins:[{name:"review",source:"./review",description:"Review code",category:"开发"}],
  }))
  await writeFile(join(market, "review/.claude-plugin/plugin.json"), JSON.stringify({
    name:"review", version:"1.0.0", userConfig:{
      token:{ type:"string", title:"Access token", sensitive:true },
      count:{ type:"number", title:"Count", min:1, max:10 },
      publish:{ type:"boolean", title:"Publish" },
    },
  }))
  await writeFile(join(market, "review/skills/notes/SKILL.md"), skill)
  await enable("技能")
  await enable("插件包")
  await button("管理市场").click()
  await page.getByLabel("市场来源").fill(market)
  await button("添加市场").click()
  await see("已添加市场")
  await page.getByText("team", {exact:true}).click()
  await page.getByRole("button", { name: /review.*开发/i }).click()
  await page.getByLabel("Access token").fill("fixture-secret")
  await page.getByLabel("Count").fill("3")
  await page.getByLabel("Publish").selectOption("false")
  await button("安装插件").click()
  await item("已加载").waitFor()
  const detail = async () => (await api(page, "plugins")).body.plugins[0]
  const installed = await detail()
  assert.equal(installed.loaded, true)
  assert.ok(!JSON.stringify(installed).includes("fixture-secret"))
  assert.equal(installed.options.find(o=>o.key==="publish").value,false)
  await item("review").click()
  assert.equal(await page.getByLabel("Access token").inputValue(), "")
  await page.getByLabel("Count").fill("4")
  await button("保存配置").click()
  await see("已保存插件配置")
  assert.equal((await detail()).options.find(o=>o.key==="count").value,4)
  assert.equal((await detail()).options.find(o=>o.key==="token").configured,true)
  await button("全部").click()
  await item("/review:notes").waitFor()
  await item("已加载").click()
  await button("停用插件").click()
  await see("已停用插件")
  assert.equal(await item("/review:notes").count(), 0)
  await button("管理市场").click()
  await button("移除市场").click()
  await button("确认移除市场").click()
  await see("已移除市场")
  assert.equal(await detail(),undefined)
})

test("Add menu, conflicting imports and failed MCP connections preserve user configuration", { timeout: 30000 }, async t => {
  const { page, button, see, item, enable } = await open(t)
  await button("添加扩展").click()
  await button("添加 MCP").click()
  await page.getByLabel("服务名称").fill("missing")
  await page.getByLabel("启动命令").fill("/nonexistent/harness-fixture")
  await button("保存 MCP 配置").click()
  await item("missing").waitFor()
  await button("导入 JSON").click()
  await page.getByLabel("粘贴 JSON 配置").fill(JSON.stringify({ missing: { command: "other" } }))
  assert.equal(await button("导入并保存").isDisabled(), true)
  await page.getByLabel("允许覆盖 missing").check()
  assert.equal(await button("导入并保存").isEnabled(), true)
  await button("取消").click()
  const conflict = await api(page, "mcp-servers/import", "POST", {
    servers: { another: { command: "ignored" }, missing: { command: "other" } }, replace: [],
  })
  assert.equal(conflict.status, 400)
  const saved = (await api(page, "mcp-servers")).body.servers
  assert.equal(saved.length, 1)
  assert.equal(saved[0].config.command, "/nonexistent/harness-fixture")
  await enable("MCP 连接器")
  await item("连接失败").click()
  await button("重试连接").click()
  await see("已重新加载扩展")
  await page.locator(".library-detail").getByRole("alert").waitFor()
  assert.equal((await api(page, "extensions/skills", "POST", {text: skill.replace("notes", "../escape")})).status, 400)
})
