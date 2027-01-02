import { useLayoutEffect, useRef, useState } from "react"
import { useQuery } from "@tanstack/react-query"
import { ArrowLeft, BookOpen, Download, FileJson, Plug, Plus, Puzzle, RefreshCw, Search, Store } from "lucide-react"
import { api, type Info, type McpServerConfig, type McpStatus, type PluginInfo, type Skill } from "@harness/sdk"
import Menu from "../Menu"
import { Catalog, Markets, PluginDetail } from "./Marketplace"
import { McpEditor, McpImport } from "./Mcp"
import { Confirm, FileButton, useLibraryActions, type Actions } from "./LibraryActions"
import LibraryRow from "./LibraryRow"
import "./library.css"

const sources = {
  skills: { label: "技能", icon: BookOpen, description: "加载个人和插件提供的技能与命令" },
  mcp: { label: "MCP 连接器", icon: Plug, description: "开启后可用。本地命令在沙箱外运行" },
  plugins: { label: "插件包", icon: Puzzle, description: "加载已启用的插件。技能和子代理需分别开启" },
}
type Source = keyof typeof sources
const keys = Object.keys(sources) as Source[]
type Filter = Source | "all"
type View = { kind: "home" | "markets" | "catalog" | "upload" | "import" }
  | { kind: "plugin"; id: string; fromCatalog: boolean }
  | { kind: "edit"; server?: McpServerConfig }
  | { kind: "server" | "skill"; name: string }

function pluginState(p: PluginInfo, active: boolean) {
  if (p.error || p.runtime?.error) return "加载失败"
  if (!p.enabled) return "已停用"
  if (!active) return "加载已关闭"
  if (p.unconfigured.length) return "待配置"
  if (!p.loaded) return "未加载"
  if (p.restricted?.length) return "部分组件未加载"
  return "已加载"
}

function serverState(active: boolean, disabled: boolean, status?: McpStatus) {
  if (!active) return "MCP 已关闭"
  if (disabled) return "已停用"
  if (!status) return "未连接"
  return status.error ? "连接失败" : `已连接 · ${status.tools?.length || 0} 个工具`
}

function Item({ type, title, description, status, open }: {
  type: Source; title: string; description: string; status: string; open: () => void
}) {
  const tone = /失败|待配置|不可用/.test(status) ? "error" : /^已(连接|加载|启用)/.test(status) ? "ok" : undefined
  return <LibraryRow icon={sources[type].icon} title={title} description={description} status={status} tone={tone} open={open}/>
}

function SkillUpload({ actions, done, active }: { actions: Actions; done: () => void; active: boolean }) {
  const [source, edit] = useState("")
  return <form className="settings-form" onSubmit={event => {
    event.preventDefault()
    actions.run({ save: () => api.addSkill(source), message: active ? "已添加技能" : "已保存技能，开启技能加载后可用。", done })
  }}>
    <label>SKILL.md 内容<textarea className="library-source" spellCheck={false} value={source} onChange={e => edit(e.target.value)}
      placeholder={"---\nname: review-notes\ndescription: 整理评审记录\n---\n列出结论、待办和负责人。\n$ARGUMENTS"}/></label>
    <p>保存到 ~/.harness/skills/ 下的新目录。仅支持独立的 SKILL.md，请先检查指令和内嵌命令。</p>
    <div className="settings-actions">
      <FileButton label="选择 SKILL.md" accept=".md,text/markdown" read={edit}/>
      <button type="button" onClick={done}>取消</button><button className="primary" disabled={!source.trim()}>保存技能</button>
    </div>
  </form>
}

function SkillDetail({ skill, invoke, actions, done }: { skill: Skill; invoke: (name: string) => void; actions: Actions; done: () => void }) {
  return <section className="library-detail">
    <div>{skill.description}</div>
    <p>{skill.plugin ? "插件" : "用户目录"} · {skill.dir}</p>
    <p>{skill.model_invocable ? "模型可按需使用" : "仅手动调用"}{skill.agent && " · 子代理 " + skill.agent}</p>
    {skill.unavailable && <p className="settings-error">依赖不可用 · {skill.unavailable}</p>}
    <div className="settings-actions">
      <button onClick={() => actions.run({
        save: () => api.switchExtension("skill", !!skill.disabled, skill.name),
        message: skill.disabled ? "已启用技能" : "已停用技能", done,
      })}>{skill.disabled ? "启用技能" : "停用技能"}</button>
      {skill.user_invocable !== false && <button className="primary" disabled={skill.disabled || !!skill.unavailable}
        onClick={() => invoke(skill.name)}>在聊天中使用</button>}
    </div>
  </section>
}

