import SessionName from '../components/SessionNames'
import { useReadResult } from '../components/ResultReview'
import { useTurnEnds } from '../hooks/useTurnEnds'
import '../styles/session.css'
// One session (frontend spec §6): its header, its transcript, whose question
// cards answer, and its composer.
//
// - The items come from the item store (`useSessionItems`): the first page,
//   then the stream. The header reads the list's summary when the caller has
//   it, else the session's detail, fetched once. While the list's first page
//   is on its way, the header waits for it rather than fetching the detail.
// - The transcript opens at its end and stays there while the reader is at
//   the end. It opens with at most the newest `TAIL` items, and grows at the
//   end while the reader is there: "Load older entries" (or scrolling
//   towards the top) first shows `TAIL` more of the items held, and only
//   when none is held fetches the entries before (redesign 2026-12 §5.1:
//   pages of 100 entries, whole turns while the session's index is
//   built). Either way what the reader sees stays where it was: the row
//   at the top of the view is the anchor, and whatever changes above it
//   (rows added, a group opened, an image that finished loading) moves the
//   scroll position by as much. A page that fails shows "Could not load
//   older entries." and "Try again", and nothing retries by itself.
// - Once the first page is shown, `PREFETCH_PAGES` more come by themselves
//   (useHistoryPrefetch): one at a time, when the browser is idle and the
//   tab is shown, by entries only, within the hat's limit, with no spinner
//   and nothing said, and a page that fails ends them quietly. The window
//   shows them as they come (rows that went in above a window that showed
//   everything held), so the way up is longer before anything loads.
// - The hat's limit (`s.limit`): once that many entries of the first
//   loaded turn are held and more are above, the limit card stands in for
//   the button, and new entries of a running turn push the oldest held
//   ones behind it, never a row on screen. A page loaded by itself asks
//   for no more than what is left to the limit, so the card comes at the
//   limit, not a page past it. "Load them anyway" lifts it for that turn,
//   in this view.
// - The strip under the header names the turn at the top of the view
//   when the message that started it is out of view; a click goes there,
//   loading what lies between. A jump to an entry not loaded (a pinned
//   question, the strip) loads pages until it is, with progress and a way
//   to stop, so a very long turn never hangs the tab.
// - The window's first row is pinned by item id: an upsert, or an item
//   joining a turn above it or at the end, never moves it. A resync (the
//   items replaced) goes back to the tail, and to the end.
// - A question the operator can answer is never held above the window: the
//   window starts at it when it is older than the tail, and stays there
//   once it is answered. Being answerable, it is pending in the open turn,
//   so this grows the window only as far as that turn reaches back.
// - The stream's state shows as "Reconnecting…", and "Resynced" for a moment
//   after the items were replaced.
// - The composer sits under the transcript: the session's own (F-17), fed
//   the header's session, the item store's catalogue and the capabilities
//   of the session's host. The hosts are fetched once per view: the header
//   names the host, the composer reads its capabilities, and the question
//   cards whether it is connected. Through it, a turn that was not delivered comes
//   back as a draft ("Send again"), and a question the agent stopped
//   waiting on is answered as a new message; neither sends on its own.
// - A session the New Session screen opened with a notice (its start's
//   delivery unknown, or its first prompt refused: lib/start.ts) shows it
//   above the composer. The notice is read from the link once, then dropped
//   from the address, so a reload does not show it again.
// - Under the composer, a session that is not running has its footer
//   (SessionFooter: Resume, the start's spinner, why it failed); the header
//   carries its menu (SessionMenu: Park, Close, Delete). The composer stays
//   whatever the lifecycle, so a draft put there is never lost.
// - A session that is gone leaves the session list (`onRemoved`), nothing
//   more is read of it, and its images are dropped; its draft is kept
//   (redesign 2026-12 §5). Deleted from here with nothing left, the view
//   goes back to the list with a toast; with something left (the agent's
//   transcript on the host, a kept branch, an unsent draft) it shows "What
//   is left" (GoneLeft). Found gone otherwise (`session_removed`, a 404),
//   `GET /api/sessions/{id}` tells a tombstone (410, then its leftovers)
//   from an address no session has (GoneLink).
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { hatList, hostList, namesOf } from '../api/names'
import { resume, prompt, continueAt } from '../api/turns'
import type { ProtocolPreference } from '../lib/protocol'
import { messageOf } from '../api/errors'
import { commands } from '../lib/catalog'
import { useSessionUsage } from '../hooks/useSessionUsage'
import UsagePanel, { UsageMeter } from '../components/SessionUsage'
import { useClient } from '../app-client'
import { Composer, type ComposerHandle } from '../components/Composer'
import { ANSWER_LABEL, answerAsMessage } from '../components/composerWords'
import ScheduledTurns from '../components/ScheduledTurns'
import SessionFooter, { type FirstMessageState } from '../components/SessionFooter'
import WorkConfigProposals from '../components/WorkConfigProposals'
import SessionHeader, { titleOf, type HeaderInfo } from '../components/SessionHeader'
import UnseenObserver from '../components/UnseenObserver'
import FamilyPanel from '../components/FamilyPanel'
import SessionFiles, { ArtifactVersions } from '../components/SessionFiles'
import SessionDetails, { type SessionDetailsTab } from '../components/SessionDetails'
import { useSessionScope } from '../components/SessionScope'
import { useRegisterAction, useRegisterContext } from '../app-actions'
import { saveTheme, useAccentStyle } from '../lib/theme'
import { themeOf } from '../lib/hats'
import type { Client } from '../api/client'
import { ENTRY_PAGE, entryPage, sessionDetail, sessionLeftovers, takeOver } from '../api/view'
import { ApiFailure } from '../api/errors'
import { GoneLeft, GoneLink, leftoversOf } from '../components/SessionGone'
import { showToast } from '../lib/toasts'
import { loadDraft } from '../lib/drafts'
import { otherAgentsOf } from '../lib/agents'
import { QuestionPresentationContext } from '../components/QuestionActions'
import { Text } from '../lib/text'
import { useMcpDelivery } from '../hooks/useMcpDelivery'
import { sourcePolicyFor } from '../lib/mcpSourcePolicy'
import { useSessionConfig } from '../hooks/useSessionConfig'
import SessionMenu from '../components/SessionMenu'
import Transcript from '../components/Transcript'
import { HistoryHead, LatestPill, TurnStrip, stripOf, type HistoryHeadState } from '../components/History'
import { useNow } from '../hooks/useNow'
import { groupKeyOf } from '../store/items'
import type { ItemEnv } from '../components/items/types'
import type { Capabilities, DeleteResult, HatItem, HostItem, SessionDetail, SessionLeftovers } from '../generated/protocol'
import type { FamilyPage, SessionSummary } from '../generated/view'
import type { Item } from '../generated/view'
import { useAnnouncement } from '../hooks/useAnnouncement'
import { isAnswerable } from '../lib/delivery'
import { useMediaQuery } from '../hooks/useMediaQuery'
import { agentLabel } from '../lib/agent'
import { forgetAttachments } from '../lib/attachments'
import { newSessionHref, readStartNotice, startNoticeText } from '../lib/start'
import { Link, navigate, useLocation } from '../router'
import { useAnswering, useHostAway } from '../store/useAnswer'
import { useSessionItems, type SessionItems, type Timing } from '../store/useSessionItems'
import { PREFETCH_PAGES, useHistoryPrefetch } from '../hooks/useHistoryPrefetch'

/** Within this many pixels of the end, the reader is at the end. */
const STICK_PX = 80
/** Within this many pixels of the top (at least; a view's height when it
 *  is more), older entries are fetched: before the reader reaches it. */
const TOP_PX = 120
/** The most items the transcript renders until the reader asks for more
 *  (the windowing measurement: a first render under load stays within
 *  budget up to about 200 items). */
