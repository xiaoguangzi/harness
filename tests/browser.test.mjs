import assert from 'node:assert/strict'
import { cp, mkdir, readFile, symlink, writeFile } from 'node:fs/promises'
import { pathToFileURL } from 'node:url'
import { join, resolve } from 'node:path'
import { execFileSync } from 'node:child_process'
import { chromium } from 'playwright'
import { test } from 'node:test'
import { createServer } from 'node:net'
import { desktop, serve, configure, api, respondToTitle } from "./support/desktop.mjs"

async function launch(t) {
  const { home, start } = await desktop(t, "browser")
  const project = join(home, 'project')
  await mkdir(project)
  const { app, page } = await start(project)
  await page.getByLabel('工作空间').click()
  await page.locator('.ws-tabs').getByText('浏览器').click()
  await page.getByLabel('网址').waitFor()
  return { page, app, project }
}

const site = (name, price) => (req, res) => {
  if (req.url === '/prices.csv') {
    res.writeHead(200, { 'content-disposition': 'attachment; filename="prices.csv"', 'content-type': 'text/csv' })
    return res.end(`${name},${price}`)
  }
  res.setHeader('content-type', 'text/html;charset=utf-8')
  res.end(`<!doctype html><title>${name}</title><style>body{font:15px system-ui;margin:9%;color:#23483a}input,select,button{padding:9px;margin:5px;border:1px solid #aaa;border-radius:6px}button{color:white;background:#25755c}</style>
  <h1>${name}</h1><p>产品报价</p><input aria-label="型号" placeholder="输入型号"><select><option>USD</option><option>CNY</option></select>
  <button onclick="document.querySelector('output').textContent=document.querySelector('input').value+' '+document.querySelector('select').value+' ${price}'">查看报价</button>
  <p><output></output></p><a href="/prices.csv">下载报价</a>`)
}

// Build the acceptance fixture through the existing approved shell, without
// introducing an Office generation dependency in the desktop client.
function workbook(rows) {
  return `python3 - <<'PY'
import zipfile, os
os.makedirs('outputs', exist_ok=True)
ns='http://schemas.openxmlformats.org/'
main=ns+'spreadsheetml/2006/main'
rel=ns+'officeDocument/2006/relationships'
def link(kind,target):
    return f'<Relationships xmlns="{ns}package/2006/relationships"><Relationship Id="rId1" Type="{rel}/{kind}" Target="{target}"/></Relationships>'
with zipfile.ZipFile('outputs/compare.xlsx','w') as z:
    z.writestr('[Content_Types].xml', f'<Types xmlns="{ns}package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>')
    z.writestr('_rels/.rels',link('officeDocument','xl/workbook.xml'))
    z.writestr('xl/workbook.xml',f'<workbook xmlns="{main}" xmlns:r="{rel}"><sheets><sheet name="报价对比" sheetId="1" r:id="rId1"/></sheets></workbook>')
    z.writestr('xl/_rels/workbook.xml.rels',link('worksheet','worksheets/sheet1.xml'))
    data='<row r="1"><c r="A1" t="inlineStr"><is><t>来源</t></is></c><c r="B1" t="inlineStr"><is><t>报价 (CNY)</t></is></c></row>'
    for i,(name,price) in enumerate(${JSON.stringify(rows)},2):
        data+=f'<row r="{i}"><c r="A{i}" t="inlineStr"><is><t>{name}</t></is></c><c r="B{i}"><v>{price}</v></c></row>'
    z.writestr('xl/worksheets/sheet1.xml',f'<worksheet xmlns="{main}"><sheetData>{data}</sheetData></worksheet>')
PY`
}
function reply(res, index, name, input, text = '报价整理完成') {
  res.writeHead(200, { 'content-type': 'text/event-stream' })
  const emit = event => res.write('data: ' + JSON.stringify(event) + '\n\n')
  emit({ type: 'message_start', message: { content: [] } })
  emit({ type: 'content_block_start', index: 0, content_block: name ? { type: 'tool_use', id: 'b' + index, name, input: {} } : { type: 'text', text: '' } })
  emit({ type: 'content_block_delta', index: 0, delta: name ? { type: 'input_json_delta', partial_json: JSON.stringify(input) } : { type: 'text_delta', text } })
  emit({ type: 'content_block_stop', index: 0 })
  emit({ type: 'message_delta', delta: { stop_reason: name ? 'tool_use' : 'end_turn' }, usage: { input_tokens: 100, output_tokens: 10 } })
  emit({ type: 'message_stop' })
  res.end()
}

