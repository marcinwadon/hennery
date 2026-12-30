// Deterministic API fixtures for a long turn (redesign 2026-12 §5.1): a
// session whose transcript is read by entries, with as many entries as a
// check needs, served page by page by cursor, and its hat's page. Shared
// by the captures and the measurement.
import type { BrowserContext, Route } from '@playwright/test'
import type { EntryPage, Item, SessionSummary } from '../src/generated/view'

export const TS = '2026-12-21T05:10:00Z'
export const HAT = { id: 'acme', name: 'Acme', colour: '#295eca', created_at: TS, default_for_new_hosts: true, purging: false, mcp_source_policy: 'legacy', mcp_policy_revision: 0 }
export const HOST = { host_id: 'dev', name: 'dev-box', platform: 'linux-x64', host_version: '0.17.0', capabilities: ['images', 'park', 'idle_hold'], default_hat_id: 'acme', workspace_roots: [], connected: true, created_at: TS, last_seen_at: TS, mcp_delivery: {}, mcp_source_policies: {} }
export const PROMPT = 'Address the review comments on #854 and get CI green. Keep the public API as it is.'

const MESSAGES = [
  'CI is green on Linux and macOS. Windows is still running, 212 of 340 tests passed so far.',
  'The Windows job fails in `parser_tests::unicode_paths`: the path separator is hard-coded. Fixing it.',
  'Rebased on main and pushed. Waiting for the checks.',
  'Two review comments left: the error message wording and the missing changelog line.',
]
const COMMANDS = ['cargo test -p parser', 'git status --short', 'pnpm --dir web typecheck', 'gh pr checks 854', 'git push --force-with-lease']
const TITLES = ['Run the parser tests', 'Check the working tree', 'Typecheck the web app', 'Check the pull request', 'Push the branch']

/** The time of entry `n`, one every twelve seconds from the turn's start. */
export function at(n: number): string {
  return new Date(Date.parse(TS) + n * 12_000).toISOString()
}

/** Entry `n` of the turn `t1`: the prompt at 1, then tool calls and
 *  messages in turn, every fourth message a little longer. With `long`,
 *  every fourth tool call's output runs to about that many characters (a
 *  test's log, a file read), as the measurement wants. */
export function entry(n: number, long = 0): Item {
  const base = { version: n, ts: at(n), turn_id: 't1', entry: n }
  if (n === 1) return { ...base, id: 'prompt', kind: 'user_turn', content: [{ type: 'text', text: PROMPT }] } as Item
  if (n % 2 === 0) {
    const command = COMMANDS[(n / 2) % COMMANDS.length]
    const output = long > 0 && n % 8 === 0 ? Array.from({ length: Math.ceil(long / 64) }, (_, i) => `[${String(i).padStart(4, '0')}] test parser_tests::case_${i} ... ok (${n}) in 0.${String(i % 100).padStart(2, '0')}s`).join('\n') : `ok (${n})`
    return { ...base, id: `call-${n}`, kind: 'tool_call', tool_call_id: `call-${n}`, title: TITLES[(n / 2) % TITLES.length], status: 'completed', tool_kind: 'execute', input: { command }, output } as unknown as Item
  }
  return { ...base, id: `msg-${n}`, kind: 'message', text: MESSAGES[((n - 1) / 2) % MESSAGES.length] } as Item
}

export interface HistoryOptions {
  /** Entries the turn has. */
  entries: number
  /** The hat's limit of entries per turn, when set. */
  limit?: number
  /** Entries per page, whatever the view asks (the view asks for 100 at
   *  a time: a screen with thousands loaded needs fewer round trips). */
  serve?: number
  /** The turn has ended. */
  ended?: boolean
  /** Entries per page the server serves at most (its own cap is 1,000). */
  pageMax?: number
  /** What an older page does: served, held open for ever (the skeleton),
   *  or failed (the error). */
  older?: 'serve' | 'hold' | 'fail'
  /** About how long every fourth tool call's output runs (`entry`). */
  longOutput?: number
}

export interface HistoryFixture {
  summary: SessionSummary
  /** The held stream routes: `release` ends them. */
  release(): Promise<void>
  /** Send items on the stream held open now (one body, then the stream
   *  ends and the page opens another, held again). */
  push(items: Item[]): Promise<void>
  /** Pages by entries served so far, as their `before` cursors (`''` for the newest). */
  pages: string[]
  /** An item stream is held open: `push` can send on it. */
  streamHeld(): boolean
}

/** A page of the turn's entries before `before` (none: the newest). */
export function pageOf(options: HistoryOptions, before: number | undefined, n: number): EntryPage {
  const to = before ?? options.entries + 1
  const from = Math.max(1, to - Math.min(options.serve ?? n, options.pageMax ?? 1000))
  const items = Array.from({ length: to - from }, (_, i) => entry(from + i, options.longOutput))
  const older = from > 1
  return {
    items, pinned: [], revision: options.entries, epoch: 'fixture', older,
    before: older ? `c${from}` : undefined, entries: options.entries, generation: 1,
    turn: { group_id: 't1', entry: 1, text: PROMPT, started_at: at(1), ended_at: options.ended ? at(options.entries + 1) : undefined, entries_before: from - 1, entries: options.entries },
    ...(options.limit ? { limit: options.limit } : {}),
  }
}