export default function Plugins({ initial, info, invoke }: {
  initial: Source; info?: Info; invoke: (name: string) => void
}) {
  const config = useQuery({ queryKey: ["extensions"], queryFn: api.extensions })
  const plugins = useQuery({ queryKey: ["plugins"], queryFn: api.plugins })
  const markets = useQuery({ queryKey: ["plugin-markets"], queryFn: api.pluginMarketplaces })
  const servers = useQuery({ queryKey: ["mcp-servers"], queryFn: api.mcpServers })
  const actions = useLibraryActions()
  const [view, show] = useState<View>({ kind: "home" })
  const [filter, setFilter] = useState<Filter>(initial === "plugins" ? "all" : initial)
  const [switching, toggle] = useState<{key: Source; enabled: boolean}>()
  const [search, setSearch] = useState("")
  const [market, setMarket] = useState("")
  const root = useRef<HTMLDivElement>(null)
  const savedScroll = useRef(0)
  useLayoutEffect(() => {
    const scroll = root.current?.closest(".settings-scroll")
    if (scroll) scroll.scrollTop = view.kind === "home" ? savedScroll.current : 0
  }, [view.kind])
  const active = config.data?.active
  const skills = info?.skill_library || info?.skills || []
  const connections = servers.data?.servers || []
  const installed = plugins.data?.plugins || []
  const choices = markets.data?.marketplaces || []
  const selected = choices.find(m => m.name === market)?.name || choices[0]?.name || ""
  const status = (name: string) => info?.mcp?.find(s => s.name === name)
  const disabled = (name: string) => !!config.data?.disabled_mcp.includes(name)
  const skill = view.kind === "skill" && skills.find(s => s.name === view.name)
  const server = view.kind === "server" && connections.find(s => s.name === view.name)
  const plugin = view.kind === "plugin" ? installed.find(p => p.id === view.id) : undefined
  const title = view.kind === "plugin" ? view.id.split("@")[0] : view.kind === "edit" ? view.server ? "编辑 MCP 服务" : "添加 MCP 服务"
    : view.kind === "skill" || view.kind === "server" ? view.name :
    ({ home: "插件", markets: "管理市场", catalog: "发现插件", import: "导入 MCP JSON", upload: "添加技能" } as const)[view.kind]
  function navigate(next: View) {
    if (view.kind === "home") savedScroll.current = root.current?.closest(".settings-scroll")?.scrollTop || 0
    if (actions.busy) return
    actions.reset()
    show(next)
  }
  function home() { show({ kind: "home" }) }
  function added(next: Filter) {
    savedScroll.current = 0
    setFilter(next); setSearch(""); home()
  }
  function browse(name: string) { setMarket(name); navigate({ kind: "catalog" }) }
  function back() {
    if (view.kind === "plugin" && view.fromCatalog) return browse(selected)
    if (view.kind === "edit" && view.server) return navigate({ kind: "server", name: view.server.name })
    navigate({ kind: "home" })
  }
  const matches = (type: Source, ...fields: (string | undefined)[]) =>
    (filter === "all" || type === filter) && fields.join(" ").toLowerCase().includes(search.trim().toLowerCase())
  const list = [
    ...installed.filter(p => matches("plugins", p.id, p.description)).map(p =>
      <Item key={"plugin:" + p.id} type="plugins" title={p.id.split("@")[0]} description={p.description || p.id}
        status={pluginState(p, !!active?.plugins)} open={() => navigate({ kind: "plugin", id: p.id, fromCatalog: false })}/>),
    ...connections.filter(s => matches("mcp", s.name, s.command, ...status(s.name)?.tools || [])).map(s =>
      <Item key={"mcp:" + s.name} type="mcp" title={s.name} description={s.url ? "MCP · HTTP" : "stdio · " + s.command}
        status={serverState(!!active?.mcp, disabled(s.name), status(s.name))} open={() => navigate({ kind: "server", name: s.name })}/>),
    ...skills.filter(s => matches("skills", "/" + s.name, s.description)).map(s =>
      <Item key={"skill:" + s.name} type="skills" title={s.user_invocable === false ? s.name : "/" + s.name} description={s.description}
        status={s.disabled ? "已停用" : s.unavailable ? "不可用" : s.plugin ? "插件技能" : "已启用"} open={() => navigate({ kind: "skill", name: s.name })}/>),
  ]
  const pending = [config, servers, plugins].some(q => q.isPending)
  const problem = [config, servers, plugins, markets].find(q => q.error)?.error
  const refresh = () => actions.run({ message: "已重新加载扩展" })
  return <div className="settings-content library" ref={root}>
    <div className="library-between">
      <div className="library-heading">
        {view.kind !== "home" && <button className="settings-icon-button" disabled={actions.busy} aria-label="返回上一级" onClick={back}><ArrowLeft size={18}/></button>}
        <h2 id="settings-title">{title}</h2>
      </div>
      {view.kind === "home" && <div className="library-tools">
        <button aria-label="重新加载扩展" title="重新加载扩展" disabled={actions.busy} onClick={refresh}><RefreshCw size={16}/></button>
        <button className="settings-secondary" onClick={() => navigate({ kind: "markets" })}><Store size={15}/>管理市场</button>
        <Menu className="library-menu" label="添加扩展" trigger={<><Plus size={15}/>添加</>}>
          <button onClick={() => browse(selected)}><Puzzle size={16}/>发现插件</button>
          <button onClick={() => navigate({ kind: "upload" })}><BookOpen size={16}/>添加技能</button>
          <button onClick={() => navigate({ kind: "edit" })}><Plug size={16}/>添加 MCP</button>
          <button onClick={() => navigate({ kind: "import" })}><FileJson size={16}/>导入 JSON</button>
        </Menu>
      </div>}
      {view.kind === "catalog" && <button className="settings-secondary" onClick={() => navigate({kind:"markets"})}>管理市场</button>}
    </div>
    {(actions.busy || actions.result || actions.error || problem) && <div className="library-feedback" aria-live="polite">
      {actions.busy && <span role="status">正在应用更改…</span>}
      {actions.result && <span role="status">{actions.result.message}</span>}
      {!!actions.result?.warnings.length && <details><summary>查看提示（{actions.result.warnings.length}）</summary>{actions.result.warnings.map((w,i) => <p key={i}>{w}</p>)}</details>}
      {(actions.error || problem) && <div role="alert" className="settings-error">{actions.error || problem?.message}</div>}
    </div>}
    <fieldset className="library-body" disabled={actions.busy}>
      {view.kind === "home" && <>
        {config.data?.reload_required && <div className="library-between">
          <p>其他窗口修改了加载设置。</p><button className="settings-secondary" onClick={refresh}>应用到当前工作区</button>
        </div>}
        <section className="settings-group library-sources">
          <div className="settings-section-heading library-tools">
            <label className="library-search"><Search size={16}/><input aria-label="搜索我的插件" type="search" placeholder="搜索插件、技能和 MCP 工具" value={search} onChange={e => setSearch(e.target.value)}/></label>
            <div className="library-filters">{(["all", ...keys] as const).map(key =>
              <button key={key} aria-pressed={filter === key} onClick={() => { setFilter(key); actions.reset() }}>{key === "all" ? "全部" : sources[key].label}</button>)}</div>
          </div>
          {active && keys.filter(key => filter === "all" || key === filter || (filter === "plugins" && key === "skills")).map(key => {
            const { label, description } = sources[key]
            return <label className="switch-row" key={key} title={description}>
              <span><strong>{label}</strong><small>{description}</small></span>
              <input type="checkbox" aria-label={"加载" + label} checked={switching?.key === key ? switching.enabled : active[key]} onChange={event => {
                const enabled = event.target.checked
                toggle({ key, enabled })
                actions.run({ settled: () => toggle(undefined), save: () => api.switchExtension(key, enabled), message: (enabled ? "已开启" : "已关闭") + label + "加载" })
              }}/>
            </label>
          })}
        </section>
        <section className="settings-group">
          <div className="settings-section-heading library-between">
            <h3>已添加 <span className="settings-count">{list.length}</span></h3>
            <div className="library-tools">
              {filter === "skills" && <button onClick={() => navigate({ kind: "upload" })}><Plus size={15}/>添加技能</button>}
              {filter === "mcp" && <>
                <button onClick={() => navigate({ kind: "import" })}><FileJson size={15}/>导入 JSON</button>
                <button onClick={() => navigate({ kind: "edit" })}><Plus size={15}/>添加 MCP</button>
              </>}
              {(filter === "all" || filter === "plugins") && !!installed.length &&
                <button onClick={() => actions.run({ save: api.updatePlugins, message: "已检查插件更新", report: true })}><Download size={15}/>更新插件</button>}
            </div>
          </div>
          <div className="library-list library-installed">{list.length ? list : <p className="library-empty">{pending ? "正在读取…" : search ? "没有匹配的结果。" :
            filter === "skills" ? (active?.skills ? "没有找到技能。可添加独立的 SKILL.md 文件。" : "开启后将读取 ~/.harness、~/.claude 和 ~/.agents 中的用户技能。") :
            filter === "mcp" ? "添加本地命令、远程 HTTP 服务，或导入现有 JSON。" : filter === "plugins" ? "从下方市场发现并安装插件。" : "还没有添加内容。使用右上角的「添加」导入技能或连接 MCP。"}</p>}</div>
        </section>
        {(filter === "all" || filter === "plugins") && <section className="settings-group">
          <h3>发现插件</h3>
          <div className="library-list">{choices.map(m =>
            <LibraryRow key={m.name} icon={Store} title={m.name} status={m.builtin ? "内置市场" : m.personal ? "个人市场" : "浏览市场"}
              open={() => browse(m.name)}/>)}</div>
        </section>}
      </>}
      {view.kind === "markets" && <Markets markets={choices} installed={installed} actions={actions} browse={browse}/>}
      {view.kind === "catalog" && <Catalog markets={choices} installed={installed} market={selected} browse={browse}
        select={id => navigate({ kind: "plugin", id, fromCatalog: true })}/>}
      {view.kind === "plugin" && <PluginDetail id={view.id} installed={plugin} actions={actions} done={() => added("plugins")} active={!!active?.plugins}/>}
      {view.kind === "upload" && <SkillUpload actions={actions} active={!!active?.skills} done={() => added("skills")}/>}
      {skill && <SkillDetail skill={skill} invoke={invoke} actions={actions} done={home}/>}
      {view.kind === "import" && <McpImport actions={actions} names={connections.map(s => s.name)} active={!!active?.mcp} done={() => added("mcp")}/>}
      {view.kind === "edit" && <McpEditor actions={actions} server={view.server} active={!!active?.mcp && !disabled(view.server?.name || "")} done={() => added("mcp")}/>}
      {server && <section className="library-detail">
        <p>{server.url ? "HTTP" : "stdio · " + server.command} · {serverState(!!active?.mcp, disabled(server.name), status(server.name))}</p>
        {status(server.name)?.error && <div role="alert" className="settings-error">{status(server.name)?.error}</div>}
        {status(server.name)?.tools?.map(name => <code key={name}>{name}</code>)}
        <p>开启 MCP 并使用 MCP 工具。停用会保留服务配置。</p>
        <div className="settings-actions">
          <button onClick={() => navigate({ kind: "edit", server })}>编辑</button>
          {status(server.name)?.error && <button onClick={refresh}>重试连接</button>}
          <button onClick={() => actions.run({ save: () => api.switchExtension("server", disabled(server.name), server.name),
            message: disabled(server.name) ? "已启用服务" : "已停用服务", done: home })}>{disabled(server.name) ? "启用服务" : "停用服务"}</button>
          <Confirm label="删除服务" description={`从用户配置中删除 ${server.name}？`}
            confirm={() => actions.run({ save: () => api.deleteMcpServer(server.name), message: "已删除服务", done: home })}/>
        </div>
      </section>}
    </fieldset>
  </div>
}
