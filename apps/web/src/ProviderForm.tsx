import { useRef, useState } from "react"
import { Loader2, Plus, Trash2, X } from "lucide-react"
import type { Info, Provider } from "@harness/sdk"
import { api } from "./sessions"

type HeaderRow = { id: number; name: string; value: string; stored: boolean }
type ProtocolName = "anthropic" | "openai-responses" | "openai-chat"

const PROTOCOLS: Record<ProtocolName, { path: string; placeholder: string }> = {
  anthropic: { path: "messages", placeholder: "https://api.anthropic.com" },
  "openai-responses": { path: "responses", placeholder: "https://api.openai.com/v1" },
  "openai-chat": { path: "chat/completions", placeholder: "https://api.openai.com/v1" },
}
const ENDPOINT_PATHS = ["chat/completions", "responses", "messages"]

function initialProtocol(name?: string): ProtocolName {
  return name === "anthropic" || name === "openai-responses" || name === "openai-chat" ? name : "anthropic"
}

// Mirrors the backend: {base}/v1/{path}, keeping a /v1 already in the base
// and dropping an endpoint path pasted at the end of it.
function normalizeBaseUrl(value: string) {
  let base = value.trim().replace(/\/+$/, "")
  for (;;) {
    const lower = base.toLowerCase()
    const path = ENDPOINT_PATHS.find(item => lower.endsWith("/" + item))
    if (!path) return base
    base = base.slice(0, -path.length - 1).replace(/\/+$/, "")
  }
}

function endpointFor(baseUrl: string, path: string) {
  const base = normalizeBaseUrl(baseUrl)
  return (base.toLowerCase().endsWith("/v1") ? base : base + "/v1") + "/" + path
}

function origin(url: string) {
  try { return new URL(url).origin } catch { return undefined }
}