test('Opening a page reveals the actual tab and leaves the result with the user', { timeout: 35000 }, async t => {
  const url = await serve(t, (req, res) => {
    res.setHeader('content-type', 'text/html;charset=utf-8')
    res.end(req.url === '/' ? '<title>搜索首页</title><form action="/results"><input name="q"><button>搜索</button></form>'
      : '<title>搜索结果</title><h1>圣诞节</h1>')
  })
  const actions = [{ action: 'open', url }, { action: 'snapshot' }, { action: 'type', ref: 1, text: '圣诞节' },
    { action: 'click', ref: 2 }, { action: 'wait', selector: 'h1' }]
  const subsequent = [{ action: 'open', url, visible: false }, { action: 'tabs' }]
  let nextTabs
  let index = 0
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    const second = index > actions.length
    const input = second ? subsequent[index - actions.length - 1] : actions[index]
    if (second && !input) nextTabs = message.messages.at(-1).content[0].content
    reply(res, ++index, input ? 'browser' : null, input, second ? '后台检查完成' : '搜索完成')
  })
  const { page, app } = await launch(t)
  await page.getByTitle('新建标签').click()
  await page.locator('.browser-tab').waitFor()
  assert.equal(await page.getByLabel('跟随 Agent').isChecked(), true)
  await page.getByLabel('跟随 Agent').uncheck()
  await page.getByTitle('关闭面板').click()
  await configure(page, gateway)
  await page.locator('.composer textarea').fill('使用内置浏览器打开搜索首页，搜索圣诞节')
  await page.getByLabel('发送').click()
  const approve = page.getByText('允许一次', { exact: true })
  await approve.click()
  await page.locator('.decision').filter({ hasText: 'snapshot' }).waitFor()
  const selected = page.locator('.browser-tab.selected')
  await selected.getByText('搜索首页').waitFor()
  await page.getByText('接管', { exact: true }).waitFor()
  for (const { action } of actions.slice(1)) {
    await page.locator('.decision').filter({ hasText: action }).getByText('允许一次').click()
  }
  await page.getByText('搜索完成', { exact: true }).waitFor()
  await page.getByText('当前 · 临时', { exact: true }).waitFor()
  await selected.getByText('搜索结果').waitFor()
  assert.equal(await page.getByLabel('网址').inputValue(), url + '/results?q=' + encodeURIComponent('圣诞节'))
  assert.equal(await page.locator('.browser-tab').count(), 2)
  assert.deepEqual(await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].contentView.children
    .filter(view => view.getVisible() && view.getBounds().height > 100)
    .map(view => [view.webContents.getTitle(), view.webContents.debugger.isAttached()])), [['搜索结果', false]])

  await page.locator('.composer textarea').fill('在后台检查首页和本轮的标签')
  await page.getByLabel('发送', { exact: true }).click()
  await approve.click()
  await page.locator('.decision').filter({ hasText: 'tabs' }).waitFor()
  await page.locator('.browser-tab').getByText('搜索首页').waitFor()
  assert.equal(await selected.getByText('搜索结果').isVisible(), true)
  await approve.click()
  await page.getByText('后台检查完成', { exact: true }).waitFor()
  assert.deepEqual(JSON.parse(nextTabs).tabs.map(tab => tab.title), ['搜索首页'])
  await page.locator('.browser-tab').getByText('搜索首页').waitFor({ state: 'detached' })
  await selected.getByTitle('关闭标签').click()
  await selected.getByText('新标签页').waitFor()
  await page.reload()
  await page.getByLabel('工作空间').click()
  assert.equal(await page.getByLabel('跟随 Agent').isChecked(), false)
})

