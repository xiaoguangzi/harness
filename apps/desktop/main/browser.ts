import { BrowserWindow, session, WebContentsView, type Rectangle, type Session, type WebContents } from 'electron'
import { randomUUID } from 'node:crypto'
import WebSocket = require('ws')
import { pageAction, type Input } from './page'
import { htmlTarget, previewHandler, previewScheme } from './htmlPreview'

type Profile = 'temporary' | 'workspace' | 'persistent'
type Tab = { id: string; view: WebContentsView; profile: Profile; run?: string; task?: number;
  error?: string; used: number; throttled?: boolean; previewFolder?: string;
  pause?: { returned: Promise<boolean>; resolve: (ok: boolean) => void; requested: boolean } }
type Command = Input & { bounds?: Rectangle; profile?: Profile; id?: string; path?: string }
type Download = { id: string; url: string; tab: string; status: string; path?: string; controller?: AbortController }
type Connection = { url: string; token: string; workspace_id: string }
// A personal profile can be shared across windows. Its request filter must
// remain valid if the window that first created it has already closed.
const localPorts = new Set<string>()
const limit = 32 * 1024 * 1024
const maxInactive = 8

function address(raw?: string) {
  if (!raw || raw.length > 4096) throw Error('请输入网址')
  const url = new URL(raw)
  if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) throw Error('仅支持 HTTP 和 HTTPS 网址')
  return url.href
}

export class BrowserManager {
  private tabs = new Map<string, Tab>()
  private active?: string
  private clock = 0
  private runFocus = new Map<string, string>()
  private bounds?: Rectangle
  private downloads: Download[] = []
  private profiles = new Map<string, Session>()
  private ws?: WebSocket
  private closed = false
  private visible = true
  private readonly base: string
  private readonly localPort: string
  private readonly resetLayout = () => { this.bounds = undefined; this.layout() }
  constructor(private window: BrowserWindow, private server: Connection, private root: string, private contents: WebContents = window.webContents) {
    this.base = server.url + '/api/workspaces/' + server.workspace_id + '/'
    this.localPort = new URL(server.url).port
    localPorts.add(this.localPort)
    this.connect()
    contents.on('did-start-loading', this.resetLayout)
    window.once('closed', () => {
      this.shutdown()
    })
  }

  setActive(visible: boolean) {
    this.visible = visible
    this.layout()
  }

  shutdown() {
    if (this.closed) return
    this.ws?.close()
    for (const tab of this.tabs.values()) this.close(tab)
    this.closed = true
    localPorts.delete(this.localPort)
    if (!this.contents.isDestroyed()) this.contents.removeListener('did-start-loading', this.resetLayout)
    for (const profile of this.profiles.values()) profile.removeListener('will-download', this.requestDownload)
  }

