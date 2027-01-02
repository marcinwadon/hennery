import { expect, test } from '@playwright/test'
import { startCollector } from './collector'

for (const width of [390, 1440]) {
  test('Operator reviews a paused batch and fences a competing edit at ' + width + 'px', async ({ browser }) => {
    const app = await startCollector()
    const ctx = await browser.newContext({ baseURL: app.origin, viewport: { width, height: 844 } })
    try {
      const headers = { Origin: app.origin }
      const setup = await ctx.request.post('/api/setup', { headers, data: {
        token: new URL(app.setupLink).hash.slice(1), password: 'correct horse battery staple', public_url: app.origin,
      } })
      expect(setup.status()).toBe(201)
      const hat = (await (await ctx.request.get('/api/hats')).json())[0].id
      const root = '/api/hats/' + hat
      const seed = await ctx.request.post(root + '/tickets', { headers, data: {
        project: 'Lab', title: 'Seed', request_key: 'seed',
      } })
      expect(seed.status()).toBe(200)
      const page = await ctx.newPage()
      const button = (name: string) => page.getByRole('button', { name, exact: true })
      await page.goto('/work')
      await button('Projects').click()
      await page.getByRole('button', { name: /Lab.*Native Work/ }).click()
      await button('Review plan').click()
      const row = (key: string, milestone: string, deps: string[] = []) => ({
        title: key, external_key: key, milestone, dependencies: deps.map(key => ({ key })),
        criteria: [{ text: 'Record a result' }],
      })
      const sims = ['SIM-A', 'SIM-B']
      const batch = [
        ...sims.map(key => row(key, 'Simulation')),
        ...Array.from({ length: 29 }, (_, i) => row('OFF-' + i, 'Offline', sims)),
        { ...row('GO', 'Bench', ['OFF-28']), manual_gate: true },
        ...Array.from({ length: 10 }, (_, i) => ({ ...row('DEVICE-' + i, 'Bench', ['GO']), resources: ['device'] })),
      ]
      const input = page.getByLabel('Plan JSON', { exact: true })
      const plan = (tickets: object[]) => ({ schema: 1, project: 'Lab', tickets })
      const preview = async (rows: object[]) => {
        await input.fill(JSON.stringify(plan(rows)))
        await button('Preview changes').click()
      }
      await preview(batch)
      const review = page.getByRole('region', { name: 'Plan review' })
      await expect(review.getByRole('article')).toHaveCount(42)
      await expect(review.getByText('Bench · 11', { exact: true })).toBeVisible()
      await expect(review.getByText('Manual GO · human decision required', { exact: true })).toBeVisible()
      const fits = async () => expect(await review.evaluate(el =>
        el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
      await fits()
      await button('Apply 42 paused').click()
      await expect(page.getByText('Applied plan v1 · 42 created · 0 edited · All changes paused', { exact: true })).toBeVisible()
      const list = await (await ctx.request.get(root + '/tickets')).json()
      expect(list.tickets.filter((t: { status: string }) => t.status === 'paused')).toHaveLength(42)
      await button('Close plan').click()
      await button('Review plan').click()
      const change = { ...batch[0], expected_version: 1, title: 'New goal', dependencies: [{ key: 'SIM-B' }] }
      await preview([change])
      await expect(review.getByText('Current · SIM-A', { exact: true })).toBeVisible()
      await expect(review.getByText('Proposed · New goal', { exact: true })).toBeVisible()
      await fits()
      await expect(button('Apply 1 paused')).toBeDisabled()
      const confirm = page.getByRole('checkbox', { name: /I reviewed the edits/ })
      await confirm.check()
      const request = async (action: string, data: object) => {
        const response = await ctx.request.post(root + '/work/plans/' + action, { headers, data })
        expect(response.status()).toBe(200)
        return response.json()
      }
      const { preview_id, digest } = await request('preview', plan([{ ...batch[0], expected_version: 1, title: 'Concurrent' }]))
      await request('apply', { project: 'Lab', preview_id, digest, confirm_changes: true })
      await button('Apply 1 paused').click()
      await expect(review.getByText('This preview is stale. Refresh before reviewing changes.', { exact: true })).toBeVisible()
      await expect(button('Apply 1 paused')).toBeDisabled()
      await preview([{ ...change, expected_version: 2 }])
      await expect(review.getByText('Current · Concurrent', { exact: true })).toBeVisible()
      await confirm.check()
      await button('Apply 1 paused').click()
      await expect(page.getByText('Applied plan v3 · 0 created · 1 edited · All changes paused', { exact: true })).toBeVisible()
    } finally {
      await ctx.close()
      await app.stop()
    }
  })
}
