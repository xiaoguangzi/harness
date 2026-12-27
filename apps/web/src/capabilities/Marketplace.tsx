import { useState } from "react"
import { useQuery } from "@tanstack/react-query"
import { Store } from "lucide-react"
import { api, type MarketplaceInfo, type PluginInfo, type PluginOption } from "@harness/sdk"
import LibraryRow from "./LibraryRow"
import { Confirm, type Actions } from "./LibraryActions"

type MarketProps = { markets: MarketplaceInfo[]; installed: PluginInfo[]; browse: (market: string) => void }

export function Markets({ markets, installed, browse, actions }: MarketProps & { actions: Actions }) {
  const [source, edit] = useState("")
  const [auto, setAuto] = useState(false)
  return <>
    <form className="settings-form" onSubmit={event => {
      event.preventDefault()
      actions.run({ save: () => api.addMarketplace(source.trim(), auto), message: "已添加市场", done() { edit(""); setAuto(false) } })
    }}>
      <label>市场来源<input required placeholder="owner/repo、Git URL、本地目录或 marketplace.json" value={source} onChange={e => edit(e.target.value)}/></label>
      <div className="library-between">
        <label className="switch-label">自动更新<input type="checkbox" checked={auto} onChange={e => setAuto(e.target.checked)}/></label>
        <button className="primary" disabled={!source.trim()}>添加市场</button>
      </div>
    </form>
    <div className="library-list">{markets.map(market => {
      const names = installed.filter(p => p.id.endsWith("@" + market.name)).map(p => p.id.split("@")[0])
      return <div className="library-row" key={market.name}>
        <button className="library-open" onClick={() => browse(market.name)}>
          <Store size={18}/><span><strong>{market.name}</strong><small>{market.source}</small></span>
        </button>
        {market.auto_update && <span>自动更新</span>}
        {market.builtin || market.personal ? <span>{market.builtin ? "内置" : "个人"}</span> :
          <Confirm label="移除市场" description={`移除 ${market.name}？` + (names.length ? "同时卸载插件并清除配置和密钥：" + names.join("、") : "")}
            confirm={() => actions.run({ save: () => api.removeMarketplace(market.name), message: "已移除市场" })}/>}
      </div>
    })}</div>
  </>
}

export function Catalog({ markets, installed, market, browse, select }: MarketProps & { market: string; select: (id: string) => void }) {
  const [search, setSearch] = useState("")
  const [category, filter] = useState("")
  const query = useQuery({
    queryKey: ["catalog", market], enabled: !!market, retry: false,
    queryFn: async () => (await api.availablePlugins(market)).marketplaces[0],
    staleTime: 60_000,
  })
  const plugins = query.data?.plugins || []
  const categories = [...new Set(plugins.flatMap(p => p.category ? [p.category] : []))].sort()
  const shown = plugins.filter(p => (!category || p.category === category) &&
    [p.name, p.description, p.category].join(" ").toLowerCase().includes(search.trim().toLowerCase()))
  const error = query.error?.message || query.data?.error
  return <>
    <div className="library-tools">
      <input type="search" placeholder="搜索市场中的插件" value={search} onChange={e => setSearch(e.target.value)}/>
      <select aria-label="选择插件市场" value={market} onChange={e => { filter(""); browse(e.target.value) }}>
        {markets.map(m => <option key={m.name}>{m.name}</option>)}
      </select>
      {!!categories.length && <select aria-label="插件类别" value={category} onChange={e => filter(e.target.value)}>
        <option value="">全部类别</option>{categories.map(name => <option key={name}>{name}</option>)}
      </select>}
    </div>
    {!market ? <p>请先添加插件市场。</p> : query.isPending ? <p role="status">正在读取市场目录…</p> :
      error ? <div role="alert" className="settings-error">{error} <button onClick={() => query.refetch()}>重试</button></div> :
      !shown.length ? <p>没有匹配的插件。</p> :
      <div className="library-list">{shown.map(plugin =>
        <LibraryRow key={plugin.id} title={plugin.name} description={plugin.description || plugin.id}
          status={installed.some(p => p.id === plugin.id) ? "已安装" : plugin.category || "查看详情"}
          open={() => select(plugin.id)}/>)}</div>}
  </>
}

