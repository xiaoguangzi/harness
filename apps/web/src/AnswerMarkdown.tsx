import { createContext, memo, useContext, useEffect, useMemo, useRef, useState } from "react"
import { Block, Streamdown, parseMarkdownIntoBlocks, type BlockProps } from "streamdown/core"
import "./answer.css"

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

type TreeNode = { type: string; value?: string; tagName?: string; properties?: Record<string, unknown>; children?: TreeNode[] }

// Subtrees whose text is never faded: highlighted code manages its own spans
// and diagrams are not text.
const skipped = new Set(["pre", "svg", "math", "annotation"])

function textLength(node: TreeNode): number {
  if (node.type === "text") return (node.value ?? "").length
  if (node.type === "element" && skipped.has(node.tagName ?? "")) return 0
  let total = 0
  for (const child of node.children ?? []) total += textLength(child)
  return total
}

// Text that arrived since the last render, as one span instead of one span per
// word: the markdown pipeline then produces a handful of animated nodes per
// update instead of dozens, so the fade costs neither DOM churn nor style
// recalculation in proportion to the length of the reply.
function runSpan(value: string, cut: number, animation: string): TreeNode[] | null {
  const head = value.slice(0, cut)
  const rest = value.slice(cut)
  const trimmed = rest.replace(/\s+$/, "")
  const tail = rest.slice(trimmed.length)
  const middle = trimmed.replace(/^\s+/, "")
  if (!middle) return null
  const lead = trimmed.slice(0, trimmed.length - middle.length)
  const nodes: TreeNode[] = []
  if (head || lead) nodes.push({ type: "text", value: head + lead })
  nodes.push({
    type: "element",
    tagName: "span",
    properties: {
      "data-sd-animate": true,
      style: { "--sd-animation": animation, "--sd-duration": "90ms", "--sd-easing": "ease" },
    },
    children: [{ type: "text", value: middle }],
  })
  if (tail) nodes.push({ type: "text", value: tail })
  return nodes
}

type RunState = { seen: number; parity: number; rendered: number }
type AnimatePlugin = NonNullable<BlockProps["animatePlugin"]>
type PluginList = BlockProps["rehypePlugins"]

function inkPlugin(state: RunState): AnimatePlugin {
  const rem = (tree: TreeNode, from: number, animation: string, base: number) => {
    if (tree.type === "element" && skipped.has(tree.tagName ?? "")) return
    let offset = base
    let output: TreeNode[] | null = null
    const children = tree.children ?? []
    for (let index = 0; index < children.length; index++) {
      const child = children[index]
      if (child.type === "text") {
        const value = child.value ?? ""
        const start = offset
        offset += value.length
        if (offset <= from) {
          if (output) output.push(child)
          continue
        }
        const pieces = runSpan(value, Math.max(0, from - start), animation)
        if (!pieces) {
          if (output) output.push(child)
          continue
        }
        output ??= children.slice(0, index)
        output.push(...pieces)
        continue
      }
      if (child.type === "element") rem(child, from, animation, offset)
      offset += textLength(child)
      if (output) output.push(child)
    }
    if (output) tree.children = output
  }
  const rehypePlugin = () => (tree: unknown) => {
    const root = tree as TreeNode
    const total = textLength(root)
    const from = state.seen
    state.seen = total
    state.rendered = total
    if (total <= from) return
    // Alternate between two identical fades so a span React reuses for the
    // newest text starts a fresh animation instead of keeping a finished one.
    state.parity ^= 1
    rem(root, from, state.parity ? "harness-ink-a" : "harness-ink-b", 0)
  }
  return {
    name: "animate",
    type: "animate",
    rehypePlugin: rehypePlugin as unknown as AnimatePlugin["rehypePlugin"],
    commit() {},
    getLastRenderCharCount: () => state.rendered,
    setPrevContentLength: (length: number) => { state.seen = length },
  }
}

type BlockRun = {
  content: string
  state: RunState
  plugin: AnimatePlugin
  /** Rehype plugins without any word animation, as this block first saw them. */
  still: PluginList
  /** The plugin list Streamdown handed over for the animated render. */
  source: PluginList
  /** The plugin list with this block's own ink plugin appended. */
  plugins: PluginList
}

const Runs = createContext<Map<number, BlockRun>>(new Map())

function samePlugins(a: PluginList, b: PluginList) {
  if (a === b) return true
  if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false
  for (let index = 0; index < a.length; index++) if (a[index] !== b[index]) return false
  return true
}

const FadeBlock = memo(function FadeBlock(props: BlockProps) {
  const settled = props.index < useContext(Settled)
  const runs = useContext(Runs)
  const { animatePlugin, rehypePlugins, ...block } = props
  const run = runs.get(props.index)
  // Streamdown appends its animate plugin last; dropping it parses the block
  // into plain text instead of one animated span per word. The list is kept on
  // the block, so a settled block, and every block of a finished reply, is
  // rendered with the very plugins it already had and never parsed again.
  let still = rehypePlugins
  if (animatePlugin && rehypePlugins) {
    still = run && run.source === rehypePlugins ? run.still
      : rehypePlugins.filter(plugin => plugin !== animatePlugin.rehypePlugin) as PluginList
  } else if (run && samePlugins(run.still, rehypePlugins)) {
    still = run.still
  }
  if (settled || !animatePlugin || !rehypePlugins) {
    if (run && animatePlugin) {
      run.still = still
      run.source = rehypePlugins
    }
    return <Block {...block} animatePlugin={null} rehypePlugins={still}/>
  }
  let current = run
  if (!current) {
    const state: RunState = { seen: 0, parity: 0, rendered: 0 }
    const plugin = inkPlugin(state)
    current = { content: "", state, plugin, still, source: rehypePlugins, plugins: [] }
    current.plugins = [...still ?? [], plugin.rehypePlugin] as PluginList
    runs.set(props.index, current)
  } else if (current.source !== rehypePlugins || current.still !== still) {
    current.plugin = inkPlugin(current.state)
    current.still = still
    current.source = rehypePlugins
    current.plugins = [...still ?? [], current.plugin.rehypePlugin] as PluginList
  }
  if (current.content !== props.content) {
    // A block whose text was rewritten (retry, rewind) rather than extended
    // fades as a whole; text that merely grew keeps its earlier fade.
    if (!props.content.startsWith(current.content)) current.state.seen = 0
    current.content = props.content
  }
  return <Block {...block} animatePlugin={current.plugin} rehypePlugins={current.plugins}/>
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
  const runs = useRef(new Map<number, BlockRun>())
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

  // A finished reply renders every block statically through the same component.
  // The blocks that already settled keep identical props and their DOM; only the
  // last arriving block is parsed once more without its fade.
  return <Settled.Provider value={streaming ? settled : Number.MAX_SAFE_INTEGER}>
    <Runs.Provider value={runs.current}>
      <Streamdown skipHtml disallowedElements={disallowed} unwrapDisallowed
        isAnimating={streaming} animated={streaming ? fade : undefined} BlockComponent={FadeBlock}>{text}</Streamdown>
    </Runs.Provider>
  </Settled.Provider>
}
