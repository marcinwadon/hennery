// Opt-in screenshots of the redesigned session view (redesign 2026-12 §4.3,
// §5), for comparison with the design boards. Deterministic API fixtures;
// the real embedded bundle. Runs only with HENNERY_REDESIGN3_CAPTURES=<dir>.
import { expect, test, type BrowserContext, type Page } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { startCollector, type Collector } from './collector'
import type { Item, SessionSummary } from '../src/generated/view'

const captures = process.env.HENNERY_REDESIGN3_CAPTURES
const ts = '2026-10-20T14:10:00Z'
type Screen = 'open' | 'ask' | 'parked' | 'offline' | 'failed' | 'details' | 'gone-left' | 'gone-link' | 'gone-toast'
const SCREENS: Screen[] = ['open', 'ask', 'parked', 'offline', 'failed', 'details', 'gone-left', 'gone-link', 'gone-toast']

const base: SessionSummary = { session_id: 's1', title: 'Settlements domain placement', host_id: 'dev', agent: 'claude', cwd: '/home/dev/projects/platform', hat_id: 'acme', lifecycle: 'active', activity: 'running', presumed_parked: false, question_waits: false, operator_attention: 0, created_at: ts, last_event_at: ts, git_branch: 'settlements-domain', model: 'Opus', mode: 'Asks before acting' } as SessionSummary
function summaryOf(screen: Screen): SessionSummary {
  switch (screen) {
    case 'ask': return { ...base, title: 'Tune gripper force limits', agent: 'codex', activity: 'blocked', operator_attention: 1, question_waits: true, cwd: '/home/dev/projects/motion', git_branch: 'gripper-limits', model: 'gpt-5-codex' }
    case 'parked': return { ...base, title: 'Payout export retries', agent: 'codex', lifecycle: 'parked', activity: 'idle', git_branch: 'payout-retries', model: 'gpt-5-codex' }
    case 'offline': return { ...base, title: 'Photo backup job', agent: 'codex', activity: 'idle', cwd: '/home/dev/backup', git_branch: undefined, model: 'gpt-5-codex' }
    case 'failed': return { ...base, title: 'Photo backup job', agent: 'codex', lifecycle: 'failed', activity: 'idle', failure_reason: 'agent_not_logged_in', cwd: '/home/dev/backup', git_branch: undefined, model: undefined } as SessionSummary
    default: return base
  }
}
const item = (id: string, turn: string, body: object): Item => ({ id, version: 1, ts, turn_id: turn, ...body }) as Item
const me = (id: string, turn: string, text: string) => item(id, turn, { kind: 'user_turn', content: [{ type: 'text', text }] })
const ai = (id: string, turn: string, text: string) => item(id, turn, { kind: 'message', text })
const tool = (id: string, turn: string, title: string, status: string) => item(id, turn, { kind: 'tool_call', tool_call_id: id, title, tool_kind: 'execute', status, input: { command: title } })
const mark = (id: string, marker: string, reason?: string) => item(id, 't1', { kind: 'marker', marker, reason })
function itemsOf(screen: Screen): Item[] {
  switch (screen) {
    case 'ask': return [
      me('u1', 't1', 'Lower the grip force for thin objects and test it on the left gripper.'),
      ai('m1', 't1', 'The new limits are in the config and the simulation passes. The next step writes the firmware on the left gripper.'),
      tool('c1', 't1', 'make sim-gripper && make config-gripper', 'completed'),
      item('q1', 't1', { kind: 'question', pending_id: 'p1', question_kind: 'permission', request: { type: 'permission', title: 'make flash-gripper TARGET=left', options: [{ option_id: 'a', name: 'Allow once', option_kind: 'allow_once' }, { option_id: 'b', name: 'Always allow', option_kind: 'allow_always' }, { option_id: 'c', name: 'Deny', option_kind: 'reject_once' }] }, answerable: true, state: 'open', answered: false }),
    ]
    case 'parked': return [me('u1', 't1', 'Add retries to the payout export.'), ai('m1', 't1', 'Retries are in, with three attempts. The alert after the third failure is not wired yet.'), mark('k1', 'parked', 'idle')]
    case 'offline': return [me('u1', 't1', 'Back up the photo library to the NAS and verify the checksums.'), ai('m1', 't1', 'CI needs about an hour. I will check at 18:00.'), mark('k1', 'host_offline')]
    case 'failed': return [me('u1', 't1', 'Back up the photo library to the NAS and verify the checksums.'), mark('k1', 'start_failed', 'agent_not_logged_in')]
    default: return [
      me('u1', 't1', 'Address the review comments on #854 and get CI green. Keep the public API as it is.'),
      ai('m1', 't1', 'I read the 7 review threads. Five ask for the settlement types to move together with their tests, two are about naming. I will move the types first, then leave an alias where the public name changed.'),
      tool('c1', 't1', 'pnpm test --filter settlements', 'completed'),
      ai('m2', 't1', 'The types are in their own package now and five threads are answered. The contract test fails because it still imports the old path. I am fixing that import and running the suite again.'),
      tool('c2', 't1', 'pnpm test --filter contracts', 'in_progress'),
    ]
  }
}

