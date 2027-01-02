import { useEffect, useRef } from "react"

type Props = { text: string; className?: string }

// A single-line title that shows an ellipsis when it overflows and scrolls
// back and forth while hovered, so a long name can be read without cutting it.
export default function ScrollTitle({ text, className }: Props) {
  const box = useRef<HTMLSpanElement>(null)
  const label = useRef<HTMLSpanElement>(null)
  const active = useRef(false)

  function stop() {
    active.current = false
    clear()
  }
  function clear() {
    const outer = box.current
    const inner = label.current
    if (!outer || !inner) return
    delete outer.dataset.scrolling
    inner.style.removeProperty("--scroll-distance")
    inner.style.removeProperty("--scroll-duration")
  }
  function measure() {
    const outer = box.current
    const inner = label.current
    if (!active.current || !outer || !inner) return
    const distance = Math.ceil(inner.scrollWidth - inner.clientWidth)
    if (distance <= 1) { clear(); return }
    inner.style.setProperty("--scroll-distance", `-${distance}px`)
    inner.style.setProperty("--scroll-duration", `${(distance / 24 + 1.6).toFixed(2)}s`)
    outer.dataset.scrolling = "true"
  }
  function start() {
    active.current = true
    measure()
    // A hovering row narrows the title to make room for its action buttons,
    // so measure again once that layout has settled.
    requestAnimationFrame(measure)
  }

  useEffect(() => {
    clear()
    const outer = box.current
    if (!outer || typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(measure)
    observer.observe(outer)
    return () => observer.disconnect()
  }, [text])

  return <span ref={box} className={className ? `scroll-title ${className}` : "scroll-title"}
    onPointerEnter={start} onPointerLeave={stop}>
    <span ref={label} className="scroll-title-text">{text}</span>
  </span>
}