test('Browser RPC → isolated tabs → CDP forms, handoff, download and Excel comparison', { timeout: 75000 }, async t => {
  const urls = [await serve(t, site('Pine', 310)), await serve(t, site('Maple', 275))]
  const rows = [], tasks = []
  let refs, jpeg, failure, index = 0
  for (const url of urls) {
    tasks.push(['open', { url, visible: false }], ['snapshot'], ['type', () => ({ ref: refs[0].ref, text: 'M1' })],
      ['select', () => ({ ref: refs[1].ref, value: 'CNY' })], ['click', () => ({ ref: refs[2].ref })],
      ['wait', { selector: 'output:not(:empty)' }], ['snapshot'])
  }
  tasks.push(['screenshot'], ['handoff'], ['download', { url: urls[1] + '/prices.csv' }], ['tabs'],
    ['bash', () => ({ command: workbook(rows) })], ['artifact_publish', { path: 'outputs/compare.xlsx', title: '供应商报价对比' }])
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    try {
      const message = JSON.parse(body)
      if (respondToTitle(res, message)) return
      if (!index) assert(message.tools.some(tool => tool.name === 'browser'))
      else {
        const result = message.messages.at(-1).content[0]
        const action = tasks[index - 1][0]
        assert(!result.is_error, `${action} ${String(result.content).slice(0, 300)}`)
        if (action === 'snapshot') {
          const { title, controls, text } = JSON.parse(result.content)
          refs = controls
          const price = /M1 CNY (\d+)/.exec(text)
          if (price) rows.push([title, Number(price[1])])
        }
        if (action === 'screenshot') jpeg = message.messages.at(-1).content.find(b => b.type === 'image')?.source.data
        if (action === 'tabs') assert.equal(JSON.parse(result.content).tabs.length, 2)
      }
      if (process.env.DEBUG_BROWSER) console.log(index, tasks[index]?.[0])
      const next = tasks[index++]
      if (!next) return reply(res, index)
      const [action, args] = next
      const input = typeof args === 'function' ? args() : args
      if (['bash', 'artifact_publish'].includes(action)) return reply(res, index, action, input)
      reply(res, index, 'browser', { action, ...input })
    } catch (e) { failure = e; reply(res, index) }
  })
  const { page, project } = await launch(t)
  await configure(page, gateway)
  await page.locator('.ws-tabs').getByText('文件').click()
  await page.locator('.composer textarea').fill('比较两个网站的 M1 报价并生成 Excel 表格')
  await page.getByLabel('发送').click()
  const done = page.getByText('报价整理完成', { exact: true })
  const approve = page.getByText('允许一次', { exact: true })
  const resume = page.getByText('交还控制', { exact: true })
  let resumed = false
  try {
    while (true) {
      await done.or(approve).or(resume).first().waitFor({ timeout: 12000 })
      if (failure) throw failure
      if (await done.isVisible()) break
      if (await resume.isVisible()) {
        assert.equal(await page.locator('.browser-tab').count(), 2)
        assert((await page.locator('.browser-viewport').boundingBox()).height > 100)
        await resume.click()
        await resume.waitFor({ state: 'hidden' })
        resumed = true
      } else {
        const decision = page.locator('.decision')
        const input = await decision.locator('pre').innerText()
        if (input.includes('snapshot')) await page.locator('.browser-ui').waitFor()
        await approve.click()
        await page.waitForFunction(old => document.querySelector('.decision pre')?.innerText !== old, input)
      }
    }
    assert(resumed)
    await page.getByLabel('发送', { exact: true }).waitFor()
    const trace = page.locator('.trace-toggle')
    assert.equal(await trace.getAttribute('aria-expanded'), 'false')
    assert.match(await trace.innerText(), /20 次工具调用/)
    await trace.click()
    // The screenshot splits the 18 browser calls into two groups and a media step.
    const activity = page.locator('.trace-body')
    await activity.getByText('已完成 14 次浏览器操作').waitFor()
    await activity.getByText('已截取页面并发送给模型').waitFor()
    await activity.getByText(/已完成 3 次浏览器操作/).waitFor()
    await trace.click()
    assert.deepEqual(rows, [['Pine', 310], ['Maple', 275]])
    assert(jpeg?.startsWith('/9j/'))
    assert.equal(await readFile(join(project, 'prices.csv'), 'utf8'), 'Maple,275')
    await page.locator('.browser-tab').first().waitFor({ state: 'detached' })
    await page.locator('.log .artifact-card').click()
    for (const text of ['Pine', '310', 'Maple', '275']) await page.locator('.grid-scroll').getByText(text, { exact: true }).waitFor()
    if (process.env.BROWSER_SCREENSHOT) await page.screenshot({ path: process.env.BROWSER_SCREENSHOT, scale: 'css' })
  } catch (e) { console.error('Step', index, failure, (await page.locator('body').innerText()).slice(-900)); throw e }
})