async function fixtures(context: BrowserContext, screen: Screen, origin: string) {
  const held: (() => Promise<void>)[] = []
  const summary = summaryOf(screen)
  let deleted = false
  await context.route('**/api/**', async route => {
    const url = new URL(route.request().url()), path = url.pathname, method = route.request().method()
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) })
    if (path.startsWith('/api/stream/')) { held.push(() => route.abort().catch(() => {})); return }
    if (path === '/api/capabilities') return json({ mode: 'full', features: ['sessions', 'hats', 'hosts', 'mcp_connections', 'session_defaults'] })
    if (path === '/api/hats') return json([{ id: 'acme', name: 'Acme', colour: '#3b6fd4', created_at: ts, default_for_new_hosts: true }, { id: 'private', name: 'Private', colour: '#2b9a7a', created_at: ts, default_for_new_hosts: false }])
    if (path === '/api/hosts') return json([{ host_id: 'dev', name: screen === 'offline' || screen === 'failed' ? 'studio' : 'dev-box', platform: 'linux', host_version: '0.17.0', capabilities: ['images', 'files', 'park', 'steering'], default_hat_id: 'acme', workspace_roots: ['/home/dev'], connected: screen !== 'offline', mcp_delivery: { codex: 'isolated', claude: 'isolated' } }])
    if (path === '/api/view/sessions') return json({ sessions: deleted || screen.startsWith('gone') ? [] : [summary], epoch: 'fixture', revision: 1, waiting: screen === 'ask' ? 1 : 0, counts: { all: 1, waiting: screen === 'ask' ? 1 : 0, running: screen === 'open' ? 1 : 0, hats: {} } })
    if (path === '/api/sessions/s1' && method === 'DELETE') { deleted = true; return json({ host_transcript: { state: 'removed', remaining: [], notes: [] } }) }
    if (path === '/api/sessions/s1') {
      if (screen === 'gone-link') return json({ code: 'not_found', message: 'no such session' }, 404)
      if (screen === 'gone-left' || deleted) return json({ code: 'deleted', message: 'this session was deleted' }, 410)
      return json({ ...summary, pending: screen === 'ask' ? [{ pending_id: 'p1', request_id: 'r1' }] : [] })
    }
    if (path === '/api/sessions/s1/leftovers') return json({ host_transcript: [{ id: 'f1', host_id: 'dev', session_id: 's1', agent: 'claude', state: 'pending', attempts: 1, created_at: ts }], workspace: { id: 'w1', host_id: 'dev', root: '/home/dev/worktrees/payout-retries', branch: 'payout-retries', state: 'ready' } })
    if (path === '/api/view/sessions/s1') return screen.startsWith('gone-l') || deleted ? json({ code: 'not_found', message: 'no such session' }, 404) : json({ items: itemsOf(screen), older: false, epoch: 'fixture', revision: 1 })
    if (path === '/api/sessions/s1/catalog') return json({ session_id: 's1', config_options: [], commands: [{ name: 'compact', description: 'Compact the context' }], steering_supported: true })
    if (path.endsWith('/scheduled-turns')) return json([])
    if (path === '/api/sessions/s1/queue') return json(screen === 'offline' ? [{ id: 'q1', state: 'queued', reason: null, content: [{ type: 'text', text: 'Skip the docs package for now' }] }, { id: 'q2', state: 'queued', reason: null, content: [{ type: 'text', text: 'Then open the pull request as a draft' }] }] : [])
    if (path === '/api/sessions/s1/usage') return json({ session_id: 's1', source: 'claude', context: { used: 76000, size: 200000, observed_at: ts }, last_turn: null, session: { tokens: { input_tokens: 120000, output_tokens: 8000, total_tokens: 128000, cache_read_tokens: 109000, cache_write_tokens: 4000 }, models: [], turns: 6, reported_turns: 6, since: ts, cost: { amount: 4.12, currency: 'USD', observed_at: ts, partial: false }, partial: false }, family: { totals: { tokens: null, models: [], turns: 0, reported_turns: 0, since: null, cost: null, partial: false }, sessions: 0, reporting_sessions: 0, cost_reporting_sessions: 0, truncated: false }, retention: { supported: false, requested: 'inherit', attached_request: null } })
    if (path === '/api/view/sessions/s1/family') return json({ summary, children: [], next: null })
    if (path === '/api/sessions/s1/pending/p1') return json({ pending_id: 'p1', request_id: 'r1', state: 'open' })
    if (path === '/api/settings') return json({ public_url: origin })
    if (path === '/api/hosts/dev/agents') return json([{ agent: 'claude', available: true }, { agent: 'codex', available: true }])
    if (path.endsWith('/path-rules')) return json({ rules: [], revision: 'rev-0' })
    if (path === '/api/mcp/connections' || path === '/api/auth/sessions' || path.endsWith('/artifacts') || path === '/api/delegation/attention') return json([])
    if (path.endsWith('/session-tools')) return json({ delegation_enabled: false, revision: 1 })
    return json({ code: 'not_found', message: 'Unavailable in capture fixture' }, 404)
  })
  return async () => { for (const release of held) await release() }
}