  private connect() {
    if (this.closed) return
    const socket = this.ws = new WebSocket(this.base.replace('http:', 'ws:') + 'browser', {
      origin: 'app://harness', headers: { Authorization: 'Bearer ' + this.server.token }, maxPayload: 100000,
    })
    socket.on('error', () => socket.terminate())
    socket.on('close', () => {
      for (const tab of this.tabs.values()) if (tab.run) this.close(tab)
      if (!this.closed) setTimeout(() => this.connect(), 750)
    })
    socket.on('message', async raw => {
      const { id, method, run, task, params, keep, cwd } = JSON.parse(raw.toString())
      if (method === 'end') {
        this.runFocus.delete(run)
        for (const tab of this.tabs.values()) {
          if (tab.run !== run) continue
          if (tab.id !== keep) { this.close(tab); continue }
          // Transfer the live page, including form state and navigation
          // history, without granting any future run access to this tab.
          const debuggerSession = tab.view.webContents.debugger
          if (debuggerSession.isAttached()) debuggerSession.detach()
          tab.pause?.resolve(false)
          delete tab.pause
          delete tab.run
          delete tab.task
          this.active ??= tab.id
          this.touch(tab)
        }
        this.retain()
        this.layout()
        return
      }
      const reply = (data: object) => { if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ id, ...data })) }
      try { reply({ result: await this.command(params, run, task, cwd) }) }
      catch (e) { reply({ error: String(e).slice(0, 512) }) }
    })
  }

  private profile(key: string) {
    let ses = this.profiles.get(key)
    if (ses) return ses
    ses = session.fromPartition(key)
    ses.setPermissionRequestHandler((_wc, _name, reply) => reply(false))
    ses.setPermissionCheckHandler(() => false)
    ses.setDevicePermissionHandler(() => false)
    ses.setDisplayMediaRequestHandler((_req, reply) => reply({}))
    ses.webRequest.onBeforeRequest((req, done) => {
      const url = new URL(req.url)
      if (url.protocol === previewScheme + ':') {
        const source = req.initiatorOrigin
        return done({ cancel: !key.startsWith('temp-') || (source !== undefined && source !== previewScheme + '://local') })
      }
      done({ cancel: !['https:', 'http:', 'blob:', 'data:', 'ws:', 'wss:', 'about:'].includes(url.protocol)
        || localPorts.has(url.port) && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname) })
    })
    ses.on('will-download', this.requestDownload)
    this.profiles.set(key, ses)
    return ses
  }

  private requestDownload = (event: Electron.Event, item: Electron.DownloadItem, wc: Electron.WebContents) => {
    event.preventDefault()
    const tab = [...this.tabs.values()].find(t => t.view.webContents === wc)
    if (!tab || this.downloads.length >= 50) return
    try { this.downloads.unshift({ id: randomUUID(), tab: tab.id, url: address(item.getURL()), status: '待保存' }) }
    catch { tab.error = '仅支持直接 HTTP(S) 文件下载' }
  }

  private async save(item: Download, tab: Tab) {
    if (item.status !== '待保存') throw Error('下载已处理')
    item.status = '下载中'
    const controller = item.controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), 45000)
    try {
      const result = await tab.view.webContents.session.fetch(item.url, { signal: controller.signal })
      if (!result.ok || !result.body || Number(result.headers.get('content-length')) > limit) {
        await result.body?.cancel()
        throw Error('下载失败或超过 32 MiB')
      }
      const reader = result.body.getReader()
      const chunks: Uint8Array[] = []
      let size = 0
      while (true) {
        const chunk = await reader.read()
        if (chunk.done) break
        size += chunk.value.length
        if (size > limit) { controller.abort(); throw Error('文件超过 32 MiB') }
        chunks.push(chunk.value)
      }
      const filename = result.headers.get('content-disposition')?.match(/filename="([^"/]+)"/i)?.[1]
        || decodeURIComponent(new URL(result.url || item.url).pathname.split('/').pop() || 'download')
      const name = filename.replace(/[/\\":\x00-\x1f]/g, '_').replace(/^\.+/, '_').slice(0, 160)
      const upload = await fetch(this.base + 'files/upload?' + new URLSearchParams({ path: name }), {
        method: 'POST', redirect: 'error', signal: controller.signal, body: Buffer.concat(chunks),
        headers: { Authorization: 'Bearer ' + this.server.token, Origin: 'app://harness', 'X-Harness': 'desktop' },
      })
      if (!upload.ok) throw Error('无法写入工作区')
      item.path = (await upload.json()).path
      item.status = '已保存'
      return { path: item.path, size }
    } catch (e) { item.status = controller.signal.aborted ? '已取消或超限' : '失败'; throw e }
    finally { clearTimeout(timer); delete item.controller }
  }

  private layout() {
    if (this.closed) return
    for (const tab of this.tabs.values()) {
      const visible = this.visible && !!this.bounds && this.active === tab.id
      if (visible) {
        this.window.contentView.addChildView(tab.view)
        tab.view.setBounds(this.bounds!)
      }
      tab.view.setVisible(visible)
      // Keep the tab a run is driving live; all other hidden tabs are throttled.
      const throttled = !visible && !(tab.run && this.runFocus.get(tab.run) === tab.id)
      if (tab.throttled !== throttled) {
        tab.throttled = throttled
        const wc = tab.view.webContents
        if (!wc.isDestroyed()) wc.setBackgroundThrottling(throttled)
      }
    }
  }

  private touch(tab: Tab) {
    tab.used = ++this.clock
  }

  private retain() {
    // Evict the least recently used inactive tabs once the cap is exceeded.
    const idle = [...this.tabs.values()].filter(tab => tab.id !== this.active && !tab.run)
    if (idle.length <= maxInactive) return
    idle.sort((a, b) => a.used - b.used)
    for (const tab of idle.slice(0, idle.length - maxInactive)) this.close(tab)
  }

  private close(tab: Tab) {
    this.tabs.delete(tab.id)
    if (tab.run && this.runFocus.get(tab.run) === tab.id) this.runFocus.delete(tab.run)
    tab.pause?.resolve(false)
    for (const item of this.downloads) if (item.tab === tab.id) {
      item.controller?.abort()
      if (item.status === '待保存') item.status = '已取消'
    }
    if (!this.closed && !this.window.isDestroyed()) this.window.contentView.removeChildView(tab.view)
    const wc = tab.view.webContents
    if (!wc.isDestroyed()) wc.close({ waitForBeforeUnload: false })
    if (tab.profile === 'temporary') {
      const key = 'temp-' + tab.id
      const ses = this.profiles.get(key)
      if (tab.previewFolder !== undefined) ses?.protocol.unhandle(previewScheme)
      ses?.removeListener('will-download', this.requestDownload)
      if (ses) { ses.webRequest.onBeforeRequest(null); void ses.clearData().catch(() => {}) }
      this.profiles.delete(key)
    }
    if (this.active === tab.id) {
      this.active = [...this.tabs.keys()].at(-1)
      const next = this.active && this.tabs.get(this.active)
      if (next) this.touch(next)
    }
    this.layout()
  }

  private open(profile: Profile, run?: string, task?: number) {
    if (this.tabs.size >= 20) throw Error('请先关闭部分标签页')
    const id = randomUUID()
    const key = profile === 'workspace' ? 'persist:project-' + this.server.workspace_id :
      profile === 'persistent' ? 'persist:harness-personal' : 'temp-' + id
    const view = new WebContentsView({ webPreferences: {
      session: this.profile(key), sandbox: true, contextIsolation: true, nodeIntegration: false,
      webSecurity: true, allowRunningInsecureContent: false, disableDialogs: true, backgroundThrottling: true,
    } })
    const tab: Tab = { id, profile, run, task, view, used: ++this.clock }
    const wc = view.webContents
    wc.once('destroyed', () => { if (this.tabs.has(tab.id)) this.close(tab) })
    wc.setWindowOpenHandler(() => ({ action: 'deny' }))
    wc.on('will-attach-webview', e => e.preventDefault())
    wc.on('will-frame-navigate', e => {
      if (tab.previewFolder !== undefined && e.url.startsWith(previewScheme + '://local/')) return
      try { address(e.url) } catch { e.preventDefault() }
    })
    wc.on('will-redirect', e => { try { address(e.url) } catch { e.preventDefault() } })
    wc.on('did-fail-load', (_e, code, message, _url, main) => { if (main && code !== -3) tab.error = message })
    wc.on('did-start-navigation', e => { if (e.isMainFrame) delete tab.error })
    wc.on('render-process-gone', () => { tab.error = '页面已退出，请重新加载' })
    view.setBounds({ x: 0, y: 0, width: 960, height: 720 })
    view.setVisible(false)
    this.window.contentView.addChildView(view)
    this.tabs.set(id, tab)
    if (run) this.runFocus.set(run, id)
    // Only the selected conversation's activity handler may move the
    // user's focus. Background commands still have their own runFocus.
    if (!run) this.active = id
    this.retain()
    this.layout()
    return tab
  }

  private state(run?: string) {
    const tabs = [...this.tabs.values()].filter(tab => !run || tab.run === run).map(tab => {
      const wc = tab.view.webContents
      return { id: tab.id, title: wc.getTitle().slice(0, 160), url: wc.getURL().slice(0, 4096),
        loading: wc.isLoading(), back: wc.navigationHistory.canGoBack(), forward: wc.navigationHistory.canGoForward(),
        profile: tab.profile, task: tab.task, human: !tab.run || !!tab.pause, waiting: !!tab.pause?.requested, error: tab.error }
    })
    const active = run ? this.runFocus.get(run) ?? tabs.at(-1)?.id : this.active
    if (run) return { active, tabs }
    return { active, tabs, downloads: this.downloads.map(({ id, url, status, path }) => ({ id, url, status, path })) }
  }

  async command(input: Command, run?: string, task?: number, cwd?: string): Promise<unknown> {
    const { action } = input
    if (!run && action === 'layout') {
      const rect = input.bounds
      this.bounds = undefined
      if (rect && [rect.x, rect.y, rect.width, rect.height].every(Number.isFinite)) {
        const zoom = this.contents.getZoomFactor()
        const [width, height] = this.window.getContentSize()
        const x = Math.max(0, Math.round(rect.x * zoom)), y = Math.max(80, Math.round(rect.y * zoom))
        const w = Math.min(width - x, Math.round(rect.width * zoom)), h = Math.min(height - y, Math.round(rect.height * zoom))
        if (w > 0 && h > 0) this.bounds = { x, y, width: w, height: h }
      }
      this.layout()
      return {}
    }
    if (!run && (action === 'save' || action === 'cancel')) {
      const item = this.downloads.find(d => d.id === input.id)
      if (!item) throw Error('下载不存在')
      if (action === 'save') {
        const tab = this.tabs.get(item.tab)
        if (!tab) throw Error('来源标签已关闭')
        await this.save(item, tab)
      }
      else { item.controller?.abort(); this.downloads = this.downloads.filter(d => d !== item) }
      return this.state()
    }
    if (run) {
      // A manual takeover suspends further commands across this run. Returning
      // control cannot resurrect actions after cancellation or tab closure.
      for (const tab of this.tabs.values()) {
        if (tab.run === run && tab.pause && !await tab.pause.returned) throw Error('已结束接管')
      }
    }
    if (action === 'tabs') return this.state(run)
    const preview = action === 'open' || action === 'navigate' ? htmlTarget(input, this.root, cwd) : undefined
    if (action === 'open') {
      const url = preview?.url ?? (run || input.url ? address(input.url) : undefined)
      if (input.profile && !['temporary', 'workspace', 'persistent'].includes(input.profile)) throw Error('未知浏览配置')
      const tab = this.open(run || preview ? 'temporary' : input.profile || 'temporary', run, task)
      try {
        if (url) await this.navigate(tab, url, preview?.folder)
      } catch (error) {
        if (preview && this.tabs.has(tab.id)) this.close(tab)
        throw error
      }
      return this.state(run)
    }
    const tab = this.tabs.get(input.tab || this.state(run).active || '')
    if (!tab || (run && tab.run !== run)) throw Error('标签不存在或不属于当前任务')
    const wc = tab.view.webContents
    const check = () => {
      if (wc.isDestroyed() || (run && tab.pause)) throw Error('用户已接管，请等待交还控制')
    }
    check()
    switch (action) {
      case 'focus':
        if (run) this.runFocus.set(run, tab.id)
        else this.active = tab.id
        this.touch(tab)
        this.retain()
        this.layout()
        break
      case 'close': this.close(tab); break
      case 'return':
        if (run || !tab.pause) throw Error('当前无法交还控制')
        tab.pause.resolve(true)
        delete tab.pause
        break
      case 'take': case 'handoff': {
        if (!tab.run || !!run !== (action === 'handoff') || tab.pause) throw Error('当前无法交接')
        const { promise, resolve } = Promise.withResolvers<boolean>()
        tab.pause = { returned: promise, resolve, requested: !!run }
        if (run) this.runFocus.set(run, tab.id)
        this.active = tab.id
        this.touch(tab)
        this.retain()
        this.layout()
        if (!run) break
        if (!await promise) throw Error('标签已关闭')
        return { resumed: true }
      }
      case 'navigate': await this.navigate(tab, preview?.url ?? address(input.url), preview?.folder); break
      case 'back': if (wc.navigationHistory.canGoBack()) wc.navigationHistory.goBack(); break
      case 'forward': if (wc.navigationHistory.canGoForward()) wc.navigationHistory.goForward(); break
      case 'reload': wc.reload(); break
      case 'download': {
        if (!run || this.downloads.length >= 50) throw Error('无法创建下载')
        const item = { id: randomUUID(), url: address(input.url), tab: tab.id, status: '待保存' }
        this.downloads.unshift(item)
        return this.save(item, tab)
      }
      default:
        if (!run) throw Error('未知操作')
        const result = await pageAction(wc, input, check)
        check()
        return result
    }
    return this.state(run)
  }

  private async navigate(tab: Tab, url: string, folder?: string) {
    const wc = tab.view.webContents
    if (folder !== undefined) {
      if (tab.profile !== 'temporary' || (tab.previewFolder !== undefined && tab.previewFolder !== folder)) {
        throw Error('请用 open 在新的临时标签中打开该 HTML 文件')
      }
      if (tab.previewFolder === undefined) {
        wc.session.protocol.handle(previewScheme, previewHandler(folder, this.base, this.server.token))
        tab.previewFolder = folder
      }
    }
    const timer = setTimeout(() => { if (!wc.isDestroyed()) wc.stop() }, 30000)
    try { await wc.loadURL(url) } catch (e) {
      const error = folder === undefined ? e : Error('无法预览 HTML，请检查工作区路径、文件大小和符号链接')
      if (!wc.isDestroyed()) tab.error = String(error).slice(0, 240)
      throw error
    }
    finally { clearTimeout(timer) }
  }
}
