// The Usage panel's line for a turn's native subagents (subagent usage
// design, 2026-12-26): a Codex session whose subagents' calls are apart from
// the counts, a Claude session whose calls are within the model rows, and a
// session whose runtime reports no calls, which has no line. Synthetic API
// fixtures in the collector's `SessionUsage` shape; the real embedded
// bundle. `HENNERY_SUBAGENT_USAGE_CAPTURES=<dir>` saves screenshots at
// 390 and 1280 px, light and dark. A fourth session's last turn ended
// without a count and was summed from its model calls (turns without a
// summary, 2026-12-27): the `~` and the approximate lines.
import { expect, test, type Page, type Route } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { startCollector, type Collector } from './collector'
import { deriveAccent } from '../src/lib/accent'
import type { SessionUsage, SubagentCalls, TokenUsage } from '../src/generated/protocol'
import type { SessionSummary } from '../src/generated/view'

let collector: Collector
const captures = process.env.HENNERY_SUBAGENT_USAGE_CAPTURES
const ts = '2026-12-26T20:00:00Z'
const CLOCK = '2026-12-26T21:00:00Z'
const base: SessionSummary = { session_id: 'codex-sub', title: 'Port the parser with two helpers', host_id: 'one', hat_id: 'personal', agent: 'codex', model: 'gpt-5.2-codex', cwd: '/srv/alpha/parser', project_root: '/srv/alpha/parser', lifecycle: 'active', activity: 'idle', presumed_parked: false, question_waits: false, operator_attention: 0, parent_handled_questions: 0, created_at: ts, last_event_at: '2026-12-26T20:58:00Z' }
const rows: SessionSummary[] = [
  base,
  { ...base, session_id: 'claude-sub', title: 'Review the parser with a scout', agent: 'claude', model: 'claude-opus-4-5-20251101' },
  { ...base, session_id: 'grok-plain', title: 'Grok reads the logs', agent: 'grok', model: 'grok-4-fast' },
  { ...base, session_id: 'grok-probe', title: 'Grok maps the callers with three subagents', agent: 'grok', model: 'grok-4.7-build' },
  { ...base, session_id: 'codex-approx', title: 'Rewrite the importer, interrupted twice', last_event_at: '2026-12-26T20:59:00Z' },
]

