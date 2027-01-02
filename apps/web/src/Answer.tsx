import { lazy, memo, Suspense } from "react"
import { GitFork } from "lucide-react"
import { CopyButton, MessageTime } from "./MessageActions"

const Markdown = lazy(async () => ({ default: (await import("./AnswerMarkdown")).default }))

const Answer = memo(function Answer({ text, streaming, at, onFork }: {
  text: string; streaming: boolean; at?: number; onFork?: () => void
}) {
  return <div className="answer">
    <Suspense fallback={<div className="pending-markdown">{text}</div>}>
      <Markdown text={text} streaming={streaming}/>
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
