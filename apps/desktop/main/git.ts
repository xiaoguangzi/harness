import { execFile } from "node:child_process"

// One local branch as the picker lists it. `worktree` is where another
// worktree has it checked out: git refuses to check out a branch twice.
export type Branch = { name: string; current: boolean; upstream?: string; worktree?: string }

// The workspace's checkout: the branch on HEAD, HEAD's short sha (also when
// detached), and whether any file differs from it. Null outside a repository.
export type BranchState = { branch: string | null; sha: string | null; dirty: boolean }

// Git runs without optional locks or an fsmonitor program, like the snapshot
// a conversation starts with. stderr is the error when it fails.
function git(cwd: string, args: string[], timeout = 5000) {
  return new Promise<string>((resolve, reject) => {
    execFile("git", ["--no-optional-locks", "-c", "core.fsmonitor=false", ...args],
      { cwd, timeout, maxBuffer: 16 * 1024 * 1024 }, (error, stdout, stderr) => {
        if (error) reject(new Error(error.killed ? "git 超时" : stderr.trim() || error.message))
        else resolve(stdout)
      })
  })
}

const empty = (): BranchState => ({ branch: null, sha: null, dirty: false })

export async function branchState(cwd: string): Promise<BranchState> {
  try {
    const out = await git(cwd, ["status", "--porcelain=v2", "--branch"])
    const head = /^# branch\.head (.*)$/m.exec(out)?.[1]
    if (!head) return empty()
    // A detached HEAD is named by its commit.
    const sha = head === "(detached)" ? (await git(cwd, ["rev-parse", "--short", "HEAD"]).catch(() => "")).trim() : ""
    return {
      branch: head === "(detached)" ? null : head,
      sha: sha || null,
      dirty: out.split("\n").some(line => line !== "" && !line.startsWith("#")),
    }
  } catch { return empty() }
}

export async function branches(cwd: string): Promise<Branch[]> {
  const out = await git(cwd, ["for-each-ref", "refs/heads", "--format=%(refname:short)\t%(HEAD)\t%(upstream:short)"])
  const list: Branch[] = []
  for (const line of out.split("\n")) {
    const [name, head, upstream] = line.split("\t")
    if (name) list.push({ name, current: head === "*", ...(upstream ? { upstream } : {}) })
  }
  // The checked-out branch first, then the rest by name.
  list.sort((a, b) => Number(b.current) - Number(a.current) || a.name.localeCompare(b.name))
  const worktrees = await git(cwd, ["worktree", "list", "--porcelain"]).catch(() => "")
  let dir = ""
  for (const line of worktrees.split("\n")) {
    if (line.startsWith("worktree ")) dir = line.slice("worktree ".length)
    else if (line.startsWith("branch refs/heads/")) {
      const branch = list.find(item => item.name === line.slice("branch refs/heads/".length))
      if (branch && !branch.current) branch.worktree = dir
    }
  }
  return list
}

export async function switchBranch(cwd: string, name: unknown): Promise<BranchState> {
  // Only a plain name reaches git. `switch` refuses what is not a local
  // branch instead of taking it as a path, and never guesses a remote one.
  if (typeof name !== "string" || !name || name.startsWith("-")) throw new Error("需要有效的分支名")
  await git(cwd, ["switch", "--quiet", "--no-guess", name], 60000)
  return branchState(cwd)
}