export const TAIL = 200

interface Props {
  id: string
  work?: boolean
  /** The list store's summary of the session, when it has one. */
  summary?: SessionSummary
  /** The list's first page is on its way: wait for it before fetching the
   *  session's detail. */
  awaitSummary?: boolean
  /** The transcript's window (tests); `TAIL` by default. */
  tail?: number
  /** Older pages read in the background after the first (tests);
   *  `PREFETCH_PAGES` by default. */
  prefetch?: number
  /** The item store's timing (tests). */
  timing?: Partial<Timing>
  /** The session was found gone (deleted from here or elsewhere, or a
   *  404): the list drops it (useSessionList's `remove`). */
  onRemoved?: (id: string) => void
}

/** The root's most recently updated plan that is still active among the
 *  loaded items: a subagent's plan is its own, never the session's. */
function latestPlan(items: Item[]): Extract<Item, { kind: 'plan' }> | undefined {
  const snapshots = new Map<string | undefined, Extract<Item, { kind: 'plan' }>>()
  for (const item of items) {
    if (item.subagent) continue
    if (item.kind !== 'plan' || !Array.isArray(item.entries)) continue
    const previous = snapshots.get(item.plan_key)
    if (!previous || item.version >= previous.version) snapshots.set(item.plan_key, item)
  }
  let latest: Extract<Item, { kind: 'plan' }> | undefined
  for (const item of snapshots.values()) {
    if (item.entries.length && (!latest || item.version >= latest.version)) latest = item
  }
  return latest
}

/** The summary owns the header while present. Delivery's detail read is
 *  shared with the header; a search dropping a summary is not a new read.
 *  Once both sources have been seen, their arrival order decides which
 *  cached one remains when the summary is absent. */
function useHeaderInfo(id: string, summary: SessionSummary | undefined, awaitSummary: boolean, detail: SessionDetail | null): HeaderInfo | undefined {
  const held = useRef<{ id: string; clock: number; summary?: { info: SessionSummary; at: number }; detail?: { source: SessionDetail; info: HeaderInfo; at: number } }>({ id, clock: 0 })
  if (held.current.id !== id) held.current = { id, clock: 0 }
  const current = held.current
  if (detail && current.detail?.source !== detail) {
    current.detail = { source: detail, info: { ...detail, question_waits: Array.isArray(detail.pending) && detail.pending.length > 0 }, at: ++current.clock }
  }
  if (summary && current.summary?.info !== summary) current.summary = { info: summary, at: ++current.clock }
  if (summary) return summary
  if (awaitSummary) return current.summary?.info
  if (current.detail && (!current.summary || current.detail.at > current.summary.at)) return current.detail.info
  return current.summary?.info ?? current.detail?.info
}

/** A list fetched once, when `wanted`; on failure, none (`undefined`). */
function useList(fetch: 'hosts' | 'hats', wanted: boolean): unknown {
  const client = useClient()
  const [list, setList] = useState<unknown>(undefined)
  useEffect(() => {
    if (!wanted) return
    let live = true
    const request = fetch === 'hosts' ? hostList(client) : hatList(client)
    request.then(
      (answer) => live && setList(answer),
      () => {},
    )
    return () => {
      live = false
    }
  }, [client, fetch, wanted])
  return list
}

/** The capabilities `GET /api/hosts` reports for host `hostId`; null while
 *  unknown (no list yet, the host not in it, or no list of capabilities). */
function capabilitiesOf(hosts: unknown, hostId: string | undefined): Capabilities | null {
  if (hostId === undefined || !Array.isArray(hosts)) return null
  for (const entry of hosts as unknown[]) {
    if (!entry || typeof entry !== 'object') continue
    const host = entry as Record<string, unknown>
    if (host.host_id === hostId) return Array.isArray(host.capabilities) ? (host.capabilities as Capabilities) : null
  }
  return null
}

/** The host `GET /api/hosts` lists as `hostId`, as far as "Use <agent>
 *  instead" needs it; undefined while unknown. */
function hostOf(hosts: unknown, hostId: string | undefined): Pick<HostItem, 'agents' | 'mcp_delivery'> | undefined {
  if (hostId === undefined || !Array.isArray(hosts)) return undefined
  for (const entry of hosts as unknown[]) {
    if (!entry || typeof entry !== 'object') continue
    const host = entry as Record<string, unknown>
    if (host.host_id === hostId) return {
      ...(host.mcp_delivery && typeof host.mcp_delivery === 'object' ? { mcp_delivery: host.mcp_delivery as HostItem['mcp_delivery'] } : {}),
      ...(Array.isArray(host.agents) ? { agents: host.agents as HostItem['agents'] } : {}),
    }
  }
  return undefined
}

/** Whether `connected` is what `GET /api/hosts` reports for host `hostId`;
 *  undefined while unknown. */
function connectedOf(hosts: unknown, hostId: string | undefined): boolean | undefined {
  if (hostId === undefined || !Array.isArray(hosts)) return undefined
  for (const entry of hosts as unknown[]) {
    if (!entry || typeof entry !== 'object') continue
    const host = entry as Record<string, unknown>
    if (host.host_id === hostId) return typeof host.connected === 'boolean' ? host.connected : undefined
  }
  return undefined
}

/** The notice a start left in the link to session `id`, in words: shown
 *  while the view shows that session, the link cleaned at once (replacing
 *  the history entry) so a reload does not show it again. */
function useStartNotice(id: string): string | null {
  const { pathname, search } = useLocation()
  const fromLink = useMemo(() => {
    const notice = readStartNotice(search)
    return notice ? startNoticeText(notice) : null
  }, [search])
  const [held, setHeld] = useState<{ id: string; text: string } | null>(null)
  useEffect(() => {
    if (fromLink === null) return
    setHeld({ id, text: fromLink })
    const query = new URLSearchParams(location.search)
    query.delete('notice'); query.delete('code')
    navigate(pathname + (query.size ? `?${query}` : ''), { replace: true })
  }, [fromLink, id, pathname])
  return fromLink ?? (held && held.id === id ? held.text : null)
}

/** Where the transcript's window starts: the pinned item's index, or the
 *  newest `size` items when nothing is pinned for these `loads`; earlier
 *  when a question that can be answered is held above it. Decided while
 *  rendering, never after: a card that left the window for one render
 *  would be mounted again. */
function windowStart(items: readonly Item[], pin: string | null, size: number, pending?: string): number {
  const tail = Math.max(0, items.length - size)
  const at = pin === null ? -1 : items.findIndex((item) => item.id === pin)
  let start = at < 0 ? tail : at
  const target = pending ? items.findIndex(item => item.kind === 'question' && item.pending_id === pending) : -1
  if (target >= 0) start = Math.min(start, target)
  const open = items.findIndex((item) => item.kind === 'question' && isAnswerable(item))
  return open >= 0 && open < start ? open : start
}

/** The transcript's window over `items`: its first row pinned by id, `TAIL`
 *  rows at first, more revealed on demand; back to the tail when `loads`
 *  changes (a resync replaced the items). */
