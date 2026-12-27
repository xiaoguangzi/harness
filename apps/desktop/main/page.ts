import type { WebContents } from "electron"

// Only fixed operations enter the isolated world. No JS or CDP method supplied by a caller.
export type Input = { action: string; tab?: string; url?: string; selector?: string; ref?: number;
  x?: number; y?: number; text?: string; value?: string; timeout?: number }

function inspect(input: Input) {
  const world = globalThis as typeof globalThis & { refs?: Map<number, Element>; counter?: number }
  if (input.action === "snapshot") {
    world.refs = new Map()
    const controls = []
    const nodes = document.querySelectorAll('a[href],button,input,textarea,select,[role=button],[role=link],[contenteditable=true]')
    for (const el of nodes) {
      if (controls.length === 100) break
      if (!(el instanceof HTMLElement) || !el.checkVisibility() || !el.getClientRects().length) continue
      const ref = world.counter = (world.counter || 0) + 1
      world.refs.set(ref, el)
      const label = el.getAttribute('aria-label') || el.innerText || el.getAttribute('placeholder') ||
        (el as HTMLInputElement).labels?.[0]?.innerText || el.getAttribute('name') || ''
      controls.push({ ref, role: el.getAttribute('role') || el.localName, label: label.trim().slice(0, 120),
        type: el.getAttribute('type'), disabled: el.matches(':disabled'),
        href: el instanceof HTMLAnchorElement && /^https?:/.test(el.href) ? el.href.slice(0, 512) : undefined,
        options: el instanceof HTMLSelectElement ? [...el.options].slice(0, 24).map(o => o.value.slice(0, 60)) : undefined })
    }
    return { title: document.title.slice(0, 200), url: location.href.slice(0, 4096),
      text: (document.body?.innerText || '').slice(0, 24000), controls, width: innerWidth, height: innerHeight }
  }
  if (input.action === "scroll") {
    window.scrollBy(Number(input.x) || 0, Number(input.y) || 0)
    return { x: scrollX, y: scrollY }
  }
  const el = input.ref ? world.refs?.get(input.ref) : input.selector ? document.querySelector(input.selector) : null
  if (input.action === "wait") return !!el?.checkVisibility()
  if (!el?.isConnected || !(el instanceof HTMLElement) || !el.checkVisibility() || el.matches(':disabled'))
    throw Error('控件不可用，请重新获取快照')
  if (el.matches('input[type=password],input[type=file],[autocomplete=one-time-code],[autocomplete=current-password],[autocomplete=new-password]')) throw Error('请交由用户操作此控件')
  el.scrollIntoView({ block: 'center', behavior: 'instant' })
  if (input.action === 'select') {
    if (!(el instanceof HTMLSelectElement) || ![...el.options].some(o => !o.disabled && o.value === input.value)) throw Error('选项不存在')
    el.value = input.value!
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
    return true
  }
  if (input.action === 'type') {
    if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) || el.readOnly) throw Error('此控件不能输入文本')
    el.focus()
    el.select()
    if (document.activeElement !== el) throw Error('控件失去焦点')
    return true
  }
  const rect = el.getBoundingClientRect()
  const x = rect.left + rect.width / 2, y = rect.top + rect.height / 2
  if (!el.contains(document.elementFromPoint(x, y))) throw Error('控件被遮挡，请重新获取快照')
  return { x, y }
}

export async function pageAction(wc: WebContents, input: Input, check: () => void) {
  const evaluate = () => wc.executeJavaScriptInIsolatedWorld(1001, [
    { code: `(${inspect.toString()})(${JSON.stringify(input)})` },
  ])
  const send = (method: string, params: object) => {
    check()
    if (!wc.debugger.isAttached()) wc.debugger.attach('1.3')
    return wc.debugger.sendCommand(method, params)
  }
  switch (input.action) {
    case 'wait': {
      const deadline = Date.now() + Math.min(30000, Math.max(0, input.timeout ?? 5000))
      do {
        check()
        if (!wc.isLoadingMainFrame() && (!input.selector || await evaluate())) return { loaded: true }
        await new Promise(resolve => setTimeout(resolve, 100))
      } while (Date.now() < deadline)
      throw Error('等待页面超时')
    }
    case 'snapshot': case 'scroll': case 'select': return evaluate()
    case 'type':
      if (typeof input.text !== 'string' || input.text.length > 10000) throw Error('请输入有效文本')
      await evaluate()
      await send('Input.insertText', { text: input.text })
      return { typed: true }
    case 'click': {
      const { x, y } = input.ref || input.selector ? await evaluate() : input
      if (![x, y].every(n => Number.isFinite(n) && n >= 0 && n < 10000)) throw Error('无效点击坐标')
      const point = { x, y, button: 'left', clickCount: 1 }
      await send('Input.dispatchMouseEvent', { ...point, type: 'mousePressed' })
      await send('Input.dispatchMouseEvent', { ...point, type: 'mouseReleased' })
      return { clicked: true }
    }
    case 'screenshot': {
      const { data } = await send('Page.captureScreenshot', { format: 'jpeg', quality: 76, captureBeyondViewport: false })
      if (!data || data.length > 6000000) throw Error('页面截图过大')
      return { jpeg: data, ...await wc.executeJavaScriptInIsolatedWorld(1001, [{ code: '({width:innerWidth,height:innerHeight})' }]) }
    }
    default: throw Error('不支持的网页操作')
  }
}