const tokens = (total: number, input: number, read: number | null, write: number | null, output: number): TokenUsage => ({ input_tokens: input, output_tokens: output, total_tokens: total, cache_read_tokens: read, cache_write_tokens: write })
const calls = (calls: number, total: number): SubagentCalls => ({ calls, tokens: tokens(total, Math.round(total * 0.3), Math.round(total * 0.6), 0, total - Math.round(total * 0.3) - Math.round(total * 0.6)) })
const codexTurn = tokens(43093, 316, 42752, 0, 25)
const claudeTurn = tokens(1500, 200, 1000, 200, 100)
const totals = (tokens: TokenUsage, turns: number, over: Partial<SessionUsage['session']>): SessionUsage['session'] => ({ tokens, models: [], turns, reported_turns: turns, since: ts, cost: null, partial: false, reports_calls: false, wakes: 0, ...over })
const USAGE: Record<string, SessionUsage> = {
  'codex-sub': {
    session_id: 'codex-sub', source: 'codex', context: { used: 43093, size: 258400, observed_at: '2026-12-26T20:58:00Z' },
    last_turn: { turn_id: 't3', outcome: 'completed', observed_at: '2026-12-26T20:58:00Z', usage: { source: 'codex', tokens: codexTurn, models: [{ model: 'gpt-5.2-codex', tokens: codexTurn }], subagents: { ...calls(2, 5000), counted: 'apart' } } },
    session: totals(tokens(3 * 43093, 3 * 316, 3 * 42752, 0, 75), 3, { models: [{ model: 'gpt-5.2-codex', tokens: tokens(3 * 43093, 3 * 316, 3 * 42752, 0, 75) }], reports_calls: true, subagents: { ...calls(8, 13500), turns: 3, apart: calls(7, 12300), pending: calls(1, 1200) } }),
    family: { totals: totals(tokens(3 * 43093 + 700, 3 * 316 + 100, 3 * 42752 + 500, 0, 175), 4, { reports_calls: true, subagents: { ...calls(9, 15800), turns: 4, apart: calls(8, 14600), pending: calls(1, 1200) } }), sessions: 2, reporting_sessions: 2, cost_reporting_sessions: 0, truncated: false },
    retention: { supported: false, requested: 'inherit', attached_request: null },
  },
  'claude-sub': {
    session_id: 'claude-sub', source: 'claude', context: { used: 61500, size: 200000, observed_at: '2026-12-26T20:58:00Z' },
    last_turn: { turn_id: 't2', outcome: 'completed', observed_at: '2026-12-26T20:58:00Z', usage: { source: 'claude', tokens: claudeTurn, models: [{ model: 'claude-opus-4-5-20251101', tokens: tokens(6500, 5200, 1000, 200, 100) }], subagents: { ...calls(1, 5000), counted: 'within' } } },
    session: totals(tokens(3000, 400, 2000, 400, 200), 2, { models: [{ model: 'claude-opus-4-5-20251101', tokens: tokens(8000, 5400, 2000, 400, 200) }], cost: { amount: 0.42, currency: 'USD', observed_at: '2026-12-26T20:58:00Z', partial: true }, reports_calls: true, subagents: { ...calls(1, 5000), turns: 1, within: calls(1, 5000) } }),
    family: { totals: totals(tokens(3000, 400, 2000, 400, 200), 2, { reports_calls: true, subagents: { ...calls(1, 5000), turns: 1, within: calls(1, 5000) } }), sessions: 1, reporting_sessions: 1, cost_reporting_sessions: 1, truncated: false },
    retention: { supported: true, requested: 'inherit', attached_request: 'inherit' },
  },
  // The second live Grok probe (2026-12-27): three prompts (two that started
  // background subagents, incomplete and unpriced), three wake turns, three
  // subagents that ended between turns.
  'grok-probe': {
    session_id: 'grok-probe', source: 'grok', context: null,
    last_turn: { turn_id: 'P3', outcome: 'completed', observed_at: '2026-12-26T20:58:00Z', usage: { source: 'grok', tokens: tokens(21990, 8452, 13312, 0, 226), models: [{ model: 'grok-4.7-build', tokens: tokens(21990, 8452, 13312, 0, 226) }], cost: { amount: 0.02199, currency: 'USD', partial: false } } },
    session: totals(tokens(169429, 127861, 39936, 0, 1632), 3, { models: [{ model: 'grok-4.7-build', tokens: tokens(169429, 127861, 39936, 0, 1632) }], wakes: 3, incomplete: { turns: 2, tokens: tokens(83391, 52791, 30000, 0, 600) }, cost: { amount: 0.15309, currency: 'USD', observed_at: '2026-12-26T20:58:00Z', partial: true }, subagents: { ...calls(6, 67052), turns: 0, apart: calls(6, 67052) } }),
    family: { totals: totals(tokens(169429, 127861, 39936, 0, 1632), 3, { wakes: 3, subagents: { ...calls(6, 67052), turns: 0, apart: calls(6, 67052) } }), sessions: 1, reporting_sessions: 1, cost_reporting_sessions: 1, truncated: false },
    retention: { supported: false, requested: 'inherit', attached_request: null },
  },
  'codex-approx': {
    session_id: 'codex-approx', source: 'codex', context: { used: 51200, size: 258400, observed_at: '2026-12-26T20:59:00Z' },
    last_turn: { turn_id: 't14', outcome: 'cancelled', observed_at: '2026-12-26T20:59:00Z', usage: { source: 'codex', tokens: tokens(51200, 2400, 48000, 0, 800), models: [{ model: 'gpt-5.2-codex', tokens: tokens(51200, 2400, 48000, 0, 800) }], precision: 'approximate' } },
    session: totals(tokens(640000, 30000, 600000, 0, 10000), 14, { reported_turns: 12, partial: true, models: [{ model: 'gpt-5.2-codex', tokens: tokens(640000, 30000, 600000, 0, 10000) }], approximate: { turns: 2, tokens: tokens(300000, 14000, 281000, 0, 5000) } }),
    family: { totals: totals(tokens(640000, 30000, 600000, 0, 10000), 14, { reported_turns: 12, partial: true, approximate: { turns: 2, tokens: tokens(300000, 14000, 281000, 0, 5000) } }), sessions: 1, reporting_sessions: 1, cost_reporting_sessions: 0, truncated: false },
    retention: { supported: false, requested: 'inherit', attached_request: null },
  },
  'grok-plain': {
    session_id: 'grok-plain', source: 'grok', context: null,
    last_turn: { turn_id: 't1', outcome: 'completed', observed_at: '2026-12-26T20:58:00Z', usage: { source: 'acp', tokens: tokens(700, 600, null, null, 100), models: [] } },
    session: totals(tokens(700, 600, null, null, 100), 1, {}),
    family: { totals: totals(tokens(700, 600, null, null, 100), 1, {}), sessions: 1, reporting_sessions: 1, cost_reporting_sessions: 0, truncated: false },
    retention: { supported: false, requested: 'inherit', attached_request: null },
  },
}

