// Node wrappers for the macOS process counters used by the baseline tool.
import { execFile } from "node:child_process"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"
import { promisify } from "node:util"

const exec = promisify(execFile)
const helper = join(dirname(fileURLToPath(import.meta.url)), "macos_rusage.py")

export async function processUsage(...pids) {
  const ids = pids.filter(pid => Number.isInteger(pid) && pid > 0)
  if (!ids.length) return new Map()
  if (process.platform !== "darwin") {
    throw new Error("processUsage currently needs macOS proc_pid_rusage")
  }
  const { stdout } = await exec("/usr/bin/python3", [helper, ...ids.map(String)], {
    encoding: "utf8",
    timeout: 10000,
  })
  const map = new Map()
  for (const line of stdout.trim().split("\n")) {
    if (!line) continue
    const item = JSON.parse(line)
    if (!item.error) map.set(item.pid, item)
  }
  return map
}

export function diffUsage(before, after, pid) {
  const a = after.get(pid)
  const b = before.get(pid)
  if (!a) return null
  const base = b || {
    user_ns: 0, system_ns: 0, cpu_ns: 0,
    disk_read_bytes: 0, disk_written_bytes: 0, logical_writes: 0,
    pageins: 0,
  }
  return {
    cpu_ns: a.cpu_ns - base.cpu_ns,
    user_ns: a.user_ns - base.user_ns,
    system_ns: a.system_ns - base.system_ns,
    disk_read_bytes: a.disk_read_bytes - base.disk_read_bytes,
    disk_written_bytes: a.disk_written_bytes - base.disk_written_bytes,
    logical_writes: a.logical_writes - base.logical_writes,
    pageins: a.pageins - base.pageins,
    phys_footprint: a.phys_footprint,
    lifetime_max_phys_footprint: a.lifetime_max_phys_footprint,
    resident_bytes: a.resident_bytes,
    disk_read_bytes_cumulative: a.disk_read_bytes,
    disk_written_bytes_cumulative: a.disk_written_bytes,
    logical_writes_cumulative: a.logical_writes,
    cpu_ns_cumulative: a.cpu_ns,
  }
}
