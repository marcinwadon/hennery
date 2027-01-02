import { expect, test } from '@playwright/test'
import { startCollector, type Collector } from './collector'

let app: Collector | undefined
let origin = process.env.HENNERY_WEB_TEST_ORIGIN
test.beforeAll(async () => { if (!origin) { app = await startCollector(); origin = app.origin } })
test.afterAll(async () => { await app?.stop() })

for (const width of [390, 1440]) {
  test(`Operator grants and revokes peer and app answer access at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    const project = { project: 'Lab', hat_id: 'demo', project_id: 'id-lab', binding: 'binding-7', revision: 1, consent_id: 'read-1' }
    const sessionId = '01900000-0000-4000-8000-000000000001'
    const expires = Math.floor(Date.now() / 1000) + 3600
    const peerPath = '/api/hats/demo/work/decision-peers'
    const appPath = '/api/external-clients/fixture/work'
    const session = { id: sessionId, title: 'Review the release build', host_id: 'host-1', agent: 'codex', cwd: '/srv/work/lab/long-workspace-directory/example/release', lifecycle: 'active' }
    const peers: {
      project_id: string; binding: string; sessions: typeof session[]; sessions_truncated: boolean;
      grants: { id: string; session_id: string; expires_at: number; status: string }[]
    } = { project_id: project.project_id, binding: project.binding, sessions: [session], grants: [], sessions_truncated: false }
    let appAnswer = false
    const writes: string[] = []
    await page.route(origin + '/api/**', async (route) => {
      const request = route.request()
      const url = new URL(request.url())
      const json = (value: unknown) => route.fulfill({ json: value })
      if (request.method() === 'POST' && url.pathname === peerPath) {
        expect(url.searchParams.get('project')).toBe('Lab')
        const body = request.postDataJSON()
        const grant = body.action === 'grant'
        expect(body).toEqual({ project_id: 'id-lab', binding: 'binding-7', session_id: sessionId,
          expected_consent_id: grant ? null : 'peer-answer-1', action: grant ? 'grant' : 'revoke',
          ...(grant ? { ttl_seconds: 3600 } : {}) })
        peers.grants = [{ id: grant ? 'peer-answer-1' : 'peer-revoked-2', session_id: sessionId, expires_at: expires, status: grant ? 'active' : 'revoked' }]
        writes.push('peer ' + body.action)
      }
      if (request.method() === 'POST' && url.pathname === appPath) {
        const body = request.postDataJSON()
        expect(body).toEqual({ project_id: 'id-lab', binding: 'binding-7', revision: 1, consent_id: 'read-1', capability: 'answer', allow: !appAnswer })
        appAnswer = body.allow
        writes.push(appAnswer ? 'app grant' : 'app revoke')
      }
      if (url.pathname === peerPath) return json(peers)
      if (url.pathname === appPath) return json([{ ...project, permissions: appAnswer ? { answer: 'app-answer-1' } : {} }])
      if (url.pathname === '/api/external-clients') return json([{ client_id: 'fixture', label: 'Fixture app', hat_id: 'demo', roots: [], read_metadata: false, existing_sessions: false, revoked: false, expires_at: expires }])
      if (url.pathname === '/api/settings') return json({ public_url: origin })
      if (url.pathname === '/api/capabilities') return json({ mode: 'full', features: ['native_work'] })
      if (url.pathname === '/api/hats') return json([{ id: 'demo', name: 'Demo', colour: '#8a3cbd' }])
      if (url.pathname === '/api/hosts') return json([])
      if (url.pathname === '/api/usage/accounts') return json({ accounts: [], hats: [], hosts_without_quota: [] })
      if (url.pathname.endsWith('/tickets')) return json({ tickets: [], next_cursor: null })
      if (url.pathname.endsWith('/work/projects')) return json({ projects: ['Lab'] })
      if (url.pathname.endsWith('/work/runner')) return json(null)
      if (url.pathname.endsWith('/work-rules')) return json({ rules: [] })
      if (url.pathname.endsWith('/ticket-categories')) return json({ labels: [], milestones: [] })
      if (url.pathname.startsWith('/api/stream/')) return route.abort()
      return json({ sessions: [], epoch: 'test', revision: 1, waiting: 0 })
    })

    await page.goto(origin + '/work?hat=demo&view=rules&project=Lab')
    await expect(page.getByText('Send your request directly in that session. Connected apps use their own Work project permissions.', { exact: true })).toBeVisible()
    await page.getByRole('button', { name: 'Manage session access' }).click()
    const form = page.getByRole('form', { name: 'Grant Work answer access' })
    await expect(form.getByRole('button', { name: 'Grant answer access' })).toBeDisabled()
    await form.getByLabel('Session', { exact: true }).selectOption(sessionId)
    await form.getByLabel('Access duration', { exact: true }).selectOption('3600')
    await expect(form).toContainText('may answer in Lab for 1 hour')
    expect(await page.locator('.wk-peer-access').evaluate((el) => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
    expect(writes).toEqual([])
    await form.getByRole('button', { name: 'Grant answer access' }).click()
    await expect(page.getByText('Answer access granted.', { exact: true })).toBeVisible()
    await page.getByRole('button', { name: 'Revoke answer access for ' + sessionId }).click()
    await expect(page.getByText('Answer access revoked.', { exact: true })).toBeVisible()

    await page.goto(origin + '/settings/apps')
    await page.getByRole('button', { name: 'Work projects' }).click()
    await page.getByRole('button', { name: 'Allow ordinary Work answers' }).click()
    const remove = page.getByRole('button', { name: 'Remove ordinary Work answers' })
    await expect(remove).toBeVisible()
    expect(await page.locator('.work-access').evaluate((el) => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth)).toBe(true)
    await remove.click()
    await expect(page.getByRole('button', { name: 'Allow ordinary Work answers' })).toBeVisible()
    expect(writes).toEqual(['peer grant', 'peer revoke', 'app grant', 'app revoke'])
  })
}