async function open(page: Page, id: string, theme: 'light' | 'dark', streams: Route[]) {
  await page.context().route('**/api/**', route => {
    const url = new URL(route.request().url()), path = url.pathname
    const json = (value: unknown) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(value) })
    if (/^\/api\/sessions\/[^/]+\/files$/.test(path) && route.request().method() === 'GET') return json({ artifacts: [], next_cursor: null, attachments: [], attachments_truncated: false })
    if (path === '/api/capabilities') return json({ mode: 'full', features: [] })
    if (path === '/api/hosts') return json([{ host_id: 'one', name: 'dev-one', connected: true, capabilities: [] }])
    if (path === '/api/hats') return json([{ id: 'personal', name: 'Personal', colour: '#8050d0', created_at: ts, purging: false, default_for_new_hosts: false }])
    if (path === '/api/view/sessions') return json({ sessions: rows, epoch: 'list', revision: 1, waiting: 0 })
    if (path.startsWith('/api/stream/')) { streams.push(route); return }
    if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [], generated_at: ts })
    if (path === '/api/delegation/attention' || path === '/api/push/subscriptions') return json([])
    const session = rows.find(row => path === `/api/sessions/${row.session_id}`)
    if (session) return json({ ...session, pending: [] })
    const usage = rows.find(row => path === `/api/sessions/${row.session_id}/usage`)
    if (usage) return json(USAGE[usage.session_id])
    const catalog = rows.find(row => path === `/api/sessions/${row.session_id}/catalog`)
    if (catalog) return json({ session_id: catalog.session_id, config_options: [], commands: [] })
    const family = rows.find(row => path === `/api/view/sessions/${row.session_id}/family`)
    if (family) return json({ summary: family, children: [], questions: [] })
    if (path.endsWith('/scheduled-turns')) return json([])
    if (rows.some(row => path === `/api/sessions/${row.session_id}/queue`)) return json([])
    if (rows.some(row => path === `/api/view/sessions/${row.session_id}`)) return json({ items: [], epoch: 'items', revision: 1, older: false })
    return route.fulfill({ status: 404, contentType: 'application/json', body: '{"code":"not_found"}' })
  })
  await page.clock.setFixedTime(new Date(CLOCK))
  await page.goto(`${collector.origin}/sessions/${id}`)
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
  await page.locator('.usage-meter-button').click()
  await expect(page.locator('.usage-panel')).toBeVisible()
}

function context(browser: import('@playwright/test').Browser, width: number, theme: 'light' | 'dark') {
  return browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 }, colorScheme: theme, reducedMotion: 'reduce' }).then(async context => {
    await context.addInitScript(({ theme, palette }) => { localStorage.setItem('hennery.theme', JSON.stringify({ version: 1, preference: theme, ...palette })) }, { theme, palette: deriveAccent('#8050d0') })
    return context
  })
}

async function capture(page: Page, name: string) {
  if (!captures) return
  await page.evaluate(async () => { await document.fonts.load('500 16px Roboto'); await document.fonts.load('400 12px Inter'); await document.fonts.ready })
  mkdirSync(captures, { recursive: true })
  await page.screenshot({ path: resolve(captures, `${name}.png`), fullPage: false })
}

test.beforeAll(async () => { collector = await startCollector() })
test.afterAll(async () => { await collector?.stop() })

const LINES: Record<string, { turn: string | null; session: string | null; family: string | null }> = {
  'codex-sub': { turn: 'Subagents 5K in 2 calls, not in the counts above', session: 'Subagents 13.5K in 8 calls over 3 turns, not included above, 1.2K pending', family: 'Subagents 15.8K in 9 calls over 4 turns, not included above, 1.2K pending' },
  'claude-sub': { turn: 'Subagents 5K in 1 call, within the model rows', session: 'Subagents 5K in 1 call over 1 turn, within the model rows', family: 'Subagents 5K in 1 call over 1 turn, within the model rows' },
  'grok-plain': { turn: null, session: null, family: null },
  'grok-probe': { turn: null, session: 'Subagents 67.05K in 6 calls, not included above', family: 'Subagents 67.05K in 6 calls, not included above' },
}

