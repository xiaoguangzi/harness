import { memo, useEffect, useRef, useState } from "react"
import { useQuery } from "@tanstack/react-query"
import { ChevronDown, ChevronRight, FileDiff } from "lucide-react"
import type { TurnFile, Workspace } from "@harness/sdk"
import DiffView from "./DiffView"
import { usePanel } from "./workspace/state"

const previewSize = 3

function Stats({ added, removed }: { added: number; removed: number }) {
  return <span className="diff-stats"><ins>+{added.toLocaleString()}</ins> <del>−{removed.toLocaleString()}</del></span>
}

function TurnDiff({ ws, task, turn, path }: { ws: Workspace; task: number; turn: string; path: string }) {
  // Opening a large review should only fetch patches near the reader.
  const placeholder = useRef<HTMLParagraphElement>(null)
  const [visible, setVisible] = useState(false)
  useEffect(() => {
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) {
        setVisible(true)
        observer.disconnect()
      }
    }, { root: placeholder.current!.closest(".log"), rootMargin: "200px" })
    observer.observe(placeholder.current!)
    return () => observer.disconnect()
  }, [])
  const diff = useQuery({
    enabled: visible,
    queryKey: ["turn-diff", ws.id, task, turn, path],
    queryFn: () => ws.diff(path, task, turn),
    staleTime: Infinity,
  })
  if (!visible) return <p ref={placeholder} className="note">正在读取差异…</p>
  if (diff.error) return <p className="error">{diff.error.message}</p>
  if (!diff.data) return <p className="note">正在读取差异…</p>
  return diff.data.diff ? <DiffView text={diff.data.diff}/> : <p className="note">新建空文件</p>
}

type Props = { ws?: Workspace; task: number; turn: string; files: TurnFile[] }
type ReviewProps = Props | { files: TurnFile[]; patches: Map<string, string[]>; ws?: never; task?: never; turn?: never }

export default memo(function TurnChanges(props: ReviewProps) {
  const { ws, task, turn, files } = props
  const patches = "patches" in props ? props.patches : undefined
  const [more, showMore] = useState(false)
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set())
  const allOpen = expanded.size === files.length
  const visible = more ? files : files.slice(0, previewSize)
  const readable = files.filter(file => file.added !== null && file.removed !== null)
  const total = readable.reduce((sum, file) => ({
    added: sum.added + (file.added ?? 0), removed: sum.removed + (file.removed ?? 0),
  }), { added: 0, removed: 0 })
  const remaining = files.length - previewSize
  return <section className="turn-changes" aria-label={patches ? "子智能体文件变更，按各次编辑累计" : "本轮文件变更"}>
    <div className="change-summary">
      <span className="change-icon"><FileDiff size={19}/></span>
      <div>
        <strong>{turn || patches ? "已编辑" : "记录了"} {files.length} 个文件</strong>
        {readable.length > 0 && <div><Stats {...total}/>{readable.length < files.length && <small> 仅文本</small>}</div>}
      </div>
      {patches && <button aria-expanded={allOpen} onClick={() => {
        showMore(true)
        setExpanded(allOpen ? new Set() : new Set(patches.keys()))
      }}>{allOpen ? "收起变更" : "查看变更"}</button>}
      {ws && readable.length > 0 && <button onClick={() => usePanel.getState().reviewTurn(turn)}>查看变更</button>}
    </div>
    {visible.map(({ path, created, added, removed }) => {
      const open = expanded.has(path)
      const slash = path.lastIndexOf("/") + 1
      const details = <>
        <span className="change-path"><span>{path.slice(0, slash)}</span>{path.slice(slash)}</span>
        {created && <small>新增</small>}
        {added !== null && removed !== null ? <Stats added={added} removed={removed}/> : ws ? <small>打开预览</small> : turn && <small>无法预览</small>}
      </>
      return <div key={path}>
        {(ws || patches) && added !== null && removed !== null ? <>
          <button className="change-row" title={path} aria-expanded={open} onClick={() => {
            const next = new Set(expanded)
            if (open) next.delete(path)
            else next.add(path)
            setExpanded(next)
          }}>
            {details}
          </button>
          {open && (ws ? <TurnDiff ws={ws} task={task} turn={turn} path={path}/>
            : patches?.get(path)?.map((patch, i) => <DiffView key={i} text={patch}/>))}
        </> : ws ? <button className="change-row" title={path} onClick={() => usePanel.getState().preview({ path })}>{details}</button>
          : <div className="change-row">{details}</div>}
      </div>
    })}
    {remaining > 0 && <button className="change-more" aria-expanded={more} onClick={() => {
      if (more) setExpanded(new Set(files.slice(0, previewSize).map(file => file.path).filter(path => expanded.has(path))))
      showMore(!more)
    }}>{more ? <>收起文件列表<ChevronDown size={14}/></> : <>再显示 {remaining} 个文件<ChevronRight size={14}/></>}</button>}
    {!turn && !patches && <p className="note">旧会话未保存修改后的快照</p>}
  </section>
})
