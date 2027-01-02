import { createContext, memo, useContext, useEffect, useMemo, useRef, useState } from "react"
import { Block, Streamdown, parseMarkdownIntoBlocks, type BlockProps } from "streamdown/core"

const disallowed = ["img", "a", "form", "input", "iframe", "video", "audio", "object", "embed"]
const fade = { duration: 90, stagger: 0.5, maxBacklogMs: 20 }
// A word finishes its fade within duration + maxBacklogMs of arriving, plus the
// stagger of the update it came in with (at most ~85 words in one update here),
// so a finished block only keeps its animation for that long before its text
// becomes static again.
const fadeMs = 190
// A burst can carry more text per update than a fade lasts. Cap how much recent
// text stays animated, so the number of live animation objects is bounded by
// the fade instead of growing with the update rate.
const activeChars = 340
// Leading blocks rendered as plain text. Streamdown's own Markdown parser
// reports the block boundaries, so every settled block is a complete construct
// (paragraph, list, fence, table, quote) that later tokens cannot change and
// that is never turned into animated spans again.
const Settled = createContext(0)

const FadeBlock = memo(function FadeBlock(props: BlockProps) {
  const settled = props.index < useContext(Settled)
  const { animatePlugin, rehypePlugins, ...block } = props
  // Streamdown appends its animate plugin last; dropping it parses the block
  // into plain text instead of one animated span per word.
  const staticPlugins = useMemo(
    () => animatePlugin && rehypePlugins ? rehypePlugins.filter(plugin => plugin !== animatePlugin.rehypePlugin) : rehypePlugins,
    [animatePlugin, rehypePlugins],
  )
  if (!settled || !animatePlugin) return <Block {...props} />
  return <Block {...block} animatePlugin={null} rehypePlugins={staticPlugins} />
})

// Leading blocks that can stop animating, and when the next one is due. A block
// is complete as soon as a later block exists; it then stays animated only
// while its fade may still be running and only while it fits in the recent text
// window. Walking back from the newest block finds the oldest one that still
// needs its animation, so everything before it is static and no settled block
// turns back into spans.
function settleWindow(blocks: string[], completeAt: Map<string, number>, now: number) {
  let settled = Math.max(0, blocks.length - 1)
  let kept = 0
  let deadline = Infinity
  for (let index = blocks.length - 2; index >= 0; index--) {
    kept += blocks[index].length
    const at = completeAt.get(blocks[index]) ?? now
    if (kept > activeChars || now - at >= fadeMs) break
    settled = index
    deadline = at + fadeMs
  }
  return { settled, deadline }
}

export default function AnswerMarkdown({ text, streaming }: { text: string; streaming: boolean }) {
  const blocks = useMemo(() => streaming ? parseMarkdownIntoBlocks(text) : [], [text, streaming])
  const track = useRef({ grown: { text: "", at: 0 }, complete: new Map<string, number>() })
  const [, refresh] = useState(0)

  // A block's fade runs from the moment it stopped growing, which is when it
  // was still the last block. Record that before choosing what to settle, so a
  // block that finished while the reply paused settles instead of waiting for
  // more text.
  if (streaming) {
    const now = Date.now()
    const state = track.current
    const last = blocks.at(-1)
    for (let index = 0; index < blocks.length - 1; index++) {
      if (state.complete.has(blocks[index])) continue
      state.complete.set(blocks[index], state.grown.text === blocks[index] ? state.grown.at : now)
    }
    if (last !== undefined && state.grown.text !== last) state.grown = { text: last, at: now }
  }
  const { settled, deadline } = streaming
    ? settleWindow(blocks, track.current.complete, Date.now())
    : { settled: 0, deadline: Infinity }

  // Settle the oldest animated block once its fade is over, even if the reply
  // pauses and no more text arrives to trigger a render, and forget blocks that
  // are no longer part of the reply.
  useEffect(() => {
    if (!streaming) return
    const state = track.current
    const present = new Set(blocks)
    for (const block of state.complete.keys()) if (!present.has(block)) state.complete.delete(block)
    if (!Number.isFinite(deadline)) return
    const timer = window.setTimeout(() => refresh(count => count + 1), Math.max(0, deadline - Date.now()) + 20)
    return () => window.clearTimeout(timer)
  })

  if (!streaming) {
    return <Streamdown skipHtml disallowedElements={disallowed} unwrapDisallowed>{text}</Streamdown>
  }
  return <Settled.Provider value={settled}>
    <Streamdown skipHtml disallowedElements={disallowed} unwrapDisallowed isAnimating animated={fade} BlockComponent={FadeBlock}>{text}</Streamdown>
  </Settled.Provider>
}