export async function routeHistory(context: BrowserContext, options: HistoryOptions): Promise<HistoryFixture> {
  const held: Route[] = []
  const pages: string[] = []
  let pending: Route | null = null
  const summary: SessionSummary = { session_id: 'long', host_id: 'dev', hat_id: 'acme', title: 'Review comments on #854', cwd: '/home/me/platform', agent: 'claude', model: 'claude-opus-5-5', mode: 'default', git_branch: 'review-854', git_dirty: false, created_at: at(0), last_event_at: at(options.entries), lifecycle: 'active', activity: options.ended ? 'idle' : 'running', presumed_parked: false, question_waits: false, operator_attention: 0, parent_handled_questions: 0 }
  await context.route('**/api/**', async route => {
    const url = new URL(route.request().url()), path = url.pathname
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) })
    if (path.startsWith('/api/stream/view/sessions/')) { pending = route; held.push(route); return }
    if (path.startsWith('/api/stream/')) { held.push(route); return }
    if (path === '/api/capabilities') return json({ mode: 'full', features: ['sessions', 'hats', 'hosts'], collector_version: '0.17.0', source_commit: null })
    if (path === '/api/hats') return json([HAT])
    if (path === '/api/hosts') return json([HOST])
    if (path === '/api/view/sessions') return json({ sessions: [summary], epoch: 'fixture', revision: 1, waiting: 0, counts: { all: 1, waiting: 0, running: options.ended ? 0 : 1, hats: {} } })
    if (path === '/api/view/sessions/long') {
      const entries = url.searchParams.get('entries')
      if (entries === null) return json({ code: 'invalid', message: 'by entries only here' }, 400)
      const before = url.searchParams.get('before')
      pages.push(before ?? '')
      if (before !== null) {
        if (options.older === 'hold') { held.push(route); return }
        if (options.older === 'fail') return json({ code: 'internal', message: 'no' }, 500)
      }
      return json(pageOf(options, before === null ? undefined : Number(before.slice(1)), Number(entries)))
    }
    if (path === '/api/sessions/long') return json({ ...summary, pending: [], mcp_delivery: { mode: 'unisolated', servers: 0, at: TS } })
    if (path === '/api/sessions/long/usage') return json({ session_id: 'long', source: 'acp', context: { used: 124000, size: 200000 }, last_turn: null, session: { tokens: null, models: [], turns: 1, reported_turns: 0, since: null, cost: null, partial: true }, family: { totals: { tokens: null, models: [], turns: 1, reported_turns: 0, since: null, cost: null, partial: true }, sessions: 1, reporting_sessions: 0, cost_reporting_sessions: 0, truncated: false }, retention: { supported: false, requested: 'inherit', attached_request: null } })
    if (path === '/api/sessions/long/events') return json([])
    if (path.endsWith('/scheduled-turns')) return json([])
    if (path === '/api/sessions/long/queue') return json([])
    if (path === '/api/sessions/long/catalog') return json({ session_id: 'long', config_options: [], commands: [] })
    if (path === '/api/sessions/long/files') return json({ artifacts: [], next_cursor: null, attachments: [], attachments_truncated: false })
    if (path === '/api/view/sessions/long/family') return json({ summary, children: [], questions: [], routing: 'detached' })
    if (path === '/api/hats/acme/history') return json({ entries_per_turn: options.limit ?? null })
    if (path === '/api/hats/acme/session-tools') return json({ hat_id: 'acme', delegation_enabled: false, revision: 1 })
    if (path === '/api/hats/acme/peer-access') return json({ hat_id: 'acme', access: 'off', revision: 0 })
    if (path === '/api/hosts/dev/path-rules') return json({ rules: [], revision: 'rev-0' })
    if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [], generated_at: TS })
    if (path === '/api/mcp/connections' || path === '/api/delegation/attention' || path === '/api/push/subscriptions' || path === '/api/push/policies') return json([])
    return json({ code: 'not_found', message: `Unavailable in the history fixture: ${path}` }, 404)
  })
  return {
    summary, pages,
    streamHeld: () => pending !== null,
    async release() { for (const route of held.splice(0)) await route.abort().catch(() => {}) },
    async push(items) {
      const route = pending
      if (!route) throw new Error('no item stream is held')
      pending = null
      held.splice(held.indexOf(route), 1)
      const body = items.map((item, i) => `event: item\ndata: ${JSON.stringify(item)}\nid: fixture:${options.entries + i + 1}\n\n`).join('')
      await route.fulfill({ status: 200, contentType: 'text/event-stream', body })
    },
  }
}

/** The fonts the boards use, loaded before a screenshot. */
export async function fonts(page: import('@playwright/test').Page) {
  await page.evaluate(async () => {
    for (const family of ['Inter', 'Roboto']) for (const weight of [400, 500, 600]) await document.fonts.load(`${weight} 16px "${family}"`, 'History')
    await document.fonts.ready
  })
}