for (const [width, theme] of [[390, 'light'], [390, 'dark'], [1280, 'light'], [1280, 'dark']] as const) for (const id of Object.keys(LINES)) test(`${id}: the subagent line at ${width}px ${theme}`, async ({ browser }) => {
  const ctx = await context(browser, width, theme)
  const streams: Route[] = []
  try {
    const page = await ctx.newPage()
    await open(page, id, theme, streams)
    const panel = page.locator('.usage-panel')
    const expected = LINES[id]
    const lines = panel.locator('.usage-subagents')
    await expect(lines).toHaveCount([expected.turn, expected.session, expected.family].filter(Boolean).length)
    if (expected.turn) await expect(panel.getByRole('region', { name: 'Last turn' }).locator('.usage-subagents')).toHaveText(expected.turn)
    if (expected.session) await expect(panel.getByRole('region', { name: 'This session' }).locator('.usage-subagents')).toHaveText(expected.session)
    if (expected.family) await expect(panel.getByRole('region', { name: 'Family' }).locator('.usage-subagents')).toHaveText(expected.family)
    // The counts above the line are what they were.
    await expect(panel.getByRole('region', { name: 'This session' }).locator('.usage-number').first()).toHaveText(id === 'codex-sub' ? '129.28K' : id === 'claude-sub' ? '3K' : id === 'grok-probe' ? '169.43K' : '700')
    if (id === 'grok-probe') {
      const session = panel.getByRole('region', { name: 'This session' })
      await expect(session).toContainText('Main loop · 3 of 3 completed turns · 3 continuations after subagents')
      await expect(session).toContainText('83.39K of it from 2 turns Grok reported as incomplete')
      await expect(session).toContainText('Priced by Grok, subagents included, not your bill.')
    }
    if (id !== 'grok-plain') await panel.getByRole('region', { name: 'This session' }).scrollIntoViewIfNeeded()
    await capture(page, `usage-${id}-${width}-${theme}`)
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})

// The approximate turn: `~` before its number, the note under its
// breakdown, and in both totals the turns note and the approximate line.
// The other three sessions show none of it.
const APPROXIMATE = "Approximate: summed from the turn's model calls; it ended without a count."
for (const [width, theme] of [[390, 'light'], [390, 'dark'], [1280, 'light'], [1280, 'dark']] as const) test(`codex-approx: the approximate marks at ${width}px ${theme}`, async ({ browser }) => {
  const ctx = await context(browser, width, theme)
  const streams: Route[] = []
  try {
    const page = await ctx.newPage()
    await open(page, 'codex-approx', theme, streams)
    const panel = page.locator('.usage-panel')
    const turn = panel.getByRole('region', { name: 'Last turn' })
    await expect(turn.locator('.usage-number')).toHaveText('~51.2K')
    await expect(turn.locator('.usage-precision')).toHaveText(APPROXIMATE)
    await expect(turn).toContainText('cancelled')
    for (const name of ['This session', 'Family'] as const) {
      const region = panel.getByRole('region', { name })
      await expect(region.locator('.usage-number').first()).toHaveText('≥ 640K')
      await expect(region.getByText('Main loop · 12 of 14 completed turns · 2 approximate', { exact: true })).toBeVisible()
      await expect(region.locator('.usage-precision')).toHaveText('~300K of the total is summed from model calls of 2 turns that ended without a count')
    }
    await expect(panel.locator('.usage-subagents')).toHaveCount(0)
    await capture(page, `usage-codex-approx-${width}-${theme}`)
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})

test('the other sessions carry no approximate mark', async ({ browser }) => {
  const ctx = await context(browser, 1280, 'light')
  const streams: Route[] = []
  try {
    const page = await ctx.newPage()
    await open(page, 'codex-sub', 'light', streams)
    const panel = page.locator('.usage-panel')
    await expect(panel.locator('.usage-subagents')).toHaveCount(3)
    await expect(panel.locator('.usage-precision')).toHaveCount(0)
    await expect(panel.getByRole('region', { name: 'Last turn' }).locator('.usage-number')).toHaveCount(0)
  } finally { for (const stream of streams) await stream.abort().catch(() => {}); await ctx.close() }
})
