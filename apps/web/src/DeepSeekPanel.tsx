import { useState } from "react"
import { useQueryClient } from "@tanstack/react-query"
import { CheckCircle2, KeyRound, Loader2 } from "lucide-react"
import { api, type Info } from "@harness/sdk"

export default function DeepSeekPanel({ info }: { info?: Info }) {
  const client = useQueryClient()
  const deepseek = info?.config.deepseek
  const [key, setKey] = useState("")
  const [pending, setPending] = useState(false)
  const [error, setError] = useState("")
  const [notice, setNotice] = useState("")

  async function save(apiKey: string) {
    if (pending) return
    setPending(true)
    setError("")
    setNotice("")
    try {
      const result = await api.saveDeepseek(apiKey)
      client.setQueryData(["info"], result.info)
      setKey("")
      setNotice(apiKey.trim() ? "已保存 DeepSeek 密钥，网页搜索与抓取立即可用。" : "已清除 DeepSeek 密钥。")
    } catch (reason) {
      setError("保存 DeepSeek 密钥失败。" + String(reason))
    } finally {
      setPending(false)
    }
  }

  return <div className="settings-content deepseek-page">
    <header className="settings-intro"><h2 id="settings-title">DeepSeek</h2><p>为 deepseek_search 和 deepseek_fetch 提供 API 密钥。密钥保存在本机用户设置中，与模型服务无关。</p></header>
    <section className="settings-group">
      <div className="settings-section-heading">
        <div><h3>网页搜索与抓取</h3><p>{deepseek ? `已配置 · 来源：${deepseek.source === "environment" ? "环境变量 DEEPSEEK_API_KEY" : "设置文件"}` : "未配置"}</p></div>
        {deepseek && <span className="provider-url">{deepseek.api_key}</span>}
      </div>
      <form className="settings-form" autoComplete="off" onSubmit={event => { event.preventDefault(); void save(key) }}>
        <div className="settings-fields">
          <label>API 密钥<input name="deepseek-api-key" type="password" autoComplete="new-password" spellCheck={false} disabled={pending} value={key} placeholder={"sk-…，或 \${DEEPSEEK_API_KEY}"} onChange={event => setKey(event.target.value)}/></label>
        </div>
        <p className="settings-help">{"也可以填写环境变量引用，例如 ${DEEPSEEK_API_KEY}。密钥不会出现在模型的命令中。"}</p>
        {error && <p role="alert" className="settings-error">{error}</p>}
        {notice && <p role="status" className="settings-feedback success"><CheckCircle2 size={14}/><span>{notice}</span></p>}
        <div className="settings-form-actions">
          {deepseek && <button type="button" className="settings-secondary" disabled={pending} onClick={() => void save("")}>清除密钥</button>}
          <button className="settings-primary" disabled={pending || !key.trim()}>{pending ? <><Loader2 size={14} className="settings-spinner"/>正在保存…</> : <><KeyRound size={14}/>保存密钥</>}</button>
        </div>
      </form>
    </section>
  </div>
}
