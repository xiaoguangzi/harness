import { create } from "zustand"
import type { RuntimeSnapshot, Task } from "@harness/sdk"
import { api } from "./sessions"

// Runtime snapshots arrive on their own cadence: SSE pushes them when live
// calls, waits or background work change, and every task poll carries a fresh
// one (with refreshed elapsed times). Keeping them in a small store instead of
// writing them into the shared ["tasks"] query means a turning clock or a wait
// reason only re-renders the run indicator and the background view, not the
// whole window.
type RuntimeState = {
  runtimes: Record<number, RuntimeSnapshot | undefined>
  publish: (id: number, runtime: RuntimeSnapshot | undefined) => void
}

const signatures = new Map<number, string>()

export const useTaskRuntimeStore = create<RuntimeState>(set => ({
  runtimes: {},
  publish(id, runtime) {
    // Compare content, not identity: a poll refreshes elapsed times even when
    // nothing the UI shows changed, and subscribers must keep their reference.
    const signature = JSON.stringify(runtime ?? null)
    if (signatures.get(id) === signature) return
    signatures.set(id, signature)
    set(state => ({ runtimes: { ...state.runtimes, [id]: runtime } }))
  },
}))

export function publishTaskRuntime(id: number, runtime: RuntimeSnapshot | undefined) {
  useTaskRuntimeStore.getState().publish(id, runtime)
}

export function useTaskRuntime(id: number | undefined, fallback?: RuntimeSnapshot) {
  return useTaskRuntimeStore(state => (id !== undefined ? state.runtimes[id] ?? fallback : fallback))
}

export function runtimeOf(id: number | undefined, fallback?: RuntimeSnapshot) {
  if (id === undefined) return fallback
  return useTaskRuntimeStore.getState().runtimes[id] ?? fallback
}

/** Any task has live calls, background processes or remote tasks. */
export function anyRuntimeWork(state = useTaskRuntimeStore.getState()) {
  return Object.values(state.runtimes).some(runtime =>
    runtime?.calls?.length || runtime?.processes?.length || runtime?.tasks?.length)
}

/** A background process or remote task must keep the session retained. */
export function hasBackgroundRuntime(state = useTaskRuntimeStore.getState()) {
  return Object.values(state.runtimes).some(runtime =>
    runtime?.processes?.length || runtime?.tasks?.length)
}

// Event replay guards compare live sequence numbers with the sequence already
// present in the snapshot that opened the conversation. That cursor is
// bookkeeping, not display state, so it lives beside the store instead of
// forcing every poll to rewrite the shared task list.
const sequences = new Map<number, number>()

export function rememberTaskSeq(id: number, seq: number) {
  if (seq > (sequences.get(id) ?? -1)) sequences.set(id, seq)
}

export function taskSeq(id: number | undefined) {
  return id === undefined ? 0 : sequences.get(id) ?? 0
}

/** Record a complete task snapshot returned by an API call. */
export function rememberTask(task: Task) {
  rememberTaskSeq(task.id, task.event_seq)
  if (task.runtime) publishTaskRuntime(task.id, task.runtime)
}

// Volatile fields the UI reads from the runtime store or never shows. Settling
// them lets TanStack Query keep the previous task list reference when a poll
// only refreshed elapsed times or event counters.
function settledTask(task: Task): Task {
  if (task.runtime === undefined && task.wait === undefined && task.elapsed === 0 && task.event_seq === 0) return task
  const { runtime: _runtime, wait: _wait, ...rest } = task
  return { ...rest, elapsed: 0, event_seq: 0 }
}

export function syncTasks(tasks: Task[]): Task[] {
  const publish = useTaskRuntimeStore.getState().publish
  return tasks.map(task => {
    rememberTaskSeq(task.id, task.event_seq)
    if (task.runtime) publish(task.id, task.runtime)
    return settledTask(task)
  })
}

/** Shared query function so every ["tasks"] observer sees the normalized list. */
export async function fetchTasks(): Promise<Task[]> {
  return syncTasks(await api.tasks())
}
