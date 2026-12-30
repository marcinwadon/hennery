// Opt-in screenshots of a Grok session whose background subagents stream
// their text and tools on the root's connection (design 2026-12-27,
// "a subagent's text apart from the root's reply"): the root's reply whole,
// each subagent's entries under a chip naming it, two subagents at once,
// one of them untitled. Deterministic API fixtures; the real embedded
// bundle. Runs only with HENNERY_SUBAGENT_CAPTURES=<dir>.
import { expect, test, type BrowserContext } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { startCollector, type Collector } from './collector'
import { fonts, HAT, HOST } from './history-fixtures'
import type { EntryPage, Item, SessionSummary } from '../src/generated/view'

const captures = process.env.HENNERY_SUBAGENT_CAPTURES
const TS = '2026-12-27T10:00:00Z'
const at = (n: number) => new Date(Date.parse(TS) + n * 9_000).toISOString()

/** The turn's entries, as the collector's fold makes them of Grok 1.0.116's
 *  stream: the subagent entries from `subagent_update`, the children's
 *  chunks and tool calls marked with their session id, the root's reply
 *  in one message around them. */
function items(): Item[] {
  const base = (n: number) => ({ version: n, first_event_id: n, ts: at(n), turn_id: 't1', entry: n })
  const list: Item[] = [
    { ...base(1), id: 'prompt', kind: 'user_turn', content: [{ type: 'text', text: 'Find every place that reads the path separator and check the Windows job. Spawn a reviewer for the parser crate.' }] },
    { ...base(2), id: 'root-1', kind: 'message', text: 'Starting two subagents: a scout over the crates and a reviewer for the parser. I will keep an eye on the Windows job meanwhile.' },
    { ...base(3), id: 'sub-scout', kind: 'subagent', session_id: 'g-7f3a', title: 'Scout', description: 'Find every read of the path separator across the workspace.', state: { state: 'running' } },
    { ...base(4), id: 'sub-reviewer', kind: 'subagent', session_id: 'g-9c21', state: { state: 'running' } },
    { ...base(5), id: 'scout-1', kind: 'message', text: 'Reading the workspace layout. Three crates read `std::path::MAIN_SEPARATOR` directly.', subagent: 'g-7f3a' },
    { ...base(6), id: 'scout-c1', kind: 'tool_call', tool_call_id: 'c1', title: 'Search the workspace', tool_kind: 'search', status: 'completed', input: { pattern: 'MAIN_SEPARATOR' }, output: 'crates/parser/src/lib.rs:41\ncrates/parser/src/tests.rs:12\ncrates/cli/src/args.rs:88', subagent: 'g-7f3a' },
    { ...base(7), id: 'scout-c2', kind: 'tool_call', tool_call_id: 'c2', title: 'Read crates/parser/src/lib.rs', tool_kind: 'read', status: 'completed', input: { path: 'crates/parser/src/lib.rs' }, output: 'fn split(path: &str) -> Vec<&str> { path.split(MAIN_SEPARATOR).collect() }', subagent: 'g-7f3a' },
    { ...base(8), id: 'rev-1', kind: 'message', text: 'The parser hard-codes the separator in `split`; the test fixture uses forward slashes, so the Windows job fails on `unicode_paths`.', subagent: 'g-9c21' },
    { ...base(9), id: 'root-2', kind: 'message', text: 'The Windows job is still running: 212 of 340 tests passed so far. Nothing to fix on the root side yet.' },
    { ...base(10), id: 'scout-2', kind: 'thinking', text: 'The CLI read is a display path only; it does not need the fix.', subagent: 'g-7f3a' },
    { ...base(11), id: 'scout-3', kind: 'message', text: 'Done. Two reads matter: `parser/src/lib.rs:41` and `parser/src/tests.rs:12`. The CLI one is display only.', subagent: 'g-7f3a' },
    { ...base(12), id: 'rev-c1', kind: 'tool_call', tool_call_id: 'c1', title: 'Run the parser tests', tool_kind: 'execute', status: 'completed', input: { command: 'cargo test -p parser' }, output: 'test result: ok. 48 passed; 0 failed', subagent: 'g-9c21' },
    { ...base(13), id: 'rev-2', kind: 'message', text: 'Review done: replace the hard-coded separator with `Path::components` and keep the fixture as it is.', subagent: 'g-9c21' },
    { ...base(14), id: 'root-3', kind: 'message', text: 'Both subagents are done. Applying the parser fix now and pushing a new run of the Windows job.' },
  ] as unknown as Item[]
  return list
}

