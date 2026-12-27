import { useState } from "react"
import { api, type McpServerConfig } from "@harness/sdk"
import { FileButton, type Actions } from "./LibraryActions"

type McpDraft = { name: string; type: "stdio" | "http"; command: string; args: string; cwd: string; url: string; env: string; headers: string; alwaysLoad: boolean; enabledTools: string; disabledTools: string }
const emptyMcpDraft = (): McpDraft => ({ name: "", type: "stdio", command: "", args: "", cwd: "", url: "", env: "{}", headers: "{}", alwaysLoad: false, enabledTools: "", disabledTools: "" })
function toMcpDraft(server: McpServerConfig): McpDraft {
  return {
    name: server.name,
    type: server.type === "stdio" || (!server.type && !server.url) ? "stdio" : "http",
    command: server.command || "", args: (server.args || []).join("\n"),
    cwd: server.cwd || "", url: server.url || "",
    env: JSON.stringify(server.env || {}, null, 2), headers: JSON.stringify(server.headers || {}, null, 2),
    alwaysLoad: !!server.alwaysLoad,
    enabledTools: (server.enabledTools || server.enabled_tools || []).join(", "),
    disabledTools: (server.disabledTools || server.disabled_tools || []).join(", "),
  }
}
function mcpConfig(draft: McpDraft, original?: McpServerConfig) {
  const object = (text: string, label: string) => {
    const value = JSON.parse(text || "{}")
    if (!isJsonObject(value) || Object.values(value).some(entry => typeof entry !== "string"))
      throw new Error(label + "必须是字符串键值对。")
    return value
  }
  // Keep OAuth, per-tool approvals and other advanced fields on edits.
  const unchangedTransport = original && toMcpDraft(original).type === draft.type
  const config: Record<string, unknown> = {
    ...original, type: unchangedTransport ? original.type : draft.type, alwaysLoad: draft.alwaysLoad,
  }
  delete config.name
  if (draft.type === "stdio") {
    for (const key of ["url", "headers", "headersHelper", "oauth", "oauth_resource", "scopes"]) delete config[key]
    config.command = draft.command.trim()
    config.args = original?.args?.join("\n") === draft.args ? original.args : draft.args ? draft.args.split(/\r?\n/) : []
    config.cwd = draft.cwd.trim() || undefined
    config.env = object(draft.env, "环境变量")
  } else {
    for (const key of ["command", "args", "env", "cwd"]) delete config[key]
    config.url = draft.url.trim()
    config.headers = object(draft.headers, "请求头")
  }
  const list = (text: string) => text.split(",").map(value => value.trim()).filter(Boolean)
  config.enabled_tools = draft.enabledTools.trim() ? list(draft.enabledTools) : original?.enabled_tools?.length === 0 ? [] : undefined
  config.disabled_tools = list(draft.disabledTools)
  return config
}

type McpImportServer = { name: string; config: Record<string, unknown> }
function isJsonObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value)
}
function isMcpServerConfig(value: unknown) {
  return isJsonObject(value) && ("command" in value || "url" in value || "type" in value)
}
function parseMcpImport(text: string): McpImportServer[] {
  let root: unknown
  try { root = JSON.parse(text) } catch (error) { throw new Error(`JSON 解析失败：${error instanceof Error ? error.message : String(error)}`) }
  if (!isJsonObject(root)) throw new Error("JSON 顶层必须是对象。")
  let entries: [string, unknown][]
  if ("mcpServers" in root) {
    if (!isJsonObject(root.mcpServers)) throw new Error("mcpServers 必须是 JSON 对象。")
    entries = Object.entries(root.mcpServers)
  } else if ("servers" in root && isJsonObject(root.servers) && Object.values(root.servers).every(isMcpServerConfig)) {
    entries = Object.entries(root.servers)
  } else if (isMcpServerConfig(root)) {
    const name = typeof root.name === "string" ? root.name.trim() : ""
    if (!name) throw new Error("单个服务配置需要包含 name 字段，或使用 { \"mcpServers\": { \"名称\": { ... } } } 格式。")
    const { name: _ignored, ...config } = root
    entries = [[name, config]]
  } else if (Object.keys(root).length > 0 && Object.values(root).every(isMcpServerConfig)) {
    entries = Object.entries(root)
  } else {
    throw new Error("没有找到 MCP 服务配置，请使用 { \"mcpServers\": { \"名称\": { ... } } } 格式。")
  }
  if (!entries.length) throw new Error("JSON 中没有 MCP 服务。")
  return entries.map(([rawName, rawConfig]) => {
    const name = rawName.trim()
    if (!name || name === "." || name === ".." || !/^[A-Za-z0-9._-]+$/.test(name)) throw new Error(`服务名称「${rawName}」只能包含字母、数字、点、下划线和连字符。`)
    if (!isJsonObject(rawConfig)) throw new Error(`服务「${name}」的配置必须是 JSON 对象。`)
    if (!isMcpServerConfig(rawConfig)) throw new Error(`服务「${name}」需要 command 或 url。`)
    return { name, config: rawConfig }
  })
}

