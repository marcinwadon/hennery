// Opt-in screenshots of usage per account (redesign 2026-12 §8): the
// Usage page and the rail's rings with an account opened. Deterministic
// API fixtures; the real embedded bundle. Runs only with
// HENNERY_REDESIGN7_CAPTURES=<dir>.
import { expect, test, type BrowserContext, type Page } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { startCollector, type Collector } from './collector'

const captures = process.env.HENNERY_REDESIGN7_CAPTURES
const NOW = Date.parse('2026-10-20T14:32:00Z')
const iso = (minutesAgo: number) => new Date(NOW - minutesAgo * 60000).toISOString()
const ts = '2026-10-03T10:00:00Z'
type Screen = 'usage' | 'usage-open' | 'usage-empty'
const SCREENS: Screen[] = ['usage', 'usage-open', 'usage-empty']

const HATS = [
  { id: 'acme', name: 'Acme', colour: '#295eca', created_at: ts, default_for_new_hosts: true, purging: false, mcp_source_policy: 'legacy', mcp_policy_revision: 0 },
  { id: 'private', name: 'Private', colour: '#0f7b1f', created_at: ts, default_for_new_hosts: false, purging: false, mcp_source_policy: 'legacy', mcp_policy_revision: 0 },
  { id: 'robot', name: 'Robot', colour: '#a94c00', created_at: ts, default_for_new_hosts: false, purging: false, mcp_source_policy: 'legacy', mcp_policy_revision: 0 },
]
const host = (host_id: string, name: string, over: Record<string, unknown>) => ({ host_id, name, platform: 'linux-x64', host_version: '0.17.0', capabilities: ['resolve_path', 'unstable_quota'], default_hat_id: 'acme', workspace_roots: [], connected: true, created_at: ts, last_seen_at: iso(1), mcp_delivery: {}, mcp_source_policies: {}, ...over })
const HOSTS = [host('dev', 'dev-box', {}), host('studio', 'studio', { platform: 'darwin-arm64', default_hat_id: 'private' }), host('robot-dev', 'robot-dev', { host_version: '0.16.2', capabilities: [], default_hat_id: 'robot', connected: false, last_seen_at: iso(60 * 5) })]

// The accounts of the Usage board: a Team account near its 5-hour limit, a
// Max account two hats share, and one Codex Plus account for every hat.
const meter = (meter_id: string, used_percent: number, window: string, resets_in: number, label?: string) => ({ meter_id, label, used_percent, window, resets_at: iso(-resets_in) })
const USAGE = {
  accounts: [
    { id: 'claude:robot@example.com', agent: 'claude', account: { label: 'Claude Team', email: 'robot@example.com', plan: 'team' }, pools: [
      { pool_id: 'plan', meters: [meter('five_hour', 91, 'PT5H', 203), meter('seven_day', 58, 'P7D', 60 * 45.5)] },
      { pool_id: 'seven_day_opus', label: 'Opus', meters: [meter('seven_day', 74, 'P7D', 60 * 45.5)] },
    ], reported_at: iso(4), hats: [{ hat_id: 'robot', host_ids: ['robot-dev'] }] },
    { id: 'claude:me@example.com', agent: 'claude', account: { label: 'Claude Max', email: 'me@example.com', plan: 'max' }, pools: [
      { pool_id: 'plan', meters: [meter('five_hour', 62, 'PT5H', 248), meter('seven_day', 31, 'P7D', 60 * 66.5)] },
      { pool_id: 'seven_day_opus', label: 'Opus', meters: [meter('seven_day', 40, 'P7D', 60 * 66.5)] },
    ], reported_at: iso(4), hats: [{ hat_id: 'acme', host_ids: ['dev', 'studio'] }, { hat_id: 'private', host_ids: ['studio'] }] },
    { id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus', email: 'me@example.com', plan: 'plus' }, pools: [
      { pool_id: 'codex', meters: [meter('primary', 18, 'PT5H', 338), meter('secondary', 44, 'P7D', 60 * 113.5)] },
    ], reported_at: iso(180), hats: [{ hat_id: 'acme', host_ids: ['dev'] }, { hat_id: 'private', host_ids: ['studio'] }, { hat_id: 'robot', host_ids: ['robot-dev'] }] },
  ],
  hats: [
    { hat_id: 'acme', host_id: 'dev', agent: 'claude', account_id: 'claude:me@example.com', session_id: 's1', observed_at: iso(4) },
    { hat_id: 'acme', host_id: 'dev', agent: 'codex', account_id: 'codex:me@example.com', session_id: 's2', observed_at: iso(180) },
    { hat_id: 'acme', host_id: 'studio', agent: 'claude', account_id: 'claude:me@example.com', session_id: 's3', observed_at: iso(30) },
    { hat_id: 'private', host_id: 'studio', agent: 'claude', account_id: 'claude:me@example.com', session_id: 's4', observed_at: iso(50) },
    { hat_id: 'private', host_id: 'studio', agent: 'codex', account_id: 'codex:me@example.com', session_id: 's5', observed_at: iso(200) },
    { hat_id: 'robot', host_id: 'robot-dev', agent: 'claude', account_id: 'claude:robot@example.com', session_id: 's6', observed_at: iso(4) },
    { hat_id: 'robot', host_id: 'robot-dev', agent: 'codex', account_id: 'codex:me@example.com', session_id: 's7', observed_at: iso(400) },
  ],
  hosts: [
    { host_id: 'dev', hat_ids: ['acme'], agents: [{ agent: 'claude', account_id: 'claude:me@example.com' }, { agent: 'codex', account_id: 'codex:me@example.com' }] },
    { host_id: 'studio', hat_ids: ['acme', 'private'], agents: [{ agent: 'claude', account_id: 'claude:me@example.com' }, { agent: 'codex', account_id: 'codex:me@example.com' }, { agent: 'grok' }] },
    { host_id: 'robot-dev', hat_ids: ['robot'], agents: [{ agent: 'claude', account_id: 'claude:robot@example.com' }, { agent: 'codex', account_id: 'codex:me@example.com' }] },
  ],
  hosts_without_quota: ['robot-dev'], generated_at: iso(0),
}
const session = (id: string, title: string, over: Record<string, unknown>) => ({ session_id: id, title, host_id: 'dev', hat_id: 'acme', cwd: '/home/dev/acme/platform', agent: 'claude', lifecycle: 'active', activity: 'idle', presumed_parked: false, question_waits: false, operator_attention: 0, parent_handled_questions: 0, created_at: ts, last_event_at: iso(0), ...over })
const SESSIONS = [
  session('s1', 'Upgrade Node to 24', { activity: 'running', git_branch: 'node-24' }),
  session('s2', 'Settlements domain placement', { last_event_at: iso(60 * 3), git_branch: 'settlements-domain' }),
  session('s3', 'Move settlement fixtures', { host_id: 'studio', last_event_at: iso(60 * 24 * 2), git_branch: 'fixtures' }),
]