function useTailWindow(items: Item[], loads: number, size: number, pending?: string) {
  const [pinned, setPinned] = useState<{ id: string; loads: number } | null>(null)
  const pin = pinned && pinned.loads === loads ? pinned.id : null
  const start = windowStart(items, pin, size, pending)
  const visible = useMemo(() => (start === 0 ? items : items.slice(start)), [items, start])
  const firstHeld = useRef<string | undefined>(undefined)

  useLayoutEffect(() => {
    const was = firstHeld.current
    firstHeld.current = items[0]?.id
    if (items.length === 0) return
    // Older turns came in above a window that showed everything held: the
    // reader asked for them, so up to `size` of them are shown.
    const prepended = was !== undefined && was !== items[0].id && pin === was && items.some((i) => i.id === was)
    const next = prepended ? Math.max(0, start - size) : start
    if (pin === null || prepended || items[start]?.id !== pin) setPinned({ id: items[next].id, loads })
  }, [items, loads, pin, start, size])

  /** Show `size` more of the held items, down to `floor` (rows behind the
   *  limit card); `false` when none is held above it. */
  const reveal = (floor = 0): boolean => {
    if (start <= floor) return false
    setPinned({ id: items[Math.max(floor, start - size)].id, loads })
    return true
  }
  /** Show the held items down to the one with `id`, when it is held. */
  const revealTo = (id: string): boolean => {
    const at = items.findIndex(item => item.id === id)
    if (at < 0) return false
    if (at < start) setPinned({ id: items[at].id, loads })
    return true
  }
  /** Back to the tail once more than twice `size` rows are shown (the
   *  reader came back to the end after a jump or a long way up): the rows
   *  above stay held, so the way up is a reveal, not a load. `false` when
   *  the window is small enough as it is. */
  const collapse = (): boolean => {
    const tail = Math.max(0, items.length - size)
    if (start >= tail || items.length - start <= 2 * size) return false
    setPinned({ id: items[tail].id, loads })
    return true
  }
  return { visible, held: start, reveal, revealTo, collapse }
}

/** The hat's limit over a turn (redesign 2026-12 §5.1): reached when that
 *  many entries of one loaded turn are held and there is something to
 *  keep behind the card (entries above the first loaded turn not loaded,
 *  or held rows above the window), unless lifted for the turn. The turn
 *  is the newest one over the limit: the first loaded, or one that began
 *  in the open view and grew past it. `behind` is where the rows hidden
 *  behind the card end: the turn's excess over the limit, and every row
 *  of earlier turns above it, but never a row at or below the window's
 *  first (`held`), so nothing on screen moves. `remaining` is what a page
 *  loaded by itself may still ask for before the first loaded turn
 *  reaches the limit, at most a page (`ENTRY_PAGE`); none when the limit
 *  does not apply. */
function useHistoryLimit(s: Pick<SessionItems, 'mode' | 'turn' | 'limit' | 'items' | 'older'>, held: number) {
  const [lifted, setLifted] = useState<string[]>([])
  const limit = s.mode === 'entries' ? s.limit : undefined
  // Each loaded turn in order: where it starts and how many of its rows are held.
  const groups: { group: string; start: number; loaded: number }[] = []
  if (limit !== undefined) for (const [index, item] of s.items.entries()) {
    const group = groupKeyOf(item), last = groups[groups.length - 1]
    if (last && last.group === group) last.loaded++
    else groups.push({ group, start: index, loaded: 1 })
  }
  const first = groups[0]
  const firstTurn = first !== undefined && s.turn?.group_id === first.group && !lifted.includes(first.group) ? first : undefined
  // Of the turns over the limit, the newest: its rows hidden behind the card
  // reach the furthest down, so no turn over the limit stands in front of it.
  const over = limit !== undefined ? groups.filter(g => g.loaded >= limit && !lifted.includes(g.group)).at(-1) : undefined
  const group = over?.group ?? firstTurn?.group
  const behind = over !== undefined && limit !== undefined ? Math.max(0, Math.min(over.start + over.loaded - limit, held)) : 0
  const reached = over !== undefined && ((s.turn?.entries_before ?? 0) > 0 || behind > 0)
  const remaining = limit !== undefined && firstTurn !== undefined && firstTurn.loaded < limit ? Math.min(ENTRY_PAGE, limit - firstTurn.loaded) : undefined
  // The rows behind the card are all of the turn when it is the first loaded.
  const ofTurn = over !== undefined && over.start === 0
  const lift = useCallback(() => { if (group) setLifted(list => [...list, group]) }, [group])
  return { reached, behind, remaining, group, ofTurn, lift }
}

export default function SessionView(props: Props) {
  return <SelectedSession key={props.id} {...props} />
}

