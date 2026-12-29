import { useEffect, useRef, type ReactNode } from "react"

// A native disclosure keeps its trigger keyboard accessible, including inside the composer.
export default function Menu({ className, label, title, trigger, children, onToggle }: {
  className: string; label: string; title?: string; trigger: ReactNode; children: ReactNode; onToggle?: (open: boolean) => void
}) {
  const ref = useRef<HTMLDetailsElement>(null)
  useEffect(() => {
    const menu = ref.current!
    function close(e: Event) {
      if (!menu.contains(e.target as Node)) menu.open = false
    }
    function escape(e: KeyboardEvent) {
      if (e.key === "Escape" && menu.open) {
        menu.open = false
        menu.querySelector("summary")?.focus()
        e.preventDefault()
      }
    }
    document.addEventListener("pointerdown", close)
    document.addEventListener("focusin", close)
    document.addEventListener("keydown", escape)
    return () => {
      document.removeEventListener("pointerdown", close)
      document.removeEventListener("focusin", close)
      document.removeEventListener("keydown", escape)
    }
  }, [])
  return <details ref={ref} onToggle={e => onToggle?.(e.currentTarget.open)} className={"menu " + className}>
    <summary role="button" aria-label={label} title={title || label}>{trigger}</summary>
    <div className="popover" onClick={e => {
      if ((e.target as Element).closest("button:not([disabled])")) ref.current!.open = false
    }}>{children}</div>
  </details>
}
