// Exact allowlist for renderer requests forwarded by the desktop protocol proxy.
// Keep this in a separate module so unit tests can cover new routes without
// launching Electron. New document APIs are GET/POST only (no PATCH).
export function allowedProxyRequest(method: string, path: string, workspace: string): boolean {
  const get = method === "GET"
  return get
    ? path === "/api/runtime/resources" || /^\/api\/tasks\/\d+\/runtime(?:\/(?:events|metrics|t_[0-9a-f]{32}\/output))?$/.test(path) || /^\/api\/sessions\/[\w.-]+\/trajectory(?:\/export)?$/.test(path) ||
      /^\/api\/(info|sessions|sessions\/all|sessions\/projects|sessions\/overview|memory|schedules|extensions|mcp-servers|mcp-servers\/[\w.-]+|plugins(?:\/(?:marketplaces|available|details))?|tools|tasks|tasks\/\d+|tasks\/\d+\/(?:events|subagents|subagents\/[\w.-]+|checkpoints|permissions))$/.test(path) ||
      /^(files(\/(stat|content|office-edit|download|diff))?|documents|documents\/drafts|documents\/inspect|documents\/diagnose|documents\/xlsx-view|documents\/docx-view|documents\/status|documents\/switches|events|artifacts|artifacts\/revisions|artifacts\/[0-9a-f]{32}\/verify|changes|project-changes)$/.test(workspace)
    : method === "PUT" ? workspace === "files/content" || workspace === "files/office-edit" || workspace === "files/docx-edit" || /^\/api\/(providers|models|extensions|memory|mcp-servers|schedules\/[\w-]+)$/.test(path)
    : method === "DELETE" ? /^\/api\/(providers|models|tasks\/\d+|mcp-servers\/[\w.-]+|sessions\/[\w.-]+|schedules\/[\w-]+)$/.test(path)
    : method === "POST" && (
      /^\/api\/(history|memory\/(?:delete|enabled)|chrome|providers|providers\/enabled|providers\/models|models|models\/default|models\/title|models\/advisor|deepseek|extensions\/(?:reload|switch|skills)|mcp-servers|mcp-servers\/import|tools|tools\/[\w.-]+|schedules|plugins\/(?:install|uninstall|enable|disable|configure|update|marketplaces\/(?:add|remove))|tasks|tasks\/\d+\/(?:runtime\/(?:wait|recover|t_[0-9a-f]{32}\/cancel)|messages(?:\/\d+\/withdraw)?|model|effort|cancel|fork|mode|browser|subagent-model|permissions\/\d+|questions\/\d+|subagents\/[\w.-]+\/stop|processes\/[\w.-]+\/stop|checkpoints|rewind)|sessions\/[\w.-]+\/(?:resume|fork|archive|project|title|auto-title))$/.test(path)
      || /^(files\/(upload|search|move)|artifacts|artifacts\/[0-9a-f]{32}\/save-as|documents\/switches|documents\/rollback|documents\/[A-Za-z0-9_-]+\/(ops|save|reload|resolve|discard|close|restore|lease|inspect|txn|prepare|commit|reject|undo|undo-last|backend|rollback))$/.test(workspace))
}