function SelectedSession({ id, work, summary, awaitSummary = false, tail = TAIL, prefetch = PREFETCH_PAGES, timing, onRemoved }: Props) {
  const client = useClient()
  const scope = useSessionScope()
  // Closed until asked for (redesign SPEC §4.3): the transcript has the width.
  const [detailsOpen, setDetailsOpen] = useState(false)
  const [detailsTab, setDetailsTab] = useState<SessionDetailsTab>('Family')
  const detailsTrigger = useRef<HTMLButtonElement>(null)
  const detailsReturn = useRef<HTMLButtonElement>(null)
  const [settingsFocus, setSettingsFocus] = useState(0)
  const [usageFocus, setUsageFocus] = useState(0)
  const openUsage = useCallback((trigger: HTMLButtonElement) => {
    detailsReturn.current = trigger; setDetailsTab('Usage'); setDetailsOpen(true); setUsageFocus(n => n + 1)
  }, [])
  const toggleDetails = useCallback(() => { detailsReturn.current = detailsTrigger.current; setDetailsOpen(open => !open) }, [])
  const openFamily = useCallback(() => { detailsReturn.current = detailsTrigger.current; setDetailsTab('Family'); setDetailsOpen(true) }, [])
  const openSettings = useCallback((trigger: HTMLButtonElement) => {
    detailsReturn.current = trigger; setDetailsTab('Details'); setDetailsOpen(true); setSettingsFocus(n => n + 1)
  }, [])
  const closeDetails = useCallback(() => { setDetailsOpen(false); (detailsReturn.current ?? detailsTrigger.current)?.focus() }, [])
  const [familyRefresh, setFamilyRefresh] = useState(0)
  const [taking, setTaking] = useState(false)
  const [takeError, setTakeError] = useState<string | null>(null)
  const [selectedQuestion, setSelectedQuestion] = useState<string | null>(null)
  const [jumpPending, setJumpPending] = useState<string | null>(null)
  const [answerNotice, setAnswerNotice] = useState<string | null>(null)
  const s = useSessionItems(id, timing)
  const configuration = useSessionConfig(id, s.setCatalog)
  const [familyRead, setFamilyRead] = useState<{ id: string; page: FamilyPage } | null>(null)
  const onFamilyPage = useCallback((page: FamilyPage) => setFamilyRead({ id, page }), [id])
  const family = familyRead?.id === id && (!summary || (summary.hat_id === familyRead.page.summary.hat_id && summary.family?.revision === familyRead.page.summary.family?.revision)) ? familyRead.page : null
  const mcp = useMcpDelivery(id, summary?.lifecycle, Math.max(0, s.loads - 1), s.catalogChanges, (summary ?? family?.summary)?.hat_id)
  const unseen = (summary ?? family?.summary)?.unseen
  const info = useHeaderInfo(id, summary ?? family?.summary, awaitSummary, mcp.detail)
  const usage = useSessionUsage(id)
  const [compactBusy, setCompactBusy] = useState(false)
  const [compactError, setCompactError] = useState<string | null>(null)
  const compactBaseline = useRef<string | undefined>(undefined)
  const compactKey = useRef<string | undefined>(undefined)
  useEffect(() => {
    if (compactBusy && usage.data?.last_turn?.turn_id !== compactBaseline.current) setCompactBusy(false)
  }, [compactBusy, usage.data?.last_turn?.turn_id])
  const compact = async () => {
    if (compactBusy) return
    compactBaseline.current = usage.data?.last_turn?.turn_id
    compactKey.current ??= crypto.randomUUID()
    setCompactBusy(true); setCompactError(null)
    try {
      await prompt(client, id, [{ type: 'text', text: '/compact' }], compactKey.current)
      compactKey.current = undefined
      await usage.refresh()
    } catch (error) { setCompactBusy(false); setCompactError(messageOf(error)) }
  }
  const { read: acknowledgeResult } = useReadResult(id, info?.review)
  const { search } = useLocation()
  useEffect(() => { if (new URLSearchParams(search).get('family') === '1') openFamily() }, [search, openFamily])
  const requested = new URLSearchParams(search).get('pending')
  const legacy = mcp.detail?.pending?.find(p => p.state === 'open' && !p.answered)?.pending_id
  const targetQuestion = requested || legacy
  const focusTarget = useRef<string | null>(null)
  const questionRegion = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!s.loading && !s.removed && targetQuestion) void s.loadQuestion(targetQuestion)
  }, [id, targetQuestion, s.loading, s.removed, s.loads, s.loadQuestion])
  useEffect(() => {
    if (!targetQuestion || focusTarget.current === `${id}:${targetQuestion}`) return
    const card = [...(questionRegion.current?.querySelectorAll<HTMLElement>('[data-pending-id]') ?? [])].find(el => el.dataset.pendingId === targetQuestion)
    if (!card) return
    focusTarget.current = `${id}:${targetQuestion}`
    if (document.activeElement === document.body || document.activeElement === null) {
      if (!card.hasAttribute('tabindex')) card.tabIndex = -1
      card.scrollIntoView?.({ block: 'nearest' }); card.focus({ preventScroll: true })
    }
  }, [id, targetQuestion, s.items, s.pinned])
  const win = useTailWindow(s.items, s.loads, tail, targetQuestion)
  const turnEnds = useTurnEnds(id, win.visible, info?.activity, s.loads)
  const limit = useHistoryLimit(s, win.held)
  // The pages after the first, in the background: by entries, while there
  // is something older, nothing failed and the hat's limit is not reached
  // (each page asks for what is left to it); a jump ends them.
  useHistoryPrefetch({
    ready: !s.loading && !s.removed && s.mode === 'entries' && s.older && !s.olderError && !limit.reached,
    cancel: s.jump !== null,
    loads: s.loads,
    pages: prefetch,
    entries: limit.remaining,
    load: s.prefetchOlder,
  })
  // The page by entries came while the session is read by turns: switch
  // once the first shown row stays (nothing moves), at once with none.
  const firstShown = win.visible[0]?.id
  useEffect(() => { if (s.ready) s.switchTo(firstShown) }, [s.ready, firstShown, s.switchTo])
  // The row at the top of the view (the Scroller tells), and the turn it
  // is in: its start message, when out of view, goes in the strip.
  const [topId, setTopId] = useState<string | null>(null)
  const now = useNow(60_000)
  const strip = useMemo(() => {
    const at = topId === null ? -1 : s.items.findIndex(item => item.id === topId)
    if (at < 0) return null
    const group = groupKeyOf(s.items[at])
    let start: Item | undefined
    for (let i = at; i >= 0 && groupKeyOf(s.items[i]) === group; i--) if (s.items[i].kind === 'user_turn') start = s.items[i]
    // The start is in view (the top row itself) or a later row: no strip.
    if (start && s.items.indexOf(start) >= at) return null
    const turn = s.turn?.group_id === group ? s.turn : undefined
    if (!start && !(turn && (turn.entries_before ?? 0) > 0)) return null
    const ended = turnEnds.get(group) ?? (info && info.lifecycle !== 'active' ? info.last_event_at : undefined)
    const made = stripOf(start, turn, ended)
    return made ? { ...made, start, turn } : null
  }, [topId, s.items, s.turn, turnEnds, info])
  // A jump to an item: load what lies between when it is not held, then
  // show it, and scroll to it once it is rendered.
  const [scrollTarget, setScrollTarget] = useState<string | null>(null)
  const [jumpTarget, setJumpTarget] = useState<string | null>(null)
  const jumpTo = useCallback(async (itemId: string | undefined, entry?: number) => {
    let id = itemId !== undefined && s.items.some(item => item.id === itemId) ? itemId : undefined
    if (id === undefined && entry !== undefined) id = (await s.loadUntil(entry))?.id
    if (id !== undefined) setJumpTarget(id)
  }, [s])
  // Once the item is held (this render's items and window, not the ones
  // the jump started from), show it and scroll to it.
  useEffect(() => {
    if (!jumpTarget || !s.items.some(item => item.id === jumpTarget)) return
    win.revealTo(jumpTarget)
    setScrollTarget(jumpTarget)
    setJumpTarget(null)
  }, [jumpTarget, s.items, win])
  const scrolled = useCallback(() => setScrollTarget(null), [])
  // Back at the end with a window grown by a jump or a long way up: the
  // window goes back to the tail (the rows stay held), unless a jump's
  // row is still on its way.
  const backAtEnd = useCallback(() => { if (!scrollTarget && !jumpTarget) win.collapse() }, [scrollTarget, jumpTarget, win])
  const loadEarlier = useCallback(() => {
    if (win.reveal(limit.behind)) return
    if (limit.reached || s.olderError || s.loadingOlder || s.jump) return
    if (s.older) void s.loadOlder(limit.remaining)
  }, [win, limit.behind, limit.reached, limit.remaining, s])
  const retryEarlier = useCallback(() => { void s.retryOlder(limit.remaining) }, [limit.remaining, s])
  // "Load them anyway": the limit lifted for this turn, and the first
  // page of them at once (the rows behind the card first).
  const loadAnyway = useCallback(() => {
    limit.lift()
    if (win.reveal(0)) return
    if (s.olderError || s.loadingOlder || s.jump) return
    if (s.older) void s.loadOlder()
  }, [win, limit, s])
  const openPending = legacy ?? selectedQuestion ?? [...s.pinned, ...s.items].filter(item => item.kind === 'question').find(item => item.state === 'open' && !item.answered)?.pending_id
  useLayoutEffect(() => {
    if (!jumpPending) return
    const card = [...(questionRegion.current?.querySelectorAll<HTMLElement>('[data-pending-id]') ?? [])].find(el => el.dataset.pendingId === jumpPending)
    if (!card) return
    card.tabIndex = -1
    card.scrollIntoView?.({ block: 'center' }); card.focus({ preventScroll: true })
    setJumpPending(null)
  }, [jumpPending, win.visible, s.pinned])
  const narrow = useMediaQuery('(max-width: 767px)')
  useLayoutEffect(() => {
    if (!selectedQuestion) return
    // A resync or removal may unmount the selected card without its live →
    // stale effect. Reconcile against both rendered transcript regions, using
    // the card's canonical actionable state (including local answer outcomes).
    const cards = questionRegion.current?.querySelectorAll<HTMLElement>('.ask:not(.stale)') ?? []
    if (![...cards].some(card => card.dataset.pendingId === selectedQuestion)) setSelectedQuestion(null)
  }, [selectedQuestion, win.visible, s.pinned, s.loading])
  useLayoutEffect(() => {
    if (!narrow || !selectedQuestion) return
    // Run after the transcript's tail pin and browser focus scrolling settle.
    // Measure the card itself: its bottom action region sits outside the card.
    const frame = requestAnimationFrame(() => {
      const card = [...(questionRegion.current?.querySelectorAll<HTMLElement>('[data-pending-id]') ?? [])].find(el => el.dataset.pendingId === selectedQuestion)
      const scroll = card?.closest<HTMLElement>('.transcript')
      if (card && scroll) scroll.scrollTop += card.getBoundingClientRect().top - scroll.getBoundingClientRect().top - 16
    })
    return () => cancelAnimationFrame(frame)
  }, [narrow, selectedQuestion, s.loads])
  const hostItems = useList('hosts', true)
  const hosts = useMemo(() => namesOf(hostItems, 'host_id'), [hostItems])
  const hatItems = useList('hats', scope === null)
  const hats = useMemo(() => scope?.hats ? new Map(scope.hats.map(h => [h.id, h.name])) : namesOf(hatItems, 'id'), [scope?.hats, hatItems])
  const actualHat = (scope?.hats ?? (Array.isArray(hatItems) ? hatItems as HatItem[] : [])).find(h => h.id === info?.hat_id)
  const reportedSource = mcp.detail?.mcp_source_policy
  const selectedSource = sourcePolicyFor(actualHat, info?.agent ?? '')
  // Revisions are local to a hat/ACP pair. A detail read from the previous hat cannot
  // override the current hat, regardless of their revision numbers. Within one
  // hat, retain the newer source setting when a stale GET/list arrives.
  const sourcePolicy = reportedSource && actualHat && (mcp.detail?.hat_id !== actualHat.id || selectedSource.revision > reportedSource.revision)
    ? { ...reportedSource, ...selectedSource }
    : reportedSource
  const accent = useAccentStyle(actualHat?.colour)
  useEffect(() => {
    if (!actualHat) return
    saveTheme(themeOf(actualHat.colour))
    return () => { if (scope?.hats) saveTheme(themeOf(scope.hats.find(h => h.id === scope.hat)?.colour)) }
  }, [actualHat?.id, actualHat?.colour, scope?.hats, scope?.hat])
  const artifactVersions = useMemo(() => { const versions = new Map<string, number>(); for (const item of s.items) if (item.kind === 'artifact') versions.set(item.artifact.artifact_id, Math.max(versions.get(item.artifact.artifact_id) ?? 0, item.artifact.revision)); return versions }, [s.items])
  const plan = useMemo(() => latestPlan(s.items), [s.items])
  const startNotice = useStartNotice(id)
  const answers = useAnswering(id, info, s.items, s.loading, s.loads, connectedOf(hostItems, info?.host_id), s.mergeQuestion, s.pinned)
  const announcement = useAnnouncement(answers)
  const hostAway = useHostAway(answers)

  // The composer's handle: the item seams reach the draft through it, and
  // stay the same functions for as long as the view is shown.
  const composer = useRef<ComposerHandle>(null)
  const focusNew = useRef(new URLSearchParams(search).get('focus') === 'prompt')
  useEffect(() => {
    if (!focusNew.current || s.loading || s.removed || !info || !composer.current) return
    focusNew.current = false
    composer.current.focus()
    const query = new URLSearchParams(location.search)
    query.delete('focus')
    navigate(location.pathname + (query.size ? `?${query}` : ''), { replace: true })
  }, [s.loading, s.removed, info])
  const focusComposer = useCallback(() => {
    setSelectedQuestion(null)
    setTimeout(() => composer.current?.focus(), 0)
  }, [])
  const openProject = useCallback(() => {
    if (info) navigate(`/new?host=${encodeURIComponent(info.host_id)}&cwd=${encodeURIComponent(info.cwd)}`)
  }, [info])
  const [renaming, setRenaming] = useState(false)
  const beginRename = useCallback(() => setRenaming(true), [])
  const finishRename = useCallback(() => setRenaming(false), [])
  useRegisterAction('rename-session', { label: 'Rename session', enabled: !s.removed && !!info, run: beginRename })
  useRegisterAction('toggle-details', { label: 'Toggle session details', enabled: !s.removed, run: toggleDetails })
  useRegisterAction('focus-composer', { label: 'Focus composer', enabled: !s.removed, run: focusComposer })
  useRegisterAction('new-session', { label: 'New session in this project', enabled: !s.removed && !!info, run: openProject })
  useRegisterContext({ sessionId: s.removed ? undefined : id, hostId: s.removed ? undefined : info?.host_id, cwd: s.removed ? undefined : info?.cwd, hatId: s.removed ? undefined : info?.hat_id })
  const takeover = async () => {
    if (taking) return
    setTaking(true); setTakeError(null)
    try { await takeOver(client, id); setFamilyRefresh(n => n + 1) }
    catch { setTakeError('This session could not be taken over. Try again.') }
    finally { setTaking(false) }
  }
  const onSendAgain = useCallback((item: Extract<Item, { kind: 'marker' }>) => {
    if (item.about_turn) {
      focusComposer()
      void composer.current?.refill(item.about_turn)
    }
  }, [focusComposer])
  const onAnswerAsMessage = useCallback(
    (question: string) => { focusComposer(); composer.current?.prefill(answerAsMessage(question), ANSWER_LABEL) },
    [focusComposer],
  )
  const composerEmpty = useCallback(() => composer.current?.isEmpty() ?? true, [])
  // The view's one resume: the footer's Resume and the composer's "Resume
  // and send" both go through it.
  const onResume = useCallback(async (protocol?: ProtocolPreference) => {
    const answer = await resume(client, id, protocol)
    mcp.refresh()
    return answer
  }, [client, id, mcp.refresh])

  // How the session went: deleted from here (with the delete's answer),
  // found deleted elsewhere (with what the server still knows), or an
  // address no session has. The answer may come after the stream's
  // `session_removed`.
  const [gone, setGone] = useState<{ own: true; result?: DeleteResult } | { own: false; leftovers?: SessionLeftovers } | { own: false; unknown: true } | null>(null)
  const { markRemoved } = s
  const onDeleted = useCallback(
    (result: DeleteResult | undefined) => {
      setGone({ own: true, result })
      markRemoved()
    },
    [markRemoved],
  )
  const back = useRef<HTMLAnchorElement>(null)
  const capabilities = capabilitiesOf(hostItems, info?.host_id)
  const nextQuestion = useCallback(() => {
    const cards = [...(questionRegion.current?.querySelectorAll<HTMLElement>('.ask:not(.stale)') ?? [])]
    const at = cards.findIndex(card => card.dataset.pendingId === selectedQuestion)
    const next = cards[at + 1] ?? cards[0]
    next?.scrollIntoView?.({ block: 'center' }); next?.focus({ preventScroll: true })
  }, [selectedQuestion])
  const presentation = useMemo(() => narrow ? { selected: selectedQuestion, select: setSelectedQuestion, acknowledge: setAnswerNotice, next: nextQuestion, writePrompt: focusComposer } : null, [narrow, selectedQuestion, nextQuestion, focusComposer])

  const lastTurnItem = useMemo(() => [...s.items].reverse().find(item => item.kind === 'user_turn'
    || (item.kind === 'marker' && item.marker.startsWith('turn_'))), [s.items])
  const failedEvent = lastTurnItem?.kind === 'marker' && lastTurnItem.marker === 'turn_failed'
    && !lastTurnItem.reason && (info?.lifecycle === 'parked' || (info?.lifecycle === 'active' && info.activity === 'idle'))
    && !s.queue.some(item => item.state !== 'failed') ? lastTurnItem.version : undefined
  const continuation = useMemo(() => failedEvent === undefined ? undefined : {
    eventId: failedEvent,
    async schedule(at: number) {
      try { await continueAt(client, id, failedEvent, at) }
      finally { await s.refreshQueue() }
    },
  }, [failedEvent, client, id, s.refreshQueue])

  const env: ItemEnv = useMemo(
    () => ({
      sessionId: id,
      agent: agentLabel(info?.agent),
      hatName: (hat: string) => hats.get(hat),
      answers,
      familyQuestions: family?.questions,
      continuation,
      onSendAgain,
      onAnswerAsMessage,
      composerEmpty,
    }),
    [id, info?.agent, hats, answers, family?.questions, continuation, onSendAgain, onAnswerAsMessage, composerEmpty],
  )
  // What stands above the oldest row shown. The limit card and the error
  // show only once the rows held above the window (down to those behind
  // the card) are revealed: the way up is the same button till then.
  const headHeld = win.held > limit.behind
  const head: HistoryHeadState = s.loading ? { kind: 'none' }
    : s.jump ? { kind: 'jump', jump: s.jump }
    : limit.reached && !headHeld ? { kind: 'limit', card: { limit: s.limit ?? 0, hidden: (s.turn?.entries_before ?? 0) + limit.behind, hatName: actualHat?.name ?? (info?.hat_id ? hats.get(info.hat_id) : undefined) ?? 'this hat', hatId: info?.hat_id, ofTurn: limit.ofTurn, running: !!limit.group && groupKeyOf(s.items[s.items.length - 1]) === limit.group && !(s.turn?.group_id === limit.group && s.turn.ended_at) && !turnEnds.has(limit.group) && info?.lifecycle === 'active' && info.activity !== 'idle', onLoadAnyway: loadAnyway } }
    : s.olderError && !headHeld ? { kind: 'error' }
    : headHeld || s.older ? { kind: 'older', loading: s.loadingOlder }
    : s.items.length > 0 ? { kind: 'start', startedAt: s.items[0].ts }
    : { kind: 'none' }

  // A gone session's images can never be sent: drop them, and the session
  // leaves the list. Its draft is kept: "What is left" shows it.
  useEffect(() => {
    if (!s.removed) return
    forgetAttachments(id)
    onRemoved?.(id)
  }, [id, s.removed, onRemoved])
  // Found gone, not deleted from here: a tombstone (410) has leftovers to
  // list; anything else is an address no session has.
  useEffect(() => {
    if (!s.removed || gone !== null) return
    let live = true
    sessionDetail(client, id).then(
      () => { if (live) setGone({ own: false, unknown: true }) },
      (err: unknown) => {
        if (!live) return
        if (err instanceof ApiFailure && err.status === 410) {
          sessionLeftovers(client, id).then(
            leftovers => { if (live) setGone({ own: false, leftovers }) },
            () => { if (live) setGone({ own: false }) },
          )
        } else setGone({ own: false, unknown: true })
      },
    )
    return () => { live = false }
  }, [client, id, s.removed, gone])
  // The header's last word on the session, kept for the gone page.
  const lastInfo = useRef<HeaderInfo | undefined>(undefined)
  if (info) lastInfo.current = info
  const known = info ?? lastInfo.current
  const left = useMemo(() => !s.removed || gone === null || 'unknown' in gone ? [] : leftoversOf({
    agent: known?.agent,
    hostId: known?.host_id,
    hostName: hostId => (hostId && hosts.get(hostId)) || hostId || 'its host',
    hostConnected: hostId => connectedOf(hostItems, hostId),
    result: gone.own ? gone.result : undefined,
    leftovers: gone.own ? undefined : gone.leftovers,
    draft: loadDraft(id),
  }), [s.removed, gone, known?.agent, known?.host_id, hosts, hostItems, id])
  // Deleted from here with nothing left: back to the list, with a toast.
  const toasted = useRef(false)
  useEffect(() => {
    if (!s.removed || !gone?.own || left.length > 0 || toasted.current) return
    toasted.current = true
    showToast(`${titleOf(known, id)} was deleted.`)
    navigate('/sessions')
    requestAnimationFrame(() => document.querySelector<HTMLElement>('.phone-head h1[tabindex]')?.focus())
  }, [s.removed, gone, left, known, id])

  // For "Use <agent> instead" on a failed session: what it was asked, as the
  // draft of the new start. The unsent draft, else the session's first
  // message: the first loaded when the store holds the session's start,
  // read from the transcript's first entries when it does not (a session
  // that failed long after it began); else the first message queued.
  const failed = info?.lifecycle === 'failed'
  const holdsStart = !s.loading && !s.older
  const unsent = failed ? loadDraft(id) : ''
  const needsRead = failed && unsent === '' && !holdsStart
  const first = useFirstMessage(client, id, needsRead && !s.loading)
  const firstMessageState: FirstMessageState = !needsRead ? 'ready' : s.loading ? 'reading' : first.state
  const firstMessage = !failed || firstMessageState === 'failed' ? '' : unsent
    || (holdsStart ? textOf(s.items.find(item => item.kind === 'user_turn')?.content) : first.text)
    || textOf(s.queue[0]?.content)

  if (s.removed) {
    if (gone === null || (gone.own && left.length === 0)) return <div className="session" />
    return (
      <div className="session hn-accent-scope" style={accent}>
        {'unknown' in gone
          ? <GoneLink id={id} focusRef={back} />
          : <GoneLeft title={titleOf(known, id)} left={left} newHref={known ? newSessionHref(known.host_id, known.cwd) : undefined} focusRef={back} />}
      </div>
    )
  }

  const sessionFooter = info && <SessionFooter key={info.lifecycle} info={info} hostName={hosts.get(info.host_id)} hostAway={hostAway} scheduled={s.queue.some(item => item.state === 'queued' && !!item.reason)} queuedCount={s.queue.filter(item => item.state === 'queued').length}
    otherAgents={info.lifecycle === 'failed' ? otherAgentsOf(hostOf(hostItems, info.host_id), info.agent) : []} firstMessage={firstMessage} firstMessageState={firstMessageState} onResume={onResume} />

  return (
    <QuestionPresentationContext.Provider value={presentation}>
    <ArtifactVersions.Provider value={artifactVersions}>
    <div className={'session hn-accent-scope' + (narrow && selectedQuestion ? ' has-question-actions' : '')} style={accent} ref={questionRegion}>
      <SessionHeader
        renaming={renaming}
        onRename={info && !s.removed ? beginRename : undefined}
        finishRename={finishRename}
        id={id}
        info={info}
        hostName={info ? hosts.get(info.host_id) : undefined}
        plan={plan}
        narrow={narrow}
        hatName={actualHat?.name}
        hostConnected={connectedOf(hostItems, info?.host_id)}
        delivery={mcp.detail?.mcp_delivery}
        nextTurn={s.scheduled[0]?.at}
        detailsOpen={detailsOpen}
        toggleDetails={toggleDetails}
        openFamily={openFamily}
        detailsTrigger={detailsTrigger}
        menu={
          <SessionMenu
            queuedCount={s.queue.filter(item => item.state !== 'delivering').length}
            sidebarPinned={info ? info.sidebar_pinned ?? false : undefined}
            onRename={info && !s.removed ? beginRename : undefined}
            id={id}
            lifecycle={info?.lifecycle}
            family={info?.family}
            canPark={capabilities?.includes('park') ?? false}
            supportsIdleHold={capabilities?.includes('idle_hold')}
            hostConnected={connectedOf(hostItems, info?.host_id)}
            onDeleted={onDeleted}
            focusAfterDelete={() => back.current}
          />
        }
      />
      {info?.family?.parent && family?.routing === 'active' && <div className="parent-banner" role="region" aria-label="Parent-driven session"><p>Driven by <Link to={`/sessions/${encodeURIComponent(info.family.parent.session_id)}`}><SessionName session={info.family.parent} fallback="parent session" /></Link>. Answers go to this child. A prompt from you takes over this session.</p><button type="button" className="btn btn-ghost btn-sm" disabled={taking} onClick={() => void takeover()}>{taking ? 'Taking over…' : 'Take over'}</button>{takeError && <p role="alert">{takeError}</p>}</div>}
      <div className="session-workspace">
      <div className="session-conversation">
      {answerNotice && <p className="answer-acknowledgement" role="status">{answerNotice}<button type="button" aria-label="Dismiss answer notice" onClick={() => setAnswerNotice(null)}>×</button></p>}
      {mcp.error && <p className="form-error"><Text>{mcp.error}</Text></p>}
      <div className="stream-state" role="status">
        {s.stream === 'reconnecting' ? 'Reconnecting…' : s.resynced ? 'Resynced' : ''}
      </div>
      {/* One region for the view: a question that opened without taking the
          focus is said here, politely, never one from the first page. */}
      <p className="sr-only" role="status" aria-live="polite">
        {announcement}
      </p>
      {s.error && (
        <p className="form-error session-error">
          <bdi>{s.error}</bdi>
        </p>
      )}
      {s.questionError && <p className="form-error" role="status">{s.questionError}</p>}
      <Scroller
        items={win.visible}
        top={strip && <TurnStrip strip={strip} now={now} onJump={() => void jumpTo(strip.start?.id, strip.start ? undefined : strip.turn?.entry)} />}
        loads={s.loads}
        autoLoad={head.kind === 'older' && !s.loadingOlder}
        loadEarlier={loadEarlier}
        onTop={setTopId}
        onEnd={backAtEnd}
        head={<HistoryHead state={head} onLoadOlder={loadEarlier} onRetry={retryEarlier} onStopJump={s.cancelJump} />}
        scrollTo={scrollTarget}
        onScrolled={scrolled}
      >
        {s.loading ? <p className="transcript-empty">Loading…</p> : <>
          {s.pinned.length > 0 && <div className="pinned-questions" aria-label="Earlier questions">
            {s.pinned.map(item => <div key={item.id} className="pinned-question">
              <Transcript items={[item]} env={env} />
              {item.entry !== undefined && s.mode === 'entries' && <button type="button" className="btn btn-ghost btn-sm pinned-show" onClick={() => void jumpTo(item.id, item.entry)}>Show in the transcript</button>}
            </div>)}
          </div>}
          <Transcript items={win.visible} env={env} review={info?.review} turnEnds={turnEnds} waiting={info?.lifecycle === 'active' && info.activity === 'idle' && !info.question_waits && !info.family?.child_counts.active} />
          {unseen && <UnseenObserver id={id} eventId={unseen.event_id} revision={s.revision} />}
        </>}
      </Scroller>
      {startNotice && (
        <p className="start-notice" role="status">
          {startNotice}
        </p>
      )}
      {work && info?.hat_id && <WorkConfigProposals key={info.hat_id} sessionId={id} hatId={info.hat_id} hatName={actualHat?.name ?? info.hat_id} />}
      {sessionFooter}
      <ScheduledTurns key={`scheduled-${id}`} sessionId={id} turns={s.scheduled} changed={s.refreshScheduled}
        state={{ lifecycle: info?.lifecycle, activity: info?.activity, hostAway, hostName: info ? hosts.get(info.host_id) : undefined, queued: s.queue.some(item => item.state === 'queued' || item.state === 'delivering') }} />
      <Composer
        placeholder={info?.lifecycle === 'parked' ? 'Write to continue' : hostAway && info?.lifecycle === 'active' ? `Write now, it is sent when ${hosts.get(info.host_id) ?? 'the host'} is back` : openPending ? 'Or write what to do instead' : s.scheduled.length > 0 ? `Write to the agent. The scheduled ${s.scheduled.length === 1 ? 'turn stays' : 'turns stay'}.` : undefined}
        usageMeter={<UsageMeter context={usage.data?.context} away={hostAway || !!info?.presumed_parked || connectedOf(hostItems, info?.host_id) === false} onClick={openUsage} />}
        onSent={info?.review ? () => void acknowledgeResult() : undefined}
        handle={composer}
        sessionId={id}
        session={info ? { activity: info.activity, lifecycle: info.lifecycle } : null}
        capabilities={capabilities}
        queue={s.queue}
        onQueueChange={s.refreshQueue}
        catalog={s.catalog}
        configuration={configuration}
        onSettings={openSettings}
        settingsExpanded={detailsOpen && detailsTab === 'Details'}
        onResume={onResume}
        onJumpToQuestion={openPending ? () => {
          setJumpPending(openPending)
          navigate(`/sessions/${encodeURIComponent(id)}?pending=${encodeURIComponent(openPending)}`)
          void s.loadQuestion(openPending)
        } : undefined}
      />
      </div>
      <SessionDetails files={<SessionFiles key={id} sessionId={id} active={detailsOpen} />} usageFocus={usageFocus} usage={<>
        {compactError && <p className="error" role="alert">{compactError}</p>}
        <UsagePanel state={usage} away={hostAway || !!info?.presumed_parked || connectedOf(hostItems, info?.host_id) === false}
          compact={commands(s.catalog).some(c => c.name === 'compact')} compacting={compactBusy}
          onCompact={info?.lifecycle === 'active' && info.activity === 'idle' && !info.question_waits && !configuration.pending && !configuration.error && s.queue.length === 0 ? () => void compact() : undefined} />
      </>} open={detailsOpen} tab={detailsTab} onTab={setDetailsTab} onClose={closeDetails} trigger={detailsReturn} settingsFocus={settingsFocus} configuration={configuration} catalog={s.catalog} info={info} agentSessionId={mcp.detail?.agent_session_id} hostName={info ? hosts.get(info.host_id) : undefined} hatName={actualHat?.name} plan={plan} delivery={mcp.detail?.mcp_delivery} hookSets={mcp.detail?.hook_sets} sourcePolicy={sourcePolicy}>
        <FamilyPanel key={id} id={id} summary={summary} hosts={hosts} resync={Math.max(0, s.loads - 1) + familyRefresh} onPage={onFamilyPage} />
      </SessionDetails>
      </div>
    </div>
    </ArtifactVersions.Provider>
    </QuestionPresentationContext.Provider>
  )
}

