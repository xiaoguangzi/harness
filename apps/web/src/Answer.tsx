import { lazy, memo, Suspense, useEffect, useState } from "react"
import { Check, CircleAlert, Copy, GitFork } from "lucide-react"

const Markdown = lazy(async () => ({ default: (await import("streamdown/core")).Streamdown }))
const disallowed = ["img", "a", "form", "input", "iframe", "video", "audio", "object", "embed"]
const fade = { duration: 120, stagger: 7, maxBacklogMs: 90 }

function replyTime(at: number) {
  const date = new Date(at * 1000)
  const now = new Date()
  const pad = (value: number) => String(value).padStart(2, "0")
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  if (date.toDateString() === now.toDateString()) return time
  const day = `${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
  return date.getFullYear() === now.getFullYear() ? `${day} ${time}` : `${date.getFullYear()}-${day} ${time}`
}

const Answer = memo(function Answer({ text, streaming, at, onFork }: {
  text: string; streaming: boolean; at?: number; onFork?: () => void
}) {
  const [result, setResult] = useState("")
  useEffect(() => {
    if (!result) return
    const timer = setTimeout(() => setResult(""), 1800)
    return () => clearTimeout(timer)
  }, [result])
  return <div className="answer">
    <Suspense fallback={<div className="pending-markdown">{text}</div>}>
      <Markdown skipHtml disallowedElements={disallowed} unwrapDisallowed isAnimating={streaming} animated={fade}>{text}</Markdown>
    </Suspense>
    {!streaming && <div className="answer-actions">
      <button className="icon-button copy" aria-label={result || "复制回复"} title={result || "复制回复"}
        onClick={() => void navigator.clipboard.writeText(text).then(() => setResult("已复制"), () => setResult("复制失败"))}>
        {result === "已复制" ? <Check size={14}/> : result ? <CircleAlert size={14} className="failed"/> : <Copy size={14}/>}
      </button>
      {onFork && <button className="icon-button fork" aria-label="从此回复后分叉" title="从此回复后分叉" onClick={onFork}>
        <GitFork size={14}/>
      </button>}
      {!!at && <time className="answer-time" dateTime={new Date(at * 1000).toISOString()}>{replyTime(at)}</time>}
    </div>}
  </div>
})

export default Answer
