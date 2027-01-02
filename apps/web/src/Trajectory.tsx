import { useEffect, useMemo, useState } from "react"
import { ChevronDown, Download, RefreshCw, Search } from "lucide-react"
import { api, type RuntimeMetrics } from "@harness/sdk"
import { clip, filterTrajectory, formatDuration as time, formatTokens, KIND_LABELS, readingRows, summarizeInput,
  type TrajectoryItem as Item, type TrajectoryRaw } from "./trajectoryModel"
import "./trajectory.css"

type Props = { taskId?: number; session: string; running?: boolean; online?: boolean; onClose: () => void }
const bytes = (n: number) => n < 1024 ? n + " B" : n < 1048576 ? (n/1024).toFixed(1) + " KiB" : (n/1048576).toFixed(2) + " MiB"
const lanes = ["输入", "模型", "工具"]
const lane = (i: Item) => i.kind === "tool" || i.kind === "subagent" ? 2 : ["user", "note"].includes(i.kind) ? 0 : 1
const nested = (i: Item) => i.kind === "tool" && i.toolId?.startsWith("code_")
const label = (i: Item) => ({ user: "用户", assistant: "助手", request: "模型", tool: "工具", note: "系统" } as Record<string,string>)[i.kind] ?? KIND_LABELS[i.kind]
function description(i: Item, duration = true) {
  if (i.kind === "retry") return /429/.test(i.text ?? "") ? "服务限流，等待后重试" : "请求未完成，正在重试"
  if (i.kind === "request" && !duration) return i.status ?? i.model ?? "模型请求"
  if (i.kind === "request") return [
    i.status ?? i.model?.split("/").pop(),
    i.raw.purpose === "compact" && i.raw.stop_reason === "max_tokens" && "摘要超出上限，未采用",
    typeof i.raw.cache_hit_ratio === "number" && "缓存命中 " + (100 * i.raw.cache_hit_ratio).toFixed(1) + "%",
    i.ttftMs != null && "等待首包 " + time(i.ttftMs),
    typeof i.raw.stream_ms === "number" && "接收 " + time(i.raw.stream_ms),
    i.usage?.input != null && "输入 " + formatTokens(i.usage.input),
    i.usage?.output != null && "输出 " + formatTokens(i.usage.output),
    typeof i.raw.backoff_ms === "number" && i.raw.backoff_ms > 0 && "退避 " + time(i.raw.backoff_ms),
    i.isError && "请求失败",
  ].filter(Boolean).join(" · ")
  if (i.kind === "tool") return [i.toolName, summarizeInput(i.input), i.output && "→ " + clip(i.output, 150)].filter(Boolean).join("  ")
  return clip(i.text || i.label || i.status || label(i), 240)
}