test('Manual browser tabs, navigation, download review, profile and workspace isolation', { timeout: 45000 }, async t => {
  const server = await serve(t, (req, res) => {
    if (req.url === '/prices.csv') return site('Pine', 310)(req, res)
    res.setHeader('content-type', 'text/html;charset=utf-8')
    res.end(`<title>${req.url.slice(1)}</title><a href="/prices.csv">下载</a><script>
      if(location.pathname === '/store') localStorage.setItem('color', 'green');
      document.title += ' ' + (localStorage.getItem('color') || 'empty') + ' ' + typeof require;
    </script>`)
  })
  const { app, page, project } = await launch(t)
  const select = page.getByLabel('新标签登录状态')
  const navigate = async (p, path, title) => {
    const input = p.getByLabel('网址')
    await input.fill(server + '/' + path)
    await input.press('Enter')
    await p.locator('.browser-tab.selected').getByText(title + ' undefined').waitFor()
  }
  const open = async () => {
    const n = await page.locator('.browser-tab').count()
    await page.getByTitle('新建标签').click()
    await page.locator('.browser-tab').nth(n).waitFor()
  }
  await navigate(page, 'store', 'store green')
  await navigate(page, 'next', 'next green')
  await page.getByTitle('后退', { exact: true }).click()
  await page.locator('.browser-tab.selected').getByText('store green').waitFor()
  await page.getByTitle('前进', { exact: true }).click()
  await page.locator('.browser-tab.selected').getByText('next green').waitFor()
  await open()
  await navigate(page, 'other', 'other empty')
  await page.locator('.browser-tab').getByText('next green').click()
  await page.locator('.browser-tab.selected').getByText('next green').waitFor()
  const visible = () => app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].contentView.children
    .filter(v => v.getVisible()).map(v => [v.webContents.getTitle(), v.getBounds().height]))
  assert.equal((await visible())[0][0], 'next green undefined')
  assert((await visible())[0][1] > 220)
  await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].contentView.children
    .find(v => v.getVisible()).webContents.executeJavaScript(`document.querySelector('a').click()`))
  await page.getByTitle('下载管理').click()
  await page.getByText('保存到工作区').click()
  await page.getByText('查看文件', { exact: true }).waitFor()
  assert.equal(await readFile(join(project, 'prices.csv'), 'utf8'), 'Pine,310')
  await page.getByTitle('下载管理').click()
  await page.locator('.ws-tabs').getByText('文件').click()
  await page.locator('.tree').getByText('prices.csv').first().waitFor()
  assert.deepEqual(await visible(), [])
  await page.locator('.ws-tabs').getByText('浏览器').click()
  await select.selectOption('workspace')
  await open()
  await navigate(page, 'store', 'store green')
  await open()
  await navigate(page, 'project', 'project green')
  await select.selectOption('persistent')
  await open()
  await navigate(page, 'shared', 'shared empty')
  await navigate(page, 'store', 'store green')
  const other = app.waitForEvent('window', { timeout: 10000 })
  await page.getByText('临时空间', { exact: true }).click()
  const second = await other
  second.setDefaultTimeout(6000)
  await second.getByLabel('工作空间').click()
  await second.locator('.ws-tabs').getByText('浏览器').click()
  await second.getByLabel('新标签登录状态').selectOption('workspace')
  await navigate(second, 'project2', 'project2 empty')
  await second.getByLabel('新标签登录状态').selectOption('persistent')
  await second.getByTitle('新建标签').click()
  await second.locator('.browser-tab').nth(1).waitFor()
  await navigate(second, 'shared2', 'shared2 green')
  await second.locator('.browser-tab.selected').getByTitle('关闭标签').click()
  await second.locator('.browser-tab.selected').getByText('project2 empty').waitFor()
  await second.getByLabel('网址').fill('file:///not-a-page')
  await second.getByLabel('网址').press('Enter')
  await second.getByText(/仅支持 HTTP/).waitFor()
})