async function fixtures(context: BrowserContext, screen: Screen) {
  const held: (() => Promise<void>)[] = []
  await context.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method()
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) })
    if (path.startsWith('/api/stream/')) { held.push(() => route.abort().catch(() => {})); return }
    if (path === '/api/capabilities') return json({ mode: 'full', features: ['sessions', 'hats', 'hosts', 'mcp_connections', 'session_defaults', 'web_push', 'skills', 'external_clients'], collector_version: '0.17.0', source_commit: null })
    if (path === '/api/hats') return json(HATS)
    if (path === '/api/hosts') return json(HOSTS)
    if (path === '/api/usage/accounts' || path === '/api/usage/accounts/refresh') return json(screen === 'usage-empty' ? { accounts: [], hats: [], hosts: [], hosts_without_quota: ['dev', 'studio', 'robot-dev'], generated_at: iso(0) } : USAGE)
    if (path === '/api/view/sessions') return json({ sessions: SESSIONS, epoch: 'fixture', revision: 1, waiting: 0, counts: { all: 3, waiting: 0, running: 1, hats: { acme: 3 } } })
    if (path === '/api/settings' && method === 'GET') return json({ public_url: 'https://hennery.example.com', contact: 'mailto:artur@example.com' })
    if (path === '/api/mcp/connections' || path === '/api/delegation/attention' || path === '/api/push/subscriptions') return json([])
    return json({ code: 'not_found', message: 'Unavailable in capture fixture' }, 404)
  })
  return async () => { for (const release of held) await release() }
}

async function fonts(page: Page) {
  await page.evaluate(async () => {
    for (const family of ['Inter', 'Roboto']) for (const weight of [400, 500, 600]) await document.fonts.load(`${weight} 16px "${family}"`, 'Usage')
    await document.fonts.ready
  })
}

let collector: Collector
test.beforeAll(async () => { if (captures) collector = await startCollector() })
test.afterAll(async () => { await collector?.stop() })

for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'light']] as const) for (const screen of SCREENS) test(`capture ${screen} ${width} ${theme}`, async ({ browser }) => {
  test.skip(!captures, 'Set HENNERY_REDESIGN7_CAPTURES to a directory')
  test.skip(screen === 'usage-open' && width === 390, 'the rail is a desktop layout')
  test.skip(screen === 'usage-empty' && theme === 'dark', 'the empty page differs by text only')
  const context = await browser.newContext({ viewport: { width, height: width === 390 ? 844 : 900 }, colorScheme: theme, reducedMotion: 'reduce' })
  await context.addInitScript((value: string) => localStorage.setItem('hennery.hat', value), 'acme')
  const release = await fixtures(context, screen)
  try {
    const page = await context.newPage()
    await page.clock.setFixedTime(new Date(NOW))
    await page.goto(collector.origin + (screen === 'usage-open' ? '/sessions' : '/settings/usage'))
    await expect(page.locator('main')).toBeVisible()
    if (screen === 'usage') {
      await expect(page.getByRole('region', { name: 'Claude Team', exact: true })).toContainText('Close to the 5-hour limit')
      await expect(page.getByRole('table', { name: 'Accounts by host', exact: true })).toContainText('Team, robot@example.com')
      expect(await page.getByRole('table', { name: 'Accounts by host', exact: true }).evaluate(t => t.scrollWidth <= t.parentElement!.clientWidth)).toBe(true)
    } else if (screen === 'usage-empty') await expect(page.getByText(/^No account has reported its limits yet/)).toBeVisible()
    else {
      await expect(page.getByRole('link', { name: /Upgrade Node to 24/ })).toBeVisible()
      const tile = page.getByRole('region', { name: 'Usage by account', exact: true }).getByRole('link', { name: /^Claude Max/ })
      await tile.hover()
      await expect(page.getByRole('dialog', { name: 'Claude Max', exact: true })).toBeVisible()
    }
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    await fonts(page)
    await mkdir(captures!, { recursive: true })
    await page.screenshot({ path: resolve(captures!, `${screen}-${width}-${theme}.png`), fullPage: width === 390 })
  } finally { await release(); await context.close() }
})
