// Electron owns the directory layout. Each renderer is bound to one location.
export const outsideProject = document.documentElement.dataset.outsideProject === "true"

export function workspaceName(cwd: string) {
  return outsideProject ? "无项目" : cwd.split(/[\\/]/).pop() || cwd || "工作区"
}

export const deletionWarning = "对话记录、草稿和检查点将永久删除，无法恢复。" +
  (outsideProject ? "如果这是专属目录中的最后一个会话，目录和其中的文件也会永久删除。" : "")