test('Manual takeover pauses browser RPC and cancellation releases only the run tabs', { timeout: 30000 }, async t => {
  const url = await serve(t, site('Garden', 99))
  const actions = ['open', 'snapshot', 'handoff']
  let index = 0
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    if (respondToTitle(res, JSON.parse(body))) return
    const action = actions[index++]
    reply(res, index, action ? 'browser' : null, { action, ...(action === 'open' ? { url } : {}) })
  })
  const { page } = await launch(t)
  await page.getByTitle('新建标签').click()
  await page.locator('.browser-tab').waitFor()
  await configure(page, gateway)
  await page.locator('.composer textarea').fill('等待我接管')
  await page.getByLabel('发送').click()
  const approve = page.getByText('允许一次', { exact: true })
  await approve.click()
  await page.locator('.decision').filter({ hasText: 'snapshot' }).waitFor()
  await page.locator('.browser-tab').getByText('Garden').click()
  await page.getByText('接管', { exact: true }).click()
  const resume = page.getByText('交还控制', { exact: true })
  await resume.waitFor()
  await approve.click()
  await page.locator('.decision').waitFor({ state: 'hidden' })
  await page.waitForTimeout(300)
  assert.equal(index, 2)
  await resume.click()
  await page.locator('.decision').filter({ hasText: 'handoff' }).waitFor()
  await page.locator('.ws-tabs').getByText('文件').click()
  await approve.click()
  await resume.waitFor()
  await page.getByLabel('停止任务').click()
  await page.getByText('已停止', { exact: true }).waitFor()
  await page.locator('.browser-tab').filter({ hasText: 'Garden' }).waitFor({ state: 'detached' })
  assert.equal(await page.locator('.browser-tab').count(), 1)
  assert.equal(index, 3)
})

// Short temporary homes keep .harness/chrome/run/<pid>.sock below macOS's
// Unix socket path limit. Never open the user's personal browser profile.
async function chromeFixture(t, home) {
  const dir = join(home, '.harness/chrome/run')
  await mkdir(dir, { recursive: true })
  await mkdir(join(home, 'harness-extension'))
  await writeFile(join(home, 'harness-extension/manifest.json'), '{}')
  await writeFile(join(dir, '1.token'), 'fixture')
  const calls = []
  const host = createServer(socket => {
    let pending = Buffer.alloc(0)
    socket.on('data', bytes => {
      pending = Buffer.concat([pending, bytes])
      while (pending.length >= 4 && pending.length >= pending.readUInt32LE() + 4) {
        const end = 4 + pending.readUInt32LE()
        const message = JSON.parse(pending.subarray(4, end))
        pending = pending.subarray(end)
        if (message.id) calls.push(message)
        const result = message.token === 'fixture'
          ? { ok: true, hello: { protocol: 2, browser: 'Chrome', version: '1', instance: 'test-profile' } }
          : { id: message.id, result: { text: 'Shared Chrome tab' } }
        const data = Buffer.from(JSON.stringify(result))
        const size = Buffer.alloc(4)
        size.writeUInt32LE(data.length)
        socket.write(Buffer.concat([size, data]))
      }
    })
  })
  await new Promise((resolve, reject) => host.once('error', reject).listen(join(dir, '1.sock'), resolve))
  t.after(() => { host.close() })
  return calls
}

