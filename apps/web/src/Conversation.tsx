import { ProjectDecisions, ThreadLinks, type ProjectView } from "./Projects"
import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ArrowDown, Brain, ChevronDown, Infinity as Ongoing, ListTree, ShieldQuestion } from "lucide-react"
import { api, type Task, type Workspace } from "@harness/sdk"
import { toolTree, traceCounts, type Row, type Transcript } from "./transcript"
import TurnChanges from "./TurnChanges"
import { ArtifactCard } from "./workspace/Panel"
import { usePanel } from "./workspace/state"
import { browserLabel, Media, ToolActivity } from "./ToolActivity"
import { waitReason } from "./runtime"
import { useTaskRuntime } from "./taskRuntime"
import { progressLabel } from "./capabilities/TaskActivity"
import { emptyTurnCache, groupTurns, type TurnView } from "./turns"
import { useQuery } from "@tanstack/react-query"
import Answer from "./Answer"
import { CopyButton, MessageTime } from "./MessageActions"

function OriginalCard({ ws, path }: { ws: Workspace; path: string }) {
  const stat = useQuery({ queryKey: ["delivery", ws.id, path], queryFn: () => ws.stat(path), retry: false, staleTime: 30000 })
  return stat.data && !stat.data.directory ? <ArtifactCard item={stat.data}/> : null
}

function approvalTitle(tool: string, input: unknown) {
  switch (tool) {
    case "write": return "允许写入这个文件吗？"
    case "edit": return "允许修改这个文件吗？"
    case "read": return "允许读取这个文件吗？"
    case "bash": return "允许在本机运行这条命令吗？"
    case "code": return "允许在本机运行这段代码吗？"
    case "browser": return `允许执行「${browserLabel(input)}」吗？`
    case "ssh": return "允许通过 SSH 在配置的远程目标执行命令吗？"
    default: return `允许调用工具 ${tool} 吗？`
  }
}

function ApprovalInput({ tool, input }: { tool: string; input: unknown }) {
  const raw = <pre>{JSON.stringify(input, null, 2)}</pre>
  if (!input || typeof input !== "object" || Array.isArray(input)) return raw
  const { path, command, old_string, new_string, content } = input as Record<string, unknown>
  const only = (...keys: string[]) => Object.keys(input).every(key => keys.includes(key))
  // Keep all options visible if the request contains anything beyond the basic operation.
  if (tool === "bash" && typeof command === "string" && only("command")) return <pre>{command}</pre>
  if (typeof path !== "string") return raw
  if (tool === "write" && typeof content === "string" && only("path", "content")) {
    return <pre><b>{path}</b>{"\n\n"}{content}</pre>
  }
  if (tool === "edit" && typeof old_string === "string" && typeof new_string === "string" && only("path", "old_string", "new_string")) {
    return <pre><b>{path}</b>{"\n\n"}<span className="removed">{old_string.replace(/^/gm, "− ")}</span>{"\n"}
      <span className="added">{new_string.replace(/^/gm, "+ ")}</span></pre>
  }
  return raw
}

function thinkingDuration(seconds: number) {
  if (seconds < 1) return "不到 1 秒"
  const rounded = Math.max(1, Math.round(seconds))
  if (rounded < 60) return `${rounded} 秒`
  const minutes = Math.floor(rounded / 60)
  const rest = rounded % 60
  return rest ? `${minutes} 分钟 ${rest} 秒` : `${minutes} 分钟`
}

function latestThinkingLine(text: string) {
  const line = text.split("\n").map(part => part.trim()).filter(Boolean).at(-1) || ""
  return line.length > 300 ? "…" + line.slice(-299) : line
}

const Thinking = memo(function Thinking({ text, streaming, elapsed }: { text: string; streaming: boolean; elapsed?: number }) {
  const [open, setOpen] = useState(false)
  const preview = streaming ? latestThinkingLine(text) : ""
  const title = streaming ? "正在思考" : elapsed === undefined ? "已思考" : elapsed < 1 ? "思考了不到 1 秒" : `思考了 ${thinkingDuration(elapsed)}`
  return <div className="thinking">
    <button type="button" className="thinking-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
      <Brain size={15} className={streaming ? "thinking-icon" : ""}/>
      <span className="thinking-title">{title}</span>
      {streaming && <span className="thinking-preview"><span>{preview}</span></span>}
      <ChevronDown size={13} className="thinking-chevron"/>
    </button>
    {open && <div className="thinking-body">{text}</div>}
  </div>
})

type RenderRow = (row: Row, failuresOnly?: boolean, thought?: React.ReactNode) => React.ReactNode

