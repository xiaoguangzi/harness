import { useEffect, useMemo, useRef, useState } from "react"
import { Box, Check, ChevronDown, ChevronRight, Search, X } from "lucide-react"
import type { ModelDetails, Provider } from "@harness/sdk"

const efforts = [
  { value: "low", label: "低" },
  { value: "medium", label: "中" },
  { value: "high", label: "高" },
  { value: "xhigh", label: "极高" },
  { value: "max", label: "最高" },
] as const

export function effortLabel(value: string) {
  return efforts.find(level => level.value === value)?.label || value
}

function splitSpec(spec: string) {
  const at = spec.indexOf("/")
  return at > 0 ? { provider: spec.slice(0, at), name: spec.slice(at + 1) } : { provider: "", name: spec }
}

export default function ModelPicker({ model, models, providers, modelDetails, effort, disabled, onModel, onEffort }: {
  model: string; models: string[]; providers: Provider[]; modelDetails: Record<string, ModelDetails>
  effort: string; disabled: boolean; onModel: (name: string) => void; onEffort: (effort: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [group, setGroup] = useState("")
  const [providersOpen, setProvidersOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [dragIndex, setDragIndex] = useState<number | null>(null)
  const dragging = useRef(false)
  const root = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const current = splitSpec(model)
  const groups = useMemo(() => {
    const specs = [...new Set([model, ...models].filter(Boolean))]
    const byProvider = new Map<string, string[]>()
    for (const spec of specs) {
      const key = splitSpec(spec).provider
      byProvider.set(key, [...(byProvider.get(key) || []), spec])
    }
    const known = providers.map(provider => provider.name)
    const order = [...known, ...[...byProvider.keys()].filter(key => !known.includes(key))]
    return order.filter(key => byProvider.has(key)).map(key => ({
      key,
      label: key || "模型",
      protocol: providers.find(provider => provider.name === key)?.protocol,
      items: byProvider.get(key)!.map(spec => ({ spec, ...splitSpec(spec) })),
    }))
  }, [model, models, providers])
  const activeGroup = groups.find(item => item.key === group) || groups.find(item => item.key === current.provider) || groups[0]
  const items = activeGroup?.items.filter(item => item.name.toLowerCase().includes(query.trim().toLowerCase())) || []
  const levels = efforts
  const details = modelDetails[model]
  const showEffort = details?.thinking !== false
  const index = Math.max(0, levels.findIndex(level => level.value === effort))
  const shownIndex = dragIndex ?? index
  const percent = levels.length > 1 ? shownIndex / (levels.length - 1) * 100 : 0
  const valueLabel = effortLabel(effort)

  useEffect(() => {
    if (!open) return
    function closeOutside(event: PointerEvent) {
      if (!root.current?.contains(event.target as Node)) setOpen(false)
    }
    function closeEscape(event: KeyboardEvent) {
      if (event.key === "Escape") setOpen(false)
    }
    document.addEventListener("pointerdown", closeOutside)
    document.addEventListener("keydown", closeEscape)
    return () => {
      document.removeEventListener("pointerdown", closeOutside)
      document.removeEventListener("keydown", closeEscape)
    }
  }, [open])
  useEffect(() => { if (disabled) setOpen(false) }, [disabled])

  function toggle() {
    if (!open) {
      setGroup(current.provider)
      setQuery("")
      setProvidersOpen(false)
      setDragIndex(null)
    }
    setOpen(value => !value)
  }
  function chooseModel(name: string) {
    setOpen(false)
    if (name !== model) onModel(name)
  }
  function commitEffort(nextIndex: number) {
    setDragIndex(null)
    const next = levels[nextIndex]
    if (next && next.value !== effort) onEffort(next.value)
  }

  return <div className="model-picker" ref={root}>
    <button type="button" className="model-trigger" title={`${model} · 思考强度 ${valueLabel}`} aria-label="选择模型" aria-haspopup="dialog" aria-expanded={open} disabled={disabled} onClick={toggle}>
      <span className="model-name">{current.name}</span>
      <span className="model-trigger-effort">{valueLabel}</span>
      <ChevronDown size={14}/>
    </button>
    {open && activeGroup && <div className="model-panel popover" role="dialog" aria-label="模型菜单">
      {groups.length > 1 ? <button type="button" className="model-provider" aria-expanded={providersOpen} aria-label={`切换模型服务：${activeGroup.label}`} onClick={() => setProvidersOpen(value => !value)}>
        <Box size={15}/>
        <span className="model-provider-name">{activeGroup.label}</span>
        {activeGroup.protocol && <span className="model-provider-badge">{activeGroup.protocol === "anthropic" ? "Anthropic" : activeGroup.protocol === "openai-responses" || activeGroup.protocol === "openai-chat" ? "OpenAI" : activeGroup.protocol}</span>}
        <ChevronRight size={14}/>
      </button> : <div className="model-provider">
        <Box size={15}/>
        <span className="model-provider-name">{activeGroup.label}</span>
        {activeGroup.protocol && <span className="model-provider-badge">{activeGroup.protocol === "anthropic" ? "Anthropic" : activeGroup.protocol === "openai-responses" || activeGroup.protocol === "openai-chat" ? "OpenAI" : activeGroup.protocol}</span>}
      </div>}
      {providersOpen && <div className="model-provider-list" role="listbox" aria-label="选择模型服务">
        {groups.map(item => <button type="button" role="option" aria-selected={item.key === activeGroup.key} className={item.key === activeGroup.key ? "model-provider-option selected" : "model-provider-option"} key={item.key} onClick={() => {
          setGroup(item.key)
          setQuery("")
          setProvidersOpen(false)
        }}>
          <span className="model-provider-name">{item.label}</span>
          {item.key === activeGroup.key && <Check size={14}/>}
        </button>)}
      </div>}
      <div className="model-divider"/>
      <div className="model-search-row">
        <span className="model-section-label">模型</span>
        <div className="model-search">
          <Search size={13} aria-hidden="true"/>
          <input type="text" role="searchbox" aria-label="搜索模型" placeholder="搜索模型..." value={query}
            onChange={event => setQuery(event.target.value)}
            onKeyDown={event => {
              if (event.key === "ArrowDown" && !event.nativeEvent.isComposing) {
                event.preventDefault()
                list.current?.querySelector<HTMLButtonElement>('[role="option"]:not(:disabled)')?.focus()
              }
            }}/>
          {query && <button type="button" className="model-search-clear" aria-label="清除搜索" onClick={() => setQuery("")}><X size={13}/></button>}
        </div>
      </div>
      <div className="model-list" ref={list} role="listbox" aria-label={"模型：" + activeGroup.label}>
        {items.length ? items.map(item => {
          const selected = item.spec === model
          const multimodal = modelDetails[item.spec]?.multimodal
          return <button type="button" role="option" aria-selected={selected} className={selected ? "model-option selected" : "model-option"} title={item.spec} key={item.spec} onClick={() => chooseModel(item.spec)}>
            <span className="model-option-main">
              <span className="truncate">{item.name}</span>
              {multimodal && <span className="model-tag">视觉</span>}
            </span>
            {selected && <Check size={15}/>}
          </button>
        }) : <div className="model-empty" role="status">未找到匹配模型</div>}
      </div>
      {showEffort && <><div className="model-divider"/>
        <div className="model-effort-section">
          <div className="model-effort-heading">
            <span className="model-section-label">思考强度</span>
            <strong>{valueLabel}</strong>
          </div>
          {(levels as readonly unknown[]).length === 1 ? null : <div className="thought-slider" data-disabled={disabled}>
            <div className="thought-track" aria-hidden="true">
              <div className="thought-fill" data-max={shownIndex === levels.length - 1} style={{ width: `calc(${percent}% + ${14 - 28 * percent / 100}px)` }}/>
            </div>
            <div className="thought-stops" aria-hidden="true">
              {levels.map((level, position) => <span className="thought-stop" data-filled={position <= shownIndex} key={level.value}/>)}
            </div>
            <div className="thought-thumb" style={{ left: `calc(${percent}% - ${28 * percent / 100}px)` }}/>
            <input type="range" className="thought-range" min={0} max={levels.length - 1} step={1} value={shownIndex}
              disabled={disabled} aria-label="思考强度" aria-valuetext={valueLabel}
              onChange={event => {
                const next = Number(event.target.value)
                if (dragging.current) setDragIndex(next)
                else commitEffort(next)
              }}
              onPointerDown={() => { dragging.current = true }}
              onPointerUp={event => {
                if (!dragging.current) return
                dragging.current = false
                commitEffort(Number(event.currentTarget.value))
              }}
              onPointerCancel={() => { dragging.current = false; setDragIndex(null) }}
              onBlur={() => { if (dragging.current) { dragging.current = false; setDragIndex(null) } }}/>
          </div>}
        </div></>}
    </div>}
  </div>
}
