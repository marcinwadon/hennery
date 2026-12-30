// One session's items, fed by its stream (plan 4c decision 4).
//
// - Open: the first page, by entries (the newest `ENTRY_PAGE`, redesign
//   2026-12 §5.1), and the catalogue, then the item stream from the page's
//   anchor, `<epoch>:<revision>`. While the session's index is being built
//   (503 `index_building`) the page by turns (8 groups under 768 px, else
//   the server's default) opens the session, and the page by entries is
//   asked for again behind it, waiting longer each time, until it comes:
//   then the store switches to entries (`switched`), once the view says
//   the switch keeps its first shown row (`switchTo`). An index that
//   cannot be read (503 `index_unavailable`) leaves the session by turns.
// - Older pages (`loadOlder`): by cursor, or by `before_turn`. One that
//   fails leaves `olderError`, for "Try again": nothing loads older again
//   by itself. A cursor the server calls stale (400 `stale_cursor`, the
//   transcript renumbered) reads the newest page afresh, once: a second
//   in a row is a failure like any other, so a server that keeps
//   renumbering cannot make this client ask in a loop. A page that came
//   while the store let items kept aside go (`asideDropped` moved) may
//   lack a change of theirs: it is read again, once, the higher version
//   winning.
// - Older pages in the background (`prefetchOlder`, the view's prefetch
//   after the first page is shown): the same read, by entries only, with
//   `prefetching` in place of `loadingOlder` (no spinner, nothing said)
//   and no `olderError` when it fails (the next page the reader asks for
//   loads as if nothing had happened); a stale cursor ends it quietly too,
//   never refreshing (that would move the reader to the end), and leaves
//   the reader's one refresh for a page of their own. One page is in
//   flight at a time, whoever asked: a `loadOlder` meanwhile joins the
//   page in flight, which is the reader's from then on (`loadingOlder`,
//   the error or the refresh if it fails), and sends nothing of its own.
// - `loadUntil(entry)` (a jump to an entry above the held ones) loads
//   older pages of `JUMP_PAGE` until the entry is held, one request at a
//   time, with progress, and stops at `cancelJump` or a failure.
// - `item` upserts, `item_removed` removes, `catalog_changed` replaces the
//   catalogue.
// - A resync (`resync_required`, or any message that does not parse):
//   close the stream at once, refetch the first page and the catalogue,
//   REPLACE the store (older pages dropped), and open a new stream from the
//   new anchor. "Resynced" shows for a moment. A resync that follows
//   another waits before refetching, longer each time (`ResyncBackoff`).
// - `session_removed`, or a 404 from the page or the stream: the stream
//   closes and the session is marked removed. So does `markRemoved`, for
//   a delete this view made (its answer may come before the stream's).
// - A page that fails otherwise is fetched again, waiting longer each time.
import { useCallback, useEffect, useMemo, useRef, useSyncExternalStore } from 'react'
import { useClient } from '../app-client'
import type { Client } from '../api/client'
import { ApiFailure, Unauthenticated, messageOf } from '../api/errors'
import { openStream, type Stream, type StreamEvent, type StreamState } from '../api/sse'
import { ENTRY_PAGE, JUMP_PAGE, anchorOf, catalog as fetchCatalog, entryPage, itemPage, itemStreamPath, questionCard } from '../api/view'
import { promptQueue, scheduledTurns } from '../api/turns'
import type { QueuedPrompt, ScheduledTurn, SessionCatalog } from '../generated/protocol'
import type { EntryPage, Item, PageTurn } from '../generated/view'
import { useMediaQuery } from '../hooks/useMediaQuery'
import { EMPTY_ITEMS, beforeTurnOf, isEntryPage, isItem, isItemPage, itemsReducer, type ItemsAction, type ItemsState, type Page } from './items'

/** Groups on a phone's first page (O-7). */
export const NARROW_PAGE_GROUPS = 8
const NARROW = '(max-width: 767px)'

