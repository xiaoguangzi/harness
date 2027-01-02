import { type ReactNode, useEffect, useRef, useState } from "react"
import { useQueryClient } from "@tanstack/react-query"
import { Archive, ArrowLeft, Bell, BookOpen, Bot, CalendarClock, Check, CheckCircle2, ChevronDown, Cpu, Loader2, Pencil, Plus, Power, Puzzle, RefreshCw, Search, Sun, Trash2, X } from "lucide-react"
import { type Info, type Provider } from "@harness/sdk"
import { api } from "./sessions"
import Capabilities from "./capabilities/Capabilities"
import AppearanceSettings from "./AppearancePanel"
import BackgroundPanel from "./BackgroundPanel"
import NotificationsPanel from "./NotificationsPanel"
import DeepSeekPanel from "./DeepSeekPanel"
import ProviderForm from "./ProviderForm"
import ArchivedSessions from "./ArchivedSessions"
import "./settings.css"

export type SettingsSection = "models" | "skills" | "mcp" | "plugins" | "capabilities" | "memory" | "schedules" | "archived" | "appearance" | "background" | "notifications" | "deepseek"
type ModelOperation = { kind: "enabled" | "model" | "delete"; provider: string } | { kind: "default"; model: string } | { kind: "title" | "advisor"; model: string | null }
type ModelNotice = { provider?: string; kind: "success" | "error"; text: string }

const MODEL_PREVIEW_LIMIT = 6

function formatContextWindow(value: number) {
  if (value >= 1_000_000) return (value / 1_000_000).toFixed(1).replace(/\.0$/, "") + "M"
  if (value >= 1_000) return Math.round(value / 1_000) + "K"
  return String(value)
}

function protocolTitle(protocol: string) {
  return protocol === "anthropic" ? "Anthropic Messages" : protocol === "openai-responses" ? "OpenAI Responses" : protocol === "openai-chat" ? "OpenAI Chat Completions" : protocol
}

