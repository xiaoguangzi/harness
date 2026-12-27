import CodeMirror, { EditorView } from "@uiw/react-codemirror"
import { javascript } from "@codemirror/lang-javascript"
import { json } from "@codemirror/lang-json"
import { markdown } from "@codemirror/lang-markdown"
import { python } from "@codemirror/lang-python"
import { useMemo } from "react"
import { useAppearance } from "../appearance"

// CodeMirror's own light/dark themes are replaced by the app's tokens, so the
// preview matches the rest of the window in either appearance.
const editorTheme = EditorView.theme({
  "&": { backgroundColor: "var(--code-bg)", color: "var(--text-soft)", height: "100%" },
  ".cm-content": { caretColor: "var(--text)" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--text)" },
  ".cm-gutters": { backgroundColor: "var(--code-bg)", color: "var(--muted)", border: "none" },
  ".cm-activeLine": { backgroundColor: "color-mix(in srgb, var(--text) 5%, transparent)" },
  ".cm-activeLineGutter": { backgroundColor: "transparent", color: "var(--text-soft)" },
  "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": { backgroundColor: "var(--selection)" },
  ".cm-scroller": { fontFamily: "var(--mono)" },
})

export default function Editor({ value, ext, editing, change }: {
  value: string; ext?: string; editing: boolean; change: (text: string) => void
}) {
  const resolved = useAppearance(state => state.resolved)
  const extensions = useMemo(() => {
    switch (ext) {
      case "js": case "jsx": case "ts": case "tsx": return [javascript({ typescript: true, jsx: true }), editorTheme]
      case "json": return [json(), editorTheme]
      case "py": return [python(), editorTheme]
      case "md": return [markdown(), editorTheme]
      default: return [editorTheme]
    }
  }, [ext])
  return <CodeMirror value={value} theme={resolved === "light" ? "light" : "dark"} height="100%" extensions={extensions}
    readOnly={!editing} editable={editing} onChange={editing ? change : undefined}/>
}