type FormProps = { actions: Actions; done: () => void; active: boolean }

export function McpImport({ actions, done, names, active }: FormProps & { names: string[] }) {
  const [text, edit] = useState("")
  const [approved, approve] = useState("")
  function change(value: string) { edit(value); approve("") }
  let servers: McpImportServer[] = []
  let problem = ""
  try {
    if (text.trim()) servers = parseMcpImport(text)
    if (new Set(servers.map(s => s.name)).size !== servers.length) problem = "服务名称重复。"
  } catch (e) { problem = (e as Error).message }
  const conflicts = servers.filter(s => names.includes(s.name))
  const conflictNames = conflicts.map(s => s.name).join("、")
  const replace = !!approved && approved === conflictNames
  return <form className="settings-form mcp-form" onSubmit={event => {
    event.preventDefault()
    actions.run({
      save: () => api.importMcpServers(Object.fromEntries(servers.map(s => [s.name, s.config])), conflicts.map(s => s.name)),
      message: `已导入 ${servers.length} 个 MCP 服务` + (active ? "" : "，开启 MCP 后连接。"), done,
    })
  }}>
    <label>粘贴 JSON 配置<textarea className="library-source" spellCheck={false} value={text} onChange={e => change(e.target.value)}
      placeholder={'{\n  "mcpServers": {\n    "example": { "url": "https://example.com/mcp" }\n  }\n}'}/></label>
    <p>支持 mcpServers、servers、服务名映射和带 name 的单个服务。{active && "保存后会连接服务，本地命令在沙箱外运行。"}</p>
    {problem && <p role="alert" className="settings-error">{problem}</p>}
    {servers.length > 0 && <p>将导入 {servers.map(s => s.name).join("、")}</p>}
    {!!conflicts.length && <label className="switch-label">允许覆盖 {conflictNames}
      <input type="checkbox" checked={replace} onChange={e => approve(e.target.checked ? conflictNames : "")}/></label>}
    <div className="settings-actions">
      <FileButton label="选择 JSON 文件" accept=".json,application/json" read={change}/>
      <button type="button" onClick={done}>取消</button>
      <button className="primary" disabled={!!problem || !servers.length || !!conflicts.length && !replace}>导入并保存</button>
    </div>
  </form>
}

export function McpEditor({ actions, done, server, active }: FormProps & { server?: McpServerConfig }) {
  const [draft, edit] = useState(() => server ? toMcpDraft(server) : emptyMcpDraft())
  const field = (key: keyof McpDraft) => ({
    value: String(draft[key]), onChange: (e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => edit({ ...draft, [key]: e.target.value }),
  })
  return <form className="settings-form mcp-form" onSubmit={event => {
    event.preventDefault()
    actions.run({
      save: () => api.saveMcpServer(draft.name.trim(), mcpConfig(draft, server), !server),
      message: active ? "已保存 MCP 配置" : "已保存 MCP 配置，开启 MCP 后连接。", done,
    })
  }}>
    <div className="settings-fields">
      <label>服务名称<input required pattern="[A-Za-z0-9._\-]+" disabled={!!server} placeholder="例如 filesystem" {...field("name")}/></label>
      <label>传输类型<select value={draft.type} onChange={e => edit({ ...draft, type: e.target.value as McpDraft["type"] })}>
        <option value="stdio">本地命令（stdio）</option><option value="http">远程 URL（HTTP）</option>
      </select></label>
      {draft.type === "stdio" ? <>
        <label>启动命令<input required placeholder="例如 npx" {...field("command")}/></label>
        <label>参数<textarea placeholder="每行一个参数" {...field("args")}/></label>
        <label>工作目录<input {...field("cwd")}/></label>
        <label>环境变量（JSON）<textarea spellCheck={false} {...field("env")}/></label>
      </> : <>
        <label>服务 URL<input required type="url" placeholder="https://example.com/mcp" {...field("url")}/></label>
        <label>请求头（JSON）<textarea spellCheck={false} {...field("headers")}/></label>
      </>}
    </div>
    <details className="library-advanced" open={!!(draft.enabledTools || draft.disabledTools || draft.alwaysLoad)}>
      <summary>工具范围与加载方式</summary>
      <div className="settings-fields">
        <label>允许的工具<input placeholder="用逗号分隔" {...field("enabledTools")}/></label>
        <label>禁用的工具<input placeholder="用逗号分隔" {...field("disabledTools")}/></label>
      </div>
      <label className="switch-row">始终加载工具定义<input type="checkbox" checked={draft.alwaysLoad} onChange={e => edit({ ...draft, alwaysLoad: e.target.checked })}/></label>
    </details>
    <p>{active ? "保存后自动连接。" : "开启 MCP 后连接。"}{draft.type === "stdio" && "本地命令在沙箱外运行，请确认来源可信。"}</p>
    <div className="settings-actions"><button type="button" onClick={done}>取消</button><button className="primary">保存 MCP 配置</button></div>
  </form>
}