// A finished turn keeps its rows and its render function, so a streaming reply
// elsewhere never re-renders it. `running` and `waitingFor` are compared only:
// the open body renders through `render`, which reads their current values.
const Trace = memo(function Trace({ rows, live, render }: {
  rows: Row[]; live: boolean; render: RenderRow; running: boolean; waitingFor?: string
}) {
  const [open, setOpen] = useState(false)
  const [failuresOnly, filter] = useState(false)
  const { calls, failures, pending, interrupted } = useMemo(() => traceCounts(rows), [rows])
  // Without a turn running, a call that never got its result was cut off.
  const unfinished = live ? interrupted : interrupted + pending
  const last = rows.at(-1)
  const thinking = !open && last?.type === "thinking" && last.streaming
  const Icon = thinking ? Brain : ListTree
  const body = []
  if (open) {
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i]
      const next = rows[i + 1]
      // Keep a script and the thinking immediately before it on one line.
      // Both can be opened independently, including during a long run.
      if (row.type === "thinking" && !row.streaming && next?.type === "tools" && next.steps[0]?.name === "code"
          && toolTree(next.steps).roots.length === 1) {
        body.push(render(next, failuresOnly, render(row)))
        i++
      } else if (!failuresOnly || row.type === "tools") {
        body.push(render(row, failuresOnly))
      }
    }
  }
  return <div className="trace">
    <div className="trace-heading">
      <button type="button" className="trace-toggle activity-toggle" aria-expanded={open}
        onClick={() => { setOpen(!open); filter(false) }}>
        <Icon size={15} className={thinking ? "thinking-icon" : ""}/>
        <span>{thinking ? "正在思考" : "执行过程"}{calls > 0 && ` · ${calls} 次工具调用`}{live && pending > 0 && ` · ${pending} 次进行中`}{unfinished > 0 && ` · ${unfinished} 次未完成`}</span>
        <ChevronDown size={13}/>
      </button>
      {failures > 0 && <button type="button" className="trace-failures" aria-pressed={failuresOnly}
        title={failuresOnly ? "显示全部调用" : "只看失败的调用"} onClick={() => { setOpen(true); filter(!failuresOnly) }}>
        {failuresOnly ? "显示全部" : `${failures} 次失败`}
      </button>}
    </div>
    {open && <div className="trace-body">{body}</div>}
  </div>
})

const ThreadLinksCard = memo(ThreadLinks)

function duration(seconds: number) {
  const minutes = Math.floor(seconds / 60)
  return (minutes ? `${minutes}分钟 ` : "") + `${seconds % 60}秒`
}

export function RunStatus({ task, phase, compacting }: { task: Task; phase: string; compacting: boolean }) {
  const [now, tick] = useState(() => Date.now())
  useEffect(() => {
    // A hidden window has nothing to show; catch up when it becomes visible.
    const update = () => { if (document.visibilityState === "visible") tick(Date.now()) }
    const timer = setInterval(update, 1000)
    document.addEventListener("visibilitychange", update)
    return () => { clearInterval(timer); document.removeEventListener("visibilitychange", update) }
  }, [])
  const runtime = useTaskRuntime(task.id, task.runtime)
  const waiting = task.pending_questions || task.pending_permissions
  const reason = waitReason(runtime)
  const label = waiting ? "等待确认" : compacting ? "正在压缩上下文" : reason || (task.status === "waiting" ? "等待中" : "处理中")
  const Tag = waiting ? "button" : "div"
  return <Tag className="run-status" title={waiting ? "定位待确认的操作" : reason || progressLabel(phase)}
    onClick={waiting ? () => document.querySelector(".log .decision")?.scrollIntoView({ block: "center" }) : undefined}>
    <Ongoing size={17}/><strong className="truncate" role="status">{label}</strong>
    {!!task.started && <time>{duration(Math.max(0, Math.floor(now / 1000) - task.started))}</time>}
  </Tag>
}

type Props = {
  project?: ProjectView
  log: Transcript; id: number; running: boolean; cwd: string; ws?: Workspace
  act: (action: () => Promise<unknown>) => Promise<void>
  /** Fork the conversation after the reply to prompt `turn`, or all of it. */
  onFork?: (turn?: number) => void
}

type TurnProps = {
  turn: TurnView
  /** Key of the following turn, where this turn's last delivery cards belong. */
  next?: string
  ws?: Workspace
  cwd: string
  running: boolean
  waitingFor?: string
  project?: ProjectView
  render: RenderRow
}

