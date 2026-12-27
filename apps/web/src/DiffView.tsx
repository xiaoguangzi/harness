export default function DiffView({ text }: { text: string }) {
  const lines = text.replace(/\n$/, "").split("\n")
  const headers = lines[0].startsWith("--- ") && lines[1]?.startsWith("+++ ")
  return <div className="patch" aria-label="文件差异">{lines.map((line, i) => {
    const kind = line.startsWith("@@") ? "hunk" :
      headers && i < 2 ? "meta" :
      line.startsWith("+") ? "added" : line.startsWith("-") ? "removed" : "context"
    return <pre key={i} className={kind}>{line || " "}</pre>
  })}</div>
}
