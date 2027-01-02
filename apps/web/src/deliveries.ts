import type { Row } from "./transcript"

const documentPath = /\.(?:html?|docx?|xlsx?|pptx?|pdf|od[tsp]|rtf|csv|tsv|pages|numbers|key)$/i

// Workspace originals a stretch of one turn refers to. A publication always
// wins over a path mentioned by the same turn, even if the file has since been
// replaced.
export function turnFiles(rows: Row[], start: number, end: number, cwd: string) {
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
  return [...paths].filter(path => !published.has(path) &&
    (path.includes("/") || ![...published, ...paths].some(other => other.endsWith("/" + path)))).slice(0, 24)
}

// Cards are attached to the next user message (or the end of the transcript)
// whose turn produced them. Only complete turns carry cards.
export function deliveries(rows: Row[], running: boolean, cwd: string) {
  const cards = new Map<string, string[]>()
  let start = 0
  for (let end = 1; end <= rows.length; end++) {
    if (end < rows.length && rows[end].type !== "user") continue
    if (end === rows.length && running) break
    const files = turnFiles(rows, start, end, cwd)
    if (files.length) cards.set(rows[end]?.key ?? "end", files)
    start = end
  }
  return cards
}

// The same cards for one turn's rows [start, end). `open` marks a turn that is
// still running, whose final stretch has no cards yet.
export function turnDeliveries(rows: Row[], start: number, end: number, cwd: string, open: boolean) {
  const cards = new Map<string, string[]>()
  let from = start
  for (let stop = start + 1; stop <= end; stop++) {
    if (stop < end && rows[stop].type !== "user") continue
    if (stop === end && open) break
    const files = turnFiles(rows, from, stop, cwd)
    if (files.length) cards.set(rows[stop]?.key ?? "end", files)
    from = stop
  }
  return cards
}