const Turn = memo(function Turn({ turn, next, ws, running, waitingFor, project, render }: TurnProps) {
  return <>
    {turn.items.map((item, index) => {
      const following = turn.items[index + 1]
      const boundary = !following || following.type === "user"
      return <Fragment key={item.key}>
        {item.type === "trace"
          // Reset only this turn's disclosure when it finishes, even if it was opened while streaming.
          ? <Fragment key={`trace-${item.key}-${item.live}`}>
            <Trace rows={item.rows} live={item.live} render={render} running={running} waitingFor={waitingFor}/>
            {project && <ThreadLinksCard rows={item.rows} project={project}/>}
          </Fragment>
          : render(item)}
        {ws && boundary && turn.cards.get(following ? following.key : next ?? "end")
          ?.map(path => <OriginalCard key={path} path={path} ws={ws}/>)}
      </Fragment>
    })}
  </>
})

export default function Conversation({ log, id, running, cwd, ws, act, project, onFork }: Props) {
  const area = useRef<HTMLDivElement>(null)
  const content = useRef<HTMLDivElement>(null)
  const follow = useRef(true)
  const frame = useRef<number | null>(null)
  const written = useRef<number | null>(null)
  const height = useRef(0)
  const [away, showAway] = useState(false)
  const [unread, showUnread] = useState(false)
  const awayRef = useRef(false)
  const unreadRef = useRef(false)
  function setAway(value: boolean) {
    if (awayRef.current === value) return
    awayRef.current = value
    showAway(value)
  }
  function setUnread(value: boolean) {
    if (unreadRef.current === value) return
    unreadRef.current = value
    showUnread(value)
  }
  const last = log.rows.at(-1)
  // Content, container size and image growth all only request a scroll pass.
  // A single frame pass reads layout once, rechecks follow (the reader may have
  // scrolled away since the request) and writes only when still off the edge.
  function requestScroll() {
    if (frame.current !== null) return
    frame.current = requestAnimationFrame(() => {
      frame.current = null
      const el = area.current
      if (!el || !el.isConnected || !follow.current) return
      const target = el.scrollHeight - el.clientHeight
      if (Math.abs(target - el.scrollTop) <= 0.5) return
      el.scrollTop = target
      written.current = el.scrollTop
    })
  }
  function cancelScroll() {
    if (frame.current === null) return
    cancelAnimationFrame(frame.current)
    frame.current = null
  }
  function writeBottom(el: HTMLElement) {
    el.scrollTop = el.scrollHeight - el.clientHeight
    written.current = el.scrollTop
  }
  function flushScroll() {
    if (frame.current === null) return
    cancelScroll()
    const el = area.current
    if (el && follow.current) writeBottom(el)
  }
  function bottom() {
    follow.current = true
    setAway(false)
    setUnread(false)
    cancelScroll()
    const el = area.current
    if (el) writeBottom(el)
  }
  function readPosition() {
    const el = area.current
    if (!el) return
    // A scroll event for our own write can arrive after more content committed,
    // when the old offset is no longer near the live edge. It is not the reader
    // leaving the edge, so keep following and let the next pass catch up.
    if (follow.current && written.current !== null && Math.abs(el.scrollTop - written.current) <= 1) {
      written.current = null
      return
    }
    written.current = null
    const distance = el.scrollHeight - el.clientHeight - el.scrollTop
    // Content that shrank under the reader (an answered decision, a block
    // settling into plain text) can lift the scroll position away from the edge
    // without the reader moving. That is not leaving: re-align on the next pass.
    const shrank = height.current - el.scrollHeight
    height.current = el.scrollHeight
    if (follow.current && distance >= 28 && shrank > 0 && distance <= shrank + 28) {
      requestScroll()
      return
    }
    follow.current = distance < 28
    setAway(!follow.current)
    if (follow.current) setUnread(false)
  }
  // Images and lazy Markdown can change height well after a text event.
  // Follow only if the reader hasn't scrolled away from the live edge.
  useLayoutEffect(() => {
    const observer = new ResizeObserver(() => { if (follow.current) requestScroll() })
    observer.observe(content.current!)
    observer.observe(area.current!)
    return () => {
      observer.disconnect()
      cancelScroll()
    }
  }, [])
  useLayoutEffect(() => {
    if (last?.type === "user") {
      follow.current = true
      setAway(false)
      setUnread(false)
      requestScroll()
    } else if (follow.current) requestScroll()
    else setUnread(true)
  }, [log.rows])
  useEffect(() => {
    const visible = () => { if (document.visibilityState === "visible" && follow.current) requestScroll() }
    document.addEventListener("visibilitychange", visible)
    return () => document.removeEventListener("visibilitychange", visible)
  }, [])

  // Rows are rendered from the newest props and state, so the render callback
  // keeps one identity and memoized turns stay settled.
  const waiting = last?.type === "permission" ? last.tool : undefined
  const streamingRow = log.streaming ? last : undefined
  const latest = useRef({ ws, id, running, cwd, project, act, waiting, streamingRow, onFork })
  latest.current = { ws, id, running, cwd, project, act, waiting, streamingRow, onFork }
  const fork = useCallback((turn?: number) => { latest.current.onFork?.(turn) }, [])
  const renderRow = useCallback<RenderRow>((row, failuresOnly = false, thought) => {
    const now = latest.current
    const key = row.key
    switch (row.type) {
      case "turn_changes": return <TurnChanges key={key} ws={now.ws} task={now.id} turn={row.turn} files={row.files}/>
      case "artifact.published": return <ArtifactCard key={key} item={row.artifact}/>
      case "text": return <Answer key={key} text={row.text} streaming={now.streamingRow === row} at={row.at}
        forkAt={row.forkTurn} onFork={now.running || !now.onFork ? undefined : fork}/>
      case "thinking": return <Thinking key={key} text={row.text} streaming={row.streaming} elapsed={row.elapsed}/>
      case "tools": return <ToolActivity key={key} steps={row.steps} running={now.running} cwd={now.cwd} failuresOnly={failuresOnly} thought={thought} waitingFor={now.waiting}/>
      case "user": return <div className="user" key={key}>
        <Media items={row.images}/><p>{row.text}</p>
        <div className="message-actions user-actions">
          <MessageTime at={row.at}/>
          <CopyButton text={row.text} label="复制消息"/>
        </div>
      </div>
      case "permission": return <div key={key} className="decision">
        <strong><ShieldQuestion size={17}/>{approvalTitle(row.tool, row.input)}</strong>
        <ApprovalInput tool={row.tool} input={row.input}/>
        <div className="decision-actions">
          {row.tool === "browser" && <button onClick={() => usePanel.setState({ tab: "browser" })}>查看浏览器</button>}
          <button className="primary" onClick={() => now.act(() => api.approve(now.id, row.id, "allow"))}>允许一次</button>
          {row.suggestion && typeof row.tool === "string" && ["write", "edit"].includes(row.tool.toLowerCase()) &&
            <button title={row.suggestion} onClick={() => now.act(() => api.approve(now.id, row.id, "always"))}>
              {row.suggestion === "Write" ? "本次会话始终允许写入文件" : row.suggestion === "Edit" ? "本次会话始终允许编辑文件" : "本次会话允许 " + row.suggestion}
            </button>}
          <button onClick={() => now.act(() => api.approve(now.id, row.id, "deny"))}>拒绝</button>
        </div>
      </div>
      case "user_question": return <form key={key} className="decision" onSubmit={e => {
        e.preventDefault()
        const answer = String(new FormData(e.currentTarget).get("reply"))
        void now.act(() => api.answer(now.id, row.id, answer))
      }}><strong>{row.request.question}</strong>
        <div className="decision-actions">{(row.request.options ?? []).map((o, index) => <button key={o.label} type="button" title={o.description} onClick={() => now.act(() => api.answer(now.id, row.id, index))}>{o.label}</button>)}</div>
        <div className="decision-actions"><input name="reply" placeholder="输入回答" required/><button className="primary">提交</button>
          <button type="button" onClick={() => now.act(() => api.answer(now.id, row.id, ""))}>跳过</button></div>
      </form>
      default: return <p key={key} className={row.type}>{row.text}</p>
    }
  }, [fork])

  // Only the turn whose rows changed is grouped again; every finished turn is
  // reused as-is, so streaming history is never re-scanned or re-rendered.
  const cache = useRef(emptyTurnCache())
  const turns = useMemo(() => groupTurns(log.rows, running, log.streaming, cwd, cache.current),
    [log.rows, running, log.streaming, cwd])
  // Scroll anchoring would shift the live edge between frame passes; follow
  // state decides the position instead.
  return <>
    <div className="log" ref={area} aria-label="对话记录" onScroll={readPosition}
      style={{ overflowAnchor: "none" }}
      onClickCapture={e => {
        // A manual disclosure should stay under the pointer, even at the live edge.
        if ((e.target as Element).closest(".tool button[aria-expanded], .tool summary, .thinking-toggle, .trace-heading button, .turn-changes button")) {
          // Keep the pending frame pass from running after follow turns off, but
          // land on the live edge first if the reader was still following.
          flushScroll()
          follow.current = false
          requestAnimationFrame(readPosition)
        }
      }}>
      <div className="column" ref={content}>
        {turns.map((turn, index) => <Turn key={turn.key} turn={turn} next={turns[index + 1]?.key}
          ws={ws} cwd={cwd} running={running} waitingFor={waiting} project={project} render={renderRow}/>)}
        {project && <ProjectDecisions project={project} act={act}/>}
      </div>
    </div>
    {away && <div className="jump-anchor"><button className="jump" onClick={bottom} aria-label="回到最新消息"><ArrowDown size={16}/>{unread && "有新消息"}</button></div>}
  </>
}
