import { StrictMode } from 'react'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import App from '../App'
import { navigate } from '../router'
import { grantEnds } from './ExternalMcp'
import { FULL, json, stubServer } from '../test-server'
const pending = (id = 'request') => ({
  request: { request_id: id, client_id: 'app-id', client_name: '<script>untrusted app</script>', redirect_uri: 'https://client.example/callback', resource: 'https://collector.example/mcp/external/hennery', scope: 'hennery:discover hennery:sessions:read offline_access', expires_at: 9999999999 },
  hats: [{ id: 'hat', name: 'Work' }], hosts: [{ id: 'host', name: 'Agent host' }],
})
// What the shell around the management page reads.
const SHELL = { 'GET /api/capabilities': json(200, FULL), 'GET /api/hats': json(200, []), 'GET /api/hosts': json(200, []) }
const load = 'GET /api/external-oauth/requests/request'
const consent = 'POST /api/external-oauth/consent'
const TITLE = '<script>untrusted app</script> wants to use your Hennery'
beforeEach(() => history.replaceState(null, '', '/external-mcp/consent?request=request'))
afterEach(() => history.replaceState(null, '', '/'))
const group = (name: string) => within(screen.getByRole('group', { name }))
const allow = () => screen.getByRole('button', { name: 'Allow access' })
const summary = () => document.querySelector('.cs-sum [aria-live="polite"]')!
it('keeps older grants reachable through bounded management pages', async () => {
  history.replaceState(null, '', '/settings/apps')
  const rows = Array.from({ length: 100 }, (_, i) => ({ client_id: 'g' + String(i).padStart(3, '0'), label: 'Client ' + i, hat_id: 'hat', roots: [], read_metadata: false, existing_sessions: false, expires_at: 9999999999, revoked: true }))
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, rows), 'GET /api/external-clients?after=g099': json(200, [{ ...rows[0], client_id: 'g100', label: 'Last client', revoked: false }]) })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('button', { name: 'Load more clients' }))
  expect(await screen.findByRole('button', { name: 'Revoke access to Last client' })).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Load more clients' })).toBeNull()
})
/** One hat, one host, one folder: the least that can be allowed. */
async function fill() {
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Work' }))
  await userEvent.click(screen.getByRole('checkbox', { name: 'Agent host' }))
  await userEvent.type(screen.getByLabelText('Folder'), '/project')
}
it('shows real callback identity and never grants existing sessions, conversations, control or an endless access by default', async () => {
  const s = stubServer({ [load]: json(200, pending()) })
  render(<App fetchImpl={s.fetch} />)
  expect(await screen.findByRole('heading', { name: TITLE })).toBeVisible()
  expect(screen.getByText('client.example', { exact: true })).toBeVisible()
  expect(document.querySelectorAll('script')).toHaveLength(0)
  expect(screen.getByLabelText('See sessions')).toBeChecked()
  expect(screen.getByLabelText('Include sessions that already exist')).not.toBeChecked()
  expect(screen.getByLabelText('Read conversations')).not.toBeChecked()
  expect(screen.getByLabelText('Get session updates while you are away')).not.toBeChecked()
  expect(screen.getByLabelText('Start and control sessions')).not.toBeChecked()
  expect(group('Access ends after').getByRole('button', { name: '7 days' })).toHaveAttribute('aria-pressed', 'true')
  expect(group('Access ends after').getByRole('button', { name: 'Never, risky' })).toHaveAttribute('aria-pressed', 'false')
  expect(group('Hats').getByRole('button', { name: 'Choose' })).toHaveAttribute('aria-pressed', 'true')
  expect(group('Hosts').getByRole('button', { name: 'Choose' })).toHaveAttribute('aria-pressed', 'true')
  expect(allow()).toBeDisabled()
  expect(screen.getByText('Choose at least one hat and one host.')).toBeVisible()
  expect(summary()).toHaveTextContent('<script>untrusted app</script> can see sessions it starts, in no hat yet, on no host yet, in no folder yet, for 7 days.')
  expect(s.sent.every(r => r.method === 'GET')).toBe(true)
})
it('captures selected boundaries and blocks duplicate clicks until the result', async () => {
  let finish!: (r: Response) => void
  const s = stubServer({ [load]: json(200, pending()), [consent]: () => new Promise<Response>(resolve => { finish = resolve }) })
  render(<StrictMode><App fetchImpl={s.fetch} /></StrictMode>)
  await fill()
  await userEvent.click(screen.getByLabelText('Include sessions that already exist'))
  expect(summary()).toHaveTextContent('<script>untrusted app</script> can see all sessions, in Work, on Agent host, in /project, for 7 days.')
  await userEvent.dblClick(allow())
  expect(s.sent.filter(r => r.method === 'POST')).toHaveLength(1)
  expect(s.sent.find(r => r.method === 'POST')?.body).toEqual({ request_id: 'request', allow: true, scope: { hat_ids: ['hat'], all_hats: false, roots: [{ host_id: 'host', root: '/project' }], all_hosts: false }, read_metadata: true, existing_sessions: true, expires_in_days: 7 })
  await act(async () => finish(json(400, { code: 'invalid_request', message: 'Expired request' })))
  expect(await screen.findByRole('alert')).toHaveTextContent('Expired request')
})
it('cannot check metadata or existing-session authority absent from requested scope', async () => {
  const p = pending(); p.request.scope = 'hennery:discover'
  const s = stubServer({ [load]: json(200, p) })
  render(<App fetchImpl={s.fetch} />)
  const read = await screen.findByLabelText('See sessions')
  expect(read).not.toBeChecked(); expect(read).toBeDisabled()
  expect(screen.getByLabelText('Include sessions that already exist')).toBeDisabled()
  expect(summary()).toHaveTextContent('<script>untrusted app</script> can only see which hats and hosts it may use')
})
it('requires explicit control and transcript consent and clears both when metadata is removed', async () => {
  const p = pending(); p.request.scope += ' hennery:sessions:control hennery:sessions:transcript'
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill()
  const control = screen.getByLabelText('Start and control sessions')
  const transcript = screen.getByLabelText('Read conversations')
  expect(control).not.toBeChecked(); expect(transcript).not.toBeChecked()
  expect(screen.queryByText(/does not ask before acting/)).toBeNull()
  await userEvent.click(control); await userEvent.click(transcript)
  expect(screen.getByText(/can choose a permission mode in which the agent does not ask before acting/)).toBeVisible()
  expect(summary()).toHaveTextContent('can see, read and control sessions it starts')
  await userEvent.click(screen.getByLabelText('See sessions'))
  expect(control).not.toBeChecked(); expect(control).toBeDisabled()
  expect(transcript).not.toBeChecked(); expect(transcript).toBeDisabled()
  expect(screen.queryByText(/does not ask before acting/)).toBeNull()
  await userEvent.click(screen.getByLabelText('See sessions'))
  await userEvent.click(control); await userEvent.click(transcript)
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ read_metadata: true, read_transcript: true, control_sessions: true, existing_sessions: false })
})
it('cannot grant control or transcripts omitted from requested scopes', async () => {
  const s = stubServer({ [load]: json(200, pending()) })
  render(<App fetchImpl={s.fetch} />)
  expect(await screen.findByLabelText('Start and control sessions')).toBeDisabled()
  expect(screen.getByLabelText('Read conversations')).toBeDisabled()
})
it('denies without requiring a host, root or hat and never sends an allow', async () => {
  const s = stubServer({ [load]: json(200, pending()), [consent]: json(400, { code: 'invalid_request', message: 'Already denied' }) })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('button', { name: 'Deny' }))
  await screen.findByRole('alert')
  expect(s.sent.filter(r => r.method === 'POST')).toHaveLength(1)
  expect(s.sent.at(-1)?.body).toMatchObject({ request_id: 'request', allow: false, existing_sessions: false, expires_in_days: 7 })
  expect(s.sent.at(-1)?.body).not.toHaveProperty('scope')
  expect(s.sent.at(-1)?.body).not.toHaveProperty('never_expires')
})
it('preserves request through login and returns only to the local consent route', async () => {
  const s = stubServer({ [load]: json(401, { code: 'unauthenticated', message: 'Sign in' }) })
  render(<App fetchImpl={s.fetch} />)
  await screen.findByRole('heading', { name: 'Sign in to Hennery' })
  expect(location.pathname).toBe('/login')
  expect(new URLSearchParams(location.search).get('next')).toBe('/external-mcp/consent?request=request')
  expect(s.sent.some(r => r.method === 'POST')).toBe(false)
})
it('a cancelled step-up does not retry consent or change the displayed scope', async () => {
  const s = stubServer({ [load]: json(200, pending()), [consent]: json(403, { code: 'step_up_required', message: 'Confirm' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill(); await userEvent.click(allow())
  await screen.findByRole('dialog')
  await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  expect(s.sent.filter(r => r.method === 'POST')).toHaveLength(1)
  expect(screen.getByLabelText('Folder')).toHaveValue('/project')
})
it('late request data after navigation cannot authorize the old request', async () => {
  let finish!: (r: Response) => void
  const s = stubServer({ [load]: () => new Promise<Response>(r => { finish = r }), 'GET /api/external-oauth/requests/new': json(200, pending('new')) })
  render(<App fetchImpl={s.fetch} />)
  await waitFor(() => expect(s.sent.length).toBe(1))
  act(() => navigate('/external-mcp/consent?request=new'))
  await fill()
  await act(async () => finish(json(200, pending())))
  expect(screen.getByLabelText('Folder')).toHaveValue('/project')
  expect(s.sent.some(r => r.method === 'POST')).toBe(false)
})
it('management revocation needs step-up and updates only the selected grant', async () => {
  history.replaceState(null, '', '/settings/apps')
  const grant = { client_id: 'g', label: 'Remote app', hat_id: 'hat', roots: [{ host_id: 'host', root: '/project' }], read_metadata: true, existing_sessions: false, expires_at: 9999999999, revoked: false }
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, [grant]), 'DELETE /api/external-clients/g': [json(403, { code: 'step_up_required', message: 'Confirm' }), new Response(null, { status: 204 })], 'POST /api/auth/step-up/password': new Response(null, { status: 204 }) })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('button', { name: 'Revoke access to Remote app' }))
  await screen.findByRole('dialog')
  await userEvent.type(screen.getByLabelText('Password'), 'correct password')
  await userEvent.click(screen.getByRole('button', { name: 'Confirm' }))
  expect(await screen.findByText('Revoked', { exact: true })).toBeVisible()
  expect(s.sent.filter(r => r.method === 'DELETE')).toHaveLength(2)
})