function ModelDialog({ label, busy, onClose, children }: {
  label: string
  busy: boolean
  onClose: () => void
  children: ReactNode
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  useEffect(() => {
    const element = dialog.current
    if (!element || element.open) return
    element.showModal()
    element.querySelector<HTMLElement>("input:not([readonly]):not([disabled]), select:not([disabled])")?.focus()
  }, [])
  return <dialog ref={dialog} className="model-dialog" aria-label={label}
    onCancel={event => { event.preventDefault(); if (!busy) onClose() }}
    onClick={event => { if (event.target === event.currentTarget && !busy) onClose() }}>
    {children}
  </dialog>
}

const groups: { label: string; items: { key: SettingsSection; label: string; icon: typeof Cpu; keywords: string }[] }[] = [
  { label: "应用", items: [
    { key: "models", label: "模型与服务", icon: Cpu, keywords: "默认模型 API 密钥 协议 服务商 提供商 删除 编辑 请求头 鉴权 headers" },
    { key: "deepseek", label: "DeepSeek", icon: Search, keywords: "网页搜索 抓取 deepseek_search deepseek_fetch API 密钥" },
    { key: "background", label: "后台运行", icon: Power, keywords: "常驻 关窗 关闭窗口 熄屏 息屏 锁屏 防止睡眠 休眠 电源 网络" },
    { key: "notifications", label: "桌面通知", icon: Bell, keywords: "通知 系统通知 提醒 后台 完成 出错 权限 声音" },
    { key: "appearance", label: "外观", icon: Sun, keywords: "主题 浅色 深色 跟随系统" },
  ] },
  { label: "扩展", items: [
    { key: "plugins", label: "插件", icon: Puzzle, keywords: "市场 目录 安装 Skills 技能 命令 MCP 连接器" },
    { key: "capabilities", label: "能力", icon: Bot, keywords: "任务能力 权限 完全访问 子代理 运行环境" },
  ] },
  { label: "工作区", items: [
    { key: "memory", label: "记忆", icon: BookOpen, keywords: "长期说明 偏好 记住 遗忘 memory" },
    { key: "schedules", label: "定时任务", icon: CalendarClock, keywords: "计划 重复 执行时间" },
    { key: "archived", label: "已归档会话", icon: Archive, keywords: "归档 会话 批量 删除 取消归档" },
  ] },
]

function Models({ info, onModelSaved }: { info?: Info; onModelSaved: (name: string, info: Info) => void }) {
  const client = useQueryClient()
  const [editor, setEditor] = useState<Provider | "add">()
  const [pending, setPending] = useState<ModelOperation | null>(null)
  const operation = useRef(false)
  const [notice, setNotice] = useState<ModelNotice>()
  const [modelProvider, setModelProvider] = useState<string>()
  const [editingModel, setEditingModel] = useState<string>()
  const [modelName, setModelName] = useState("")
  const [makeDefault, setMakeDefault] = useState(false)
  const [availableModels, setAvailableModels] = useState<Array<Record<string, unknown>>>([])
  const [loadingModels, setLoadingModels] = useState(false)
  const [contextWindow, setContextWindow] = useState("")
  const [maxTokens, setMaxTokens] = useState("")
  const [thinking, setThinking] = useState(true)
  const [multimodal, setMultimodal] = useState(true)
  const [effort, setEffort] = useState("")
  const [modelError, setModelError] = useState("")
  const discovery = useRef(0)
  const [confirmDelete, setConfirmDelete] = useState<string>()
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const active = info?.config.active as (NonNullable<Info["config"]["active"]> & { title_model?: string | null }) | null | undefined
  const configured = info?.config.providers || active?.providers || []
  const busy = pending !== null
  function begin(next: ModelOperation) {
    if (operation.current) return false
    operation.current = true
    setPending(next)
    setConfirmDelete(undefined)
    setNotice(undefined)
    return true
  }
  function finish() { operation.current = false; setPending(null) }
  function saved(nextInfo: Info, selectDefault = false) {
    client.setQueryData(["info"], nextInfo)
    const model = nextInfo.config.active?.default_model
    if (selectDefault && model) onModelSaved(model, nextInfo)
  }
  function cancelModel() {
    discovery.current++
    setLoadingModels(false)
    setModelProvider(undefined)
    setEditingModel(undefined)
    setModelName("")
    setMakeDefault(false)
    setAvailableModels([])
    setContextWindow("")
    setMaxTokens("")
    setEffort("")
    setThinking(true)
    setMultimodal(true)
    setModelError("")
  }
  function openProvider(provider: Provider | "add") {
    cancelModel()
    setNotice(undefined)
    setConfirmDelete(undefined)
    setEditor(provider)
  }
  function startModel(provider: string) {
    cancelModel()
    setConfirmDelete(undefined)
    setModelProvider(provider)
    setNotice(undefined)
    setExpanded(previous => ({ ...previous, [provider]: true }))
  }
  function editModel(provider: Provider, model: string) {
    cancelModel()
    setConfirmDelete(undefined)
    setNotice(undefined)
    const settings = provider.model_settings?.[model] ?? {}
    setModelProvider(provider.name)
    setEditingModel(model)
    setModelName(model)
    setContextWindow(settings.context_window ? String(settings.context_window) : "")
    setMaxTokens(settings.max_tokens ? String(settings.max_tokens) : "")
    setEffort(settings.effort ?? "")
    setThinking(settings.thinking ?? true)
    setMultimodal(settings.multimodal ?? true)
    setExpanded(previous => ({ ...previous, [provider.name]: true }))
  }
  async function loadModels(provider: string) {
    const request = ++discovery.current
    setModelError("")
    setLoadingModels(true)
    try {
      const result = await api.listProviderModels(provider)
      if (request === discovery.current) setAvailableModels(result.models)
    } catch (reason) {
      if (request === discovery.current) setModelError("获取模型列表失败。" + String(reason))
    } finally {
      if (request === discovery.current) setLoadingModels(false)
    }
  }
  function selectDiscoveredModel(model: string) {
    setModelName(model)
    if (modelError) setModelError("")
    const item = availableModels.find(entry => entry.id === model)
    const value = item && ["context_window", "context_length", "max_input_tokens"].map(key => item[key]).find(entry => typeof entry === "number")
    const top = item?.top_provider as Record<string, unknown> | undefined
    const context = value ?? top?.context_length
    setContextWindow(typeof context === "number" ? String(context) : "")
  }
  async function saveModel(provider: Provider) {
    const model = editingModel ?? modelName.trim()
    setModelError("")
    if (!model) { setModelError("请输入模型 ID。"); return }
    if (!editingModel && provider.models.includes(model)) { setModelError("此服务已配置该模型，可在模型列表中直接设为默认。"); return }
    if (!begin({ kind: "model", provider: provider.name })) return
    let added = false
    try {
      if (editingModel) {
        const optional = (value: string) => value.trim() ? Number(value) : null
        const result = await api.updateModel(provider.name, editingModel, {
          context_window: optional(contextWindow), max_tokens: optional(maxTokens), effort: effort || null, thinking, multimodal,
        })
        saved(result.info)
        cancelModel()
        setNotice({ provider: provider.name, kind: "success", text: "已更新模型 " + editingModel + "。" })
      } else {
        const number = (value: string) => value.trim() ? Number(value) : undefined
        const result = await api.addModel(provider.name, model, { context_window: number(contextWindow), max_tokens: number(maxTokens), effort: effort || undefined, thinking, multimodal })
        saved(result.info)
        added = true
        if (makeDefault) {
          const next = await api.defaultModel(provider.name + "/" + model)
          saved(next.info, true)
        }
        cancelModel()
        setNotice({ provider: provider.name, kind: "success", text: "已添加模型 " + model + (makeDefault ? "，并设为默认模型。" : "。") })
      }
    } catch (reason) {
      if (added) {
        cancelModel()
        setNotice({ provider: provider.name, kind: "error", text: "模型已添加，设为默认失败。可在模型列表中重试。" + String(reason) })
      } else setModelError((editingModel ? "更新模型失败。" : "添加模型失败。") + String(reason))
    } finally { finish() }
  }
  async function chooseDefault(provider: string, model: string) {
    const spec = provider + "/" + model
    if (spec === active?.default_model || !begin({ kind: "default", model: spec })) return
    try {
      const result = await api.defaultModel(spec)
      saved(result.info, true)
      setNotice({ provider, kind: "success", text: "默认模型已更新为 " + spec })
    } catch (reason) { setNotice({ provider, kind: "error", text: "设置默认模型失败。" + String(reason) }) }
    finally { finish() }
  }
  async function chooseAdvisorModel(model: string | null) {
    if ((active?.advisor_model ?? null) === model || !begin({ kind: "advisor", model })) return
    try {
      const result = await api.setAdvisorModel(model)
      saved(result.info)
      setNotice({ kind: "success", text: model ? "顾问模型已更新为 " + model : "已关闭顾问模型" })
    } catch (reason) { setNotice({ kind: "error", text: "设置顾问模型失败。" + String(reason) }) }
    finally { finish() }
  }
  async function chooseTitleModel(model: string | null) {
    if ((active?.title_model ?? null) === model || !begin({ kind: "title", model })) return
    try {
      const result = await api.setTitleModel(model)
      saved(result.info)
      setNotice({ kind: "success", text: model ? "自动命名模型已更新为 " + model : "自动命名模型已设为跟随默认模型" })
    } catch (reason) { setNotice({ kind: "error", text: "设置自动命名模型失败。" + String(reason) }) }
    finally { finish() }
  }
  async function removeModel(provider: string, model: string) {
    const spec = provider + "/" + model
    if (!begin({ kind: "model", provider })) return
    try {
      const result = await api.deleteModel(provider, model)
      saved(result.info)
      setNotice({ provider, kind: "success", text: "已删除模型 " + spec })
    } catch (reason) { setNotice({ provider, kind: "error", text: "删除模型失败。" + String(reason) }) }
    finally { finish() }
  }
  async function removeProvider(provider: string) {
    if (!begin({ kind: "delete", provider })) return
    try {
      const { info } = await api.deleteProvider(provider)
      saved(info)
      if (modelProvider === provider) cancelModel()
      const fromEnv = info.config.providers?.some(entry => entry.name === provider && entry.implicit)
      setNotice({ kind: "success", text: "已删除服务 " + provider + (fromEnv ? " 的本地配置。环境变量仍提供同名服务。" : "。") })
    } catch (reason) { setNotice({ provider, kind: "error", text: "删除服务失败。" + String(reason) }) }
    finally { finish() }
  }
  async function toggleProvider(provider: string, enabled: boolean) {
    if (!begin({ kind: "enabled", provider })) return
    try {
      const result = await api.setProviderEnabled(provider, enabled)
      saved(result.info)
      if (!enabled && modelProvider === provider) cancelModel()
      setNotice({ provider, kind: "success", text: enabled ? "已启用服务 " + provider : "已关闭服务 " + provider })
    } catch (reason) { setNotice({ provider, kind: "error", text: (enabled ? "启用服务失败。" : "关闭服务失败。") + String(reason) }) }
    finally { finish() }
  }
  function feedback(message: ModelNotice) {
    return <p className={"settings-feedback " + message.kind} role={message.kind === "error" ? "alert" : "status"}>{message.kind === "success" && <CheckCircle2 size={14}/>}<span>{message.text}</span></p>
  }
  const modelTarget = modelProvider ? configured.find(provider => provider.name === modelProvider) : undefined
  return <div className="settings-content model-page">
    <header className="settings-intro"><h2 id="settings-title">模型与服务</h2><p>服务配置保存在用户设置中，供所有项目使用。运行中的任务保持现有配置。</p></header>
    {notice && !notice.provider && feedback(notice)}
    {!editor && <section className="settings-group">
      <h3>模型</h3>
      <div className="default-model-row">
        <div><strong>默认模型</strong><p>{active ? `新任务默认使用此模型，共有 ${active.models.length} 个可用模型` : "尚未设置默认模型，请先在下方服务中添加模型"}</p></div>
        <span title={active?.default_model}>{active?.default_model || "未设置"}</span>
      </div>
      {active && <div className="default-model-row">
        <div><strong>自动命名模型</strong><p>自动生成会话标题时使用此模型；跟随默认模型则使用 {active.default_model}</p></div>
        <select aria-label="自动命名模型" disabled={busy} value={active.title_model ?? ""}
          onChange={event => void chooseTitleModel(event.target.value || null)}>
          <option value="">跟随默认模型</option>
          {active.models.map(model => <option key={model} value={model}>{model}</option>)}
        </select>
      </div>}
      {active && <div className="default-model-row">
        <div><strong>顾问模型</strong><p>主模型可按需咨询。仅将问题和附带的上下文发送给所选服务，可能产生额外用量。</p></div>
        <select aria-label="顾问模型" disabled={busy} value={active.advisor_model ?? ""}
          onChange={event => void chooseAdvisorModel(event.target.value || null)}>
          <option value="">关闭</option>
          {active.advisor_model && !active.models.includes(active.advisor_model) &&
            <option value={active.advisor_model} disabled>{active.advisor_model}（未列出）</option>}
          {active.models.map(model => <option key={model} value={model}>{model}</option>)}
        </select>
      </div>}
    </section>}
    {editor && <ProviderForm provider={editor === "add" ? undefined : editor} onCancel={() => setEditor(undefined)}
      onSaved={(info, name) => {
        saved(info)
        setEditor(undefined)
        setNotice({ kind: "success", text: editor === "add" ? "已添加服务 " + name + "。请在服务下添加模型。" : "已更新服务 " + name + "。" })
      }}/>}
    {!editor && <section className="settings-group provider-list">
      <div className="settings-section-heading">
        <h3>已配置服务 <span className="settings-count">{configured.length}</span></h3>
        <button className="settings-secondary" disabled={busy} onClick={() => openProvider("add")}><Plus size={14}/>添加服务</button>
      </div>
      {configured.length ? configured.map(provider => {
        const deleting = pending?.kind === "delete" && pending.provider === provider.name
        const toggling = pending?.kind === "enabled" && pending.provider === provider.name
        const hasDefault = provider.enabled && !!active?.default_model.startsWith(provider.name + "/")
        const showAll = expanded[provider.name] === true
        const visibleModels = showAll ? provider.models : provider.models.slice(0, MODEL_PREVIEW_LIMIT)
        const hiddenCount = provider.models.length - visibleModels.length
        return <article className={"provider" + (provider.enabled ? "" : " is-disabled")} key={provider.name} aria-label={provider.name + " 模型服务"}>
        <div className="provider-heading">
          <div className="provider-title">
            <h4>{provider.name}{hasDefault && <span className="settings-count">含默认模型</span>}{!provider.enabled && <span className="settings-count">已关闭</span>}</h4>
            <p className="provider-meta">{protocolTitle(provider.protocol)} · API 密钥{provider.api_key ? "已配置" : "未配置"} · {provider.models.length} 个模型{!!provider.header_names?.length && ` · ${provider.header_names.length} 个自定义请求头`}</p>
            <p className="provider-url" title={provider.base_url}>{provider.base_url || "未指定服务地址"}</p>
          </div>
          {provider.implicit ? <span className="settings-count" title="由环境变量提供，请在环境中修改或移除">来自环境变量</span> : <div className="provider-actions">
            <label className="switch-label provider-switch" title={provider.enabled ? "关闭后模型不再出现在模型选择中" : "启用后恢复使用此服务"}>
              <input type="checkbox" checked={provider.enabled} disabled={busy} aria-label={"启用 " + provider.name + " 服务"} onChange={event => void toggleProvider(provider.name, event.target.checked)}/>
              <span>{toggling ? "处理中…" : provider.enabled ? "已启用" : "已关闭"}</span>
            </label>
            <button type="button" className="settings-secondary" disabled={busy || !provider.enabled || modelProvider === provider.name} title={provider.enabled ? undefined : "请先启用服务"} aria-label={"为 " + provider.name + " 添加模型"} onClick={() => startModel(provider.name)}><Plus size={13}/>添加模型</button>
            <button type="button" className="settings-icon-button" disabled={busy} title="编辑服务" aria-label={"编辑服务 " + provider.name} onClick={() => openProvider(provider)}><Pencil size={15}/></button>
            <button type="button" className="settings-icon-button provider-delete" disabled={busy} title="删除服务" aria-label={"删除服务 " + provider.name}
              onClick={() => { setNotice(undefined); setConfirmDelete(provider.name) }}>
              {deleting ? <Loader2 size={15} className="settings-spinner"/> : <Trash2 size={15}/>}
            </button>
          </div>}
        </div>
        {!provider.implicit && confirmDelete === provider.name && <div className="provider-confirm" role="group" aria-label="确认删除服务">
          <p>删除「{provider.name}」的本地配置{provider.models.length > 0 ? `及其 ${provider.models.length} 个模型` : ""}？所有项目都会生效，无法撤销。{hasDefault && "将改用其他可用模型，如无可用模型则需重新配置。"}</p>
          <div className="settings-form-actions">
            <button type="button" disabled={busy} onClick={() => setConfirmDelete(undefined)}>取消</button>
            <button type="button" className="settings-secondary provider-delete" disabled={busy} onClick={() => void removeProvider(provider.name)}>确认删除服务</button>
          </div>
        </div>}
        {provider.enabled && !provider.implicit && <><div className="provider-model-panel">
          {provider.models.length ? <>
            <div className="provider-model-list" aria-label={provider.name + " 模型列表"}>{visibleModels.map(model => {
              const spec = provider.name + "/" + model
              const selected = active?.default_model === spec
              const selecting = pending?.kind === "default" && pending.model === spec
              const details = active?.model_details?.[spec]
              return <div className={"provider-model-row" + (selected ? " is-default" : "")} key={model}>
                <div className="provider-model-copy">
                  <span className="provider-model-name" title={spec}>{model}</span>
                  {details && <span className="provider-model-details" title={"上下文 " + details.context_window.toLocaleString() + " tokens"}>
                    {formatContextWindow(details.context_window)}{details.thinking ? " · 思考" : ""}{details.multimodal ? " · 多模态" : ""}
                  </span>}
                </div>
                <div className="provider-model-actions">
                  {selected ? <span className="provider-model-default"><Check size={13}/>默认</span> : <button type="button" className="provider-model-select" disabled={busy} aria-label={"将 " + spec + " 设为默认模型"} onClick={() => void chooseDefault(provider.name, model)}>{selecting ? <><Loader2 size={12} className="settings-spinner"/>正在设置…</> : "设为默认"}</button>}
                  <button type="button" className="settings-icon-button provider-model-edit" disabled={busy} title="编辑模型设置" aria-label={"编辑模型 " + spec} onClick={() => editModel(provider, model)}><Pencil size={14}/></button>
                  <button type="button" className="provider-model-delete" disabled={busy || selected} title={selected ? "请先切换默认模型" : "删除模型"} aria-label={"删除 " + spec} onClick={() => void removeModel(provider.name, model)}><Trash2 size={14}/></button>
                </div>
              </div>
            })}</div>
            {hiddenCount > 0 && <button type="button" className="provider-models-toggle" aria-expanded={false} onClick={() => setExpanded(previous => ({ ...previous, [provider.name]: true }))}><ChevronDown size={13}/>展开其余 {hiddenCount} 个模型</button>}
            {showAll && provider.models.length > MODEL_PREVIEW_LIMIT && <button type="button" className="provider-models-toggle" aria-expanded={true} onClick={() => setExpanded(previous => ({ ...previous, [provider.name]: false }))}><ChevronDown size={13}/>收起模型列表</button>}
          </> : <p className="provider-no-models">尚未添加模型，点击「添加模型」选择或填写模型 ID。</p>}
        </div></>}
      {notice?.provider === provider.name && feedback(notice)}
      </article>
      }) : <p className="note">尚无模型服务。添加服务后即可开始新任务。</p>}
      {info?.config.error && <details className="settings-diagnostic"><summary>查看模型配置详情</summary><p className="settings-error">{info.config.error}</p></details>}
    </section>}
    {modelTarget && <ModelDialog label={editingModel ? "编辑模型" : "添加模型"} busy={busy} onClose={cancelModel}>
      <form className="model-form" aria-busy={pending?.kind === "model" && pending.provider === modelTarget.name}
        onSubmit={event => { event.preventDefault(); void saveModel(modelTarget) }}>
        <header className="model-form-heading">
          <div>
            <h3>{editingModel ? "编辑模型" : "添加模型"}</h3>
            <p>{modelTarget.name} · {protocolTitle(modelTarget.protocol)}</p>
          </div>
          <button type="button" className="settings-icon-button" title="关闭" aria-label="关闭" disabled={busy} onClick={cancelModel}><X size={17}/></button>
        </header>
        <div className="model-form-body">
          <fieldset className="model-form-fieldset" disabled={busy}>
            <div className="model-field">
              <div className="model-field-head">
                <label htmlFor="provider-model-input">模型 ID</label>
                {!editingModel && <button type="button" className="settings-secondary" disabled={busy || loadingModels} onClick={() => void loadModels(modelTarget.name)}>
                  {loadingModels ? <><Loader2 size={14} className="settings-spinner"/>正在获取…</> : <><RefreshCw size={14}/>获取模型列表</>}
                </button>}
              </div>
              <input id="provider-model-input" name="provider-model" required autoComplete="off" spellCheck={false} readOnly={!!editingModel} disabled={busy} value={modelName}
                placeholder="输入此服务支持的模型名称" onChange={event => { setModelName(event.target.value); if (modelError) setModelError("") }}/>
              {!editingModel && availableModels.length > 0 && <div className="provider-model-discovery">
                <select aria-label="选择已发现的模型" disabled={busy} value={modelName} onChange={event => selectDiscoveredModel(event.target.value)}>
                  <option value="">选择已发现的模型</option>
                  {availableModels.map(item => <option key={String(item.id)} value={String(item.id)}>{String(item.id)}</option>)}
                </select>
              </div>}
            </div>
            <div className="model-form-grid">
              <label className="model-field"><span>上下文长度</span><input placeholder="默认" type="number" min="1" value={contextWindow} disabled={busy} onChange={event => setContextWindow(event.target.value)}/></label>
              <label className="model-field"><span>最大输出 token</span><input placeholder="默认" type="number" min="1" value={maxTokens} disabled={busy} onChange={event => setMaxTokens(event.target.value)}/></label>
            </div>
            <label className="model-field"><span>思考强度</span><select value={effort} disabled={busy} onChange={event => setEffort(event.target.value)}>
              <option value="">默认（跟随全局）</option><option value="low">低</option><option value="medium">中</option><option value="high">高</option><option value="xhigh">极高</option><option value="max">最高</option>
            </select></label>
            <div className="model-switches">
              <label className="model-switch"><span><strong>支持思考</strong><small>允许模型在回答前进行推理</small></span><input type="checkbox" checked={thinking} disabled={busy} onChange={event => setThinking(event.target.checked)}/></label>
              <label className="model-switch"><span><strong>支持多模态输入</strong><small>可发送图片等非文本内容</small></span><input type="checkbox" checked={multimodal} disabled={busy} onChange={event => setMultimodal(event.target.checked)}/></label>
              {!editingModel && <label className="model-switch"><span><strong>同时设为默认模型</strong><small>保存后立即作为新任务的默认模型</small></span><input type="checkbox" checked={makeDefault} disabled={busy} onChange={event => setMakeDefault(event.target.checked)}/></label>}
            </div>
          </fieldset>
          {modelError && <p role="alert" className="settings-error model-form-error">{modelError}</p>}
        </div>
        <footer className="model-form-footer">
          <p className="settings-help">{editingModel ? "留空或选择默认时使用默认配置；服务地址和密钥沿用 " + modelTarget.name + "。" : "沿用 " + modelTarget.name + " 的服务地址和密钥，无需重新填写。"}</p>
          <div className="settings-form-actions">
            <button type="button" disabled={busy} onClick={cancelModel}>取消</button>
            <button className="settings-primary" disabled={busy || !modelName.trim()}>{pending?.kind === "model" && pending.provider === modelTarget.name ? <><Loader2 size={14} className="settings-spinner"/>正在保存…</> : editingModel ? "保存更改" : "保存模型"}</button>
          </div>
        </footer>
      </form>
    </ModelDialog>}
  </div>
}

export default function SettingsDialog({ section, onSectionChange, info, onClose, onModelSaved, invoke, openTask, onSessionsDeleted }: {
  section: SettingsSection; onSectionChange: (section: SettingsSection) => void; info?: Info; onClose: () => void
  onModelSaved: (name: string, info: Info) => void; invoke: (name: string) => void
  openTask: (id: number | null, session: string | null) => void
  onSessionsDeleted?: (ids: string[]) => void
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const [query, setQuery] = useState("")
  useEffect(() => {
    if (dialog.current && !dialog.current.open) dialog.current.showModal()
  }, [])
  const search = query.trim().toLowerCase()
  const results = groups.map(group => ({
    ...group,
    items: group.items.filter(item => [group.label, item.label, item.key, item.keywords].some(text => text.toLowerCase().includes(search))),
  })).filter(group => group.items.length)
  return <dialog ref={dialog} className="settings-dialog" aria-label="Harness 设置" onCancel={event => { event.preventDefault(); onClose() }} onClick={event => { if (event.target === event.currentTarget) onClose() }}>
    <div className="settings-layout">
      <nav className="settings-nav" aria-label="设置分类">
        <button className="settings-back" aria-label="关闭设置" onClick={onClose}><ArrowLeft size={16}/>返回聊天</button>
        <label className="settings-search">
          <Search size={15}/>
          <input type="search" aria-label="搜索设置" placeholder="搜索" value={query} onChange={event => setQuery(event.target.value)}
            onKeyDown={event => {
              if (event.key === "Escape" && query && !event.nativeEvent.isComposing) { event.preventDefault(); setQuery("") }
            }}/>
        </label>
        {results.map(group => <div key={group.label} className="settings-category">
          <p>{group.label}</p>
          {group.items.map(({ key, label, icon: Icon }) =>
            <button key={key} aria-current={(section === "skills" || section === "mcp" ? "plugins" : section) === key ? "page" : undefined} onClick={() => { setQuery(""); onSectionChange(key) }}><Icon size={16}/>{label}</button>
          )}
        </div>)}
        {!results.length && <p className="settings-no-results">未找到相关设置</p>}
      </nav>
      <section className="settings-main" aria-labelledby="settings-title"><div className="settings-scroll" key={section}>{section === "models" ? <Models info={info} onModelSaved={onModelSaved}/> : section === "background" ? <BackgroundPanel/> : section === "notifications" ? <NotificationsPanel/> : section === "deepseek" ? <DeepSeekPanel info={info}/> : section === "appearance" ? <AppearanceSettings/> : section === "archived" ? <ArchivedSessions onDeleted={onSessionsDeleted}/> : <Capabilities section={section} info={info} invoke={invoke} openTask={openTask}/>}</div></section>
    </div>
  </dialog>
}
