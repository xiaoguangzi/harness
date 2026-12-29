import { extname, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

// Only a temporary tab explicitly opened for HTML gets this protocol handler.
// The URL contains no local filesystem root, server address or bearer token.
export const previewScheme = 'harness-preview'
const origin = previewScheme + '://local/'
const types = new Map(Object.entries({
  html: 'text/html', htm: 'text/html', css: 'text/css', js: 'text/javascript', mjs: 'text/javascript',
  png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp',
  avif: 'image/avif', svg: 'image/svg+xml', ico: 'image/x-icon', woff: 'font/woff', woff2: 'font/woff2',
  ttf: 'font/ttf', otf: 'font/otf', mp3: 'audio/mpeg', wav: 'audio/wav', mp4: 'video/mp4', webm: 'video/webm',
}))
const valid = (path: string) => !path.includes('\\') && path.split('/').every(part => part && !part.startsWith('.'))

export function htmlTarget(input: { path?: string; url?: string }, root: string, cwd?: string) {
  let path = input.path
  let suffix = ''
  if (path !== undefined && input.url !== undefined) throw Error('请只提供 path 或 url 其中一项')
  if (path === undefined) {
    const raw = input.url
    if (!raw) return
    if (/^file:/i.test(raw) || raw.startsWith(origin)) {
      const url = new URL(raw)
      path = url.protocol === 'file:' ? fileURLToPath(url) : decodeURIComponent(url.pathname.slice(1))
      suffix = url.search + url.hash
    } else if (!/^[a-z][a-z\d+.-]*:/i.test(raw) && /\.html?$/i.test(raw)) path = raw
    else return
  }
  if (!path || path.length > 4096 || !/\.html?$/i.test(path)) {
    throw Error('仅支持 HTTP(S) 网址或工作区 HTML 文件，例如 path="outputs/index.html"')
  }
  const name = relative(root, resolve(cwd || root, path))
  if (!valid(name)) throw Error('只能预览当前工作区内的 HTML 文件，请使用工作区相对路径 path')
  return { url: origin + name.split('/').map(encodeURIComponent).join('/') + suffix, folder: name.slice(0, name.lastIndexOf('/') + 1) }
}

export function previewHandler(folder: string, base: string, token: string) {
  return async (request: Request) => {
    try {
      if (request.method !== 'GET' || !request.url.startsWith(origin)) return Response.error()
      const path = decodeURIComponent(new URL(request.url).pathname.slice(1))
      const mime = types.get(extname(path).slice(1).toLowerCase())
      if (!mime || !valid(path) || !path.startsWith(folder)) return Response.error()
      // files/download uses the workspace's pinned directory and refuses symlinks
      // at every level. Never forward page headers, query parameters or redirects.
      const response = await fetch(base + 'files/download?' + new URLSearchParams({ path }), {
        redirect: 'error', headers: { Authorization: 'Bearer ' + token, Origin: 'app://harness' },
      })
      if (!response.ok) { await response.body?.cancel(); return Response.error() }
      return new Response(response.body, { headers: {
        'Content-Type': mime.startsWith('text/') ? mime + '; charset=utf-8' : mime,
        'X-Content-Type-Options': 'nosniff', 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer',
        'Cross-Origin-Resource-Policy': 'same-origin',
        'Content-Security-Policy': "object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
      } })
    } catch { return Response.error() }
  }
}