it('sends multiple selected hats and hosts without future authority, and / for every folder', async () => {
  const p = pending(); p.hats.push({ id: 'hat2', name: 'Personal' }); p.hosts.push({ id: 'host2', name: 'Second host' })
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Work' }))
  await userEvent.click(screen.getByRole('checkbox', { name: 'Personal' }))
  await userEvent.click(screen.getByRole('checkbox', { name: 'Agent host' }))
  await userEvent.click(screen.getByRole('checkbox', { name: 'Second host' }))
  expect(allow()).toBeDisabled()
  expect(screen.getByText('Enter a folder that starts with /, or / for every folder.')).toBeVisible()
  await userEvent.type(screen.getByLabelText('Folder'), '/')
  expect(summary()).toHaveTextContent('in Work and Personal, on Agent host and Second host, in every folder, for 7 days.')
  await userEvent.click(allow())
  expect(s.sent.find(r => r.method === 'POST')?.body).toMatchObject({ scope: { hat_ids: ['hat', 'hat2'], all_hats: false, roots: [{ host_id: 'host', root: '/' }, { host_id: 'host2', root: '/' }], all_hosts: false }, existing_sessions: false })
})
it('snapshots all current objects and grants future access only through its separate choices', async () => {
  const p = pending(); p.hats.push({ id: 'hat2', name: 'Personal' }); p.hosts.push({ id: 'host2', name: 'Second host' })
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await screen.findByRole('heading', { name: TITLE })
  await userEvent.click(group('Hats').getByRole('button', { name: 'All current' }))
  await userEvent.click(group('Hosts').getByRole('button', { name: 'All current' }))
  expect(screen.getByText('Work and Personal. A new hat needs a new approval.')).toBeVisible()
  expect(screen.getByText('Agent host and Second host. A new host needs a new approval.')).toBeVisible()
  await userEvent.type(screen.getByLabelText('Folder'), '/')
  await userEvent.click(allow())
  expect(s.sent.filter(r => r.method === 'POST').at(-1)?.body).toMatchObject({ scope: { hat_ids: ['hat', 'hat2'], all_hats: false, roots: [{ host_id: 'host', root: '/' }, { host_id: 'host2', root: '/' }], all_hosts: false } })
  await screen.findByRole('alert')
  await userEvent.click(group('Hats').getByRole('button', { name: 'All, including new' }))
  await userEvent.click(group('Hosts').getByRole('button', { name: 'All, including new' }))
  expect(screen.getByText('Hats you create later are included.')).toBeVisible()
  expect(screen.getByText(/Every folder on every host, also hosts you pair later/)).toBeVisible()
  expect(screen.queryByLabelText('Folder')).toBeNull()
  expect(summary()).toHaveTextContent('in every hat, also new ones, on every host, also new ones, for 7 days.')
  await userEvent.click(allow())
  expect(s.sent.filter(r => r.method === 'POST').at(-1)?.body).toMatchObject({ scope: { hat_ids: [], all_hats: true, roots: [], all_hosts: true } })
  await screen.findByRole('alert')
  await userEvent.click(group('Hats').getByRole('button', { name: 'Choose' }))
  await userEvent.click(group('Hosts').getByRole('button', { name: 'Choose' }))
  expect(allow()).toBeDisabled()
})
it('management displays every selected hat and explicit future host authority', async () => {
  history.replaceState(null, '', '/settings/apps')
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, [{ client_id: 'multi', label: 'Multi', hat_id: null, roots: [], scope: { hat_ids: ['hat-one', 'hat-two'], all_hats: false, roots: [], all_hosts: true }, read_metadata: true, existing_sessions: true, expires_at: 9999999999, revoked: false }]) })
  render(<App fetchImpl={s.fetch} />)
  expect(await screen.findByText('hat-one')).toBeVisible()
  expect(screen.getByText('hat-two')).toBeVisible()
  expect(screen.getByText('All workspaces on all current and future hosts.')).toBeVisible()
})
it('sends session capacity only with session control and defaults it to 32', async () => {
  const p = pending(); p.request.scope += ' hennery:sessions:control'
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill()
  expect(screen.queryByRole('group', { name: 'Live sessions at once' })).toBeNull()
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).not.toHaveProperty('session_capacity')
  await userEvent.click(screen.getByLabelText('Start and control sessions'))
  expect(group('Live sessions at once').getByRole('button', { name: '32' })).toHaveAttribute('aria-pressed', 'true')
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ control_sessions: true, session_capacity: 32 })
  await userEvent.click(group('Live sessions at once').getByRole('button', { name: '128' }))
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ control_sessions: true, session_capacity: 128 })
  await userEvent.click(group('Live sessions at once').getByRole('button', { name: 'Custom' }))
  const capacity = screen.getByLabelText('Custom number of live sessions, 1 to 1024')
  expect(capacity).toHaveValue('128')
  await userEvent.clear(capacity); await userEvent.type(capacity, '100')
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ control_sessions: true, session_capacity: 100 })
})
it('management shows each client capacity', async () => {
  history.replaceState(null, '', '/settings/apps')
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, [{ client_id: 'c', label: 'Cap', hat_id: 'hat', roots: [], read_metadata: true, existing_sessions: false, expires_at: 9999999999, revoked: false, control_sessions: true, session_capacity: 40 }]) })
  render(<App fetchImpl={s.fetch} />)
  expect(await screen.findByText('See and control sessions it started, up to 40 at once.', { exact: true })).toBeVisible()
  expect(screen.getByText('High impact', { exact: true })).toBeVisible()
})
it('a custom capacity must be a whole number from 1 to 1024, and clearing it does not leave a stray zero', async () => {
  const p = pending(); p.request.scope += ' hennery:sessions:control'
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill()
  await userEvent.click(screen.getByLabelText('Start and control sessions'))
  await userEvent.click(group('Live sessions at once').getByRole('button', { name: 'Custom' }))
  const capacity = screen.getByLabelText('Custom number of live sessions, 1 to 1024')
  expect(capacity).toHaveValue('32')
  await userEvent.clear(capacity)
  expect(capacity).toHaveValue('')
  expect(allow()).toBeDisabled()
  expect(capacity).toHaveAttribute('aria-invalid', 'true')
  expect(screen.getByText('Enter a number from 1 to 1024.')).toBeVisible()
  await userEvent.type(capacity, '100')
  expect(capacity).toHaveValue('100')
  expect(allow()).toBeEnabled()
  await userEvent.clear(capacity); await userEvent.type(capacity, '2.5')
  expect(allow()).toBeDisabled()
  await userEvent.clear(capacity); await userEvent.type(capacity, '2000')
  expect(allow()).toBeDisabled()
  await userEvent.clear(capacity); await userEvent.type(capacity, '64')
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ control_sessions: true, session_capacity: 64 })
  expect(s.sent.length).toBe(2)
})
it('requires requested Events scope and explicit consent, and clears it with metadata', async () => {
  const p = pending(); p.request.scope += ' hennery:events:subscribe'
  const s = stubServer({ [load]: json(200, p), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill()
  const events = screen.getByLabelText('Get session updates while you are away')
  expect(events).not.toBeChecked()
  await userEvent.click(events)
  expect(summary()).toHaveTextContent(', and gets session updates, for 7 days.')
  await userEvent.click(screen.getByLabelText('See sessions'))
  expect(events).not.toBeChecked(); expect(events).toBeDisabled()
  await userEvent.click(screen.getByLabelText('See sessions'))
  await userEvent.click(events)
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ read_metadata: true, read_events: true })
})
it('disables Events consent when the app did not request its scope', async () => {
  const s = stubServer({ [load]: json(200, pending()) })
  render(<App fetchImpl={s.fetch} />)
  const events = await screen.findByLabelText('Get session updates while you are away')
  expect(events).not.toBeChecked(); expect(events).toBeDisabled()
})
it('an access with no end date is an explicit choice, warned about, sent as such, and not part of a refusal', async () => {
  const s = stubServer({ [load]: json(200, pending()), [consent]: json(400, { code: 'expired', message: 'Expired' }) })
  render(<App fetchImpl={s.fetch} />)
  await fill()
  expect(screen.queryByText(/Access never ends on its own/)).toBeNull()
  await userEvent.click(group('Access ends after').getByRole('button', { name: 'Never, risky' }))
  expect(screen.getByText('Access never ends on its own. It lasts until you revoke it in Settings.')).toBeVisible()
  expect(summary()).toHaveTextContent('in /project, with no end date.')
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ allow: true, expires_in_days: 0, never_expires: true })
  await userEvent.click(group('Access ends after').getByRole('button', { name: '30 days' }))
  expect(screen.queryByText(/Access never ends on its own/)).toBeNull()
  await userEvent.click(allow())
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ allow: true, expires_in_days: 30 })
  expect(s.sent.at(-1)?.body).not.toHaveProperty('never_expires')
  await userEvent.click(group('Access ends after').getByRole('button', { name: 'Never, risky' }))
  await userEvent.click(screen.getByRole('button', { name: 'Deny' }))
  await screen.findByRole('alert')
  expect(s.sent.at(-1)?.body).toMatchObject({ allow: false, expires_in_days: 7 })
  expect(s.sent.at(-1)?.body).not.toHaveProperty('never_expires')
})
it('warns when the app is reached over plain HTTP', async () => {
  const p = pending(); p.request.redirect_uri = 'http://127.0.0.1:4455/callback'
  const s = stubServer({ [load]: json(200, p) })
  render(<App fetchImpl={s.fetch} />)
  expect(await screen.findByText(/reached over plain HTTP/)).toBeVisible()
  expect(screen.getByText('127.0.0.1:4455', { exact: true })).toBeVisible()
})
it('management says a grant with no end date never ends', async () => {
  history.replaceState(null, '', '/settings/apps')
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, [
    { client_id: 'open', label: 'Open app', hat_id: 'hat', roots: [], read_metadata: true, existing_sessions: false, expires_at: null, never_expires: true, revoked: false },
    { client_id: 'dated', label: 'Dated app', hat_id: 'hat', roots: [], read_metadata: true, existing_sessions: false, expires_at: Math.floor(Date.now() / 1000) + 86400 * 3, never_expires: false, revoked: false },
  ]) })
  render(<App fetchImpl={s.fetch} />)
  const open = await screen.findByRole('listitem', { name: 'Open app' })
  expect(within(open).getByText('Never, until revoked', { exact: true })).toBeVisible()
  expect(within(open).getByText('No end date', { exact: true })).toBeVisible()
  const dated = screen.getByRole('listitem', { name: 'Dated app' })
  expect(within(dated).getByText('In 3 days', { exact: true })).toBeVisible()
  expect(within(dated).queryByText('No end date')).toBeNull()
})

