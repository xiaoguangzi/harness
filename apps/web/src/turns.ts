import { turns, turnItems, type Item, type Row } from "./transcript.ts"
import { turnDeliveries } from "./deliveries.ts"

/** One rendered turn of the conversation, kept stable while its rows are unchanged. */
export type TurnView = {
  key: string
  items: Item[]
  /** Cards for workspace originals, keyed by the next user row's key or "end". */
  cards: Map<string, string[]>
  live: boolean
}

type Entry = {
  rows: Row[]
  live: boolean
  fork: number | null | undefined
  /** The open turn carries the streaming flag of the reply it is still writing. */
  streaming: boolean
  cwd: string
  key: string
  items: Item[]
  cards: Map<string, string[]>
  view: TurnView
}

function sameRows(previous: Row[], rows: Row[], start: number, end: number) {
  if (previous.length !== end - start) return false
  for (let i = 0; i < previous.length; i++) if (previous[i] !== rows[start + i]) return false
  return true
}

/**
 * Display turns for a transcript, reusing every turn whose rows and boundary
 * facts are unchanged. A streaming reply only re-groups its own turn, so
 * finished history is never scanned, flattened or rebuilt again.
 *
 * `cache` is a caller-owned array of previous entries, updated in place.
 */
export function groupTurns(rows: Row[], running: boolean, streaming: boolean, cwd: string, cache: Entry[]): TurnView[] {
  const ranges = turns(rows, running)
  const views: TurnView[] = []
  for (let index = 0; index < ranges.length; index++) {
    const range = ranges[index]
    const open = index + 1 === ranges.length
    const entry = cache[index]
    const key = rows[range.start].key
    if (entry && entry.key === key && entry.live === range.live && entry.fork === range.fork &&
        entry.cwd === cwd && (!open || entry.streaming === streaming) && sameRows(entry.rows, rows, range.start, range.end)) {
      views.push(entry.view)
      continue
    }
    const grouped = turnItems(rows, range.start, range.end, range.live)
    const items = grouped.items.map((item, at) =>
      at === grouped.reply && range.fork !== undefined ? { ...(item as Row), forkTurn: range.fork } : item)
    const cards = turnDeliveries(rows, range.start, range.end, cwd, running && open)
    const view: TurnView = { key, items, cards, live: range.live }
    cache[index] = {
      rows: rows.slice(range.start, range.end),
      live: range.live,
      fork: range.fork,
      streaming: open ? streaming : false,
      cwd,
      key,
      items,
      cards,
      view,
    }
    views.push(view)
  }
  cache.length = ranges.length
  return views
}

export function emptyTurnCache(): Entry[] {
  return []
}
