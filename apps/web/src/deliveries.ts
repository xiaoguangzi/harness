import type { Row } from "./transcript"

const documentPath = /\.(?:html?|docx?|xlsx?|pptx?|pdf|od[tsp]|rtf|csv|tsv|pages|numbers|key)$/i

// Only infer workspace originals. A publication always wins over a path
// mentioned by the same turn, even if the file has since been replaced.
export function deliveries(rows: Row[], running: boolean, cwd: string) {
  const cards = new Map<string, string[]>()
  let start = 0
  for (let end = 1; end <= rows.length; end++) {
    if (end < rows.length && rows[end].type !== "user") continue
    if (end === rows.length && running) break
    const paths = new Set<string>()
    const published = new Set<string>()
    let reply = ""
    function add(raw: unknown) {
      if (typeof raw !== "string") return
      let path = raw.replace(/^file:\/\//, "")
      if (cwd && path.startsWith(cwd + "/")) path = path.slice(cwd.length + 1)
      path = path.replace(/^\.\//, "")
      if (!documentPath.test(path) || /[:\\\n]/.test(path) ||
          path.split("/").some(p => !p || p.startsWith(".") || p.startsWith("~$"))) return
      paths.add(path)
    }
    for (let i = start; i < end; i++) {
      const row = rows[i]
      if (row.type === "artifact.published") published.add(row.artifact.path)
      if (row.type === "turn_changes") row.files.forEach(f => add(f.path))
      if (row.type === "text") reply = row.text
      if (row.type === "tools") {
        reply = ""
        for (const step of row.steps) {
          if (step.failed || step.output === undefined || step.interrupted) continue
          const input = step.input as Record<string, unknown> | undefined
          if (/office_(run|pack)$/.test(step.name) ||
              (step.name === "office" && (input?.action === "run" || input?.action === "pack"))) {
            add(input?.output_path)
          }
          if (["write", "edit"].includes(step.name)) add(input?.path)
        }
      }
    }
    const plain = reply.replace(/\[[^\]\n]*\]\(<?([^)>\n]+)>?\)|`([^`\n]+)`/g, (_, link, code) => {
      if (link) {
        try { add(decodeURIComponent(link)) } catch { add(link) }
      } else add(code)
      return " "
    })
    for (const token of plain.split(/[\s，。；：、“”《》【】[\]()（）*"`]+/)) add(token)
    const files = [...paths].filter(path => !published.has(path) &&
      (path.includes("/") || ![...published, ...paths].some(other => other.endsWith("/" + path))))
    if (files.length) cards.set(rows[end]?.key ?? "end", files.slice(0, 24))
    start = end
  }
  return cards
}
