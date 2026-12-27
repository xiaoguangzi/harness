import { useRef, useState } from "react"
import { useMutation, useQueryClient, type QueryClient } from "@tanstack/react-query"
import { api } from "@harness/sdk"

export async function reloadLibrary(client: QueryClient) {
  const result = await api.reloadExtensions()
  await client.cancelQueries({ queryKey: ["info"] })
  client.setQueryData(["info"], result.info)
  await Promise.all(["extensions", "plugins", "plugin-markets", "mcp-servers", "catalog", "plugin-details"]
    .map(key => client.invalidateQueries({ queryKey: [key] })))
  return result
}

type Change = { report?: boolean; save?: () => Promise<unknown>; message: string; done?: () => void; settled?: () => void }

export function useLibraryActions() {
  const client = useQueryClient()
  const mutation = useMutation({
    scope: { id: "extensions" },
    mutationFn: async ({ save, message, report }: Change) => {
      const saved = await save?.()
      const lines = report && saved && typeof saved === "object" && "lines" in saved && Array.isArray(saved.lines) ? saved.lines as string[] : []
      try {
        const result = await reloadLibrary(client)
        const busy = result.tasks_busy ? ` · ${result.tasks_busy} 个任务会在本轮结束后更新` : ""
        return { message: message + busy, warnings: [...lines, ...result.warnings] }
      } catch (error) {
        if (!save) throw error
        return { message: "更改已保存，请重新加载。", warnings: [String(error)] }
      }
    },
  })
  return {
    busy: mutation.isPending,
    error: mutation.error?.message,
    result: mutation.data,
    reset: mutation.reset,
    run: (change: Change) => mutation.mutate(change, { onSuccess: change.done, onSettled: change.settled }),
  }
}
export type Actions = ReturnType<typeof useLibraryActions>

export function FileButton({ accept, read, label }: { accept: string; read: (value: string) => void; label: string }) {
  const ref = useRef<HTMLInputElement>(null)
  const [problem, fail] = useState("")
  return <>
    <input ref={ref} hidden type="file" accept={accept} onChange={async event => {
      const file = event.target.files?.[0]
      event.target.value = ""
      if (!file) return
      if (file.size > 1024 * 1024) return fail("文件不能超过 1 MiB。")
      try { read(await file.text()); fail("") } catch { fail("无法读取文件。") }
    }}/>
    {problem && <span className="settings-error" role="alert">{problem}</span>}
    <button className="settings-secondary" type="button" onClick={() => ref.current?.click()}>{label}</button>
  </>
}

export function Confirm({ label, description, confirm }: { label: string; description: string; confirm: () => void }) {
  const [open, setOpen] = useState(false)
  return open ? <div className="library-confirm">
    <p>{description}</p>
    <div className="settings-actions">
      <button onClick={() => setOpen(false)}>取消</button>
      <button className="danger" onClick={confirm}>确认{label}</button>
    </div>
  </div> : <button className="danger settings-secondary" onClick={() => setOpen(true)}>{label}</button>
}