interface ScrollerProps {
  /** The rows rendered. */
  items: Item[]
  /** The item store's first pages taken: a new one (a resync) goes to the end. */
  loads: number
  /** Scrolling towards the top may load more (nothing failed, nothing is
   *  loading, no limit reached). */
  autoLoad: boolean
  loadEarlier: () => void
  /** The row at the top of the view changed: its item's id, or none. */
  onTop?: (id: string | null) => void
  /** The reader came back to the end (by scrolling, or by the pill). */
  onEnd?: () => void
  /** What stands above the oldest row (`HistoryHead`). */
  head?: React.ReactNode
  /** What lies over the top of the view (the turn's strip). Over it, not
   *  above it, on purpose: above the transcript, its coming and going
   *  changed the view's height, so the row at the top, so the strip, for
   *  ever. Over it, the view's padding grows instead, which the end pin
   *  and the anchor absorb, and at the very top nothing is under it. */
  top?: React.ReactNode
  /** A row to put at the top of the view and focus, once rendered (a jump). */
  scrollTo?: string | null
  /** The jump's row was shown. */
  onScrolled?: () => void
  children: React.ReactNode
}

/** The row holding the item `id`: its own, or the run of tool calls it is in. */
export function rowOf(root: ParentNode | null, id: string): HTMLElement | null {
  if (!root) return null
  for (const row of root.querySelectorAll<HTMLElement>('.entry[data-item-id]')) {
    if (row.dataset.itemId === id || row.dataset.items?.split(' ').includes(id)) return row
  }
  return null
}

