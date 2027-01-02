import { expect, test } from '@playwright/test'
import { startCollector, type Collector } from './collector'

let app: Collector | undefined
let origin = process.env.HENNERY_WEB_TEST_ORIGIN
test.beforeAll(async () => { if (!origin) { app = await startCollector(); origin = app.origin } })
test.afterAll(async () => { await app?.stop() })

for (const width of [390, 1440]) {
  test(`Find an imported ticket and manage read consent at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    const projection = { external_key: 'SIM-42', ticket_version: 1, label: 'Waiting for the configured host to reconnect', host_ready: false, launch_confirmed: null }
    const ticket = { id: 'one', title: 'Run simulator', hat_id: 'demo', project: 'Lab', status: 'queued', projection, version: 1,
      description: '', original_request: '', next_action: '', labels: [], steps: [], criteria: [], dependencies: [], priority: 2, reviewed_version: 1, updated_at: 1, created_at: 1, result: '' }
    let reads = 0
    const changes: boolean[] = []
    const access = { project: 'Lab', hat_id: 'demo', project_id: 'p', binding: 'b', revision: 1, consent_id: null as string | null }
    await page.route(origin + '/api/**', async route => {
      const request = route.request()
      const path = new URL(request.url()).pathname
      const json = (value: unknown) => route.fulfill({ json: value })
      if (path === '/api/capabilities') return json({ mode: 'full', features: ['native_work'] })
      if (path === '/api/hats') return json([{ id: 'demo', name: 'Demo', colour: '#8a3cbd' }])
      if (path === '/api/hosts') return json([])
      if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [], generated_at: '2026-01-01T00:00:00Z' })
      if (path === '/api/settings') return json({ public_url: origin })
      if (path === '/api/external-clients') return json([{ client_id: 'reader', label: 'Reader', hat_id: 'demo', roots: [], read_metadata: false, existing_sessions: false, expires_at: 9999999999, revoked: false }])
      if (path === '/api/external-clients/reader/work') {
        if (request.method() === 'POST') {
          const body = request.postDataJSON()
          expect(body).toEqual({ project_id: 'p', binding: 'b', revision: 1, consent_id: access.consent_id, allow: !access.consent_id })
          changes.push(body.allow)
          access.consent_id = body.allow ? 'consent' : null
        }
        return json([access])
      }
      if (path.endsWith('/tickets')) return json({ tickets: [ticket, { ...ticket, id: 'two', title: 'Unrelated', projection: null }], next_cursor: null })
      if (path.endsWith('/tickets/one')) return json(ticket)
      if (path.endsWith('/execution')) { reads++; return json({ enabled: true, projection, reason: projection.label, attempts: [] }) }
      if (path.endsWith('/work/runner')) return json(null)
      if (path.endsWith('/sources')) return json({ sources: [] })
      if (path.endsWith('/results')) return json({ results: [] })
      if (path.endsWith('/work-rules')) return json({ rules: [] })
      if (path.endsWith('/ticket-categories')) return json({ labels: [], milestones: [] })
      if (path.startsWith('/api/stream/')) return route.abort()
      return json({ sessions: [], epoch: 'test', revision: 1, waiting: 0 })
    })
    await page.goto(origin + '/work?hat=demo')
    await expect(page.getByText('Unrelated', { exact: true })).toBeVisible()
    await page.getByLabel('Find tickets', { exact: true }).fill('sim-42')
    await expect(page.getByText('Unrelated', { exact: true })).toHaveCount(0)
    const card = page.getByRole('link').filter({ hasText: ticket.title })
    await expect(card).toContainText(projection.label)
    expect(reads).toBe(0)
    await card.click()
    const detail = page.locator('[aria-label="Execution status"]')
    await expect(detail).toContainText('Host offline')
    await expect(detail).toContainText(projection.label)
    expect(await page.locator('.wk-page').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
    await page.goto(origin + '/settings/apps')
    await page.getByRole('button', { name: 'Work projects' }).click()
    await expect(page.getByText('Demo / Lab', { exact: true })).toBeVisible()
    expect(changes).toEqual([])
    await page.getByRole('button', { name: 'Allow read access' }).click()
    await expect(page.getByText('Read only', { exact: true })).toBeVisible()
    expect(await page.locator('.work-access').evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
    await page.getByRole('button', { name: 'Remove access' }).click()
    await expect(page.getByText('No access', { exact: true })).toBeVisible()
    expect(changes).toEqual([true, false])
  })
}
