import { lazy, memo, Suspense } from "react"
import { GitFork } from "lucide-react"
import { CopyButton, MessageTime } from "./MessageActions"

const Markdown = lazy(async () => ({ default: (await import("streamdown/core")).Streamdown }))
const disallowed = ["img", "a", "form", "input", "iframe", "video", "audio", "object", "embed"]
const fade = { duration: 120, stagger: 7, maxBacklogMs: 90 }

const Answer = memo(function Answer({ text, streaming, at, onFork }: {
  text: string; streaming: boolean; at?: number; onFork?: () => void
}) {
  return <div className="answer">
    <Suspense fallback={<div className="pending-markdown">{text}</div>}>
      <Markdown skipHtml disallowedElements={disallowed} unwrapDisallowed isAnimating={streaming} animated={fade}>{text}</Markdown>
    </Suspense>
    {!streaming && <div className="message-actions answer-actions">
      <CopyButton text={text} label="复制回复"/>
      {onFork && <button className="icon-button fork" aria-label="从此回复后分叉" title="从此回复后分叉" onClick={onFork}>
        <GitFork size={14}/>
      </button>}
      <MessageTime at={at}/>
    </div>}
  </div>
})

export default Answer