function OptionField({ option, index }: { option: PluginOption; index: number }) {
  const value = option.value ?? option.default ?? ""
  const props = {
    name: "option-" + index,
    required: !!option.required && !option.configured,
    defaultValue: Array.isArray(value) ? value.join("\n") : String(value),
    placeholder: option.sensitive && option.configured ? "已设置，留空保留" : option.multiple ? "每行填一项" : "",
  }
  const choices = option.kind === "boolean" ? ["true", "false"] : option.options
  return <label>
    <span>{option.title || option.key}{props.required && " *"}</span>
    {choices ? <select {...props}>
      <option value="">{props.placeholder || "请选择"}</option>
      {choices.map(v => <option key={v} value={v}>{option.kind === "boolean" ? v === "true" ? "是" : "否" : v}</option>)}
    </select> : option.multiple && !option.sensitive ? <textarea {...props}/> :
      <input {...props} type={option.sensitive ? "password" : option.kind === "number" ? "number" : "text"}
        placeholder={option.multiple ? "用逗号分隔" : props.placeholder} autoComplete="off" step="any" min={option.min} max={option.max}/>}
    {option.description && <small>{option.description}</small>}
  </label>
}

export function PluginDetail({ id, installed, actions, done, active }: {
  id: string; installed?: PluginInfo; actions: Actions; done: () => void; active: boolean
}) {
  const query = useQuery({ queryKey: ["plugin-details", id], enabled: !installed, queryFn: () => api.pluginDetails(id), retry: false })
  const plugin = installed || query.data
  if (!plugin) return query.error ? <div role="alert" className="settings-error">{query.error.message} <button onClick={() => query.refetch()}>重试</button></div> : <p>正在读取插件…</p>
  const error = plugin.error || plugin.runtime?.error
  const warnings = [...new Set([...plugin.warnings, ...plugin.runtime?.warnings || []])]
  return <>
    <section className="library-detail">
      <p>{id}{plugin.version && " · " + plugin.version}</p>
      <div>{plugin.description}</div>
      {!!plugin.parts?.length && <p>包含 {plugin.parts.join(" · ")}</p>}
      {!!plugin.runtime?.parts?.length && <p>已加载 {plugin.runtime.parts.join(" · ")}</p>}
      {!!plugin.restricted?.length && <p>未加载 {plugin.restricted.join("、")}</p>}
      <p>桌面端只加载已开启的技能、命令和子代理。插件提供的 hooks、MCP、LSP 和 bin/ 不会执行。</p>
      {!active && <p>桌面插件加载已关闭，可在插件页开启。</p>}
      {error && <div className="settings-error" role="alert">{error}</div>}
      {!!warnings.length && <details><summary>查看警告（{warnings.length}）</summary>{warnings.map(w => <p key={w}>{w}</p>)}</details>}
    </section>
    {(!installed || !!plugin.options.length) && <form className="settings-form" onSubmit={e => {
      e.preventDefault()
      const data = new FormData(e.currentTarget)
      const options: Record<string, unknown> = Object.create(null)
      const secrets: Record<string, unknown> = Object.create(null)
      plugin.options.forEach((o, i) => {
        const raw = String(data.get("option-" + i) ?? "")
        if (raw === "") return
        const value = o.multiple ? raw.split(o.sensitive ? "," : "\n").map(s => s.trim()).filter(Boolean)
          : o.kind === "number" ? Number(raw) : o.kind === "boolean" ? raw === "true" : raw
        if (o.sensitive) secrets[o.key] = value
        else options[o.key] = value
      })
      actions.run({
        save: () => installed ? api.configurePlugin(id, options, secrets) : api.installPlugin(id, options, secrets),
        message: installed ? "已保存插件配置" : "已安装 " + id, done,
      })
    }}>
      {plugin.options.map((option, index) => <OptionField key={option.key} option={option} index={index}/>)}
      <div className="settings-actions"><button className="primary" disabled={!!plugin.error}>{installed ? "保存配置" : "安装插件"}</button></div>
    </form>}
    {installed && <div className="library-between">
      <Confirm label="卸载插件" description={`卸载 ${id} 并删除其配置、密钥和数据？`}
        confirm={() => actions.run({ save: () => api.uninstallPlugin(id), message: "已卸载插件", done })}/>
      <button className="settings-secondary" onClick={() => actions.run({
        save: () => api.setPluginEnabled(id, !installed.enabled), message: installed.enabled ? "已停用插件" : "已启用插件", done,
      })}>{installed.enabled ? "停用插件" : "启用插件"}</button>
    </div>}
  </>
}