async function fonts(page: Page) {
  await page.evaluate(async () => {
    for (const family of ['Inter', 'Roboto']) for (const weight of [400, 500, 600]) await document.fonts.load(`${weight} 16px "${family}"`, 'Settlements')
    await document.fonts.ready
  })
}

let collector: Collector
test.beforeAll(async () => { if (captures) collector = await startCollector() })
test.afterAll(async () => { await collector?.stop() })

for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'light']] as const) for (const screen of SCREENS) test(`capture ${screen} ${width} ${theme}`, async ({ browser }) => {
  test.skip(!captures, 'Set HENNERY_REDESIGN3_CAPTURES to a directory')
  const context = await browser.newContext({ viewport: { width, height: width === 390 ? 844 : 900 }, colorScheme: theme, reducedMotion: 'reduce' })
  const release = await fixtures(context, screen, collector.origin)
  try {
    const page = await context.newPage()
    await page.clock.setFixedTime(new Date('2026-10-20T14:32:00Z'))
    await page.goto(collector.origin + '/sessions/s1')
    await expect(page.locator('main')).toBeVisible()
    if (screen === 'gone-link') await expect(page.getByRole('heading', { name: 'No session at this address', exact: true })).toBeVisible()
    else if (screen === 'gone-left') await expect(page.getByRole('heading', { name: /was deleted$/ })).toBeVisible()
    else {
      await expect(page.locator('.session-head h1')).toBeVisible()
      await expect(page.locator('.transcript .msg').first()).toBeVisible()
      if (screen === 'ask') await expect(page.getByRole('button', { name: 'Allow once', exact: true })).toBeVisible()
      if (screen === 'offline') await expect(page.getByRole('region', { name: 'Queued messages', exact: true })).toBeVisible()
      if (screen === 'failed') await expect(page.getByRole('button', { name: 'Use Claude instead', exact: true })).toBeVisible()
      if (screen === 'details') {
        const toggle = page.getByRole('button', { name: 'Session details', exact: true })
        if (await toggle.getAttribute('aria-pressed') !== 'true') await toggle.click()
        await expect(width === 390 ? page.getByRole('dialog', { name: 'Session details', exact: true }) : page.getByRole('complementary', { name: 'Session details', exact: true })).toBeVisible()
      }
      if (screen === 'gone-toast') {
        await page.getByRole('button', { name: 'Session actions', exact: true }).click()
        await page.getByRole('button', { name: 'Delete session', exact: true }).click()
        await page.getByRole('dialog', { name: 'Delete this session?', exact: true }).getByRole('button', { name: 'Delete', exact: true }).click()
        await expect(page.getByRole('status').filter({ hasText: /was deleted\.$/ })).toBeVisible()
        await expect(page).toHaveURL(`${collector.origin}/sessions`)
      }
    }
    await fonts(page)
    await mkdir(captures!, { recursive: true })
    await page.screenshot({ path: resolve(captures!, `${screen}-${width}-${theme}.png`), fullPage: false })
  } finally { await release(); await context.close() }
})