async function fixture(context: BrowserContext) {
  const held: (() => Promise<void>)[] = []
  const list = items()
  const summary: SessionSummary = { session_id: 'grok', host_id: 'dev', hat_id: 'acme', title: 'Path separator on Windows', cwd: '/home/me/platform', agent: 'grok', model: 'grok-4', mode: 'default', git_branch: 'fix-separator', git_dirty: true, created_at: at(0), last_event_at: at(14), lifecycle: 'active', activity: 'running', presumed_parked: false, question_waits: false, operator_attention: 0, parent_handled_questions: 0 }
  const page: EntryPage = { items: list, pinned: [], revision: 14, epoch: 'fixture', older: false, entries: 14, generation: 1, turn: { group_id: 't1', entry: 1, text: 'Find every place that reads the path separator', started_at: at(1), entries_before: 0, entries: 14 } }
  await context.route('**/api/**', async route => {
    const url = new URL(route.request().url()), path = url.pathname
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) })
    if (path.startsWith('/api/stream/')) { held.push(() => route.abort().catch(() => {})); return }
    if (path === '/api/capabilities') return json({ mode: 'full', features: ['sessions', 'hats', 'hosts'], collector_version: '0.19.0', source_commit: null })
    if (path === '/api/hats') return json([HAT])
    if (path === '/api/hosts') return json([HOST])
    if (path === '/api/view/sessions') return json({ sessions: [summary], epoch: 'fixture', revision: 1, waiting: 0, counts: { all: 1, waiting: 0, running: 1, hats: {} } })
    if (path === '/api/view/sessions/grok') return json(page)
    if (path === '/api/sessions/grok') return json({ ...summary, pending: [], mcp_delivery: { mode: 'unisolated', servers: 0, at: TS } })
    if (path === '/api/sessions/grok/usage') return json({ session_id: 'grok', source: 'acp', context: null, last_turn: null, session: { tokens: null, models: [], turns: 1, reported_turns: 0, since: null, cost: null, partial: true }, family: { totals: { tokens: null, models: [], turns: 1, reported_turns: 0, since: null, cost: null, partial: true }, sessions: 1, reporting_sessions: 0, cost_reporting_sessions: 0, truncated: false }, retention: { supported: false, requested: 'inherit', attached_request: null } })
    if (path.endsWith('/scheduled-turns')) return json([])
    if (path === '/api/sessions/grok/events' || path === '/api/sessions/grok/queue') return json([])
    if (path === '/api/sessions/grok/catalog') return json({ session_id: 'grok', config_options: [], commands: [] })
    if (path === '/api/sessions/grok/files') return json({ artifacts: [], next_cursor: null, attachments: [], attachments_truncated: false })
    if (path === '/api/view/sessions/grok/family') return json({ summary, children: [], questions: [], routing: 'detached' })
    if (path === '/api/hats/acme/history') return json({ entries_per_turn: null })
    if (path === '/api/hats/acme/session-tools') return json({ hat_id: 'acme', delegation_enabled: false, revision: 1 })
    if (path === '/api/hats/acme/peer-access') return json({ hat_id: 'acme', access: 'off', revision: 0 })
    if (path === '/api/hosts/dev/path-rules') return json({ rules: [], revision: 'rev-0' })
    if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [], generated_at: TS })
    if (path === '/api/mcp/connections' || path === '/api/delegation/attention' || path === '/api/push/subscriptions' || path === '/api/push/policies') return json([])
    return json({ code: 'not_found', message: `Unavailable in the subagent fixture: ${path}` }, 404)
  })
  return async () => { for (const release of held) await release() }
}

let collector: Collector
test.beforeAll(async () => { if (captures) collector = await startCollector() })
test.afterAll(async () => { await collector?.stop() })

for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'light'], [390, 'dark']] as const) test(`capture subagent text ${width} ${theme}`, async ({ browser }) => {
  test.skip(!captures, 'Set HENNERY_SUBAGENT_CAPTURES to a directory')
  const context = await browser.newContext({ viewport: { width, height: width === 390 ? 844 : 900 }, colorScheme: theme, reducedMotion: 'reduce' })
  await context.addInitScript(() => localStorage.setItem('hennery.hat', 'acme'))
  const release = await fixture(context)
  try {
    const page = await context.newPage()
    await page.clock.setFixedTime(new Date(at(15)))
    await page.goto(`${collector.origin}/sessions/grok`)
    await expect(page.locator('.entry').last()).toBeInViewport()
    // The chips name the subagents: the titled one by its title, the
    // other as "Subagent"; the root's entries have none.
    await expect(page.locator('.subagent-tag', { hasText: 'Scout' }).first()).toBeVisible()
    await expect(page.locator('.subagent-tag', { hasText: /^Subagent$/ }).first()).toBeAttached()
    expect(await page.locator('.entry[data-item-id="root-2"] .subagent-tag').count()).toBe(0)
    // The whole turn on one screen at 1280; the phone shows its tail and
    // a second shot from the top.
    await fonts(page)
    await mkdir(resolve(captures!), { recursive: true })
    await page.screenshot({ path: resolve(captures!, `subagent-text-${width}-${theme}.png`), fullPage: width === 390 })
    if (width === 390) {
      await page.locator('.transcript').evaluate(el => { el.scrollTop = 0 })
      await page.screenshot({ path: resolve(captures!, `subagent-text-${width}-${theme}-top.png`) })
    }
  } finally {
    await release()
    await context.close()
  }
})
