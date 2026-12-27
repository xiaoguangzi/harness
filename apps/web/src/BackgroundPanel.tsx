import { useEffect, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Check, ListChecks, Moon, Plug } from "lucide-react"
import { desktop, type BackgroundSettings } from "@harness/sdk"

const options = [
  { value: "tasks", label: "仅在任务运行时", description: "所有项目的任务结束后，恢复系统的睡眠设置。", icon: ListChecks },
  { value: "always", label: "只要 Harness 在运行", description: "空闲时也保持唤醒，适合等待定时任务。使用电池时会增加耗电。", icon: Plug },
  { value: "off", label: "跟随系统", description: "允许电脑自动睡眠，网络连接和任务可能会中断。", icon: Moon },
] as const

export default function BackgroundPanel() {
  const client = useQueryClient()
  const { data, error } = useQuery({ queryKey: ["background"], queryFn: desktop.background })
  const [pending, setPending] = useState<Omit<BackgroundSettings, "awake">>()
  const [problem, setProblem] = useState("")
  useEffect(() => {
    const refresh = () => { void client.invalidateQueries({ queryKey: ["background"] }) }
    window.addEventListener("harness:background-changed", refresh)
    return () => window.removeEventListener("harness:background-changed", refresh)
  }, [client])

  async function save(background: boolean, keepAwake: BackgroundSettings["keepAwake"]) {
    setPending({ background, keepAwake })
    setProblem("")
    try {
      const next = await desktop.setBackground({ background, keepAwake })
      client.setQueryData(["background"], next)
    } catch (reason) {
      setProblem("保存失败。" + String(reason))
    } finally {
      setPending(undefined)
    }
  }

  return <div className="settings-content appearance-page">
    <header className="settings-intro"><h2 id="settings-title">后台运行</h2><p>设置对本机所有项目生效。退出 Harness 会停止任务。</p></header>
    {data && <>
      <section className="settings-group">
        <h3>窗口</h3>
        <div className="default-model-row">
          <div><strong>关窗后继续运行</strong><p>{navigator.platform.startsWith("Mac")
            ? "点击程序坞图标恢复窗口，右键可选择工作区。按 ⌘Q 退出。"
            : "关闭窗口时最小化到任务栏，可从应用菜单退出。"}</p></div>
          <label className="switch-label provider-switch">
            <input type="checkbox" aria-label="关窗后继续运行" checked={pending?.background ?? data.background} disabled={!!pending} onChange={event => void save(event.target.checked, data.keepAwake)}/>
          </label>
        </div>
      </section>
      <section className="settings-group appearance-options" aria-label="熄屏后继续运行">
        <div className="settings-section-heading"><div><h3>熄屏后继续运行</h3><p>屏幕仍可正常熄灭和锁定。合盖或手动睡眠仍可能中断任务。</p></div>
          <small role="status">{data.awake ? "正在阻止自动睡眠" : "允许自动睡眠"}</small>
        </div>
        {options.map(({ value, label, description, icon: Icon }) =>
          <button key={value} className="appearance-option" aria-pressed={(pending ?? data).keepAwake === value} disabled={!!pending}
            onClick={() => { if (data.keepAwake !== value) void save(data.background, value) }}>
            <Icon size={16}/><span><strong>{label}</strong><small>{description}</small></span>
            {(pending ?? data).keepAwake === value && <Check className="appearance-check" size={16}/>}
          </button>)}
      </section>
    </>}
    {(problem || error) && <p className="settings-error" role="alert">{problem || String(error)}</p>}
  </div>
}
