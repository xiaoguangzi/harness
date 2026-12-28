import type { RuntimeCall, RuntimeSnapshot } from "@harness/sdk"

export function resourceLabel(resource: string) {
  const name = resource.replace(/^resource\s+/, "").replace(/^`(.*)`$/, "$1")
  if (name === "the workspace") return "工作区"
  if (name.startsWith("file:")) return "文件 " + name.slice(5).split("/").pop()
  return "资源 " + name
}

export function callStatus(call: RuntimeCall): string {
  switch (call.phase) {
    case "preparing": return "正在准备工具"
    case "permission": return "等待权限确认"
    case "resource": {
      const target = resourceLabel(call.resource)
      const owner = [call.owner, call.background].filter(Boolean).join(" · ")
      return `等待${target} · ${owner}${call.queued ? " 排队中" : " 占用中"}`
    }
    case "finishing": return "收到追加指令，等待当前操作安全结束"
    case "capacity": return "后台已满，等待空位"
    case "waiting": return call.tasks?.length ? "等待 " + call.tasks.join("、") : "等待你回答问题"
    case "post_hook": return "等待执行后钩子"
    case "running": return "运行中"
  }
}

export function waitReason(runtime?: RuntimeSnapshot | null) {
  const priority = { resource: 0, permission: 0, waiting: 0, capacity: 0, finishing: 1, post_hook: 2, preparing: 3, running: 4 }
  const call = runtime?.calls.filter(call => call.phase !== "running")
    .sort((a, b) => priority[a.phase] - priority[b.phase] || a.id - b.id)[0]
  if (call) return callStatus(call)
  const pending = runtime?.processes.filter(p => !p.service) || []
  const tasks = runtime?.tasks || []
  const unknown = tasks.find(t => t.status === "unknown")
  if (unknown) return "远端状态未知，仍保留写入锁 · " + unknown.id
  const cancelling = tasks.find(t => t.status === "cancelling")
  if (cancelling) return "等待远端确认取消 · " + cancelling.id
  const background = [...pending.map(p => p.id), ...tasks.map(t => t.id)]
  if (background.length && !runtime?.calls.length) return "后台运行中 · " + background.join("、")
}
