import { randomUUID } from "node:crypto"
import { lstat, mkdir, readFile, realpath, rename, rm, unlink, writeFile } from "node:fs/promises"
import { basename, dirname, join } from "node:path"

// Only folders allocated by this installation are disposable. Keep ownership
// outside the working tree, where an imported file cannot impersonate it.
export class ChatFolders {
  readonly root: string
  private records: string

  constructor(root: string, records: string) {
    this.root = root
    this.records = records
  }

  private record(dir: string) {
    return join(this.records, basename(dir))
  }

  private async identity(dir: string) {
    const info = await lstat(dir, { bigint: true })
    if (!info.isDirectory() || dirname(dir) !== this.root || await realpath(dir) !== dir)
      throw new Error("无效的会话目录")
    return [info.dev, info.ino, info.birthtimeNs].join("-")
  }

  private async owns(dir: string) {
    try { return await this.identity(dir) === await readFile(this.record(dir), "utf8") }
    catch { return false }
  }

  // A blank composer still needs a cwd for file previews. Reuse a hidden
  // staging area until the first turn, including across application restarts.
  async draft(inUse: (path: string) => boolean) {
    await mkdir(this.records, { recursive: true, mode: 0o700 })
    for (let i = 0; ; i++) {
      const dir = join(this.root, i ? ".draft-" + i : ".draft")
      if (inUse(dir)) continue
      try {
        await mkdir(dir, { mode: 0o700 })
        await writeFile(this.record(dir), await this.identity(dir), { mode: 0o600 })
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error
        if (!await this.owns(dir)) continue
      }
      for (const part of ["inputs", "work", "outputs"]) {
        const child = join(dir, part)
        await mkdir(child, { recursive: true, mode: 0o700 })
        if (!(await lstat(child)).isDirectory()) throw new Error("无效的草稿子目录")
      }
      return dir
    }
  }

  async promote(draft: string) {
    if (!/^\.draft(-\d+)?$/.test(basename(draft)) || !await this.owns(draft)) throw new Error("草稿目录已更改")
    const dir = join(this.root, "chat-" + randomUUID())
    await rename(draft, dir)
    try { await rename(this.record(draft), this.record(dir)) }
    catch (error) { await rename(dir, draft); throw error }
    return dir
  }

  async rollback(dir: string, draft: string) {
    await rename(dir, draft)
    await rename(this.record(dir), this.record(draft))
  }

  async isSessionFolder(dir: string) {
    return /^chat-[a-f0-9-]{36}$/.test(basename(dir)) && await this.owns(dir)
  }

  async remove(dir: string) {
    if (!await this.isSessionFolder(dir)) return false
    await rm(dir, { recursive: true })
    await unlink(this.record(dir))
    return true
  }
}