function Row({ item: i, first, duration }: { item: Item; first: boolean; duration: boolean }) {
  const [open, toggle] = useState(false)
  const r = i.raw
  const phases = { ...(r.round_model as TrajectoryRaw), ...(r.round_tools as TrajectoryRaw) }
  const commands = phases.commands as TrajectoryRaw | undefined
  const comparison = r.compared_to_main as Record<string, boolean> | undefined
  const attempt = Array.isArray(r.attempts) ? r.attempts.at(-1) : undefined
  const outputBytes = (attempt?.text_bytes ?? 0) + (attempt?.tool_input_bytes ?? 0)
  const streamBytes = outputBytes + (attempt?.thinking_bytes ?? 0)
  return <div id={"traj-" + i.id} className={"traj-row kind-" + i.kind + (nested(i) ? " nested" : "") + (i.isError ? " failed" : "")}>
    <button className="traj-line" aria-expanded={open} onClick={() => toggle(!open)}>
      <small>{first ? "第 " + i.turn + " 轮" : "·"}</small>
      <b>{label(i)}</b><span>{description(i, duration)}</span>
      {duration && <time>{time(i.durationMs ?? i.waitMs)}</time>}
      <ChevronDown size={13}/>
    </button>
    {open && <div className="traj-detail">
      {i.text && <pre>{i.text}</pre>}
      {i.input !== undefined && <><strong>输入</strong><pre>{JSON.stringify(i.input, null, 2)}</pre></>}
      {i.output !== undefined && <><strong>{i.isError ? "执行失败" : "结果"}</strong><pre>{i.output}</pre></>}
      {i.kind === "request" && <>
        <strong>{i.model}</strong>
        <p>{[typeof r.effort === "string" && "推理强度 " + r.effort,
          typeof r.max_output_tokens === "number" && "输出上限 " + r.max_output_tokens,
          typeof r.reasoning_tokens === "number" && "推理 " + r.reasoning_tokens + " token",
          typeof r.non_reasoning_ratio === "number" && "非推理输出占比 " + (100 * r.non_reasoning_ratio).toFixed(1) + "%",
          r.reasoning_tokens == null && attempt?.thinking_bytes > 0 && "推理流 " + attempt.thinking_bytes + " B",
          r.reasoning_tokens == null && attempt?.thinking_bytes > 0 && "正文与工具占流式字节 " + (100 * outputBytes / streamBytes).toFixed(1) + "%",
          r.stop_reason === "max_tokens" && "达到输出上限"].filter(Boolean).join(" · ")}</p>
        <p>{[typeof phases.estimated_input_tokens === "number" && "上下文估算 " + formatTokens(phases.estimated_input_tokens),
          typeof phases.checkpoint_input_tokens === "number" && "上一轮实际输入 " + formatTokens(phases.checkpoint_input_tokens),
          typeof phases.checkpoint_threshold === "number" && "提前压缩阈值 " + formatTokens(phases.checkpoint_threshold),
          phases.checkpoint_deferred === "warm_cache" && "缓存命中率高，推迟压缩",
          phases.checkpoint_deferred === "input_below_threshold" && "实际输入未达阈值",
          phases.compact_reason === "deepseek_long_context" && (phases.compact_applied ? "已提前压缩" : "未提前压缩"),
          typeof phases.lookups === "number" && "本轮查找 " + phases.lookups + " 次",
          typeof commands?.slow === "number" && commands.slow > 0 && "慢命令 " + commands.slow,
          typeof commands?.timeouts === "number" && commands.timeouts > 0 && "超时 " + commands.timeouts,
          typeof commands?.skipped === "number" && commands.skipped > 0 && "跳过重复命令 " + commands.skipped].filter(Boolean).join(" · ")}</p>
        <p>{[typeof r.history_messages === "number" && r.history_messages + " 条历史消息",
          typeof r.request_bytes === "number" && "请求体 " + bytes(r.request_bytes),
          typeof r.image_count === "number" && r.image_count > 0 && r.image_count + " 张图片"
            + (typeof r.user_image_count === "number" && typeof r.tool_image_count === "number" ? "（用户 " + r.user_image_count + " / 工具 " + r.tool_image_count + "）" : ""),
          typeof r.media_bytes === "number" && r.media_bytes > 0 && "媒体 Base64 " + bytes(r.media_bytes)
            + (typeof r.user_media_bytes === "number" && typeof r.tool_media_bytes === "number" ? "（用户 " + bytes(r.user_media_bytes) + " / 工具 " + bytes(r.tool_media_bytes) + "）" : ""),
          typeof r.total_wire_bytes === "number" && "传输体积（含重试）" + bytes(r.total_wire_bytes),
          typeof r.cache_hit_ratio === "number" && "缓存命中 " + (100 * r.cache_hit_ratio).toFixed(1) + "%",
          i.usage?.cacheRead != null && "缓存读取 " + i.usage.cacheRead.toLocaleString() + " token",
          i.usage?.input != null && i.usage.cacheRead != null && i.usage.input >= i.usage.cacheRead &&
            "未命中 " + (i.usage.input - i.usage.cacheRead).toLocaleString() + " token",
          typeof r.first_output_ms === "number" && "首次输出 " + time(r.first_output_ms)].filter(Boolean).join(" · ")}</p>
        <p>{[typeof r.system_bytes === "number" && "系统提示 " +
            (i.previousSystemBytes == null ? "" : i.previousSystemBytes + " → ") + r.system_bytes + " B",
          comparison && (comparison.system_matches ? "系统提示一致" : "系统提示已变"),
          comparison && (comparison.tools_match ? "工具定义一致" : "工具定义已变"),
          comparison && (comparison.settings_match ? "模型与缓存设置一致" : "模型或缓存设置已变"),
          typeof r.overflow_retries === "number" && r.overflow_retries > 0 && "超窗后已缩短摘要输入",
          i.status === "压缩后首轮" && "历史已替换，网关可能需要重新缓存"].filter(Boolean).join(" · ")}</p>
        <p>{[["工具", "tools_ms"], ["结果折叠", "fold_ms"], ["保存", "save_round_ms"], ["压缩", "compact_ms"], ["本轮累计", "round_elapsed_ms"]]
          .flatMap(([name, key]) => typeof phases[key] === "number" ? [name + " " + time(phases[key])] : []).join(" · ")}</p>
        {Array.isArray(r.attempts) && r.attempts.map((a, n) => <p key={n}>{[
          "尝试 " + (n+1), a.status ? "HTTP " + a.status : "未收到响应头", !a.status && a.error_kind,
          "并发 " + a.provider_inflight, "耗时 " + time(a.duration_ms), a.backoff_ms && "退避 " + time(a.backoff_ms),
        ].filter(Boolean).join(" · ")}</p>)}
      </>}
      <details><summary>技术细节</summary><pre>{JSON.stringify(r, null, 2)}</pre></details>
    </div>}
  </div>
}

