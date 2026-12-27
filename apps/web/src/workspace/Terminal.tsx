import { Terminal } from "@xterm/xterm"
import { FitAddon } from "@xterm/addon-fit"
import { useEffect, useRef } from "react"
import { desktop } from "@harness/sdk"
import "@xterm/xterm/css/xterm.css"
import { resolveAppearance, useAppearance, type ResolvedAppearance } from "../appearance"

const terminalThemes: Record<ResolvedAppearance, { background: string; foreground: string; cursor: string; selectionBackground: string }> = {
  dark: { background: "#191919", foreground: "#ececef", cursor: "#60afff", selectionBackground: "#ffffff2a" },
  light: { background: "#ffffff", foreground: "#1a1c1f", cursor: "#066acb", selectionBackground: "#6699e055" },
}

export default function Shell() {
  const host = useRef<HTMLDivElement>(null)
  const term = useRef<Terminal | undefined>(undefined)
  useEffect(() => {
    let stopped = false
    const instance = new Terminal({
      fontSize: 13, fontFamily: "Menlo, monospace", cursorBlink: true, scrollback: 3000,
      theme: terminalThemes[resolveAppearance(useAppearance.getState().mode)],
    })
    term.current = instance
    const fit = new FitAddon()
    instance.loadAddon(fit)
    instance.open(host.current!)
    let ws: WebSocket | undefined
    const resize = () => {
      if (!host.current?.offsetWidth) return
      fit.fit()
      if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ cols: instance.cols, rows: instance.rows }))
    }
    const observer = new ResizeObserver(resize)
    observer.observe(host.current!)
    instance.onData(value => {
      if (ws?.readyState === WebSocket.OPEN) ws.send(new TextEncoder().encode(value))
    })
    desktop.terminal().then(({ url }) => {
      if (stopped) return
      ws = new WebSocket(url)
      ws.binaryType = "arraybuffer"
      ws.onopen = () => { resize(); instance.focus() }
      ws.onmessage = event => instance.write(typeof event.data === "string" ? event.data : new Uint8Array(event.data))
      ws.onclose = () => { if (!stopped) instance.writeln("\r\n[终端已断开]") }
    }).catch(e => { if (!stopped) instance.writeln(String(e)) })
    return () => { stopped = true; observer.disconnect(); ws?.close(); instance.dispose(); term.current = undefined }
  }, [])
  const resolved = useAppearance(state => state.resolved)
  useEffect(() => {
    if (term.current) term.current.options.theme = terminalThemes[resolved]
  }, [resolved])
  return <div ref={host} className="pty" aria-label="交互终端"/>
}
