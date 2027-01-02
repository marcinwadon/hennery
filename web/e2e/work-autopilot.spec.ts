import { expect, test } from '@playwright/test'
import { realpathSync } from 'node:fs'
import { startCollector } from './collector'
import { testHost } from './host'

for (const width of [390, 1440]) {
  test('Plan autopilot requires review and survives reload until stopped at ' + width + 'px', async ({ browser }) => {
    const app = await startCollector()
    const host = testHost()
    const ctx = await browser.newContext({ baseURL: app.origin, viewport: { width, height: 844 } })
    try {
      const headers = { Origin: app.origin }
      const setup = await ctx.request.post('/api/setup', { headers, data: {
        token: new URL(app.setupLink).hash.slice(1), password: 'correct horse battery staple', public_url: app.origin,
      } })
      expect(setup.status()).toBe(201)
      const minted = await (await ctx.request.post('/api/hosts/pairing-codes', { headers })).json()
      expect(await host.join('hennery host join ' + app.origin + ' ' + minted.code, ['--name', 'Fixture', '--no-runtime'])).toBe(0)
      const [paired] = await (await ctx.request.get('/api/hosts')).json()
      const root = '/api/hats/' + paired.default_hat_id
      const runner = await ctx.request.put(root + '/work/runner?project=Lab', { headers, data: {
        host_id: paired.host_id, agent: 'claude', cwd: realpathSync(host.dir), enabled: true, concurrency: 2, revision: 0,
      } })
      expect(runner.status()).toBe(200)
      const post = async (action: string, data: object) => {
        const res = await ctx.request.post(root + '/work/plans/' + action, { headers, data })
        expect(res.status()).toBe(200)
        return res.json()
      }
      const ticket = (key: string) => ({ external_key: key, title: 'Build ' + key, criteria: [{ text: 'Record result' }], resources: ['offline'] })
      const { preview_id, digest } = await post('preview', { project: 'Lab', schema: 1, tickets: [
        ticket('SIM'), { ...ticket('GO'), manual_gate: true }, { ...ticket('Bench'), dependencies: [{ key: 'GO' }] },
      ] })
      await post('apply', { project: 'Lab', preview_id, digest, confirm_changes: true })
      const page = await ctx.newPage()
      const button = (name: string) => page.getByRole('button', { name, exact: true })
      const project = async () => {
        await page.goto('/work')
        await button('Projects').click()
        await page.getByRole('button', { name: /Lab.*Native Work/ }).click()
      }
      await project()
      await button('Autopilot · Off').click()
      const panel = page.getByRole('region', { name: 'Plan autopilot' })
      await expect(panel.getByText('Plan v1 · 1 selected · 2 excluded', { exact: true })).toBeVisible()
      await expect(panel.getByRole('article')).toHaveCount(1)
      await expect(panel.getByText('SIM · v1 · Build SIM', { exact: true })).toBeVisible()
      const enable = button('Enable autopilot for this plan')
      await expect(enable).toBeDisabled()
      await panel.getByLabel('Start delay (minutes)', { exact: true }).fill('10')
      await panel.getByRole('checkbox').check()
      await enable.click()
      await expect(button('Stop autopilot')).toBeVisible()
      await project()
      await expect(button('Autopilot · On')).toBeVisible()
      await expect(panel.getByText('Scheduled. No admissions before the start time.', { exact: true })).toBeVisible()
      expect(await panel.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
      const queue = page.getByRole('region', { name: 'Work maintenance' })
      await button('Work queue').click()
      await expect(button('Drain Work')).toBeDisabled()
      await queue.getByRole('checkbox').check()
      await button('Drain Work').click()
      await expect(queue.getByText('Work drained', { exact: true })).toBeVisible()
      await project()
      await button('Work paused for maintenance').click()
      await expect(button('Resume Work admission')).toBeDisabled()
      await expect(queue.getByText('0 queued · 0 waiting · 0 blocked · 1 open plans', { exact: true })).toBeVisible()
      expect(await queue.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
      await queue.getByRole('checkbox').check()
      await button('Resume Work admission').click()
      await expect(button('Work queue')).toBeVisible()
      await button('Stop autopilot').click()
      await expect(button('Autopilot · Off')).toBeVisible()
      await button('Autopilot · Off').click()
      await expect(panel.getByText('Stopped by operator', { exact: true })).toBeVisible()
      await expect(enable).toHaveCount(0)
      const all = await (await ctx.request.get(root + '/tickets')).json()
      expect(all.tickets.map((t: { status: string }) => t.status)).toEqual(['paused', 'paused', 'paused'])
    } finally {
      await ctx.close()
      await host.stop()
      await app.stop()
    }
  })
}
