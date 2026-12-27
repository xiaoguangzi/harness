import { useState } from "react"
import { Check, Monitor, Moon, Sun } from "lucide-react"
import { desktop } from "@harness/sdk"
import { useAppearance, type Appearance } from "./appearance"

const options: { value: Appearance; label: string; description: string; icon: typeof Sun }[] = [
  { value: "dark", label: "深色", description: "始终使用深色界面", icon: Moon },
  { value: "light", label: "浅色", description: "始终使用浅色界面", icon: Sun },
  { value: "system", label: "跟随系统", description: "随系统外观自动切换", icon: Monitor },
]

export default function AppearanceSettings() {
  const mode = useAppearance(state => state.mode)
  const update = useAppearance(state => state.update)
  const [pending, setPending] = useState<Appearance>()
  const [error, fail] = useState("")

  async function choose(next: Appearance) {
    if (next === mode || pending) return
    const previous = mode
    setPending(next)
    fail("")
    update(next)
    try {
      await desktop.setAppearance(next)
    } catch (reason) {
      update(previous)
      fail("保存外观设置失败。" + String(reason))
    } finally {
      setPending(undefined)
    }
  }

  return <div className="settings-content appearance-page">
    <div className="settings-intro"><h2 id="settings-title">外观</h2><p>选择界面配色，保存在本机，不写入项目设置。</p></div>
    <div className="settings-group appearance-options" role="group" aria-label="外观模式">
      <h3>外观模式</h3>
      {options.map(option => {
        const Icon = option.icon
        const selected = mode === option.value
        return <button key={option.value} type="button" className="appearance-option" aria-pressed={selected} disabled={!!pending} title={option.label} onClick={() => void choose(option.value)}>
          <Icon size={16}/>
          <span><strong>{option.label}</strong><small>{option.description}</small></span>
          {selected && <Check size={16} className="appearance-check"/>}
        </button>
      })}
    </div>
    <p className="note">切换后立即生效，并同步到所有打开的窗口。</p>
    {error && <p role="alert" className="error">{error}</p>}
  </div>
}