it('shows the configured public MCP endpoint instead of the browser origin', async () => {
  history.replaceState(null, '', '/settings/apps')
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, []), 'GET /api/settings': json(200, { public_url: 'https://remote.example' }) })
  render(<App fetchImpl={s.fetch} />)
  const input = await screen.findByRole('textbox', { name: 'Server address' })
  await waitFor(() => expect(input).toHaveValue('https://remote.example/mcp/external/hennery'))
  expect(input).toHaveAttribute('readonly')
  expect(screen.getByRole('button', { name: 'Copy server address' })).toBeEnabled()
  expect(screen.getByText('No app has access.', { exact: true })).toBeVisible()
})

describe('when a grant ends', () => {
  const local = (day: number, hour: number, minute = 0) => new Date(2026, 11, day, hour, minute).getTime()
  const clock = (ms: number) => new Date(ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
  const ends = (ms: number, now: number) => grantEnds({ expires_at: ms / 1000, never_expires: false }, now)

  it('goes by the local calendar and gives the hour when the end is near', () => {
    const now = local(23, 9)
    expect(ends(local(23, 11), now)).toBe(`Today at ${clock(local(23, 11))}`)
    expect(ends(local(24, 8), now)).toBe(`Tomorrow at ${clock(local(24, 8))}`)
    expect(ends(local(25, 8), now)).toBe('In 2 days')
    expect(ends(local(26, 8), now)).toBe('In 3 days')
    expect(ends(local(23, 8, 59), now)).toBe('Ended')
    expect(ends(local(30, 9), now)).toBe(new Date(local(30, 9)).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' }))
  })
})

it('uses explicit project consent and revokes it without touching session access', async () => {
  history.replaceState(null, '', '/settings/apps')
  const grant = { client_id: 'g1', label: 'Reader', hat_id: 'hat', roots: [], read_metadata: false, existing_sessions: false, expires_at: 9999999999, revoked: false }
  const project = { project: 'Lab', hat_id: 'hat', project_id: 'p1', binding: 'b1', revision: 1, consent_id: null }
  const path = '/api/external-clients/g1/work'
  const s = stubServer({ ...SHELL, 'GET /api/external-clients': json(200, [grant]), ['GET ' + path]: json(200, [project]),
    ['POST ' + path]: [json(200, [{ ...project, consent_id: 'consent' }]), json(200, [project])] })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('button', { name: 'Work projects' }))
  expect(await screen.findByText(/\/ Lab$/)).toBeVisible()
  expect(s.sent.every(r => r.method === 'GET')).toBe(true)
  await userEvent.click(screen.getByRole('button', { name: 'Allow read access' }))
  await userEvent.click(await screen.findByRole('button', { name: 'Remove access' }))
  expect(await screen.findByText('No access')).toBeVisible()
  expect(s.sent.filter(r => r.method === 'POST').map(r => r.body)).toEqual([
    { project_id: 'p1', binding: 'b1', revision: 1, consent_id: null, allow: true },
    { project_id: 'p1', binding: 'b1', revision: 1, consent_id: 'consent', allow: false },
  ])
})

it.each([['answer', 'ordinary Work answers'], ['run', 'manual Work runs']])('allows and removes %s only for the selected app project', async (capability, label) => {
  history.replaceState(null, '', '/settings/apps')
  const grant = { client_id: 'g1', label: 'Reader', hat_id: 'hat', roots: [], read_metadata: false, existing_sessions: false, expires_at: 9999999999, revoked: false }
  const project = { project: 'Lab', hat_id: 'hat', project_id: 'p1', binding: 'b1', revision: 1, consent_id: 'read-1', permissions: { events: 'events-1' } }
  const readOnly = { ...project, project: 'Other', project_id: 'p2', consent_id: null }
  const path = '/api/external-clients/g1/work'
  const s = stubServer({
    ...SHELL, 'GET /api/external-clients': json(200, [grant]), ['GET ' + path]: json(200, [project, readOnly]),
    ['POST ' + path]: [json(200, [{ ...project, permissions: { ...project.permissions, [capability]: `${capability}-1` } }, readOnly]), json(200, [project, readOnly])],
  })
  render(<App fetchImpl={s.fetch} />)
  await userEvent.click(await screen.findByRole('button', { name: 'Work projects' }))
  const allow = await screen.findByRole('button', { name: `Allow ${label}` })
  expect(s.sent.every((request) => request.method === 'GET')).toBe(true)
  await userEvent.click(allow)
  await userEvent.click(await screen.findByRole('button', { name: `Remove ${label}` }))
  expect(await screen.findByRole('button', { name: `Allow ${label}` })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Remove change feed' })).toBeVisible()
  const choice = { project_id: 'p1', binding: 'b1', revision: 1, consent_id: 'read-1', capability }
  expect(s.sent.filter((request) => request.method === 'POST').map((request) => request.body)).toEqual([
    { ...choice, allow: true },
    { ...choice, allow: false },
  ])
})