test('A single turn uses both browsers, with one-turn slash overrides', { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, 'br')
  const calls = await chromeFixture(t, home)
  await writeFile(join(home, '.harness/settings.json'), JSON.stringify({ chrome: true }))
  const requests = []
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    requests.push(message)
    const n = requests.length
    if (n === 2) reply(res, n, 'chrome_tabs', {})
    else if (n === 3) reply(res, n, 'browser', { action: 'tabs' })
    else reply(res, n, null, null, '本轮结束' + n)
  })
  const { page } = await start(home)
  await page.getByText('今天想完成什么？').waitFor()
  await configure(page, gateway)
  const send = async prompt => {
    await page.locator('.composer textarea').fill(prompt)
    await page.getByLabel('发送', { exact: true }).click()
  }
  const done = n => page.getByText('本轮结束' + n, { exact: true }).waitFor()
  const browsers = i => requests[i - 1].tools.map(t => t.name).filter(n => ['browser', 'chrome_tabs'].includes(n)).sort()
  await send('/chrome 查看共享页面')
  await done(1)
  assert.deepEqual(browsers(1), ['chrome_tabs'])
  assert.match(JSON.stringify(requests[0].messages.at(-1)), /查看共享页面/)
  await send('比较本地页面和 Chrome 已分享的页面')
  const approve = page.locator('.decision').filter({ hasText: 'tabs' }).getByText('允许一次')
  await approve.waitFor()
  await page.locator('.composer textarea').fill('/chrome 补充检查共享页面')
  // Keep the current approval active. Steer intentionally revokes pending
  // admissions; queued input still cannot expand this turn's browser access.
  await page.getByLabel('排队发送').click()
  await page.waitForFunction(() => document.querySelector('.composer textarea')?.value === '')
  await approve.click()
  await done(4)
  for (const n of [2, 3, 4]) assert.deepEqual(browsers(n), ['browser', 'chrome_tabs'])
  assert.match(JSON.stringify(requests[1].system), /both in one task/)
  assert.match(JSON.stringify(requests[2].messages.at(-1)), /Shared Chrome tab/)
  const messages = requests[3].messages
  assert.match(JSON.stringify(messages), /补充检查共享页面/)
  const result = messages.flatMap(m => m.content).find(block => block.tool_use_id === 'b3')
  assert.deepEqual(JSON.parse(result.content).tabs, [])
  const task = (await api(page, 'tasks')).body[0]
  assert.equal(task.browser_mode, 'auto')
  assert.deepEqual(calls.map(c => [c.session, c.method]), [[task.session_id, 'tabs']])
  await send('/browser 检查本地页面')
  await done(5)
  assert.deepEqual(browsers(5), ['browser'])
  assert.match(JSON.stringify(requests[4].messages.at(-1)), /检查本地页面/)
  await send('继续对比')
  await done(6)
  assert.deepEqual(browsers(6), ['browser', 'chrome_tabs'])
})

test('Explicit Chrome access ends on cancellation and respects Minimal mode', { timeout: 35000 }, async t => {
  const { home, start } = await desktop(t, 'br')
  const calls = await chromeFixture(t, home)
  await writeFile(join(home, '.harness/settings.json'), JSON.stringify({ chrome: true, desktop: { chrome: false } }))
  const tools = []
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    tools.push(message.tools.map(t => t.name))
    if (tools.length === 1) reply(res, 1, 'chrome_navigate', { url: 'https://example.com' })
    else reply(res, 2, null, null, '恢复自动选择')
  })
  const { page } = await start(home)
  await page.getByText('今天想完成什么？').waitFor()
  await configure(page, gateway)
  const send = async prompt => {
    await page.locator('.composer textarea').fill(prompt)
    await page.getByLabel('发送', { exact: true }).click()
  }
  await send('/chrome')
  await page.locator('.note').filter({ hasText: 'test-profile' }).waitFor()
  assert.deepEqual((await api(page, 'tasks')).body, [])
  assert.equal((await api(page, 'tasks', 'POST', { prompt: '/chrome 查看', tool_mode: 'minimal' })).status, 400)
  await send('/chrome 打开示例页')
  await page.locator('.decision').getByText('允许一次').waitFor()
  const task = (await api(page, 'tasks')).body[0]
  assert.equal((await api(page, 'tasks/' + task.id + '/cancel', 'POST', {})).status, 200)
  await send('继续')
  await page.getByText('恢复自动选择', { exact: true }).waitFor()
  assert(tools[0].includes('chrome_navigate'))
  assert(!tools[0].includes('browser'))
  assert(tools[1].includes('browser'))
  assert(!tools[1].some(t => t.startsWith('chrome_')))
  assert.deepEqual(calls, [])
})

