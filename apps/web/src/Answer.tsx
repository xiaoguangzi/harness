import { lazy, memo, Suspense } from "react"
import { GitFork } from "lucide-react"
import { CopyButton, MessageTime } from "./MessageActions"

const Markdown = lazy(async () => ({ default: (await import("./AnswerMarkdown")).default }))

// `forkAt` is the prompt this reply answers (null for the whole conversation).
// Both it and `onFork` are stable values, so a finished reply is not re-rendered
// when another turn streams.
const Answer = memo(function Answer({ text, streaming, at, forkAt, onFork }: {
  text: string; streaming: boolean; at?: number; forkAt?: number | null; onFork?: (turn?: number) => void
}) {
  // The streaming class lets CSS skip content-visibility bookkeeping for the
  // live reply only; stored answers keep their offscreen skipping.
  return <div className={streaming ? "answer streaming" : "answer"}>
    <Suspense fallback={<div className="pending-markdown">{text}</div>}>
      <Markdown text={text} streaming={streaming}/>
    </Suspense>
    {!streaming && <div className="message-actions answer-actions">
      <CopyButton text={text} label="复制回复"/>
      {onFork && forkAt !== undefined && <button className="icon-button fork" aria-label="从此回复后分叉" title="从此回复后分叉" onClick={() => onFork(forkAt ?? undefined)}>
        <GitFork size={14}/>
      </button>}
      <MessageTime at={at}/>
    </div>}
  </div>
})

export default Answer
