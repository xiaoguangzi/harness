import { useEffect, useLayoutEffect, useRef, useState } from "react"
import { useQuery } from "@tanstack/react-query"
import { ArrowLeft, ArrowRight, Download, Globe, LoaderCircle, Plus, RefreshCw, X } from "lucide-react"
import { desktop, type BrowserState } from "@harness/sdk"
import { usePanel } from "./state"

const profiles = { temporary: "临时", workspace: "此项目保留", persistent: "跨项目保留" }

export default function Browser() {
  const [draft, edit] = useState<string>()
  const [error, report] = useState("")
  const [profile, choose] = useState<keyof typeof profiles>("temporary")
  const [list, show] = useState(false)
  const viewport = useRef<HTMLDivElement>(null)
  // Pause the snapshot poll while the window is hidden or the user is idle.
  const idle = 30000
  const [polling, setPolling] = useState(() => !document.hidden)
  const awake = useRef(false)
  useEffect(() => {
    let timer: number | undefined
    let lastInput = Date.now()
    const wake = () => {
      window.clearTimeout(timer)
      timer = undefined
      if (document.hidden) return setPolling(false)
      awake.current = true
      setPolling(true)
      timer = window.setTimeout(() => {
        timer = undefined
        if (Date.now() - lastInput >= idle) { awake.current = false; setPolling(false) }
        else wake()
      }, idle)
    }
    const input = () => {
      lastInput = Date.now()
      if (!awake.current) wake()
    }
    const visible = () => document.hidden ? wake() : input()
    document.addEventListener("visibilitychange", visible)
    window.addEventListener("focus", input)
    for (const name of ["pointermove", "pointerdown", "keydown", "wheel"]) {
      window.addEventListener(name, input, { capture: true, passive: true })
    }
    wake()
    return () => {
      window.clearTimeout(timer)
      document.removeEventListener("visibilitychange", visible)
      window.removeEventListener("focus", input)
      for (const name of ["pointermove", "pointerdown", "keydown", "wheel"]) {
        window.removeEventListener(name, input, { capture: true })
      }
    }
  }, [])
  const status = useQuery<BrowserState>({
    queryKey: ["browser"], queryFn: () => desktop.browser({ action: "tabs" }),
    refetchInterval: polling ? 2000 : false,
  })
  const wasPolling = useRef(polling)
  useEffect(() => {
    if (polling && !wasPolling.current) void status.refetch()
    wasPolling.current = polling
  }, [polling])
  const { tabs = [], active, downloads = [] } = status.data || {}
  const current = tabs.find(t => t.id === active)
  // A conversation can move focus without a toolbar command.
  useLayoutEffect(() => { edit(undefined) }, [active])
  async function command(action: string, args: Record<string, unknown> = {}) {
    report("")
    if (["open", "focus", "close", "navigate"].includes(action)) edit(undefined)
    try { await desktop.browser({ action, tab: active, ...args }) }
    catch (e) { report(String(e)) }
    finally { void status.refetch() }
  }
  useLayoutEffect(() => {
    const pane = viewport.current!
    let last = ""
    function measure() {
      const { x, y, width, height } = pane.getBoundingClientRect()
      const bounds = width && height && !document.querySelector("dialog[open]") ? { x, y, width, height } : undefined
      const key = JSON.stringify(bounds || null) + devicePixelRatio
      if (key !== last) {
        last = key
        void desktop.layout(bounds).catch(e => report(String(e)))
      }
    }
    const observer = new ResizeObserver(measure)
    observer.observe(pane)
    const modal = new MutationObserver(measure)
    modal.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open"] })
    window.addEventListener("resize", measure)
    measure()
    return () => {
      observer.disconnect()
      modal.disconnect()
      window.removeEventListener("resize", measure)
      void desktop.layout().catch(() => {})
    }
  }, [])
  function navigate() {
    const raw = (draft ?? current?.url ?? "").trim()
    if (!raw) return
    const host = /^[^/\s]+\.[a-z]{2,}(?::\d+)?\//i.test(raw)
    if (/^file:/i.test(raw) || (!host && !/^[a-z][a-z\d+.-]*:/i.test(raw) && /\.html?$/i.test(raw))) {
      void command("open", { url: raw })
      return
    }
    const url = /^[a-z][a-z\d+.-]*:/i.test(raw) && !/^localhost:\d/i.test(raw) ? raw : `https://${raw}`
    void command(active ? "navigate" : "open", { url, profile })
  }
  return <div className="browser-ui">
    <div className="browser-toolbar">
      <button title="后退" disabled={!current?.back} onClick={() => command("back")}><ArrowLeft/></button>
      <button title="前进" disabled={!current?.forward} onClick={() => command("forward")}><ArrowRight/></button>
      <button title="重新加载" disabled={!active} onClick={() => command("reload")}><RefreshCw/></button>
      <form onSubmit={e => { e.preventDefault(); navigate() }}><Globe/><input aria-label="网址" value={draft ?? current?.url ?? ""}
        placeholder="网址或工作区 HTML 路径" onFocus={e => e.target.select()} onChange={e => edit(e.target.value)} onKeyDown={e => { if (e.key === "Escape") edit(undefined) }}/></form>
      <button title="新建标签" onClick={() => command("open", { profile })}><Plus/></button>
      <button title="下载管理" aria-pressed={list} onClick={() => show(!list)}><Download/>{downloads.length || null}</button>
    </div>
    {!!tabs.length && <div className="browser-tabs">{tabs.map(tab =>
      <div key={tab.id} className={tab.id === active ? "browser-tab selected" : "browser-tab"}>
        <button title={tab.url} onClick={() => command("focus", { tab: tab.id })}>
          {tab.loading && <LoaderCircle className="spin"/>}<span>{tab.title || tab.url || "新标签页"}</span>
        </button>
        <button title="关闭标签" onClick={() => command("close", { tab: tab.id })}><X/></button>
      </div>)}</div>}
    <div className="browser-control">
      <label>新标签 <select aria-label="新标签登录状态" value={profile} onChange={e => choose(e.target.value as keyof typeof profiles)}>
        {Object.entries(profiles).map(([name, label]) => <option key={name} value={name}>{label}</option>)}
      </select></label>
      {current?.task ? <><span>任务 #{current.task} · {current.waiting ? "等待人工操作" : current.human ? "已接管" : "Agent 操作中"}</span>
        <button className="primary" onClick={() => command(current.human ? "return" : "take")}>{current.human ? "交还控制" : "接管"}</button></>
        : current && <span>当前 · {profiles[current.profile]}</span>}
    </div>
    {list && <div className="browser-downloads">
      {!downloads.length && <p className="hint">暂无下载</p>}
      {downloads.map(d => <div className="bar" key={d.id}><span className="truncate" title={d.url}>{d.path || d.url}</span>
        {d.path ? <button onClick={() => usePanel.getState().preview({ path: d.path! })}>查看文件</button> : d.status}
        {d.status === "待保存" && <button onClick={() => command("save", { id: d.id })}>保存到工作区</button>}
        <button title="取消或移除记录" onClick={() => command("cancel", { id: d.id })}><X/></button>
      </div>)}
    </div>}
    {(error || current?.error || status.error) && <p className="browser-error" role="alert">{error || current?.error || status.error?.message}</p>}
    {!current?.url && <div className="browser-empty"><Globe/><strong>内置浏览器</strong>
      <span>输入网址或工作区路径，如 outputs/index.html</span>
      <span>临时标签关闭后清除登录状态</span></div>}
    <div className="browser-viewport" hidden={!current?.url} ref={viewport} aria-label="隔离的网页视图"/>
  </div>
}
