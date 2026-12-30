// Usage on demand (plan 2026-12-25) against the real binary: two paired
// hosts, each running the scripted stand-in agent, and no session ever
// started. One agent reports its account and limits as Claude does; a
// second answers slowly and with nothing; a third reports as Codex does
// for an account with no bought credits (a report of 2026-12-25).
// The page shows the first and the third as cards read from the hosts,
// the credits as no limit, names the second as not read, and Refresh
// shows it is running, then the same cards. Nothing is mocked. With
// `HENNERY_USAGE_CAPTURES` naming a directory, the 1280 px run saves
// screenshots of the Codex ring and card, light and dark.
import { expect, test, type APIRequestContext, type Page } from '@playwright/test'
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { startCollector, type Collector } from './collector'
import { defaultHostDir, fakeAgent, testHost, type TestHost } from './host'

const PASSWORD = 'correct horse battery staple'

const REPORTING = {
  chunks: [],
  quota_status: { pools: [{ poolId: 'plan', label: 'Plan usage', meters: [{ meterId: 'five_hour', label: '5-hour limit', usedPercent: 62, window: 'PT5H', resetsAt: new Date(Date.now() + 3 * 3600_000).toISOString() }] }] },
  auth_status: { state: 'authenticated', accounts: [{ label: 'Claude Max', email: 'me@example.com', active: true, _meta: { claudeCode: { kind: 'claude_ai', plan: 'max' } } }] },
}
/** Slow, and with nothing to show: each answer after 1.5 s, and empty. */
const HOLLOW = { chunks: [], quota_status: { pools: [] }, quota_delay_ms: 1500 }
/** codex-acp 2.18.0's answer for an account at 4% of its week with no
 *  bought credits: the `balance` meter has nothing remaining and the
 *  status `exceeded`, which is no limit. */
const CODEX_NO_CREDITS = {
  chunks: [],
  quota_status: { pools: [
    { poolId: 'codex', meters: [{ meterId: 'primary', label: 'Weekly limit', usedPercent: 4, window: 'P7D', resetsAt: new Date(Date.now() + 3 * 86_400_000).toISOString() }] },
    { poolId: 'credits', label: 'Credits', state: 'exhausted', meters: [{ meterId: 'balance', unit: 'credits', remaining: 0, status: 'exceeded' }] },
  ] },
  auth_status: { state: 'authenticated', accounts: [{ label: 'ChatGPT Plus', email: 'codex@example.com', active: true, _meta: { codex: { plan: 'plus' } } }] },
}
const CAPTURES = process.env.HENNERY_USAGE_CAPTURES

async function setup(page: Page, collector: Collector) {
  await page.goto(collector.setupLink)
  await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
  await page.getByLabel('Password again', { exact: true }).fill(PASSWORD)
  await page.getByRole('button', { name: 'Set up', exact: true }).click()
  await page.getByRole('button', { name: 'Skip for now', exact: true }).click()
  await expect(page).toHaveURL(`${collector.origin}/sessions`)
}

async function pair(request: APIRequestContext, collector: Collector, host: TestHost, name: string) {
  const code = await (await request.post(`${collector.origin}/api/hosts/pairing-codes`, { headers: { origin: collector.origin } })).json()
  expect(await host.join(`hennery host join ${collector.origin} ${code.code}`, ['--name', name, '--no-runtime'])).toBe(0)
  const configPath = join(defaultHostDir(host.dir), 'host.toml')
  const config = readFileSync(configPath, 'utf8')
  writeFileSync(configPath, `workspace_roots = [${JSON.stringify(realpathSync(host.dir))}]\n${config}`)
  host.run()
  await expect(async () => {
    const hosts = await (await request.get(`${collector.origin}/api/hosts`)).json()
    expect(hosts.find((h: { name: string; connected: boolean }) => h.name === name && h.connected)).toBeTruthy()
  }).toPass({ timeout: 30_000 })
}