export interface Timing {
  /** The wait before fetching a failed page again, by attempt (0, 1, …). */
  retryMs: (attempt: number) => number
  /** How long "Resynced" shows. */
  resyncedMs: number
  /** How long a stream stays open with no resync before the next resync
   *  is a first one again (`ResyncBackoff`). */
  settleMs: number
  /** The wait before asking for the page by entries again while the
   *  index is built, by attempt; `undefined` gives up (the session stays
   *  by turns). */
  probeMs: (attempt: number) => number | undefined
}

const DEFAULT_TIMING: Timing = {
  retryMs: (attempt) => Math.min(1000 * 2 ** attempt, 30000),
  resyncedMs: 3000,
  settleMs: 30000,
  // 2 s, 4 s, … 30 s, for about ten minutes in all.
  probeMs: (attempt) => (attempt < 24 ? Math.min(2000 * 2 ** attempt, 30000) : undefined),
}

/** A jump's progress: entries of the session loaded so far towards
 *  `target`, which is `total` entries below the first held at the start. */
export interface Jump {
  target: number
  loaded: number
  total: number
}

/**
 * The wait before a resync's refetch. The first resync refetches at once;
 * each one after it waits `retryMs(0)`, `retryMs(1)` … (1 s, 2 s, 4 s …,
 * at most 30 s), so a server that keeps sending a message this client
 * refuses cannot make it refetch and reopen in a loop.
 *
 * The run of resyncs ends once a stream has stayed open for `settleMs`
 * with no resync. Neither of the obvious signals bounds the loop:
 * - "the stream opened": it opens before the bad message comes, so every
 *   resync of the loop would look like a first one;
 * - "a well-formed message came": a resume burst may bring good messages
 *   before the bad one (the list's `waiting_changed` ends every burst),
 *   so again every resync would look like a first one.
 * A stream that stayed open long enough has had its burst, so a resync
 * after it is a new one, and refetches at once.
 */
export class ResyncBackoff {
  private resyncs = 0
  private openedAt: number | undefined
  private readonly timing: Timing

  constructor(timing: Timing) {
    this.timing = timing
  }

  /** A new start (`start` after `stop`, as when a hidden view is shown
   *  again): no resync before it. */
  reset(): void {
    this.resyncs = 0
    this.openedAt = undefined
  }

  /** The stream opened (or reopened by itself). */
  opened(): void {
    this.openedAt = Date.now()
  }

  /** A resync: how long to wait before refetching. */
  next(): number {
    if (this.openedAt !== undefined && Date.now() - this.openedAt >= this.timing.settleMs) this.resyncs = 0
    const attempt = this.resyncs++
    return attempt === 0 ? 0 : this.timing.retryMs(attempt - 1)
  }
}

export interface SessionItemsSnapshot {
  store: ItemsState
  /** The first page has not come yet. */
  loading: boolean
  /** An older page the reader asked for is on its way. */
  loadingOlder: boolean
  /** An older page is on its way in the background (`prefetchOlder`),
   *  which the reader has not asked for. */
  prefetching: boolean
  /** The last older page failed: "Try again" asks for it; nothing does
   *  by itself. */
  olderError: boolean
  /** The session is read by turns while its index is built; the page by
   *  entries is asked for behind it. */
  indexing: boolean
  /** The page by entries came while the session is read by turns: the
   *  view says when the switch keeps its place (`switchTo`). */
  ready: boolean
  /** A jump is loading what lies between (`loadUntil`). */
  jump: Jump | null
  /** The session was deleted, or is not the operator's: nothing more comes. */
  removed: boolean
  error: string | null
  stream: StreamState
  /** A resync replaced the items a moment ago. */
  resynced: boolean
  catalog: SessionCatalog | null
  /** Catalog snapshots received from the stream/config answers. Unlike the
   *  initial GET, these also mark a confirmed attach after a rapid resume. */
  catalogChanges: number
  queue: QueuedPrompt[]
  /** What the session scheduled for itself, the nearest first. */
  scheduled: ScheduledTurn[]
  /** First pages taken: bumped by the first load and by every resync (the
   *  items were replaced). */
  loads: number
  questionError: string | null
}

const INITIAL: SessionItemsSnapshot = {
  store: EMPTY_ITEMS,
  loading: true,
  loadingOlder: false,
  prefetching: false,
  olderError: false,
  indexing: false,
  ready: false,
  jump: null,
  removed: false,
  error: null,
  stream: 'connecting',
  resynced: false,
  catalog: null,
  catalogChanges: 0,
  queue: [],
  scheduled: [],
  loads: 0,
  questionError: null,
}