export default function ProviderForm({ provider, onCancel, onSaved }: {
  provider?: Provider
  onCancel: () => void
  onSaved: (info: Info, name: string) => void
}) {
  const names = provider?.header_names ?? []
  const [rows, setRows] = useState<HeaderRow[]>(() => names.map((name, id) => ({ id, name, value: "", stored: true })))
  const nextId = useRef(rows.length)
  const [clearKey, setClearKey] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const hasKey = provider?.has_api_key ?? !!provider?.api_key
  const [url, setUrl] = useState(provider?.base_url || "")
  const [protocol, setProtocol] = useState<ProtocolName>(() => initialProtocol(provider?.protocol))
  const protocolInfo = PROTOCOLS[protocol]
  const baseUrl = normalizeBaseUrl(url)
  const typed = url.trim() !== ""
  const strippedPath = typed && url.trim().replace(/\/+$/, "") !== baseUrl
  const validUrl = !typed || /^https?:\/\/[^/\s]+/i.test(baseUrl) || /^\$\{[^}]+\}/.test(baseUrl)
  const requestUrl = validUrl ? endpointFor(typed ? baseUrl : protocolInfo.placeholder, protocolInfo.path) : undefined
  const go = /^https:\/\/opencode\.ai\/(?:inference|zen)\/go(?:\/|$)/i.test(url.trim())
  const moved = provider && origin(baseUrl) && origin(provider.base_url) !== origin(baseUrl)
  const sessionOverride = rows.some(row => row.name.toLowerCase().trim() === "x-opencode-session")
  function update(id: number, change: Partial<HeaderRow>) {
    setRows(previous => previous.map(row => row.id === id ? { ...row, ...change } : row))
  }
  async function save(form: HTMLFormElement) {
    if (busy) return
    const fields = Object.fromEntries(new FormData(form)) as Record<string, string>
    const name = fields.name.trim()
    const base_url = baseUrl
    const headers: Record<string, string | null> = Object.create(null)
    const seen = new Set<string>()
    for (const row of rows) {
      const key = row.name.trim()
      if (!key || (!row.stored && !row.value.trim())) return setError("请填写请求头的名称和值，或移除空行。")
      if (seen.has(key.toLowerCase())) return setError("请求头名称重复，请检查大小写。")
      seen.add(key.toLowerCase())
      if (row.value) headers[key] = row.value
    }
    for (const key of names) if (!seen.has(key.toLowerCase())) headers[key] = null
    const config = { name, protocol: fields.protocol, auth: fields.auth, api_key: clearKey ? "" : fields.api_key || undefined, headers }
    setBusy(true)
    setError("")
    try {
      const result = provider
        ? await api.updateProvider({ ...config, base_url: base_url === provider.base_url ? undefined : base_url })
        : await api.addProvider({ ...config, base_url })
      onSaved(result.info, name)
    } catch (reason) {
      let message = String(reason)
      for (const secret of [fields.api_key, ...rows.map(row => row.value)]) {
        if (secret) message = message.replaceAll(secret, "••••")
      }
      setError(message)
    } finally { setBusy(false) }
  }
  return <form className="provider-form" autoComplete="off" aria-busy={busy} onSubmit={event => {
    event.preventDefault()
    void save(event.currentTarget)
  }}>
    <div className="settings-section-heading">
      <div><h3>{provider ? "编辑模型服务" : "添加模型服务"}</h3>
        <p>{provider ? "服务名称用于关联模型。保存后将保留现有模型和默认选择。" : "保存后可在服务下单独添加模型。"}</p></div>
      <button type="button" className="settings-icon-button" aria-label={provider ? "取消编辑服务" : "取消添加服务"} disabled={busy} onClick={onCancel}><X size={17}/></button>
    </div>
    <fieldset className="provider-form-fields" disabled={busy}>
      <div className="settings-fields">
        <label>服务名称<input name="name" defaultValue={provider?.name} readOnly={!!provider} autoFocus={!provider} required pattern="[a-zA-Z0-9._\-]+" placeholder="例如 my-relay"/></label>
        <label>协议<select name="protocol" autoFocus={!!provider} value={protocol} onChange={event => setProtocol(event.target.value as ProtocolName)}>
          <option value="anthropic">Anthropic Messages</option><option value="openai-responses">OpenAI Responses</option><option value="openai-chat">OpenAI Chat Completions</option>
        </select></label>
        <label className="provider-base-url">服务地址<input name="base_url" type="url" required value={url} aria-label="服务地址" aria-describedby="provider-endpoint" onChange={e => setUrl(e.target.value)} placeholder={protocolInfo.placeholder}/>
          <small id="provider-endpoint" className="provider-endpoint" aria-live="polite">
            {typed
              ? requestUrl
                ? <>实际请求：<code>{requestUrl}</code>{strippedPath && <>（保存时去掉末尾接口路径，基址为 <code>{baseUrl}</code>）</>}</>
                : "请输入以 http:// 或 https:// 开头的服务地址。"
              : <>示例 <code>{protocolInfo.placeholder}</code> → 实际请求：<code>{requestUrl}</code></>}
          </small>
        </label>
        <label>鉴权方式<select name="auth" defaultValue={provider?.auth ?? ""}>
          <option value="">跟随协议</option><option value="bearer">Authorization · Bearer</option><option value="x-api-key">x-api-key</option>
        </select></label>
        <label>API 密钥<input name="api_key" type="password" disabled={clearKey} autoComplete="new-password" placeholder={clearKey ? "保存后清除" : hasKey ? "已配置，留空保留原密钥" : "可选，支持 ${VAR} 引用"}/></label>
      </div>
      <p className="settings-help">服务地址填到域名（可带 <code>/v1</code>）即可，接口路径 <code>{"/v1/" + protocolInfo.path}</code> 由 Harness 自动拼接；带不带 <code>/v1</code>、粘贴完整接口地址都可以，保存时会去掉末尾路径。</p>
      {moved && (hasKey || names.length > 0) && <p className="settings-help">地址的域名、端口或协议已改变。请重新填写或清除旧密钥和自定义请求头。</p>}
      {hasKey && <label className="switch-label provider-clear-key"><input type="checkbox" checked={clearKey} onChange={e => setClearKey(e.target.checked)}/>清除已保存的密钥</label>}
      <section className="provider-headers">
        <div className="settings-section-heading"><h4>自定义请求头</h4>
          <button type="button" className="settings-secondary" onClick={() => setRows([...rows, { id: nextId.current++, name: "", value: "", stored: false }])}><Plus size={14}/>添加请求头</button>
        </div>
        {rows.map((row, index) => <div className="provider-header-row" key={row.id}>
          <input aria-label={"请求头名称 " + (index + 1)} placeholder="名称，如 X-Project" spellCheck={false} readOnly={row.stored} value={row.name} onChange={e => update(row.id, { name: e.target.value })}/>
          <input aria-label={"请求头值 " + (index + 1)} placeholder={row.stored ? "已配置，留空保留原值" : "值，支持 ${VAR}"} autoComplete="off" spellCheck={false} value={row.value} onChange={e => update(row.id, { value: e.target.value })}/>
          <button type="button" className="settings-icon-button provider-delete" aria-label={"移除请求头 " + (index + 1)} onClick={() => setRows(rows.filter(item => item.id !== row.id))}><Trash2 size={14}/></button>
        </div>)}
        {go && <p>{sessionOverride ? "手动配置将覆盖 x-opencode-session。删除该请求头即可恢复自动发送会话 ID。" : "OpenCode Go 会自动发送 x-opencode-session，无需手动添加。"}</p>}
        <p className="settings-help">密钥和请求头保存在本机，支持 <code>{"${VAR}"}</code> 环境变量。请求头值中的 <code>{"{{session_id}}"}</code> 会替换为当前会话 ID。</p>
      </section>
    </fieldset>
    {error && <p role="alert" className="settings-error">{error}</p>}
    <div className="settings-form-actions">
      <button type="button" disabled={busy} onClick={onCancel}>取消</button>
      <button className="settings-primary" disabled={busy}>{busy ? <><Loader2 size={14} className="settings-spinner"/>正在保存…</> : provider ? "保存更改" : "保存服务"}</button>
    </div>
  </form>
}