for (const [width, appearance] of [[1280, 'light'], [390, 'dark']] as const) {
  test(`usage is read from the hosts without a session at ${width}px ${appearance}`, async ({ browser }) => {
    const collector = await startCollector()
    const reporting = testHost(fakeAgent('claude', REPORTING))
    const hollow = testHost(fakeAgent('codex', HOLLOW))
    const codex = testHost(fakeAgent('codex', CODEX_NO_CREDITS))
    const context = await browser.newContext({ baseURL: collector.origin, viewport: { width, height: width < 768 ? 844 : 900 }, reducedMotion: 'reduce', colorScheme: appearance, deviceScaleFactor: CAPTURES && width >= 768 ? 2 : 1 })
    const page = await context.newPage()
    try {
      await setup(page, collector)
      await pair(context.request, collector, reporting, 'dev-box')
      await pair(context.request, collector, hollow, 'studio')
      await pair(context.request, collector, codex, 'laptop')
      await page.goto('/settings/usage')
      // The card, read from the host after it connected: no session exists.
      const card = page.getByRole('region', { name: 'Claude Max', exact: true })
      await expect(card).toBeVisible()
      await expect(card.getByRole('meter', { name: '5 hours' })).toHaveAttribute('aria-valuenow', '62')
      await expect(card.getByText(/^Reported /)).toBeVisible()
      await expect(card.getByRole('list', { name: 'Hosts signed in to Claude Max' }).getByRole('listitem')).toHaveText([/^dev-box/])
      expect(await (await context.request.get(`${collector.origin}/api/sessions`)).json()).toMatchObject({ sessions: [] })
      // Codex with no bought credits: the week at 4% is its only meter, the
      // credits no limit, no warning; and it is not first, Claude's 62% is.
      const plus = page.getByRole('region', { name: 'ChatGPT Plus', exact: true })
      await expect(plus).toBeVisible()
      await expect(plus.getByRole('meter')).toHaveCount(1)
      await expect(plus.getByRole('meter', { name: 'Week' })).toHaveAttribute('aria-valuenow', '4')
      await expect(plus.getByText('4%', { exact: true })).toBeVisible()
      await expect(plus).not.toContainText(/balanc|credits|Limit reached|Full/i)
      await expect(plus.getByRole('alert')).toHaveCount(0)
      await expect(page.getByRole('region', { name: /^(Claude Max|ChatGPT Plus)$/ })).toHaveText([/^Claude Max/, /^ChatGPT Plus/])
      if (width >= 768) {
        const rail = page.getByRole('region', { name: 'Usage by account' })
        const ring = rail.getByRole('link', { name: /^ChatGPT Plus, 4% of Weekly limit used/ })
        await expect(ring).toBeVisible()
        await expect(ring).toHaveText(/4%/)
        await expect(ring).not.toHaveText(/—/)
        // The svg carries no frame: its class is not Tailwind's `ring` utility.
        await expect(ring.locator('svg')).toHaveCSS('box-shadow', 'none')
      }
      // The slow, empty agent on the other host: named, once the read ends.
      const status = page.getByRole('status')
      await expect(status).toHaveText('Could not read Codex on studio.', { timeout: 20_000 })
      if (CAPTURES && width >= 768) {
        const rail = page.getByRole('region', { name: 'Usage by account' })
        mkdirSync(CAPTURES, { recursive: true })
        for (const theme of ['light', 'dark'] as const) {
          await page.emulateMedia({ colorScheme: theme })
          await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
          await page.screenshot({ path: join(CAPTURES, `usage-codex-page-${width}-${theme}.png`) })
          await plus.screenshot({ path: join(CAPTURES, `usage-codex-card-${width}-${theme}.png`) })
          await rail.screenshot({ path: join(CAPTURES, `usage-codex-rings-${width}-${theme}.png`) })
          // The rail's card, 232 px wide: the week's bar beside its short name.
          await rail.getByRole('link', { name: /^ChatGPT Plus, 4% of Weekly limit used/ }).hover()
          const pop = page.getByRole('dialog', { name: 'ChatGPT Plus', exact: true })
          await expect(pop).toBeVisible()
          await pop.screenshot({ path: join(CAPTURES, `usage-codex-pop-${width}-${theme}.png`) })
          await page.mouse.move(width / 2, 300)
          await expect(pop).toBeHidden()
        }
        await page.emulateMedia({ colorScheme: appearance })
      }
      const table = page.getByRole('table', { name: 'Accounts by host' })
      await expect(table.getByRole('rowgroup').filter({ hasText: 'dev-box' })).toContainText('Max, me@example.com')
      expect(await table.evaluate(t => t.scrollWidth <= t.parentElement!.clientWidth)).toBe(true)
      // Refresh shows it is running, then the same card, and the failure again.
      const refresh = page.getByRole('button', { name: 'Refresh', exact: true })
      await refresh.click()
      const running = page.getByRole('button', { name: 'Refreshing…', exact: true })
      await expect(running).toBeDisabled()
      await expect(running).toHaveAttribute('aria-busy', 'true')
      await expect(status).toHaveText('Reading the limits from the hosts…')
      await expect(refresh).toBeEnabled({ timeout: 20_000 })
      await expect(status).toHaveText('Could not read Codex on studio.')
      await expect(card.getByRole('meter', { name: '5 hours' })).toHaveAttribute('aria-valuenow', '62')
      // The rail takes the same reading, and the page keeps its width.
      if (width >= 768) await expect(page.getByRole('region', { name: 'Usage by account' }).getByRole('link', { name: /^Claude Max, 62% of 5-hour limit used/ })).toBeVisible()
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    } finally {
      await context.close()
      await Promise.all([reporting.stop(), hollow.stop(), codex.stop()])
      await collector.stop()
    }
  })
}