/** The first row whose bottom is below the top edge of `el`: the anchor
 *  the reader's place is kept by. Rows are in order: a binary search over
 *  their boxes. None when nothing is laid out (jsdom). */
function topRow(el: HTMLElement): { row: HTMLElement; top: number } | null {
  const rows = el.querySelectorAll<HTMLElement>('.entry[data-item-id]')
  if (rows.length === 0) return null
  const edge = el.getBoundingClientRect().top
  let lo = 0, hi = rows.length - 1
  while (lo < hi) {
    const mid = (lo + hi) >> 1
    if (rows[mid].getBoundingClientRect().bottom > edge) hi = mid
    else lo = mid + 1
  }
  const box = rows[lo].getBoundingClientRect()
  if (box.height === 0 && box.top === 0) return null
  return { row: rows[lo], top: box.top - edge }
}

/** The transcript's scrolling box: opens at the end, follows the end while
 *  the reader is there, and keeps the reader's place when what is above the
 *  view changes: rows going in (held rows revealed, older entries loaded),
 *  the head changing shape, a group opened, an image that finished loading.
 *  The row at the top of the view is the anchor: after each render, and
 *  after each change of the content's size, the scroll position moves by
 *  as much as the anchor did. Where nothing is laid out (jsdom), the
 *  content's height stands in for rows going in above. The browser's own
 *  anchoring is off (`overflow-anchor: none`): it would move twice.
 *
 *  The end and the anchor are taken from scroll events, which the browser
 *  sends a frame after the position changed. A scroll by script (a card
 *  scrolled into view, a field focused) and a render in the same frame
 *  would so be judged by the place before it, and undone: the end pinned
 *  again, or the anchor put back. So a position that moved since it was
 *  last taken is taken anew first, and the anchor is kept relative to
 *  that move. */