// Set HARNESS_TEST_CHROME to a Chrome for Testing executable on macOS.
// Only the model responses are scripted. Both browsers use the actual drivers.
test('Chrome extension → native host → Electron, alternating page reads', {
  timeout: 60000, skip: process.platform !== 'darwin' || !process.env.HARNESS_TEST_CHROME,
}, async t => {
  const { home, start } = await desktop(t, 'br')
  const env = { HOME: home, CFFIXED_USER_HOME: home, PATH: process.env.PATH, LANG: 'en_US.UTF-8' }
  const support = join(home, 'Library/Application Support')
  const profile = join(support, 'Google/Chrome')
  await mkdir(profile, { recursive: true })
  const run = command => execFileSync(resolve('target/debug/harness'), ['chrome', command], { env, encoding: 'utf8' })
  run('install')
  // Different Chrome for Testing builds look in the Chrome or Chromium tree.
  for (const family of ['Google/Chrome for Testing', 'Chromium']) {
    await cp(join(profile, 'NativeMessagingHosts'), join(support, family, 'NativeMessagingHosts'), { recursive: true })
  }
  const extension = join(home, 'harness-extension')
  const context = await chromium.launchPersistentContext(profile, {
    env, executablePath: process.env.HARNESS_TEST_CHROME, headless: true,
    ignoreDefaultArgs: ['--disable-extensions'],
    args: ['--disable-extensions-except=' + extension, '--load-extension=' + extension, '--disable-sync'],
  })
  try {
    if (!context.serviceWorkers().length) await context.waitForEvent('serviceworker', { timeout: 7000 })
    for (let i = 0; i < 20 && !run('status').includes('browser: connected to '); i++)
      await new Promise(resolve => setTimeout(resolve, 250))
    assert.match(run('status'), /browser: connected to /)
    await writeFile(join(home, '.harness/settings.json'), JSON.stringify({ chrome: true }))
    const url = await serve(t, (req, res) => {
      res.setHeader('content-type', 'text/html; charset=utf-8')
      res.end(req.url === '/external' ? '<title>External</title><h1>Chrome result 971</h1>'
        : '<title>Internal</title><h1>Electron result 572</h1>')
    })
    const results = []
    const gateway = await serve(t, async (req, res) => {
      let data = ''
      for await (const chunk of req) data += chunk
      const message = JSON.parse(data)
      if (respondToTitle(res, message)) return
      const result = message.messages.at(-1).content[0]
      if (result.type === 'tool_result') results.push(result.content)
      const step = results.length
      if (result.is_error) return reply(res, step, null, null, '联调失败')
      if (step === 0) return reply(res, step, 'chrome_tabs', {})
      if (step === 1) return reply(res, step, 'chrome_navigate', { url: url + '/external' })
      if (step === 2) return reply(res, step, 'browser', { action: 'open', url: url + '/internal' })
      if (step === 3) return reply(res, step, 'chrome_read_page', { tab: Number(/Tab (\d+)/.exec(results[1])?.[1]), format: 'text' })
      if (step === 4) return reply(res, step, 'browser', { action: 'snapshot' })
      reply(res, step, null, null, '联调完成')
    })
    const project = join(home, 'project')
    await mkdir(project)
    const { page } = await start(project)
    await page.getByText('今天想完成什么？').waitFor()
    await configure(page, gateway)
    await page.locator('.composer textarea').fill('分别用 Chrome 和内置浏览器打开两个测试页面，对比内容')
    await page.getByLabel('发送', { exact: true }).click()
    for (const action of ['chrome_navigate', 'open', 'snapshot']) {
      const approve = page.locator('.decision').filter({ hasText: action }).getByText('允许一次')
      const failed = page.locator('.answer').getByText('联调失败')
      await approve.or(failed).waitFor()
      assert(!await failed.isVisible(), String(results.at(-1)))
      await approve.click()
    }
    await page.locator('.answer').getByText(/联调完成|联调失败/).waitFor()
    assert.match(results[3], /Chrome result 971/)
    assert.match(results[4], /Electron result 572/)
    await page.locator('.browser-tab.selected').getByText('Internal').waitFor()
    assert(context.pages().some(p => p.url() === url + '/external'))
  } finally {
    await context.close()
  }
})

