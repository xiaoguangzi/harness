import { useEffect, useState } from "react"
import { Check, CircleAlert, Copy } from "lucide-react"

export function MessageTime({ at }: { at?: number }) {
  if (!at || !Number.isFinite(at)) return null
  const date = new Date(at * 1000)
  if (Number.isNaN(date.getTime())) return null
  const now = new Date()
  const pad = (value: number) => String(value).padStart(2, "0")
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  const day = `${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
  const full = `${date.getFullYear()}-${day} ${time}`
  const label = date.toDateString() === now.toDateString() ? time
    : date.getFullYear() === now.getFullYear() ? `${day} ${time}` : full
  return <time dateTime={date.toISOString()} title={`${full}:${pad(date.getSeconds())}`}>{label}</time>
}

export function CopyButton({ text, label }: { text: string; label: string }) {
  const [result, setResult] = useState("")
  useEffect(() => {
    if (!result) return
    const timer = setTimeout(() => setResult(""), 1800)
    return () => clearTimeout(timer)
  }, [result])

  async function copy() {
    try {
      await navigator.clipboard.writeText(text)
      setResult("已复制")
    } catch {
      setResult("复制失败")
    }
  }

  return <button type="button" className="icon-button copy" aria-label={result || label} title={result || label} onClick={copy}>
    {result === "已复制" ? <Check size={14}/> : result ? <CircleAlert size={14} className="failed"/> : <Copy size={14}/>}
  </button>
}