export default function Trajectory({ taskId, session, running, online, onClose }: Props) {
  const [events, setEvents] = useState<TrajectoryRaw[]>()
  const [metrics, setMetrics] = useState<RuntimeMetrics>()
  const [error, fail] = useState("")
  const [version, refresh] = useState(0)
  const [query, search] = useState("")
  const [duration, showTime] = useState(true)
  const [turns, showTurns] = useState(true)
  const [children, showChildren] = useState(true)
  const [tools, showTools] = useState(true)
  const [limit, more] = useState(200)
  useEffect(() => {
    const escape = (e: KeyboardEvent) => { if (e.key === "Escape") onClose() }
    window.addEventListener("keydown", escape)
    return () => window.removeEventListener("keydown", escape)
  }, [onClose])
  useEffect(() => {
    let stopped = false, timer = 0, loading = false
    const clear = () => { if (timer) { clearTimeout(timer); timer = 0 } }
    async function load() {
      if (loading) return
      loading = true
      clear()
      try {
        if (taskId) void api.runtimeMetrics(taskId).then(data => { if (!stopped) setMetrics(data.metrics) }).catch(() => {})
        const result = await api.trajectory(session)
        if (!stopped) { setEvents(result.events ?? []); fail("") }
      } catch (e) { if (!stopped) fail(String(e)) }
      finally { loading = false }
      // A hidden window pauses the 5s refresh; becoming visible reloads at once.
      if (!stopped && running && online && document.visibilityState === "visible") timer = window.setTimeout(load, 5000)
    }
    const visible = () => { if (document.visibilityState === "visible" && !stopped) void load() }
    document.addEventListener("visibilitychange", visible)
    void load()
    return () => { stopped = true; loading = false; clear(); document.removeEventListener("visibilitychange", visible) }
  }, [session, taskId, version, running, online])
  const items = useMemo(() => readingRows(events ?? []), [events])
  const visible = useMemo(() => {
    const list = items.filter(i => i.kind !== "tool" || (tools && (children || !nested(i))))
    return query.trim() ? filterTrajectory(list, { query, kinds: [] }).items : list
  }, [items, tools, children, query])
  const requests = items.filter(i => i.kind === "request")
  const transferred = requests.reduce((total, {raw}) => {
    if (typeof raw.total_wire_bytes === "number") return total + raw.total_wire_bytes
    if (Array.isArray(raw.attempts) && raw.attempts.length) return total + raw.attempts.reduce((n, a) => n + (a.wire_bytes ?? 0), 0)
    return total + (typeof raw.wire_bytes === "number" ? raw.wire_bytes : 0)
  }, 0)
  const slow = requests.reduce<Item | undefined>((a, b) => (b.durationMs ?? 0) > (a?.durationMs ?? 0) ? b : a, undefined)
  function jump(index: number) {
    const item = visible[index]
    if (!item) return
    more(n => Math.max(n, index + 1))
    requestAnimationFrame(() => {
      const el = document.getElementById("traj-" + item.id)
      el?.scrollIntoView({ block: "center" })
      el?.querySelector("button")?.focus({ preventScroll: true })
    })
  }
  return <section className="trajectory" aria-label="轨迹">
    <div className="traj-tabs">
      <button aria-label="返回对话" onClick={onClose}>对话</button><strong>轨迹</strong>
      <span>{running ? online ? "运行中" : "离线" : ""}</span>
      <button aria-label="刷新轨迹" onClick={() => refresh(n => n+1)}><RefreshCw size={15}/></button>
      <a title="导出 JSONL" aria-label="导出 JSONL" href={api.trajectoryExportUrl(session)} download={"trajectory-" + session + ".jsonl"}><Download size={16}/></a>
    </div>
    <div className="traj-bar">
      <button aria-pressed={duration} onClick={() => showTime(!duration)}>时长</button>
      <button aria-pressed={turns} onClick={() => showTurns(!turns)}>轮次</button>
      <button aria-pressed={tools} onClick={() => showTools(!tools)}>调用</button>
      <button disabled={!tools} aria-pressed={children && tools} onClick={() => showChildren(!children)}>子调用</button>
      <label><Search size={14}/><input aria-label="搜索轨迹" type="search" placeholder="搜索" value={query} onChange={e => search(e.target.value)}/></label>
    </div>
    {!!visible.length && <div className="traj-map">{lanes.map((name, l) =>
      <div key={name}><span>{name}</span><div>{visible.map((i, index) =>
        lane(i) === l ? <button key={i.id} style={{left: (100 * index / visible.length) + "%", width: "min(9px," + (100 / visible.length) + "%)"}} title={description(i)} aria-label={"定位" + label(i) + (index+1)} onClick={() => jump(index)}/> : null
      )}</div></div>)}</div>}
    {slow && duration && visible.includes(slow) && <button className="traj-slow" onClick={() => jump(visible.indexOf(slow))}>
      {requests.length} 次请求{transferred > 0 && "　累计请求体 " + bytes(transferred)}　最慢一次 {time(slow.durationMs)}{slow.ttftMs != null && " · 等待首包 " + time(slow.ttftMs)}{typeof slow.raw.stream_ms === "number" && " · 接收 " + time(slow.raw.stream_ms)}
    </button>}
    <div className="trajectory-body">
      {metrics && duration && <details className="traj-runtime">
        <summary>任务耗时 · {metrics.tool_exec_ms?.count ?? 0} 次执行 · {metrics.resource_contention_count ?? 0} 次资源竞争</summary>
        <table><thead><tr><th>阶段</th><th>次数</th><th>最近</th><th>最长</th></tr></thead>
          <tbody>{Object.entries({
            工具排队: metrics.tool_queue_ms, 权限确认: metrics.permission_ms, 资源等待: metrics.resource_wait_ms,
            容量等待: metrics.capacity_wait_ms, 工具执行: metrics.tool_exec_ms, 转入后台: metrics.handoff_ms,
            追加到下次请求: metrics.steer_boundary_ms, 追加到首次回复: metrics.message_response_ms,
            工作树准备: metrics.worktree_setup_ms,
          }).map(([label, sample]) => sample?.count ? <tr key={label}>
            <td>{label}</td><td>{sample.count}</td><td>{time(sample.last)}</td><td>{time(sample.max)}</td>
          </tr> : null)}</tbody>
        </table>
        <span>后台命令 {metrics.background_slots_in_use ?? 0} · 子代理 {metrics.subagent_slots_in_use ?? 0} · 冲突拒绝 {metrics.conflict_refusal_count ?? 0} · 工作树失败 {metrics.worktree_setup_failures ?? 0} · 合并冲突 {metrics.worktree_merge_conflicts ?? 0}</span>
      </details>}
      {error && <p role="alert">读取轨迹失败，点击上方刷新重试。{error}</p>}
      {!error && !visible.length && <p>{!events ? "正在加载轨迹…" : query ? "没有匹配的内容" : "暂无可显示的轨迹"}</p>}
      {visible.slice(0, limit).map((i, n) => <Row key={i.id} item={i} first={turns && visible[n-1]?.turn !== i.turn} duration={duration}/>)}
      {visible.length > limit && <button className="traj-more" onClick={() => more(limit + 200)}>加载更多</button>}
    </div>
  </section>
}
