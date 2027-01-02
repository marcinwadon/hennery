// The UI and MCP client share a real scratch collector. There is no host,
// session permission, runner or agent in this fixture.
import { expect, test, request } from '@playwright/test'
import { startCollector } from './collector'

for (const width of [390, 1440]) {
  test(`Operator grants a project, client imports paused and follows changes at ${width}px`, async ({ browser }) => {
    const app = await startCollector()
    const ctx = await browser.newContext({ baseURL: app.origin, viewport: { width, height: 844 } })
    const remote = await request.newContext({ baseURL: app.origin })
    try {
      const headers = { Origin: app.origin }
      const setup = await ctx.request.post('/api/setup', { headers, data: {
        token: new URL(app.setupLink).hash.slice(1), password: 'correct horse battery staple', public_url: app.origin,
      } })
      expect(setup.status()).toBe(201)
      const hat = (await (await ctx.request.get('/api/hats')).json())[0].id
      const seed = await ctx.request.post(`/api/hats/${hat}/tickets`, { headers, data: {
        project: 'Lab', title: 'Seed', request_key: 'seed',
      } })
      expect(seed.status()).toBe(200)
      const issue = await ctx.request.post('/api/external-clients', { headers, data: {
        label: 'Fixture reader', scope: { hat_ids: [hat], all_hosts: true }, expires_in_days: 1,
      } })
      expect(issue.status()).toBe(201)
      const { token } = await issue.json()
      const call = async (name: string, args: object) => {
        const response = await remote.post('/mcp/external/hennery', {
          headers: { Authorization: 'Bearer ' + token, Accept: 'application/json, text/event-stream' },
          data: { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } },
        })
        expect(response.status()).toBe(200)
        return response.json()
      }
      const page = await ctx.newPage()
      const button = (name: string) => page.getByRole('button', { name, exact: true })
      await page.goto('/settings/apps')
      await button('Work projects').click()
      await button('Allow read access').click()
      await expect(page.getByText('Read only', { exact: true })).toBeVisible()
      expect((await call('work_import', {})).error.message).toBe('unknown_tool')
      for (const label of ['paused intake', 'next-step edits', 'change feed']) {
        await button('Allow ' + label).click()
        await expect(button('Remove ' + label)).toBeVisible()
      }
      await page.reload()
      await button('Work projects').click()
      await expect(page.getByText('Read with permissions', { exact: true })).toBeVisible()
      await expect(button('Remove next-step edits')).toBeVisible()
      expect(await page.locator('.work-access').evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
      const project = (await call('work_capabilities', {})).result.structuredContent.data.projects[0]
      expect(project.runner_revision).toBe(0)
      const scope = { project_id: project.project_id }
      const after = (await call('work_list_tickets', scope)).result.structuredContent.data.snapshot_cursor
      const args = { ...scope, binding: project.binding, expected_runner_revision: 0, capability_id: project.permissions.intake,
        request_key: 'batch', tickets: [{ title: 'Build simulator', external_key: 'SIM-1' }] }
      const receipt = (await call('work_import', args)).result.structuredContent.data
      expect(receipt.state).toBe('committed')
      const changes = (await call('work_changes', { ...scope, after })).result.structuredContent.data
      expect(changes.events).toMatchObject([{ operation_id: receipt.operation_id, reason: 'ticket.paused' }])
      const ticket = (await call('work_get_ticket', { ...scope, ticket_id: receipt.outcome.ticket_ids['SIM-1'] })).result.structuredContent.data
      expect(ticket.status).toBe('paused')
      await button('Remove paused intake').click()
      await expect(button('Allow paused intake')).toBeVisible()
      await expect(button('Remove change feed')).toBeVisible()
      expect((await call('work_import', args)).error.message).toBe('unknown_tool')
      await button('Remove access').click()
      await expect(page.getByText('No access', { exact: true })).toBeVisible()
      expect((await call('work_changes', { ...scope, after })).result.isError).toBe(true)
    } finally {
      await remote.dispose()
      await ctx.close()
      await app.stop()
    }
  })
}