function Scroller({ items, loads, autoLoad, loadEarlier, onTop, onEnd, head, top, scrollTo, onScrolled, children }: ScrollerProps) {
  const ref = useRef<HTMLDivElement>(null)
  const inner = useRef<HTMLDivElement>(null)
  const atEnd = useRef(true)
  const before = useRef<{ first?: string; last?: string; count: number; height: number; loads: number }>({ count: 0, height: 0, loads })
  const anchor = useRef<{ id: string; top: number } | null>(null)
  /** The scroll position and the content's height the end and the anchor
   *  were taken at. */
  const taken = useRef({ top: 0, height: 0 })
  const topReported = useRef<string | null>(null)
  const [fresh, setFresh] = useState(0)

  /** Remember the anchor: the row at the top of the view, and where it is. */
  const remember = useCallback(() => {
    const el = ref.current
    if (!el) return
    const top = topRow(el)
    anchor.current = top ? { id: top.row.dataset.itemId!, top: top.top } : null
    taken.current = { top: el.scrollTop, height: el.scrollHeight }
    const id = top?.row.dataset.itemId ?? null
    if (id !== topReported.current) { topReported.current = id; onTop?.(id) }
  }, [onTop])

  /** Put the anchor back where it was, less what the view scrolled by
   *  since it was taken (a scroll not yet told); `true` when it could be. */
  const restore = useCallback((): boolean => {
    const el = ref.current
    const a = anchor.current
    if (!el || !a) return false
    const row = rowOf(el, a.id)
    if (!row) return false
    const box = row.getBoundingClientRect()
    if (box.height === 0 && box.top === 0) return false
    const delta = box.top - el.getBoundingClientRect().top - (a.top - (el.scrollTop - taken.current.top))
    if (delta !== 0) el.scrollTop += delta
    return true
  }, [])

  /** Whether the reader is at the end, from where the view stands now,
   *  against the content `height`; coming back to the end clears the pill
   *  and tells. */
  const track = useCallback((height: number) => {
    const el = ref.current
    if (!el) return
    const wasEnd = atEnd.current
    atEnd.current = el.scrollTop + el.clientHeight >= height - STICK_PX
    if (atEnd.current && !wasEnd) { setFresh(0); onEnd?.() }
  }, [onEnd])

  /** `track` after a render or a change of size, for a scroll not yet
   *  told: against the content's height before it (the new rows are not
   *  where the reader was), or the current one when it shrank. */
  const trackMoved = useCallback(() => {
    const el = ref.current
    if (el && el.scrollTop !== taken.current.top) track(Math.min(el.scrollHeight, taken.current.height))
  }, [track])

  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const first = items[0]?.id
    const last = items[items.length - 1]?.id
    const was = before.current
    // A resync replaced the items: the window went back to the tail.
    if (loads !== was.loads) { atEnd.current = true; setFresh(0) }
    // The view scrolled since the end was taken, and its event is still
    // to come: whether the reader is at the end is read from where the
    // view stands, not from before the scroll.
    else trackMoved()
    if (atEnd.current) el.scrollTop = el.scrollHeight
    else if (!restore()) {
      // Nothing laid out, or the anchor row is gone: rows went in above
      // when the old first row is still here, below the new ones.
      const prepended = loads === was.loads && was.first !== undefined && first !== was.first && items.some((i) => i.id === was.first)
      if (prepended) el.scrollTop += el.scrollHeight - was.height
    }
    // New rows at the end while the reader is elsewhere: the pill counts them.
    if (!atEnd.current && loads === was.loads && last !== was.last && first === was.first && items.length > was.count) setFresh(n => n + items.length - was.count)
    // A jump: the row asked for goes to the top of the view and takes the
    // focus, and becomes the anchor (so a later change of size keeps it,
    // not the end or the row before the jump).
    if (scrollTo) {
      const row = rowOf(el, scrollTo)
      if (row) {
        atEnd.current = false
        // Below the strip over the top, when there is one.
        const over = el.parentElement?.querySelector<HTMLElement>('.turn-strip')?.getBoundingClientRect().height ?? 0
        el.scrollTop += row.getBoundingClientRect().top - el.getBoundingClientRect().top - over
        row.tabIndex = -1
        row.focus({ preventScroll: true })
        onScrolled?.()
      }
    }
    before.current = { first, last, count: items.length, height: el.scrollHeight, loads }
    remember()
  })

  // The content's size changed without a render of this view (an image
  // loaded, a group opened), or the view's own (the composer grew as the
  // operator typed): keep the end, or the anchor.
  useEffect(() => {
    const el = ref.current, box = inner.current
    if (!el || !box || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      trackMoved()
      if (atEnd.current) el.scrollTop = el.scrollHeight
      else restore()
      remember()
    })
    observer.observe(box)
    observer.observe(el)
    return () => observer.disconnect()
  }, [restore, remember, trackMoved])

  const onScroll = () => {
    const el = ref.current
    if (!el) return
    // A scroll event for the position already taken (the end pinned, a jump)
    // says nothing of the reader: the box may have changed shape meanwhile
    // (the composer grew), which the size observer answers for.
    if (el.scrollTop !== taken.current.top) track(el.scrollHeight)
    if (atEnd.current && fresh) setFresh(0)
    remember()
    if (el.scrollTop < Math.max(TOP_PX, el.clientHeight) && autoLoad) loadEarlier()
  }

  const toEnd = () => {
    const el = ref.current
    if (!el) return
    atEnd.current = true
    setFresh(0)
    onEnd?.()
    if (typeof el.scrollTo === 'function') el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
    else el.scrollTop = el.scrollHeight
  }

  return (
    <div className={top ? 'transcript-wrap with-strip' : 'transcript-wrap'}>
      {top}
      <div className="transcript" ref={ref} onScroll={onScroll} tabIndex={-1}>
        <div className="transcript-inner" ref={inner}>
          {head}
          {children}
        </div>
      </div>
      {fresh > 0 && <LatestPill fresh={fresh} onClick={toEnd} />}
    </div>
  )
}

/** The text of a message's blocks, joined; empty when there is none. */
function textOf(content: { type: string; text?: string }[] | undefined): string {
  return (content ?? []).flatMap(block => block.type === 'text' && typeof block.text === 'string' ? [block.text] : []).join('\n').trim()
}

/** The session's first message, read once from the first entries of its
 *  transcript (`?from=1`) when `wanted`: the first prompt among them, or
 *  the first turn's text. `reading` till it is read; `failed` when it
 *  cannot be (no index): no message is carried over then, rather than a
 *  wrong one. */
function useFirstMessage(client: Client, id: string, wanted: boolean): { text: string; state: FirstMessageState } {
  const [first, setFirst] = useState<{ text: string; state: FirstMessageState }>({ text: '', state: 'reading' })
  const asked = useRef(false)
  useEffect(() => {
    if (!wanted || asked.current) return
    asked.current = true
    entryPage(client, id, { entries: ENTRY_PAGE, from: 1 }).then(page => {
      const prompt = page.items.find(item => item.kind === 'user_turn')
      setFirst({ text: prompt ? textOf(prompt.content) : (page.turn?.text ?? ''), state: 'ready' })
    }, () => setFirst({ text: '', state: 'failed' }))
  }, [client, id, wanted])
  return first
}