/** `JSON.parse`, or `undefined` for text that is not JSON. */
function parse(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

function isCatalog(value: unknown): value is SessionCatalog {
  if (!value || typeof value !== 'object') return false
  const v = value as Record<string, unknown>
  return typeof v.session_id === 'string' && Array.isArray(v.config_options) && Array.isArray(v.commands)
}

function isScheduled(value: unknown): value is ScheduledTurn[] {
  return Array.isArray(value) && value.every(turn => turn && typeof turn === 'object' && typeof turn.id === 'string' && typeof turn.at === 'number' && typeof turn.text === 'string')
}

function isQueue(value: unknown): value is QueuedPrompt[] {
  return Array.isArray(value) && value.every(item => item && typeof item === 'object' && typeof item.id === 'string' && Array.isArray(item.content) && ['queued', 'delivering', 'failed', 'uncertain'].includes(item.state) && (item.reason === null || typeof item.reason === 'string'))
}

/** Whether `err` is the server saying the index is not there for a page
 *  by entries: being built (`index_building`), or unavailable. */
function indexNotReady(err: unknown): 'building' | 'unavailable' | null {
  if (!(err instanceof ApiFailure) || err.status !== 503) return null
  return err.code === 'index_building' ? 'building' : err.code === 'index_unavailable' ? 'unavailable' : null
}

/** The entry of the first held item, when the store is by entries. */
export function firstEntryOf(store: ItemsState): number | undefined {
  const entry = store.items[0]?.entry
  return typeof entry === 'number' ? entry : undefined
}

/** The held item at the entry, or the first one after it. */
function itemAt(store: ItemsState, entry: number): Item | undefined {
  return store.items.find(item => typeof item.entry === 'number' && item.entry >= entry)
}

export class SessionItemsController {
  private snapshot: SessionItemsSnapshot = INITIAL
  private readonly listeners = new Set<() => void>()
  /** Bumped by `start`, `stop`, a resync and `gone`: a continuation of
   *  another run is dropped. */
  private run = 0
  private queueSeq = 0
  private scheduledSeq = 0
  /** Bumped by each first page: an older page of the one before is dropped. */
  private generation = 0
  /** Bumped by each catalogue from the stream or a config answer: a fetch
   *  begun before it is older, and dropped. */
  private catalogSeq = 0
  private stream: Stream | null = null
  private attempt = 0
  private retryTimer: ReturnType<typeof setTimeout> | undefined
  private resyncedTimer: ReturnType<typeof setTimeout> | undefined
  private probeTimer: ReturnType<typeof setTimeout> | undefined
  /** The page by entries that came while the store is by turns. */
  private readyPage: EntryPage | null = null
  /** Stale cursors answered in a row: the first reads the newest page
   *  afresh, the second is a failure. */
  private stale = 0
  /** The older page in flight, and whether the reader asked for it (or
   *  joined it): one at a time, whoever asked. */
  private older: { promise: Promise<boolean>; foreground: boolean } | null = null
  /** Bumped by `cancelJump` and by whatever ends a run: a jump's next
   *  page is dropped. */
  private jumpSeq = 0
  private readonly client: Client
  private readonly id: string
  private readonly limit: () => number | undefined
  private readonly timing: Timing
  private readonly backoff: ResyncBackoff
  private questionSeq = 0

  constructor(client: Client, id: string, limit: () => number | undefined, timing: Partial<Timing> = {}) {
    this.client = client
    this.id = id
    this.limit = limit
    this.timing = { ...DEFAULT_TIMING, ...timing }
    this.backoff = new ResyncBackoff(this.timing)
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  getSnapshot = (): SessionItemsSnapshot => this.snapshot

  start(): void {
    this.stop()
    this.snapshot = INITIAL
    this.attempt = 0
    this.stale = 0
    this.readyPage = null
    this.backoff.reset()
    this.notify()
    void this.load(this.run, false)
  }

  stop(): void {
    this.run++
    this.jumpSeq++
    this.older = null
    this.closeStream()
    clearTimeout(this.retryTimer)
    clearTimeout(this.resyncedTimer)
    clearTimeout(this.probeTimer)
  }

  /** Whether an older page can be asked for now. */
  private canLoadOlder(): boolean {
    const { store, removed, loading } = this.snapshot
    if (this.older || removed || loading || !store.older) return false
    return store.mode === 'entries' ? store.before !== undefined : beforeTurnOf(store) !== undefined
  }

  /** The entries (or groups) before the first loaded one, prepended.
   *  `entries` is the page's size by entries (`ENTRY_PAGE` by default).
   *  A page in flight (the reader's, or the background's) is joined, not
   *  asked for again, and is the reader's from then on. Answers whether a
   *  page was prepended. */
  loadOlder = (entries = ENTRY_PAGE): Promise<boolean> => {
    const inflight = this.older
    if (inflight) {
      if (!inflight.foreground) {
        inflight.foreground = true
        this.update({ loadingOlder: true, prefetching: false })
      }
      return inflight.promise
    }
    if (!this.canLoadOlder()) return Promise.resolve(false)
    return this.readOlder(entries, true)
  }

  /** The page before the first loaded one, in the background: by entries
   *  only (a page by turns has no size to speak of), with no spinner and
   *  no error for the reader; one in flight is shared. Answers whether a
   *  page was prepended. */
  prefetchOlder = (entries = ENTRY_PAGE): Promise<boolean> => {
    if (this.older) return this.older.promise
    if (this.snapshot.store.mode !== 'entries' || !this.canLoadOlder()) return Promise.resolve(false)
    return this.readOlder(entries, false)
  }

  private readOlder(entries: number, foreground: boolean): Promise<boolean> {
    const inflight = { promise: Promise.resolve(false), foreground }
    this.older = inflight
    this.update(foreground ? { loadingOlder: true } : { prefetching: true })
    inflight.promise = this.fetchOlder(entries, inflight)
    return inflight.promise
  }

  private async fetchOlder(entries: number, inflight: { foreground: boolean }): Promise<boolean> {
    const run = this.run
    const generation = this.generation
    const { store } = this.snapshot
    try {
      const read = (): Promise<Page> => store.mode === 'entries'
        ? entryPage(this.client, this.id, { entries, before: store.before })
        : itemPage(this.client, this.id, { beforeTurn: beforeTurnOf(store), limit: this.limit() })
      const dropped = store.asideDropped
      let page = await read()
      if (run !== this.run || generation !== this.generation) return false
      if (!isItemPage(page) || (store.mode === 'entries' && !isEntryPage(page))) throw new Error('The older entries could not be read.')
      if (this.snapshot.store.asideDropped !== dropped) {
        // Items aside were let go while the page was read: it may lack a
        // change of theirs. The same page again, in its place; a read
        // that fails applies nothing, so "Try again" asks for this page.
        const again = this.snapshot.store.asideDropped
        page = await read()
        if (run !== this.run || generation !== this.generation) return false
        if (!isItemPage(page) || (store.mode === 'entries' && !isEntryPage(page))) throw new Error('The older entries could not be read.')
        // Let go once more meanwhile: this page is no surer than the first.
        // Nothing is applied, and "Try again" asks for it.
        if (this.snapshot.store.asideDropped !== again) throw new Error('The older entries could not be read.')
      }
      this.stale = 0
      this.apply({ type: 'prepended', page })
      this.update({ olderError: false })
      return true
    } catch (err) {
      if (run !== this.run || generation !== this.generation) return false
      if (err instanceof ApiFailure && err.status === 404) { this.gone(); return false }
      if (err instanceof Unauthenticated) return false
      if (err instanceof ApiFailure && err.status === 400) {
        if (store.mode === 'turns') {
          // The turn is no longer this session's first loaded one: start over.
          this.resync()
          return false
        }
        // The transcript was renumbered: the newest page afresh, once,
        // for the reader (the view goes to the end). A page nobody asked
        // for may not move the reader: it ends quietly, and the stale
        // cursors counted stay as they were, so the reader's own next page
        // still gets its one refresh.
        if (err.code === 'stale_cursor') {
          if (!inflight.foreground) return false
          if (this.stale++ === 0) {
            void this.refresh(run)
            return false
          }
        }
      }
      // A page nobody asked for fails quietly: the next one asked for
      // loads as if nothing had happened.
      if (inflight.foreground) this.update({ olderError: true })
      return false
    } finally {
      if (this.older === inflight) this.older = null
      if (run === this.run) this.update({ loadingOlder: false, prefetching: false })
    }
  }

  /** "Try again" after a failed older page. */
  retryOlder = (entries?: number): Promise<boolean> => {
    this.update({ olderError: false })
    return this.loadOlder(entries)
  }

  /** The newest page by entries afresh, in place of everything held (a
   *  stale cursor): the stream stays, the view goes to the end (`loads`).
   *  A refresh that fails is a failed older page. */
  private async refresh(run: number): Promise<void> {
    try {
      const page = await entryPage(this.client, this.id, { entries: ENTRY_PAGE })
      if (run !== this.run) return
      if (!isEntryPage(page)) throw new Error('The session’s entries could not be read.')
      this.generation++
      this.update({ store: itemsReducer(this.snapshot.store, { type: 'loaded', page }), loads: this.snapshot.loads + 1, olderError: false })
    } catch (err) {
      if (run !== this.run) return
      if (err instanceof ApiFailure && err.status === 404) return this.gone()
      if (!(err instanceof Unauthenticated)) this.update({ olderError: true })
    }
  }

  /** Load older pages (`JUMP_PAGE` each) until the entry `target` is held,
   *  or nothing older is left, or the jump is cancelled, or a page fails.
   *  One request at a time: the view stays live, and shows the progress
   *  (`jump`). Answers the held item at the entry (or the first one after
   *  it, when the entry's own event folded into a later item), or nothing
   *  when the entry is not held. */
  loadUntil = async (target: number): Promise<Item | undefined> => {
    const { store } = this.snapshot
    if (store.mode !== 'entries') return undefined
    const seq = ++this.jumpSeq
    const run = this.run
    const from = firstEntryOf(store)
    if (from === undefined || from <= target) return itemAt(store, target)
    this.update({ jump: { target, loaded: 0, total: from - target } })
    try {
      for (;;) {
        const first = firstEntryOf(this.snapshot.store)
        if (first === undefined) return undefined
        if (first <= target) return itemAt(this.snapshot.store, target)
        // A page in flight (the background's) is joined, like any other.
        if (!this.older && !this.canLoadOlder()) return undefined
        const page = Math.min(JUMP_PAGE, Math.max(ENTRY_PAGE, first - target))
        const got = await this.loadOlder(page)
        if (seq !== this.jumpSeq || run !== this.run) return undefined
        if (!got) return undefined
        const now = firstEntryOf(this.snapshot.store) ?? first
        this.update({ jump: { target, loaded: from - now, total: from - target } })
      }
    } finally {
      if (seq === this.jumpSeq && run === this.run) this.update({ jump: null })
    }
  }

  cancelJump = (): void => {
    this.jumpSeq++
    if (this.snapshot.jump) this.update({ jump: null })
  }

  /** The page by entries that came while the session is read by turns
   *  replaces the store's pages, keeping every item held, when the row
   *  the view shows first (`firstShown`) stays held; with no row named
   *  (nothing shown yet), at once. Answers whether it switched. */
  switchTo = (firstShown?: string): boolean => {
    const page = this.readyPage
    if (!page || this.snapshot.removed) return false
    const store = itemsReducer(this.snapshot.store, { type: 'switched', page })
    if (store === this.snapshot.store) { this.readyPage = null; this.update({ ready: false }); return false }
    if (firstShown !== undefined && !store.items.some(item => item.id === firstShown)) return false
    this.readyPage = null
    this.stale = 0
    this.update({ store, ready: false, indexing: false, olderError: false })
    return true
  }

  /** The session was deleted from here: as a `session_removed`. */
  markRemoved = (): void => this.gone()

  mergeQuestion = (item: Item): void => {
    if (!this.snapshot.removed && item.kind === 'question') this.apply({ type: 'pin', item })
  }

  /** Shares the stream's version fence and lifecycle generation. A late
   * read cannot restore a removed session or overwrite a newer SSE card. */
  loadQuestion = async (pending: string): Promise<void> => {
    const run = this.run, seq = ++this.questionSeq
    if (this.snapshot.removed) return
    this.update({ questionError: null })
    try {
      const item = await questionCard(this.client, this.id, pending)
      if (run !== this.run || seq !== this.questionSeq || this.snapshot.removed) return
      if (!isItem(item) || item.kind !== 'question' || item.pending_id !== pending) throw new Error('Invalid question response.')
      this.apply({ type: 'pin', item })
    } catch (err) {
      if (run !== this.run || seq !== this.questionSeq || this.snapshot.removed) return
      this.update({ questionError: err instanceof ApiFailure && err.status === 404 ? 'Question no longer available' : messageOf(err) })
    }
  }

  /** A catalogue from a config answer (202) replaces the one held. */
  setCatalog = (catalog: SessionCatalog): void => {
    this.catalogSeq++
    this.update({ catalog, catalogChanges: this.snapshot.catalogChanges + 1 })
  }

  private notify(): void {
    for (const listener of this.listeners) listener()
  }

  private update(patch: Partial<SessionItemsSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch }
    this.notify()
  }

  private apply(action: ItemsAction): void {
    const store = itemsReducer(this.snapshot.store, action)
    if (store !== this.snapshot.store) this.update({ store })
  }

  private closeStream(): void {
    this.stream?.close()
    this.stream = null
  }

  private async loadCatalog(run: number): Promise<void> {
    const seq = this.catalogSeq
    try {
      const catalog = await fetchCatalog(this.client, this.id)
      if (run === this.run && seq === this.catalogSeq && isCatalog(catalog)) this.update({ catalog })
    } catch {
      // The page's own answer says what is wrong.
    }
  }

  refreshScheduled = async (): Promise<void> => { await this.loadScheduled(this.run) }

  private async loadScheduled(run: number): Promise<void> {
    const seq = ++this.scheduledSeq
    try {
      const scheduled = await scheduledTurns(this.client, this.id)
      if (run === this.run && seq === this.scheduledSeq && isScheduled(scheduled)) this.update({ scheduled })
    } catch { /* A collector from before it, or a gap the stream closes. */ }
  }

  refreshQueue = async (): Promise<void> => { await this.loadQueue(this.run) }

  private async loadQueue(run: number): Promise<void> {
    const seq = ++this.queueSeq
    try {
      const queue = await promptQueue(this.client, this.id)
      if (run === this.run && seq === this.queueSeq && isQueue(queue)) this.update({ queue })
    } catch { /* Stream reconnect/resync restores the durable queue. */ }
  }

  /** The first page: by entries, or by turns while the index is not
   *  there (`indexing` says it is being built). */
  private async firstPage(): Promise<{ page: Page; indexing: boolean; retryAfter?: number }> {
    try {
      return { page: await entryPage(this.client, this.id, { entries: ENTRY_PAGE }), indexing: false }
    } catch (err) {
      const why = indexNotReady(err)
      if (why === null) throw err
      const page = await itemPage(this.client, this.id, { limit: this.limit() })
      return { page, indexing: why === 'building', retryAfter: err instanceof ApiFailure ? err.retryAfter : undefined }
    }
  }

  private async load(run: number, resync: boolean): Promise<void> {
    // Every (re)load: a gap may have hidden a `catalog_changed`.
    void this.loadCatalog(run)
    try {
      const { page, indexing, retryAfter } = await this.firstPage()
      if (run !== this.run) return
      if (!isItemPage(page)) throw new Error('The session’s items could not be read.')
      // Read after the page anchor: a change included in that anchor must
      // already be reflected here; later stream snapshots fence this GET.
      void this.loadQueue(run)
      void this.loadScheduled(run)
      this.generation++
      this.attempt = 0
      this.stale = 0
      this.readyPage = null
      clearTimeout(this.probeTimer)
      this.update({
        store: itemsReducer(this.snapshot.store, { type: 'loaded', page }),
        loading: false,
        error: null,
        olderError: false,
        indexing,
        ready: false,
        jump: null,
        resynced: resync || this.snapshot.resynced,
        loads: this.snapshot.loads + 1,
      })
      if (resync) {
        clearTimeout(this.resyncedTimer)
        this.resyncedTimer = setTimeout(() => this.update({ resynced: false }), this.timing.resyncedMs)
      }
      this.open(anchorOf(page))
      if (indexing) this.probeLater(run, 0, retryAfter === undefined ? undefined : retryAfter * 1000)
    } catch (err) {
      if (run !== this.run) return
      if (err instanceof ApiFailure && err.status === 404) return this.gone()
      if (err instanceof Unauthenticated) return this.update({ stream: 'closed' })
      if (err instanceof ApiFailure && err.status >= 400 && err.status < 500) {
        return this.update({ error: messageOf(err), loading: false, stream: 'closed' })
      }
      this.update({ error: messageOf(err), stream: 'reconnecting' })
      this.retryTimer = setTimeout(() => void this.load(run, resync), this.timing.retryMs(this.attempt++))
    }
  }

  /** Ask for the page by entries again after the timing's wait for
   *  `attempt`, or after `wait` (the server's Retry-After) when that is
   *  longer. The attempts come first: none left gives up, whatever the
   *  server says, so one that always names a Retry-After cannot keep this
   *  client asking for ever. */
  private probeLater(run: number, attempt: number, wait?: number): void {
    const own = this.timing.probeMs(attempt)
    if (own === undefined) return this.update({ indexing: false })
    const ms = wait === undefined ? own : Math.max(wait, own)
    clearTimeout(this.probeTimer)
    this.probeTimer = setTimeout(() => void this.probe(run, attempt), ms)
  }

  private async probe(run: number, attempt: number): Promise<void> {
    try {
      const page = await entryPage(this.client, this.id, { entries: ENTRY_PAGE })
      if (run !== this.run) return
      if (!isEntryPage(page)) throw new Error('not a page by entries')
      this.readyPage = page
      this.update({ ready: true })
    } catch (err) {
      if (run !== this.run) return
      if (err instanceof ApiFailure && err.status === 404) return this.gone()
      if (indexNotReady(err) === 'building') return this.probeLater(run, attempt + 1, err instanceof ApiFailure && err.retryAfter !== undefined ? err.retryAfter * 1000 : undefined)
      // Unavailable, or anything else: the session stays by turns.
      this.update({ indexing: false })
    }
  }

  private open(anchor: string): void {
    // One stream at a time, whatever opened the one before.
    this.closeStream()
    this.stream = openStream(this.client, itemStreamPath(this.id), {
      lastEventId: anchor,
      // Nothing comes after `close()`: the helper drops it.
      onState: (stream) => {
        if (stream === 'open') this.backoff.opened()
        this.update({ stream })
      },
      onEvent: (event) => this.onEvent(event),
      onResync: () => this.resync(),
      onError: (status) => {
        if (status === 404) return this.gone()
        this.update({ error: `The session’s updates stopped (${status}).`, stream: 'closed' })
      },
    })
  }

  private onEvent(event: StreamEvent): void {
    switch (event.event) {
      case 'item': {
        const item = parse(event.data)
        if (!isItem(item)) return this.resync()
        return this.apply({ type: 'upsert', item: item as Item })
      }
      case 'item_removed': {
        const removed = parse(event.data) as { id?: unknown } | undefined
        if (!removed || typeof removed !== 'object' || typeof removed.id !== 'string') return this.resync()
        return this.apply({ type: 'removed', id: removed.id })
      }
      case 'session_removed':
        return this.gone()
      case 'queue_changed': {
        const queue = parse(event.data)
        if (!isQueue(queue)) return this.resync()
        ++this.queueSeq
        this.update({ queue })
        return
      }
      case 'scheduled_changed': {
        const scheduled = parse(event.data)
        if (!isScheduled(scheduled)) return this.resync()
        ++this.scheduledSeq
        this.update({ scheduled })
        return
      }
      case 'catalog_changed': {
        const catalog = parse(event.data)
        if (!isCatalog(catalog)) return this.resync()
        return this.setCatalog(catalog)
      }
      default:
        // A message this client does not know: a newer server's, ignored.
        return
    }
  }

  /** Close now (the server ends the stream after `resync_required`), then
   *  refetch, replace and reopen from the new anchor, at once or after
   *  `ResyncBackoff`'s wait. A new run: whatever was in flight (an older
   *  page, a load, a retry, a wait) is dropped, so it can neither resync
   *  again nor open a second stream. */
  private resync(): void {
    this.run++
    this.jumpSeq++
    this.closeStream()
    clearTimeout(this.retryTimer)
    clearTimeout(this.probeTimer)
    this.readyPage = null
    this.older = null
    this.update({ stream: 'reconnecting', loadingOlder: false, prefetching: false, jump: null, ready: false })
    const run = this.run
    const wait = this.backoff.next()
    if (wait === 0) void this.load(run, true)
    // `stop`, `gone` and the next resync clear it, and bump the run.
    else this.retryTimer = setTimeout(() => void this.load(run, true), wait)
  }

  /** A new run too: a load in flight cannot reopen a removed session. */
  private gone(): void {
    this.run++
    this.jumpSeq++
    this.closeStream()
    clearTimeout(this.retryTimer)
    clearTimeout(this.probeTimer)
    this.readyPage = null
    this.older = null
    this.update({ removed: true, loading: false, loadingOlder: false, prefetching: false, stream: 'closed', jump: null, ready: false, indexing: false })
  }
}

export interface SessionItems extends Omit<SessionItemsSnapshot, 'store'> {
  /** Loaded page cursor or latest rendered item version, never a list cursor. */
  revision: number
  items: Item[]
  pinned: Item[]
  /** Groups exist before the first loaded one. */
  older: boolean
  /** How the pages are read (`ItemsState.mode`). */
  mode: ItemsState['mode']
  /** The turn the first held item is in (by entries). */
  turn: PageTurn | undefined
  /** The hat's limit of entries loaded by themselves per turn. */
  limit: number | undefined
  /** `entries`: the page's size, `ENTRY_PAGE` by default (the hat's
   *  limit asks for no more than what is left to it). */
  loadOlder: (entries?: number) => Promise<boolean>
  /** An older page in the background: no spinner, no error. */
  prefetchOlder: (entries?: number) => Promise<boolean>
  retryOlder: (entries?: number) => Promise<boolean>
  loadUntil: (entry: number) => Promise<Item | undefined>
  cancelJump: () => void
  switchTo: (firstShown?: string) => boolean
  setCatalog: (catalog: SessionCatalog) => void
  refreshQueue: () => Promise<void>
  refreshScheduled: () => Promise<void>
  markRemoved: () => void
  loadQuestion: (pending: string) => Promise<void>
  mergeQuestion: (item: Item) => void
}

export function useSessionItems(id: string, timing?: Partial<Timing>): SessionItems {
  const client = useClient()
  const narrow = useMediaQuery(NARROW)
  // Read when a page is fetched: a resize does not reload the session.
  const narrowRef = useRef(narrow)
  narrowRef.current = narrow
  const timingRef = useRef(timing)
  const controller = useMemo(
    () =>
      new SessionItemsController(client, id, () => (narrowRef.current ? NARROW_PAGE_GROUPS : undefined), timingRef.current),
    [client, id],
  )
  useEffect(() => {
    controller.start()
    return () => controller.stop()
  }, [controller])
  const snapshot = useSyncExternalStore(controller.subscribe, controller.getSnapshot)
  const { store, ...rest } = snapshot
  const loadOlder = useCallback((entries?: number) => controller.loadOlder(entries), [controller])
  return { ...rest, revision: store.items.reduce((max, item) => Math.max(max, item.version), store.revision), items: store.items, pinned: store.pinned, older: store.older, mode: store.mode, turn: store.turn, limit: store.limit, mergeQuestion: controller.mergeQuestion, loadQuestion: controller.loadQuestion, loadOlder, prefetchOlder: controller.prefetchOlder, retryOlder: controller.retryOlder, loadUntil: controller.loadUntil, cancelJump: controller.cancelJump, switchTo: controller.switchTo, setCatalog: controller.setCatalog, refreshQueue: controller.refreshQueue, refreshScheduled: controller.refreshScheduled, markRemoved: controller.markRemoved }
}
