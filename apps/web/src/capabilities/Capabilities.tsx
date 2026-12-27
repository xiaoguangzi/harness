import { useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { api, type ExtensionConfig, type Info, type Schedule, type ScheduleInput } from "@harness/sdk"
import "./style.css"
import type { SettingsSection } from "../SettingsDialog"
import MemorySection from "./Memory"
import Plugins from "./Plugins"

function CapabilitiesSection({ info }: { info?: Info }) {
  const client = useQueryClient()
  const state = useQuery({ queryKey: ["extensions"], queryFn: api.extensions })
  const [draft, setDraft] = useState<ExtensionConfig>()
  const [saving, setSaving] = useState(false)
  const [error, fail] = useState("")
  const config = draft || state.data?.config
  return <div className="settings-content">
    <div className="settings-intro"><h2 id="settings-title">任务能力</h2><p>管理工具权限、子代理和运行环境。</p></div>
    {config && <form className="settings-form capability-form" onSubmit={async event => {
      event.preventDefault()
      setSaving(true); fail("")
      try {
        const { full_access, subagents, tool_mode } = config
        const chrome = config.chrome !== state.data?.config.chrome ? config.chrome : undefined
        client.setQueryData(["extensions"], await api.saveExtensions({ full_access, subagents, tool_mode, chrome }))
        setDraft(undefined)
      } catch (error) { fail(String(error)) }
      finally { setSaving(false) }
    }}>
      <section className="settings-group capability-options">
        <h3>协作</h3>
        <label className="switch-row"><input type="checkbox" checked={config.subagents} onChange={event => setDraft({ ...config, subagents: event.target.checked })}/><span><strong>允许创建子代理</strong><small>主 Agent 可以把独立工作交给内置及用户级子代理</small></span></label>
      </section>
      <section className="settings-group capability-options">
        <h3>权限与工具</h3>
        <label className="switch-row"><input type="checkbox" checked={config.full_access} onChange={event => setDraft({ ...config, full_access: event.target.checked })}/><span><strong>允许完全访问</strong><small>Agent 的 Bash、SSH 和文件修改直接执行，不再逐条确认</small></span></label>
        <label className="switch-row"><input type="checkbox" checked={config.chrome} onChange={event => setDraft({ ...config, chrome: event.target.checked })}/><span><strong>允许自动使用本机 Chrome</strong><small>需要登录状态或已分享的标签页时，Agent 可通过扩展使用 Chrome。关闭后仍可用 /chrome 指定单次请求。</small></span></label>
        <label className="default-mode"><span><strong>新任务默认工具模式</strong><small>{config.full_access ? "完全访问下工具调用不再逐条审批" : "权限审批仍适用于所有模式"}</small></span><select aria-label="默认工具模式" value={config.tool_mode} onChange={event => setDraft({ ...config, tool_mode: event.target.value as ExtensionConfig["tool_mode"] })}>
        <option value="minimal">Minimal · Bash</option><option value="standard">Standard · 工作区与浏览器</option><option value="full">Full · 全部已启用能力</option>
      </select></label>
      </section>
      <div className="settings-actions"><span className="settings-save-note">{state.data?.restart_required ? "已保存，重启工作区后生效" : draft ? "有未保存的修改" : ""}</span><button className="primary" disabled={saving || !draft}>保存更改</button></div>
    </form>}
    {state.data?.restart_required && <p role="status" className="settings-restart">能力设置已保存，关闭并重新打开此工作区窗口后生效。</p>}
    {(error || state.error) && <p className="error">{error || String(state.error)}</p>}
    <section className="settings-group"><h3>子代理类型</h3>
    {info?.agents?.length ? info.agents.map(agent => <div className="capability-entry" key={agent.name}><h4>{agent.name}</h4><p className="note">{agent.description}{agent.source ? ` · 来源：${agent.source}` : " · 内置"}</p></div>) : <p className="note">当前没有可用的子代理类型。</p>}
    </section><section className="settings-group"><h3>运行环境</h3>
    <div className="capability-entry">
      <h4>{info?.runtime?.label || info?.runtime?.kind || "本机运行时"}</h4>
      {info?.runtime?.sandbox_status ? <p className="note">
        沙箱 {info.runtime.sandbox_status.enabled ? "已启用" : "未启用"}{info.runtime.sandbox_status.backend ? " · " + info.runtime.sandbox_status.backend : ""} · 网络 {info.runtime.sandbox_status.network}
        {info.runtime.sandbox_status.startup_ms !== null && ` · 启动检查 ${info.runtime.sandbox_status.startup_ms} ms`}
      </p> : <p className="note">{state.data?.active.full_access ? "本机工具按工作区设置执行，完全访问已开启，Agent 的命令与修改无需确认。" : "本机工具按工作区设置执行，所有有副作用的调用仍经过审批。"}</p>}
      {info?.runtime?.ssh_targets?.map(target => {
        const name = typeof target === "string" ? target : target.name
        return <p className="note" key={name}>SSH 目标 {name} · 由 full 工具模式下的 ssh 工具按普通权限规则使用</p>
      })}
    </div></section>
  </div>
}

function localTime(seconds: number) {
  const date = new Date(seconds * 1000)
  return new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0, 16)
}
function scheduleDraft(schedule?: Schedule) {
  return { title: schedule?.title || "", prompt: schedule?.prompt || "", model: schedule?.model || "",
    time: localTime(schedule?.next_run_at || Math.floor(Date.now() / 1000) + 3600), repeat: String(schedule?.interval_seconds || ""), enabled: schedule?.enabled ?? true }
}
export function SchedulesSection({ enabled, models, openTask }: { enabled: boolean; models: string[]; openTask: (id: number | null, session: string | null) => void }) {
  const client = useQueryClient()
  const schedules = useQuery({ queryKey: ["schedules"], queryFn: api.schedules, enabled, refetchInterval: enabled ? 3000 : false })
  const [editing, setEditing] = useState<Schedule>()
  const [form, setForm] = useState(() => scheduleDraft())
  const [expanded, expand] = useState(false)
  const [pending, setPending] = useState(false)
  const [error, fail] = useState("")
  async function act(action: () => Promise<unknown>) {
    setPending(true); fail("")
    try { await action(); await client.invalidateQueries({ queryKey: ["schedules"] }) }
    catch (error) { fail(String(error)) }
    finally { setPending(false) }
  }
  return <div className="settings-content schedule-settings">
    <div className="settings-intro schedule-intro"><div><h2 id="settings-title">定时任务</h2><p>任务沿用工作区模型、工具模式和审批。</p></div>{!expanded && <button className="primary" onClick={() => { setEditing(undefined); setForm(scheduleDraft()); expand(true) }}>新建任务</button>}</div>
    <p className="settings-schedule-note">仅当此工作区服务运行时触发，不会唤醒电脑或启动应用。错过的重复时段会合并为一次补跑。</p>
    {schedules.data?.map(schedule => <div className="schedule-entry" key={schedule.id}>
      <div className="schedule-row"><h4>{schedule.title}</h4><span className="note">{schedule.enabled ? "已启用" : "已暂停"}</span></div>
      <p className="note">{new Date(schedule.next_run_at * 1000).toLocaleString()} · {schedule.interval_seconds ? `每 ${schedule.interval_seconds / 60} 分钟` : "执行一次"} · {schedule.model || "默认模型"}</p>
      <details><summary>查看任务内容</summary><pre>{schedule.prompt}</pre></details>
      {schedule.last_error && <p className="error">{schedule.last_error}</p>}
      <div className="settings-actions">
        {(schedule.last_task_id || schedule.last_session_id) && <button onClick={() => openTask(schedule.last_task_id, schedule.last_session_id)}>查看上次执行</button>}
        <button disabled={pending} onClick={() => { setEditing(schedule); setForm(scheduleDraft(schedule)); expand(true); fail("") }}>编辑</button>
        <button disabled={pending} onClick={() => act(() => api.updateSchedule({ ...schedule, enabled: !schedule.enabled }))}>{schedule.enabled ? "暂停" : "启用"}</button>
        <button disabled={pending} onClick={() => { if (window.confirm(`删除定时任务「${schedule.title}」？`)) void act(() => api.deleteSchedule(schedule)) }}>删除</button>
      </div>
    </div>)}
    {!expanded && !schedules.data?.length && !schedules.isPending && <p className="note">还没有定时任务。</p>}
    {expanded && <form className="settings-form schedule-form" onSubmit={event => {
      event.preventDefault()
      const input: ScheduleInput = { title: form.title.trim(), prompt: form.prompt.trim(), model: form.model || null,
        next_run_at: Math.floor(new Date(form.time).getTime() / 1000), interval_seconds: form.repeat ? Number(form.repeat) : null, enabled: form.enabled }
      if (!Number.isSafeInteger(input.next_run_at) || (!editing && input.next_run_at <= Date.now() / 1000)) { fail("请选择将来的执行时间。"); return }
      void act(async () => {
        if (editing) await api.updateSchedule({ ...editing, ...input })
        else await api.schedule(input)
        expand(false); setEditing(undefined); setForm(scheduleDraft())
      })
    }}>
      <h3>{editing ? "编辑定时任务" : "新建定时任务"}</h3>
      <div className="settings-fields">
        <label>任务名称<input name="schedule-title" placeholder="输入任务名称" required maxLength={256} value={form.title} onChange={event => setForm({ ...form, title: event.target.value })}/></label>
        <label>任务内容<textarea name="schedule-prompt" placeholder="输入要执行的任务" required value={form.prompt} onChange={event => setForm({ ...form, prompt: event.target.value })}/></label>
        <label>执行时间（本机时区）<input name="schedule-time" type="datetime-local" required value={form.time} onChange={event => setForm({ ...form, time: event.target.value })}/></label>
        <label>重复<select name="schedule-repeat" value={form.repeat} onChange={event => setForm({ ...form, repeat: event.target.value })}>
          <option value="">执行一次</option><option value="3600">每小时</option><option value="86400">每天</option><option value="604800">每周</option>
          {form.repeat && !["3600", "86400", "604800"].includes(form.repeat) && <option value={form.repeat}>每 {Number(form.repeat) / 60} 分钟</option>}
        </select></label>
        <label>模型<select name="schedule-model" value={form.model} onChange={event => setForm({ ...form, model: event.target.value })}><option value="">跟随默认模型</option>
          {[...new Set([...models, ...(form.model ? [form.model] : [])])].map(model => <option key={model}>{model}</option>)}
        </select></label>
      </div>
      <label className="switch-label"><input type="checkbox" checked={form.enabled} onChange={event => setForm({ ...form, enabled: event.target.checked })}/>启用任务</label>
      <div className="settings-actions"><button type="button" disabled={pending} onClick={() => expand(false)}>取消编辑</button><button className="primary" disabled={pending}>保存定时任务</button></div>
    </form>}
    {(error || schedules.error) && <p role="alert" className="error">{error || String(schedules.error)}</p>}
  </div>
}

export default function Capabilities({ section, info, invoke, openTask }: {
  section: SettingsSection; info?: Info; invoke: (name: string) => void; openTask: (id: number | null, session: string | null) => void
}) {
  if (section === "plugins" || section === "skills" || section === "mcp") return <Plugins initial={section} info={info} invoke={invoke}/>
  if (section === "capabilities") return <CapabilitiesSection info={info}/>
  if (section === "memory") return <MemorySection invoke={invoke}/>
  if (section === "schedules") return <SchedulesSection enabled models={info?.config.active?.models || []} openTask={openTask}/>
  return null
}