test('Workspace HTML opens through the browser tool and file URL, renders local assets and stays isolated', { timeout: 45000 }, async t => {
  const { page, project } = await launch(t)
  const path = '输出/demo page.html'
  await mkdir(join(project, '输出/assets'), { recursive: true })
  await writeFile(join(project, path), `<!doctype html><title>未加载</title>
    <link rel="stylesheet" href="assets/style.css"><button>测试</button>
    <script type="module" src="assets/main.js"></script>`)
  await writeFile(join(project, '输出/assets/style.css'), 'button { color: rgb(32, 51, 78) }')
  await writeFile(join(project, '输出/assets/main.js'), `
    const button = document.querySelector('button')
    button.onclick = () => button.textContent = '点击成功'
    const blocked = await Promise.all(['../private.js', 'assets/link.js', '.hidden.js', 'secret.txt'].map(async path => {
      try { return !(await fetch(path)).ok } catch { return true }
    }))
    document.title = [location.protocol, getComputedStyle(button).color, typeof require, blocked.every(Boolean)].join(' ')
  `)
  await writeFile(join(project, 'private.js'), 'private')
  await writeFile(join(project, '输出/.hidden.js'), 'private')
  await writeFile(join(project, '输出/secret.txt'), 'private')
  await symlink(join(project, 'private.js'), join(project, '输出/assets/link.js'))
  const title = 'harness-preview: rgb(32, 51, 78) undefined true'
  const actions = [{ action: 'open', path }, { action: 'snapshot' }, { action: 'click', ref: 1 }, { action: 'snapshot' },
    { action: 'navigate', url: pathToFileURL(join(project, path)).href + '?demo=1#top' }, { action: 'snapshot' }]
  const requests = []
  const gateway = await serve(t, async (req, res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    const message = JSON.parse(body)
    if (respondToTitle(res, message)) return
    const action = actions[requests.length]
    requests.push(message)
    reply(res, requests.length, action ? 'browser' : null, action, '本地页面检查完成 [查看页面](输出/demo%20page.html)')
  })
  await configure(page, gateway)
  await page.getByTitle('关闭面板').click()
  await page.locator('.composer textarea').fill('打开输出目录中的 HTML，验证按钮')
  await page.getByLabel('发送').click()
  for (const [index, action] of actions.entries()) {
    const decision = page.locator('.decision').filter({ hasText: action.action })
    await decision.waitFor()
    if (!index) {
      assert.match(JSON.stringify(requests[0].system), /outputs\/index.html/)
      const tool = requests[0].tools.find(tool => tool.name === 'browser')
      assert.equal(tool.input_schema.properties.path.type, 'string')
    } else {
      const result = requests[index].messages.at(-1).content[0]
      assert(!result.is_error, String(result.content))
      if (index === 1) await page.locator('.browser-tab.selected').getByText(title).waitFor()
      if (index === 4) assert.equal(JSON.parse(result.content).text, '点击成功')
    }
    await decision.getByText('允许一次').click()
  }
  await page.locator('.answer').getByText(/本地页面检查完成/).waitFor()
  await page.getByText('当前 · 临时').waitFor()
  const snapshot = JSON.parse(requests.at(-1).messages.at(-1).content[0].content)
  assert.equal(snapshot.title, title)
  assert.match(snapshot.url, /\?demo=1#top$/)
  assert(!snapshot.url.includes(project))
  await page.locator('.ws-tabs').getByText('文件').click()
  await page.locator('.tree').getByText('输出', { exact: true }).first().click()
  await page.locator('.tree').getByText('demo page.html').first().click()
  await page.getByText('在内置浏览器打开', { exact: true }).click()
  await page.locator('.browser-tab.selected').getByText(title).waitFor()
  assert.equal(await page.locator('.browser-tab').count(), 2)
  const address = page.getByLabel('网址')
  for (const [bad, reason] of [['file:///etc/test.html', /只能预览/], ['输出/missing.html', /无法预览/], ['../test.html', /只能预览/]]) {
    await address.fill(bad)
    await address.press('Enter')
    await page.locator('.browser-error').getByText(reason).waitFor()
    assert.equal(await page.locator('.browser-tab').count(), 2)
  }
  await page.locator('.log .delivery').getByText('浏览器打开', { exact: true }).click()
  await page.locator('.browser-tab').nth(2).getByText(title).waitFor()
})
