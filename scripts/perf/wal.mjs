// Incremental SQLite WAL frame watcher.
//
// Counts page writes (frames) and committed transactions (frames whose
// database-size header field is non-zero) by parsing the WAL file while a
// server writes to it. It follows WAL resets (salt change or truncation), so
// totals cover the whole measured window. Polling can miss frames that are
// written and checkpointed away between two polls; `resets` and `polls`
// expose that limitation in the baseline record.
import { closeSync, openSync, readSync, statSync } from "node:fs"

const WAL_MAGIC = new Set([0x377f0682, 0x377f0683])

export class WalWatcher {
  constructor(dbPath, { intervalMs = 10 } = {}) {
    this.path = dbPath + "-wal"
    this.intervalMs = intervalMs
    this.timer = null
    this.pageSize = 0
    this.salt1 = 0
    this.salt2 = 0
    this.generations = 0
    this.offset = 0
    this.initialized = false
    this.stats = {
      frames: 0,
      commits: 0,
      resets: 0,
      polls: 0,
      readErrors: 0,
      lastSize: 0,
    }
  }

  start() {
    if (this.timer) return
    this.poll()
    this.timer = setInterval(() => this.poll(), this.intervalMs)
    if (typeof this.timer.unref === "function") this.timer.unref()
  }

  stop() {
    if (this.timer) clearInterval(this.timer)
    this.timer = null
    this.poll()
    return this.snapshot()
  }

  snapshot() {
    const { frames, commits, resets, polls, readErrors, lastSize } = this.stats
    const pageSize = this.pageSize || 4096
    return {
      page_writes: frames,
      transactions: commits,
      wal_resets: resets,
      polls,
      read_errors: readErrors,
      wal_file_bytes: lastSize,
      page_bytes: frames * pageSize,
      wal_logical_bytes: frames * (pageSize + 24) + resets * 32,
      page_size: pageSize,
    }
  }

  poll() {
    this.stats.polls += 1
    let size
    try {
      size = statSync(this.path).size
    } catch {
      return
    }
    if (size === 0) return
    if (size < 32) return
    let fd
    try {
      fd = openSync(this.path, "r")
      const header = Buffer.alloc(32)
      if (readSync(fd, header, 0, 32, 0) !== 32) return
      const magic = header.readUInt32BE(0)
      if (!WAL_MAGIC.has(magic)) return
      const pageSizeRaw = header.readUInt32BE(8)
      const pageSize = pageSizeRaw === 1 ? 65536 : pageSizeRaw
      if (pageSize < 512 || pageSize > 65536) return
      const salt1 = header.readUInt32BE(16)
      const salt2 = header.readUInt32BE(20)
      // A new salt, a different page size or a rewind to fewer bytes means
      // SQLite reset the WAL; start over at the first frame.
      const reset = !this.initialized
        || salt1 !== this.salt1
        || salt2 !== this.salt2
        || pageSize !== this.pageSize
        || size < this.offset
      if (reset) {
        if (this.initialized) this.stats.resets += 1
        this.initialized = true
        this.pageSize = pageSize
        this.salt1 = salt1
        this.salt2 = salt2
        this.generations += 1
        this.offset = 32
      }
      const frameSize = 24 + pageSize
      while (this.offset + frameSize <= size) {
        const frame = Buffer.alloc(frameSize)
        if (readSync(fd, frame, 0, frameSize, this.offset) !== frameSize) break
        const frameSalt1 = frame.readUInt32BE(8)
        const frameSalt2 = frame.readUInt32BE(12)
        if (frameSalt1 !== this.salt1 || frameSalt2 !== this.salt2) break
        const dbSize = frame.readUInt32BE(4)
        this.stats.frames += 1
        if (dbSize !== 0) this.stats.commits += 1
        this.offset += frameSize
      }
      this.stats.lastSize = size
    } catch {
      this.stats.readErrors += 1
    } finally {
      if (fd !== undefined) {
        try { closeSync(fd) } catch { /* best effort */ }
      }
    }
  }
}
