import { useEffect, useState } from "react"
import { useQuery, useQueryClient } from "@tanstack/react-query"
import { Bell } from "lucide-react"
import { desktop } from "@harness/sdk"

export default function NotificationsPanel() {
  const client = useQueryClient()
  const { data, error } = useQuery({ queryKey: ["notifications"], queryFn: desktop.notifications })
  const [pending, setPending] = useState<boolean>()
  const [testing, setTesting] = useState(false)
  const [status, setStatus] = useState("")
  async function test() {
    setTesting(true)
    setStatus("")
    try {
      const { accepted } = await desktop.testNotification()
      setStatus(accepted ? "系统已接收测试通知。若未看到横幅，请检查系统通知设置和专注模式。" : "未确认投递。请在系统设置中允许 Harness 发送通知后重试。")
    } catch (error) {
      setStatus(String(error))
    } finally {
      setTesting(false)
    }
  }
  const [problem, setProblem] = useState("")
  useEffect(() => {
    const refresh = () => { void client.invalidateQueries({ queryKey: ["notifications"] }) }
    window.addEventListener("harness:notifications-changed", refresh)
    return () => window.removeEventListener("harness:notifications-changed", refresh)
  }, [client])

  async function save(enabled: boolean) {
    setStatus("")
    setPending(enabled)
    setProblem("")
    try {
      const next = await desktop.setNotifications(enabled)
      client.setQueryData(["notifications"], next)
    } catch (reason) {
      setProblem("保存失败。" + String(reason))
    } finally {
      setPending(undefined)
    }
  }

  return <div className="settings-content appearance-page">
    <header className="settings-intro"><h2 id="settings-title">桌面通知</h2><p>回合完成、出错或后台会话需要你处理时发送系统通知。设置对本机所有项目生效。</p></header>
    {data && <>
      <section className="settings-group">
        <h3>系统通知</h3>
        <div className="default-model-row">
          <div><strong>桌面通知</strong><p>窗口聚焦且正在查看该会话时不打扰。点击通知会回到对应会话。</p></div>
          <label className="switch-label provider-switch">
            <input type="checkbox" aria-label="桌面通知" checked={pending ?? data.enabled} disabled={pending !== undefined} onChange={event => void save(event.target.checked)}/>
          </label>
        </div>
        {data.supported && data.enabled && <button type="button" disabled={testing || pending !== undefined} onClick={() => void test()}>{testing ? "正在发送…" : "发送测试通知"}</button>}
        {status && <p className="note" role="status">{status}</p>}
      </section>
      {!data.supported && <p className="settings-error" role="status">当前系统不支持桌面通知。</p>}
      {data.supported && data.permission === "denied" && <p className="settings-error" role="status">系统通知权限已被拒绝，请在系统设置中允许 Harness 发送通知。</p>}
      {data.supported && data.permission === "unknown" && <p className="note">首次发送通知时，系统可能会请求通知权限。</p>}
    </>}
    {(problem || error) && <p className="settings-error" role="alert">{problem || String(error)}</p>}
  </div>
}
