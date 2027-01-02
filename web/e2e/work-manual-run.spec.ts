import { expect, test } from '@playwright/test'
import type { Execution, Ticket } from '../src/api/work'
import { startCollector, type Collector } from './collector'

let app: Collector | undefined
let origin = process.env.HENNERY_WEB_TEST_ORIGIN
test.beforeAll(async () => { if (!origin) { app = await startCollector(); origin = app.origin } })
test.afterAll(async () => { await app?.stop() })

for (const width of [390, 1440]) {
  test(`Run now launches one Work ticket at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    const base = '/api/hats/demo'
    const ticketPath = base + '/tickets/mix-001'
    const runPath = base + '/work/tickets/mix-001/run'
    let ticket: Ticket = {
      id: 'mix-001', hat_id: 'demo', project: 'mixer', title: 'MIX-001 · Test mixer',
      description: '', original_request: '', authority: '', priority: 2, parent_id: null,
      criteria: [], steps: [], labels: [], dependencies: [], milestone: null, source: null,
      status: 'paused', next_action: '', result: '', version: 3, created_at: 1,
      updated_at: 2, reviewed_version: 1, archived: false,
    }
    const otherPaused = Array.from({ length: 41 }, (_, i): Ticket => ({
      ...ticket, id: `paused-${i}`, title: `Paused fixture ${i}`,
    }))
    const waiting = { ...ticket, id: 'other-queued', title: 'Another queued ticket', status: 'queued' }
    const execution: Execution = { enabled: false, runner_revision: 2, manual_run: null, attempts: [], question: null }
    const writes: string[] = []

    await page.route(origin + '/api/**', async (route) => {
      const request = route.request()
      const path = new URL(request.url()).pathname
      const json = (value: unknown) => route.fulfill({ json: value })
      if (request.method() !== 'GET') writes.push(request.method() + ' ' + path)
      if (request.method() === 'POST' && path === runPath) {
        expect(request.postDataJSON()).toEqual({
          expected_version: 3, runner_revision: 2, request_key: expect.any(String),
        })
        ticket = { ...ticket, status: 'queued', version: 4 }
        execution.manual_run = { state: 'queued' }
        execution.reason = 'Waiting for the configured host to reconnect'
        return json(ticket)
      }
      if (path === '/api/capabilities') return json({ mode: 'full', features: ['native_work'] })
      if (path === '/api/hats') return json([{ id: 'demo', name: 'Demo', colour: '#8a3cbd' }])
      if (path === '/api/hosts') return json([])
      if (path === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [] })
      if (path === ticketPath) return json(ticket)
      if (path === base + '/tickets') return json({ tickets: [ticket, ...otherPaused, waiting], next_cursor: null })
      if (path.endsWith('/execution')) return json(execution)
      if (path.endsWith('/sources')) return json({ sources: [] })
      if (path.endsWith('/results')) return json({ results: [] })
      if (path.endsWith('/work-rules')) return json({ rules: [] })
      if (path.endsWith('/ticket-categories')) return json({ labels: [], milestones: [] })
      if (path.startsWith('/api/stream/')) return route.abort()
      return json({ sessions: [], epoch: 'test', revision: 1, waiting: 0 })
    })

    await page.goto(origin + '/work?hat=demo&ticket=mix-001')
    await expect(page.getByRole('button', { name: 'Run now', exact: true })).toBeVisible()
    await page.getByRole('button', { name: 'More actions', exact: true }).click()
    await page.getByRole('menuitem', { name: 'Run now', exact: true }).click()
    await expect(page.getByText('Manual run queued', { exact: true })).toBeVisible()
    await expect(page.getByText('Waiting for the configured host to reconnect', { exact: true })).toBeVisible()

    ticket = { ...ticket, status: 'working', version: 5 }
    execution.manual_run = { state: 'running', generation: 1 }
    execution.attempts = [{ generation: 1, phase: 'running', checkpoint: '', next_check: null, started_at: 1, session_id: null }]
    execution.reason = null
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(page.getByText('Manual run in progress', { exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeVisible()
    expect(await page.locator('.wk-page').evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true)
    ticket = { ...ticket, status: 'waiting', version: 6 }
    execution.manual_run = null
    execution.projection = { primary_reason: 'wait.review', label: 'Waiting for review', generation: 1, outcome_limit: 12,
      task_state: 'accepted', execution_state: 'waiting', external_key: 'MIX-001', host_ready: true, manual: false,
      launch_confirmed: true, ticket_version: 6 }
    execution.attempts = [{ ...execution.attempts[0], phase: 'stopped', next_check: 1900000000,
      outcome_check: { state: 'wait_review', ci: 'passed', review: 'wrong_head', head: 'a'.repeat(40), version: 5, epoch: 1, at: 1800000000 },
      feedback: { reason: 'review', round: 1, source: 'https://github.com/fake/widget/pull/42',
        observed_head: 'a'.repeat(40), scheduled_at: 1900000000, exhausted: false } }]
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await page.getByRole('button', { name: 'Activity', exact: true }).click()
    await expect(page.getByText('Review · Recheck 1 of 6', { exact: true })).toBeVisible()
    await expect(page.getByText('CI passed · Review wrong_head · Ticket v5', { exact: true })).toBeVisible()
    await expect(page.getByText('Attempts used 1 · Automatic limit 12. Further attempts require operator Run now.', { exact: true })).toBeVisible()
    const head = page.getByText('Worker-reported head ' + 'a'.repeat(40), { exact: true })
    await expect(head).toBeVisible()
    expect(await head.evaluate(e => e.scrollWidth <= e.clientWidth && e.getBoundingClientRect().right <= window.innerWidth)).toBe(true)
    expect(writes).toEqual(['POST ' + runPath])
  })
}
