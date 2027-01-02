import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it } from 'vitest'
import App from '../../App'
import { hat, host } from '../../test-fixtures'
import { FULL, json, stubServer, type Answer } from '../../test-server'
import type { Ticket } from '../../api/work'

const ticket: Ticket = {
  id: 'ticket-1',
  hat_id: 'hat-b',
  project: 'default',
  title: 'Collect results',
  original_request: 'Collect results',
  description: '',
  authority: '',
  steps: [],
  criteria: [],
  dependencies: [],
  labels: [],
  milestone: null,
  parent_id: null,
  priority: 2,
  created_at: 1,
  updated_at: 2,
  source: null,
  result: '',
  next_action: '',
  status: 'queued',
  version: 3,
  reviewed_version: 1,
  archived: false,
}
const base = '/api/hats/hat-b'
function open(view: string, routes: Record<string, Answer | Answer[]> = {}) {
  history.replaceState(null, '', '/work?hat=hat-b&' + view)
  const server = stubServer({
    'GET /api/capabilities': json(200, { ...FULL, features: ['native_work'] }),
    'GET /api/hats': json(200, [hat()]),
    'GET /api/hosts': json(200, [host()]),
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, { tickets: [ticket], next_cursor: null }),
    ['GET ' + base + '/work-rules']: json(200, { rules: [] }),
    ['GET ' + base + '/work/projects']: json(200, { projects: [] }),
    ['GET ' + base + '/tickets/ticket-1']: json(200, ticket),
    ['GET ' + base + '/tickets/ticket-1/sources']: json(200, { sources: [] }),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, { enabled: true, attempts: [], question: null }),
    ['GET ' + base + '/ticket-categories?project=default']: json(200, { labels: [], milestones: [] }),
    ['GET ' + base + '/work/runner?project=default']: json(200, null),
    ...routes,
  })
  render(<App fetchImpl={server.fetch} />)
  return server
}
/** The "…" menu of the open ticket. */
async function pick(item: string) {
  await userEvent.click(await screen.findByRole('button', { name: 'More actions' }))
  await userEvent.click(screen.getByRole('menuitem', { name: item }))
}
afterEach(() => {
  history.replaceState(null, '', '/')
  localStorage.clear()
})
it('captures a title-only request and retries the same uncertain create with its original key', async () => {
  const server = open('view=new', {
    ['POST ' + base + '/tickets']: [json(503, { code: 'unavailable', message: 'Retry later' }), json(201, ticket)],
  })
  await userEvent.type(await screen.findByLabelText('What should be done?'), ticket.title)
  const create = screen.getByRole('button', { name: 'Create ticket' })
  await userEvent.click(create)
  expect(await screen.findByRole('alert')).toHaveTextContent('Retry later')
  await userEvent.click(create)
  expect(await screen.findByRole('heading', { name: ticket.title })).toBeVisible()
  const requests = server.sent.filter((r) => r.method === 'POST' && r.path === base + '/tickets')
  expect(requests.map((r) => r.body)).toEqual([
    expect.objectContaining({ title: ticket.title, request_key: expect.any(String), criteria: [] }),
    requests[0].body,
  ])
})
it('groups the cards by state with the source line first, across every hat', async () => {
  const other = '/api/hats/hat-other'
  const pull = { ...ticket, id: 'pull', hat_id: 'hat-other', status: 'working' as const, title: 'Settlements domain placement', labels: ['review'],
    source: { url: 'https://github.com/acme/platform/pull/854', provider: 'github' }, linked_sources: 1 }
  const blocked = { ...ticket, id: 'blocked', status: 'blocked' as const, title: 'Rotate the signing keys', next_action: 'Which day can the old key stop working?\n\nThe rest is detail.', priority: 0 }
  const feed = { ...ticket, id: 'feed', status: 'done' as const, title: 'Runbook', source: { url: 'https://status.example.com/incidents/9', provider: 'feed' }, archived: true }
  const server = open('', {
    'GET /api/hats': json(200, [hat(), hat({ id: 'hat-other', name: 'Other' })]),
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, { tickets: [ticket, blocked, feed], next_cursor: null }),
    ['GET ' + other + '/tickets?limit=100&daily=true']: json(200, { tickets: [pull], next_cursor: null }),
  })
  const needsYou = await screen.findByRole('region', { name: 'Needs you' })
  expect(within(needsYou).getByText('Which day can the old key stop working?')).toBeVisible()
  expect(within(needsYou).getByText('Urgent')).toBeVisible()
  const working = screen.getByRole('region', { name: 'In progress' })
  const card = within(working).getByRole('link', { name: /Settlements domain placement/ })
  expect(card).toHaveAttribute('href', '/work?hat=hat-other&ticket=pull')
  expect(within(card).getByTitle('GitHub pull request acme/platform#854, 1 more linked')).toHaveTextContent('GitHub acme/platform#854+1')
  expect(within(card).getByTitle('Other')).toHaveTextContent('O')
  expect(screen.getByRole('region', { name: 'Queued' })).toHaveTextContent('Added here')
  expect(screen.queryByText('Runbook')).toBeNull()
  const sources = screen.getByRole('group', { name: 'Source' })
  expect(within(sources).getByRole('button', { name: /^GitHub/ })).toHaveTextContent('GitHub 1')
  await userEvent.click(within(sources).getByRole('button', { name: /^GitHub/ }))
  expect(screen.queryByText('Rotate the signing keys')).toBeNull()
  expect(screen.getByText('Settlements domain placement')).toBeVisible()
  await userEvent.click(within(sources).getByRole('button', { name: /^GitHub/ }))
  await userEvent.click(screen.getByRole('button', { name: /^Archive/ }))
  expect(await screen.findByText('Runbook')).toBeVisible()
  expect(server.sent.filter((r) => r.path.endsWith('/tickets?limit=100&daily=true')).map((r) => r.path).sort()).toEqual([base + '/tickets?limit=100&daily=true', other + '/tickets?limit=100&daily=true'])
})
it('acknowledges only filtered changes using their observed versions across pages', async () => {
  const late = { ...ticket, id: 'ticket-2', title: 'Validate report', version: 7 }
  const server = open('', {
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, { tickets: [ticket], next_cursor: ticket.id }),
    ['GET ' + base + '/tickets?limit=100&daily=true&after=' + ticket.id]: json(200, { tickets: [late], next_cursor: null }),
    ['POST ' + base + '/tickets/reviewed']: json(204),
  })
  await screen.findByText(late.title)
  await userEvent.click(screen.getByRole('button', { name: /^Changed/ }))
  await userEvent.type(screen.getByLabelText('Find tickets'), 'report')
  await userEvent.click(screen.getByRole('button', { name: 'Mark 1 reviewed' }))
  await waitFor(() => expect(server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/reviewed'))?.body).toEqual({
    tickets: [{ id: late.id, version: late.version }],
  }))
})
it('marks each hat’s changed tickets with that hat, and says what could not be marked', async () => {
  const other = '/api/hats/hat-other'
  const elsewhere = { ...ticket, id: 'ticket-2', hat_id: 'hat-other', title: 'Validate report', version: 5, reviewed_version: 2 }
  const server = open('', {
    'GET /api/hats': json(200, [hat(), hat({ id: 'hat-other', name: 'Other' })]),
    ['GET ' + other + '/tickets?limit=100&daily=true']: json(200, { tickets: [elsewhere], next_cursor: null }),
    ['POST ' + base + '/tickets/reviewed']: json(204),
    ['POST ' + other + '/tickets/reviewed']: json(500, { code: 'internal', message: 'The other hat did not answer.' }),
  })
  await screen.findByText(elsewhere.title)
  await userEvent.click(screen.getByRole('button', { name: /^Changed/ }))
  await userEvent.click(screen.getByRole('button', { name: 'Mark 2 reviewed' }))
  await waitFor(() => expect(server.sent.filter((r) => r.method === 'POST' && r.path.endsWith('/reviewed'))).toHaveLength(2))
  expect(server.sent.find((r) => r.method === 'POST' && r.path === base + '/tickets/reviewed')?.body).toEqual({ tickets: [{ id: ticket.id, version: ticket.version }] })
  expect(server.sent.find((r) => r.method === 'POST' && r.path === other + '/tickets/reviewed')?.body).toEqual({ tickets: [{ id: elsewhere.id, version: elsewhere.version }] })
  expect(await screen.findByRole('status')).toHaveTextContent('Marked 1 reviewed. Those of Other could not be marked.')
  expect(screen.getByRole('alert')).toHaveTextContent('The other hat did not answer.')
})
it('takes a quick request of several lines, titled by the first; Enter sends it', async () => {
  const server = open('', { ['POST ' + base + '/tickets']: json(201, ticket) })
  const field = await screen.findByLabelText('Quick request')
  await userEvent.type(field, 'Check #42{Shift>}{Enter}{/Shift}then fix the failing check')
  expect(field).toHaveValue('Check #42\nthen fix the failing check')
  expect(server.sent.filter((r) => r.method === 'POST')).toHaveLength(0)
  await userEvent.type(field, '{Enter}')
  await waitFor(() => expect(server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/tickets'))?.body).toMatchObject({
    title: 'Check #42', original_request: 'Check #42\nthen fix the failing check',
  }))
})
it('requires a new check when a proposed enabled rule changes', async () => {
  const preview = base + '/work-rules/preview'
  const server = open('view=rules', {
    ['POST ' + preview]: json(200, { matches: 2, existing: 1, issue: null, examples: ['Report received'] }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'New rule' }))
  const dialog = await screen.findByRole('dialog', { name: 'New source' })
  await userEvent.type(within(dialog).getByLabelText('Name'), 'Reports')
  await userEvent.click(within(dialog).getByRole('button', { name: 'Feed' }))
  await userEvent.type(within(dialog).getByLabelText('Feed URL'), 'https://example.org/reports')
  await userEvent.type(within(dialog).getByLabelText('A ticket is finished when'), 'Review report')
  await userEvent.type(within(dialog).getByLabelText('What agents may do without asking'), 'Read reports')
  expect(within(dialog).getByRole('switch', { name: 'Turned on' })).toBeChecked()
  await userEvent.click(within(dialog).getByRole('button', { name: 'Check the source' }))
  await within(dialog).findByRole('button', { name: 'Turn on, open 1 ticket' })
  expect(within(dialog).getByText('First check found 2')).toBeVisible()
  expect(within(dialog).getByText('Report received')).toBeVisible()
  await userEvent.type(within(dialog).getByLabelText('A ticket is finished when'), ' today')
  await within(dialog).findByRole('button', { name: 'Check the source' })
  expect(server.sent.find((r) => r.path === preview)?.body).toMatchObject({
    source: 'https://example.org/reports',
    project: 'default',
    enabled: true,
  })
  expect(server.sent.filter((r) => r.method === 'PUT')).toHaveLength(0)
})
it('shows a pending edited rule check and retries a failed scan without saving', async () => {
  const rule = { id: 'existing', version: 3, project: 'default', name: 'Reports', provider: 'feed',
    source: 'https://example.org/reports', author: '', finish: 'Review reports', authority: 'Read',
    enabled: true, include_existing: true, has_token: false, last_checked_at: null, issue: null }
  let finishScan!: (value: Response) => void
  const scan = new Promise<Response>(resolve => { finishScan = resolve })
  const server = open('view=rules', {
    ['GET ' + base + '/work-rules']: json(200, { rules: [rule] }),
    ['POST ' + base + '/work-rules/preview']: [() => scan, json(200, { matches: 1, existing: 0, examples: [], issue: null })],
  })
  expect(await screen.findByText('Feed, example.org. Not checked yet.')).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Edit' }))
  const dialog = await screen.findByRole('dialog', { name: 'Edit source' })
  await userEvent.type(within(dialog).getByLabelText('A ticket is finished when'), ' today')
  await userEvent.click(within(dialog).getByRole('button', { name: 'Check the changes' }))
  expect(await within(dialog).findByText('Checking the feed for matching work…')).toBeVisible()
  expect(within(dialog).getByRole('button', { name: 'Checking the source…' })).toBeDisabled()
  await act(async () => finishScan(json(200, { matches: 0, existing: 0, examples: [], issue: 'Feed unavailable' })))
  await userEvent.click(await within(dialog).findByRole('button', { name: 'Check again' }))
  expect(await within(dialog).findByRole('button', { name: 'Save changes' })).toBeEnabled()
  expect(server.sent.filter(r => r.method === 'PUT')).toHaveLength(0)
})
it('turns a rule off from its row without touching its token', async () => {
  const rule = { id: 'prs', version: 2, project: 'default', name: 'My open pull requests', provider: 'github', source: 'acme/platform', repositories: ['acme/platform', 'acme/web'],
    observer_host_id: null, author: 'dev', finish: 'Merged', authority: 'Push fixes', enabled: true, include_existing: false, has_token: true, last_checked_at: 1, issue: 'No answer', coverage_gap_since: 1 }
  const server = open('view=rules', {
    ['GET ' + base + '/work-rules']: json(200, { rules: [rule] }),
    ['PUT ' + base + '/work-rules/prs']: json(200, { ...rule, version: 3, enabled: false }),
  })
  const row = (await screen.findByText('My open pull requests')).closest('.ui-row') as HTMLElement
  expect(within(row).getByText('Gap')).toBeVisible()
  expect(row).toHaveTextContent('GitHub, acme/platform, acme/web, opened by dev.')
  await userEvent.click(within(row).getByRole('switch', { name: 'My open pull requests' }))
  const put = await waitFor(() => { const sent = server.sent.find((r) => r.method === 'PUT'); expect(sent).toBeDefined(); return sent })
  expect(put?.body).toMatchObject({ expected_version: 2, enabled: false, repositories: ['acme/platform', 'acme/web'], observer_host_id: null, finish: 'Merged' })
  expect(put?.body).not.toHaveProperty('token')
})
it('keeps unsaved scoped changes editable after a version conflict', async () => {
  const server = open('ticket=ticket-1', {
    ['PATCH ' + base + '/tickets/ticket-1']: json(409, { code: 'conflict', message: 'Ticket changed' }),
  })
  await pick('Edit ticket')
  const dialog = await screen.findByRole('dialog', { name: 'Edit ticket' })
  await userEvent.type(within(dialog).getByLabelText('What should be done?'), ' again')
  const save = within(dialog).getByRole('button', { name: 'Save changes' })
  expect(save).toBeDisabled()
  await userEvent.click(within(dialog).getByLabelText(/Confirm the updated scope/))
  await userEvent.click(save)
  await waitFor(() => expect(within(dialog).getByRole('alert')).toHaveTextContent('Ticket changed'))
  expect(within(dialog).getByLabelText('What should be done?')).toHaveValue(ticket.title + ' again')
  const patch = server.sent.find((r) => r.method === 'PATCH')?.body
  expect(patch).toMatchObject({ expected_version: 3, scope_confirmed: true })
  expect(patch).not.toHaveProperty('project')
})
it('discards an answer drafted before the ticket question changed', async () => {
  const before = { ...ticket, status: 'blocked', next_action: 'Include the draft report?' }
  const after = { ...before, version: 4, next_action: 'Publish the final report?' }
  let current = before
  const server = open('ticket=ticket-1', { ['GET ' + base + '/tickets/ticket-1']: () => json(200, current) })
  await userEvent.type(await screen.findByLabelText('Answer'), 'Yes, include it')
  current = after
  await act(async () => {
    window.dispatchEvent(new Event('focus'))
  })
  await screen.findByText(after.next_action)
  expect(screen.queryByRole('button', { name: 'Send and continue' })).toBeNull()
  await userEvent.click(screen.getByRole('button', { name: 'Review changed question' }))
  expect(screen.getByLabelText('Answer')).toHaveValue('')
  expect(server.sent.some((r) => r.path.endsWith('/answer'))).toBe(false)
})
it('shows every linked source in the strip and can attach another to the ticket', async () => {
  const sha = '0123456789abcdef0123456789abcdef01234567'
  const origin = { ...ticket, source: { url: 'https://example.atlassian.net/browse/BILL-231', provider: 'feed' } }
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, origin),
    ['GET ' + base + '/tickets/ticket-1/sources']: json(200, {
      sources: [
        { url: 'https://github.com/acme/platform/pull/861', external_owner: 'Review desk', observation: 'State: OPEN. Merge: CLEAN. Review: APPROVED. Checks: SUCCESS. Head: ' + sha + '. Unresolved review threads: 0.' },
        { url: origin.source.url, external_owner: null, observation: '' },
      ],
    }),
    ['POST ' + base + '/work-intake']: json(200, ticket),
  })
  const strip = await screen.findByRole('region', { name: 'Sources' })
  const rows = within(strip).getAllByRole('listitem')
  expect(rows[0]).toHaveTextContent('GitHub acme/platform#861Linked laterOpen, approved, checks passed')
  expect(rows[1]).toHaveTextContent('Jira BILL-231Ticket came from hereStatus is not tracked')
  expect(within(rows[0]).getByRole('link', { name: 'Open GitHub pull request acme/platform#861 in a new tab' })).toHaveAttribute('target', '_blank')
  await userEvent.click(screen.getByRole('button', { name: 'Scope and permissions' }))
  expect(screen.getByText('External steward · Review desk')).toBeVisible()
  expect(screen.getByText('Approved').tagName).toBe('DD')
  await userEvent.click(within(strip).getByRole('link', { name: 'Add source' }))
  const dialog = await screen.findByRole('dialog', { name: 'Add source' })
  expect(within(dialog).getByLabelText('Ticket', { selector: 'select' })).toHaveValue(ticket.id)
  await userEvent.type(within(dialog).getByLabelText('Source link'), 'https://example.org/second')
  await userEvent.click(within(dialog).getByRole('button', { name: 'Link to ticket' }))
  await screen.findByRole('heading', { name: ticket.title })
  expect(server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/work-intake'))?.body).toMatchObject({
    url: 'https://example.org/second',
    project: ticket.project,
    ticket_id: ticket.id,
  })
})
it('sends runtime permission answers to the owning session', async () => {
  const question = { ...ticket, status: 'blocked', next_action: 'Answer the pending request in the assigned session' }
  open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, question),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, {
      enabled: true,
      attempts: [],
      runtime_question: { session_id: 'assigned', pending_id: 'ask', kind: 'permission' },
    }),
  })
  expect(await screen.findByRole('link', { name: 'Answer in session' })).toHaveAttribute('href', '/sessions/assigned?pending=ask')
  expect(screen.queryByLabelText('Answer')).toBeNull()
})
it('recovers a lost result while keeping the completed ticket closed', async () => {
  const done = { ...ticket, status: 'done', result: '/api/sessions/worker/artifacts/item/1' }
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, done),
    ['GET ' + base + '/tickets/ticket-1/results']: json(200, {
      results: [
        {
          result: done.result,
          criteria: [],
          at: 2,
          actor: 'worker',
          version: 3,
          kind: 'artifact',
          availability: 'lost',
          href: null,
          check: null,
        },
      ],
      next_before: null,
    }),
    ['PATCH ' + base + '/tickets/ticket-1']: json(200, { ...done, version: 4, result: 'Inspection complete' }),
  })
  expect(await screen.findByText(/^Result lost · Recorded /)).toBeVisible()
  expect(screen.queryByRole('link', { name: 'Download revision' })).toBeNull()
  expect(screen.getByRole('button', { name: 'Accept and archive' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Update result' }))
  const result = screen.getByLabelText('Recovered result or current link')
  await userEvent.clear(result)
  await userEvent.type(result, 'Inspection complete')
  await userEvent.click(screen.getByRole('button', { name: 'Save result record' }))
  await waitFor(() =>
    expect(server.sent.find((r) => r.method === 'PATCH')?.body).toMatchObject({
      result: 'Inspection complete',
      expected_version: 3,
    })
  )
  expect(server.sent.find((r) => r.method === 'PATCH')?.body).not.toHaveProperty('status')
})
it('forgets previously loaded ticket details when the hat is removed', async () => {
  let authorized = true
  open('ticket=ticket-1', {
    ['GET ' + base + '/tickets?limit=100&daily=true']: () =>
      authorized
        ? json(200, { tickets: [ticket], next_cursor: null })
        : json(404, { code: 'ticket_not_found', message: 'Hat unavailable' }),
  })
  await screen.findByRole('heading', { name: ticket.title })
  authorized = false
  await act(async () => {
    window.dispatchEvent(new Event('focus'))
  })
  expect(await screen.findByRole('alert')).toHaveTextContent('Hat unavailable')
  await waitFor(() => expect(screen.queryByRole('heading', { name: ticket.title })).toBeNull())
})
it('preserves attempt history and verifies a deleted session stopped using its generation', async () => {
  const confirmPath = base + '/work/tickets/ticket-1/confirm-stop'
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, {
      enabled: true,
      attempts: [{ generation: 4, phase: 'stopping', session_id: null, checkpoint: 'Saved report', started_at: 20 }],
      stop_verification: { generation: 4, session_id: null },
    }),
    ['POST ' + confirmPath]: json(200, { ...ticket, version: 4 }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Activity' }))
  expect(screen.getByText('Attempt 4 · stopping')).toBeVisible()
  expect(screen.getAllByText('Session deleted')).toHaveLength(2)
  expect(screen.queryByRole('link', { name: 'Open session' })).toBeNull()
  expect(screen.queryByRole('link', { name: 'Inspect the previous session' })).toBeNull()
  await userEvent.click(screen.getByRole('button', { name: 'Record stop verification' }))
  const confirm = screen.getByRole('button', { name: 'Confirm previous session stopped' })
  expect(confirm).toBeDisabled()
  await userEvent.type(screen.getByLabelText('Evidence that the session stopped'), 'Verified process exit on host')
  await userEvent.click(screen.getByLabelText('I verified the previous process can no longer act'))
  await userEvent.click(confirm)
  await waitFor(() =>
    expect(server.sent.find((r) => r.path === confirmPath)?.body).toEqual({
      confirmed: true,
      expected_version: ticket.version,
      generation: 4,
      evidence: 'Verified process exit on host',
      request_key: expect.any(String),
    })
  )
})
it('checks multiple repositories with the selected hat host and no token', async () => {
  const preview = base + '/work-rules/preview'
  const server = open('view=rules', {
    'GET /api/hosts': json(200, [host(), host({ host_id: 'observer', default_hat_id: 'hat-b', name: 'Observer' })]),
    ['POST ' + preview]: json(200, { matches: 1, existing: 0, issue: 'org/two is unavailable', accessible_repositories: 1, examples: [] }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'New rule' }))
  const dialog = await screen.findByRole('dialog', { name: 'New source' })
  expect(within(dialog).queryByLabelText('GitHub read token')).not.toBeInTheDocument()
  const access = within(dialog).getByLabelText('Read GitHub with')
  expect(access).toHaveValue('host:observer')
  expect(access).not.toHaveTextContent('laptop')
  await userEvent.type(within(dialog).getByLabelText('Name'), 'Review')
  const repos = within(dialog).getByLabelText('Repositories')
  await userEvent.type(repos, 'Org/One{Enter}org/two,org/one')
  await userEvent.type(within(dialog).getByLabelText('A ticket is finished when'), 'Merged')
  await userEvent.type(within(dialog).getByLabelText('What agents may do without asking'), 'Review')
  await userEvent.click(within(dialog).getByRole('button', { name: 'Check the source' }))
  await within(dialog).findByRole('button', { name: 'Turn on, open 1 ticket' })
  expect(within(dialog).getByText('1 of 2 repositories checked')).toBeVisible()
  expect(within(dialog).getByText('org/two is unavailable')).toBeVisible()
  const body = server.sent.find((r) => r.path === preview)?.body
  expect(body).toMatchObject({ repositories: ['org/one', 'org/two'], observer_host_id: 'observer' })
  expect(body).not.toHaveProperty('token')
  await userEvent.type(repos, ',org/three')
  expect(within(dialog).getByRole('button', { name: 'Check the source' })).toBeVisible()
})
it('saves a plain request with its full text and opens the ticket', async () => {
  const server = open('', { ['POST ' + base + '/tickets']: json(201, ticket) })
  await userEvent.type(await screen.findByLabelText('Quick request'), 'Check #42 and fix the failing check')
  await userEvent.click(screen.getByRole('button', { name: 'Add to Work' }))
  await waitFor(() => expect(location.search).toContain(ticket.id))
  expect(server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/tickets'))?.body).toMatchObject({
    project: 'default', title: 'Check #42 and fix the failing check', provisional_title: true, authority: expect.stringContaining('merge only after current required approvals, checks and resolved conversations'), original_request: 'Check #42 and fix the failing check',
  })
})
it('shows and saves the observed project authority for a quick request', async () => {
  const authority = 'Stop when the PR is ready for review.'
  const server = open('', {
    ['GET ' + base + '/work/runner?project=default']: json(200, { revision: 3, quick_request_authority: authority }),
    ['POST ' + base + '/tickets']: json(201, ticket),
  })
  await waitFor(() => expect(screen.getByLabelText('Quick request')).toHaveAttribute('title', 'Agents may: ' + authority))
  await userEvent.type(screen.getByLabelText('Quick request'), '#41')
  await userEvent.click(screen.getByRole('button', { name: 'Add to Work' }))
  await waitFor(() => expect(server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/tickets'))?.body)
    .toMatchObject({ authority, expected_runner_revision: 3 }))
})
it('displays the prior answer before resuming the observed question with it', async () => {
  const path = base + '/work/tickets/ticket-1'
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, { ...ticket, status: 'blocked', next_action: 'Which operation?' }),
    ['GET ' + path + '/execution']: json(200, {
      enabled: true, attempts: [], previous_answer: { version: 2, answer: 'Review only' },
    }),
    ['POST ' + path + '/answer']: json(200, { ...ticket, status: 'queued', version: 4 }),
  })
  expect(await screen.findByText('Review only')).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Resume with previous answer' }))
  const body = await waitFor(() => { const sent = server.sent.find((r) => r.method === 'POST' && r.path.endsWith('/answer')); expect(sent).toBeDefined(); return sent?.body })
  expect(body).toMatchObject({ expected_version: ticket.version, previous_answer_version: 2, request_key: expect.any(String) })
  expect(body).not.toHaveProperty('answer')
})

it('renders agent Markdown safely while preserving raw evidence when edited', async () => {
  const evidence = 'Checked **two builds**.\n\n- [Build log](https://example.com/build)\n- Path: `src/work_item.rs`\n\n<script>alert(1)</script>'
  const blocked = { ...ticket, status: 'blocked', next_action: 'Which **build** should continue?\n\n1. Stable\n2. Preview', criteria: [{ text: 'Build verified', evidence }] }
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, blocked),
    ['PATCH ' + base + '/tickets/ticket-1']: json(200, { ...blocked, version: 4 }),
  })
  expect(await screen.findByText('build', { selector: 'strong' })).toBeVisible()
  expect(screen.getByRole('link', { name: 'Build log' })).toHaveAttribute('href', 'https://example.com/build')
  expect(document.querySelector('.work-markdown script')).toBeNull()
  expect(screen.getByText('<script>alert(1)</script>')).toBeVisible()
  expect(screen.getByRole('heading', { name: 'Done when 1 of 1' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Edit evidence' }))
  expect(screen.getByLabelText('Evidence')).toHaveValue(evidence)
  await userEvent.click(screen.getByRole('button', { name: 'Save evidence' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'PATCH')?.body).toMatchObject({ criteria: [{ text: 'Build verified', evidence }] }))
})

it('formats recorded and older results, completion evidence and attempt checkpoints', async () => {
  const done = { ...ticket, status: 'done', result: '**Current result**' }
  const record = (version: number, result: string) => ({ version, result, at: 1, actor: 'worker', kind: 'text', availability: 'available', href: null, check: null, criteria: [{ text: 'Verified', evidence: 'See [Evidence log](https://example.com/log)' }] })
  open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, done),
    ['GET ' + base + '/tickets/ticket-1/results']: json(200, { results: [record(3, '**Current result**'), record(2, 'Legacy line one\nLegacy line two <status>')], next_before: null }),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, { enabled: true, attempts: [
      { generation: 2, checkpoint: 'Checked **build logs**', phase: 'done', started_at: 2, session_id: null },
      { generation: 1, checkpoint: 'Earlier checkpoint', feedback: { reason: 'ci', round: 2, source: 'https://github.com/fake/widget/pull/3', observed_head: 'a'.repeat(40), scheduled_at: 1700000000, exhausted: false }, phase: 'stopped', started_at: 1, session_id: 'previous-session' },
    ] }),
  })
  expect(await screen.findByText('Current result', { selector: 'strong' })).toBeVisible()
  await userEvent.click(screen.getByText('Earlier records · 1'))
  expect(screen.getByText(/^Legacy line one.*Legacy line two <status>$/)).toBeVisible()
  await userEvent.click(screen.getAllByText('Completion evidence')[0])
  expect(screen.getAllByRole('link', { name: 'Evidence log' })[0]).toHaveAttribute('href', 'https://example.com/log')
  await userEvent.click(screen.getByRole('button', { name: 'Activity' }))
  expect(screen.getByRole('heading', { name: 'Attempts 2' })).toBeVisible()
  expect(screen.getByText('CI · Recheck 2 of 6')).toBeVisible()
  expect(screen.getByText('Worker-reported head ' + 'a'.repeat(40))).toBeVisible()
  expect(screen.getByRole('link', { name: 'Open session' })).toHaveAttribute('href', '/sessions/previous-session')
  const earlier = screen.getByText('Earlier checkpoint')
  const recent = screen.getAllByText('build logs', { selector: 'strong' }).at(-1)!
  expect(earlier).not.toBeVisible()
  expect(recent).not.toBeVisible()
  const toggle = screen.getByLabelText('Checkpoint for attempt 1')
  await userEvent.click(toggle)
  expect(earlier).toBeVisible()
  expect(recent).not.toBeVisible()
  await userEvent.click(toggle)
  expect(earlier).not.toBeVisible()
})

it('renders an imported description and linked pull request, including stored observations', async () => {
  const sha = '0123456789abcdef0123456789abcdef01234567'
  const pull = 'https://github.com/example/widgets/pull/42'
  const issue = 'https://example.atlassian.net/browse/UX-42'
  const description = [
    '## Summary', '', 'Check [UX-42] and inspect `widget.ts`.', '',
    '- [x] Validation complete', '', '[UX-42]: ' + issue, '', '<!-- generator marker -->', '', '> [!NOTE]', '> Review the result.',
  ].join('\n')
  open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, { ...ticket, description, original_request: 'Read [the brief](' + issue + ')' }),
    ['GET ' + base + '/tickets/ticket-1/sources']: json(200, { sources: [
      { url: pull, observation: 'State: OPEN. Merge: UNKNOWN. Review: CHANGES_REQUESTED. Checks: SUCCESS. Head: ' + sha + '. Unresolved review threads: 9.' },
      { url: 'https://example.org/report', observation: 'See [logs](https://example.org/logs).' },
    ] }),
  })
  expect(await screen.findByRole('heading', { name: 'Summary' })).toBeVisible()
  expect(screen.getByRole('link', { name: 'UX-42' })).toHaveAttribute('href', issue)
  expect(screen.getByText('widget.ts').tagName).toBe('CODE')
  expect(screen.getByRole('checkbox', { checked: true })).toBeDisabled()
  expect(screen.queryByText(/^<!-- generator marker -->$/)).toBeNull()
  expect(screen.getByText('Note').tagName).toBe('STRONG')
  expect(screen.getByText('Open, changes requested, checks passed')).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Scope and permissions' }))
  expect(screen.getByRole('link', { name: 'example/widgets#42' })).toHaveAttribute('href', pull)
  expect(screen.getByText('Changes requested').tagName).toBe('DD')
  expect(screen.getByText('Unresolved review threads').nextElementSibling).toHaveTextContent('9')
  expect(screen.getByRole('link', { name: sha.slice(0, 8) })).toHaveAttribute('href', 'https://github.com/example/widgets/commit/' + sha)
  expect(screen.getByRole('link', { name: 'logs' })).toHaveAttribute('href', 'https://example.org/logs')
  expect(screen.getByRole('link', { name: 'the brief' })).toHaveAttribute('href', issue)
})

it('discovers runner-only projects and preserves the selected settings when saving', async () => {
  const runner = { revision: 5, enabled: true, concurrency: 8, host_id: 'host-1', cwd: '/scratch/project', agent: 'claude' }
  const server = open('view=rules', {
    ['GET ' + base + '/work/projects']: json(200, { projects: ['open-mercato'] }),
    ['GET ' + base + '/work/runner?project=open-mercato']: json(200, runner),
    ['GET ' + base + '/ticket-categories?project=open-mercato']: json(200, { labels: ['backend'], milestones: [] }),
    ['PUT ' + base + '/work/runner?project=open-mercato']: json(200, { ...runner, revision: 6, concurrency: 6 }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Change project' }))
  const project = await screen.findByRole('combobox', { name: 'Project' })
  await screen.findByRole('option', { name: 'open-mercato' })
  await userEvent.selectOptions(project, 'open-mercato')
  expect(new URLSearchParams(location.search).get('project')).toBe('open-mercato')
  expect(await screen.findByRole('heading', { name: 'open-mercato' })).toBeVisible()
  const agents = screen.getByRole('form', { name: 'How agents work on tickets' })
  const concurrency = await within(agents).findByLabelText('Tickets at the same time')
  expect(concurrency).toHaveValue(8)
  expect(within(agents).getByLabelText('Folder')).toHaveValue('/scratch/project')
  expect(within(agents).getByRole('switch', { name: 'Start work automatically' })).toBeChecked()
  expect(within(agents).getByRole('button', { name: 'Save' })).toBeDisabled()
  expect(screen.getByText('backend')).toBeVisible()
  await userEvent.clear(concurrency)
  await userEvent.type(concurrency, '6')
  expect(server.sent.filter(r => r.method !== 'GET')).toHaveLength(0)
  await userEvent.click(within(agents).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'PUT')).toMatchObject({
    path: base + '/work/runner?project=open-mercato',
    body: expect.objectContaining({ revision: 5, concurrency: 6, enabled: true, cwd: '/scratch/project', agent: 'claude' }),
  }))
})

it('saves what quick requests may do with the rest of the runner unchanged', async () => {
  const runner = { revision: 5, enabled: true, concurrency: 2, host_id: 'host-1', cwd: '/srv/app', agent: 'codex', quick_request_authority: 'Old policy' }
  const server = open('view=rules', {
    ['GET ' + base + '/work/runner?project=default']: json(200, runner),
    ['PUT ' + base + '/work/runner?project=default']: json(200, { ...runner, revision: 6, quick_request_authority: 'Old policy, merged only after approval' }),
  })
  const policy = await screen.findByRole('form', { name: 'What quick requests may do' })
  const text = within(policy).getByRole('textbox')
  expect(text).toHaveValue('Old policy')
  expect(within(policy).getByRole('button', { name: 'Save' })).toBeDisabled()
  await userEvent.type(text, ', merged only after approval')
  await userEvent.click(within(policy).getByRole('button', { name: 'Reset' }))
  expect(text).toHaveValue('Old policy')
  await userEvent.type(text, ', merged only after approval')
  await userEvent.click(within(policy).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'PUT')?.body).toEqual({ revision: 5, enabled: true, concurrency: 2, host_id: 'host-1', cwd: '/srv/app', agent: 'codex', quick_request_authority: 'Old policy, merged only after approval' }))
})

it('clears what quick requests may do with an empty text, and shows what the collector kept instead', async () => {
  const runner = { revision: 5, enabled: true, concurrency: 2, host_id: 'host-1', cwd: '/srv/app', agent: 'codex', quick_request_authority: 'Old policy' }
  const server = open('view=rules', {
    ['GET ' + base + '/work/runner?project=default']: json(200, runner),
    ['PUT ' + base + '/work/runner?project=default']: json(200, { ...runner, revision: 6 }),
  })
  const policy = await screen.findByRole('form', { name: 'What quick requests may do' })
  const text = within(policy).getByRole('textbox')
  await userEvent.clear(text)
  await userEvent.click(within(policy).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'PUT')?.body).toMatchObject({ quick_request_authority: '' }))
  expect(await within(policy).findByRole('alert')).toHaveTextContent('The collector kept a different text; it is shown now.')
  expect(text).toHaveValue('Old policy')
  expect(within(policy).queryByRole('status')).toBeNull()
})
it('keeps URL project scope and supports explicit entry of a new project', async () => {
  const server = open('view=rules&project=url-project', {
    ['GET ' + base + '/work/runner?project=url-project']: json(200, null),
    ['GET ' + base + '/work/runner?project=new-project']: json(200, null),
    ['GET ' + base + '/ticket-categories?project=url-project']: json(200, { labels: [], milestones: [] }),
    ['GET ' + base + '/ticket-categories?project=new-project']: json(200, { labels: [], milestones: [] }),
  })
  expect(await screen.findByRole('heading', { name: 'url-project' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Change project' }))
  expect(screen.getByRole('combobox', { name: 'Project' })).toHaveValue('url-project')
  await userEvent.type(screen.getByLabelText('New project name'), 'new-project')
  await userEvent.click(screen.getByRole('button', { name: 'Use project' }))
  expect(await screen.findByRole('heading', { name: 'new-project' })).toBeVisible()
  expect(new URLSearchParams(location.search).get('project')).toBe('new-project')
  expect(server.sent.filter(r => r.method !== 'GET')).toHaveLength(0)
})

it('follows the hat switch to another hat and its project rules', async () => {
  const other = '/api/hats/hat-other'
  open('view=rules&project=first-only', {
    'GET /api/hats': json(200, [hat(), hat({ id: 'hat-other', name: 'Other' })]),
    ['GET ' + base + '/work/projects']: json(200, { projects: ['first-only'] }),
    ['GET ' + base + '/work/runner?project=first-only']: json(200, null),
    ['GET ' + base + '/ticket-categories?project=first-only']: json(200, { labels: [], milestones: [] }),
    ['GET ' + other + '/tickets?limit=100&daily=true']: json(200, { tickets: [], next_cursor: null }),
    ['GET ' + other + '/work-rules']: json(200, { rules: [] }),
    ['GET ' + other + '/work/projects']: json(200, { projects: ['other-only'] }),
    ['GET ' + other + '/work/runner?project=default']: json(200, null),
    ['GET ' + other + '/ticket-categories?project=default']: json(200, { labels: [], milestones: [] }),
  })
  expect(await screen.findByRole('heading', { name: 'first-only' })).toBeVisible()
  await userEvent.click(within(screen.getByRole('navigation', { name: 'Where you are' })).getByRole('link', { name: 'Work' }))
  await userEvent.click((await screen.findAllByRole('button', { name: 'Other' }))[0])
  expect(await screen.findByRole('heading', { name: 'No tickets in Other' })).toBeVisible()
  await userEvent.click(screen.getByRole('link', { name: 'Project rules' }))
  expect(await screen.findByRole('heading', { name: 'default' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Change project' }))
  expect(await screen.findByRole('option', { name: 'other-only' })).toBeVisible()
  expect(screen.queryByRole('option', { name: 'first-only' })).toBeNull()
})
it('adds and replaces instructions for the next round and can start a paused ticket', async () => {
  const paused = { ...ticket, status: 'paused' as const, next_action: 'Hold' }
  let current: Ticket = paused
  let execution = { enabled: true, attempts: [], question: null, instructions: [] as object[] }
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: () => json(200, current),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: () => json(200, execution),
    ['POST ' + base + '/work/tickets/ticket-1/instruction']: () => {
      current = { ...paused, version: current.version + 1, status: 'queued' }
      execution = {
        ...execution,
        instructions: [{ version: current.version, at: 1, mode: 'append', text: 'Use the staging database' }],
      }
      return json(200, current)
    },
  })
  await screen.findByText('No instructions yet. The next session follows the ticket and its last checkpoint.')
  await userEvent.click(screen.getByRole('button', { name: 'Add instruction' }))
  await userEvent.type(screen.getByLabelText('Instruction'), 'Use the staging database')
  await userEvent.click(screen.getByLabelText('Queue the next round'))
  await userEvent.click(screen.getByRole('button', { name: 'Add to next round' }))
  // A controlled textarea's text content is its value, so the typed text
  // matches the field until the answer takes it down: the list's entry is
  // the one wanted.
  expect(await screen.findByText('Use the staging database', { ignore: 'script, style, textarea' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Change instruction' }))
  expect(screen.getByLabelText('Instruction')).toHaveValue('')
  await userEvent.type(screen.getByLabelText('Instruction'), 'Only write the report')
  await userEvent.click(screen.getByRole('button', { name: 'Replace instructions' }))
  await waitFor(() =>
    expect(server.sent.filter((r) => r.path.endsWith('/instruction')).map((r) => r.body)).toEqual([
      expect.objectContaining({
        expected_version: 3,
        mode: 'append',
        text: 'Use the staging database',
        start_now: true,
        request_key: expect.any(String),
      }),
      expect.objectContaining({ expected_version: 4, mode: 'replace', text: 'Only write the report', start_now: false }),
    ])
  )
})
it('deletes a ticket after confirmation and refuses while a session works on it', async () => {
  const working = { ...ticket, status: 'working' as const }
  let current: Ticket = working
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: () => json(200, current),
    ['DELETE ' + base + '/work/tickets/ticket-1?expected_version=3']: json(200, { deleted: true, id: 'ticket-1' }),
  })
  await pick('Delete ticket')
  const dialog = await screen.findByRole('dialog')
  expect(dialog).toHaveTextContent('A session is still working on this ticket')
  expect(within(dialog).getByRole('button', { name: 'Delete ticket' })).toBeDisabled()
  await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))
  current = { ...ticket, status: 'paused' }
  await act(async () => {
    window.dispatchEvent(new Event('focus'))
  })
  await screen.findByRole('button', { name: 'Resume' })
  await pick('Delete ticket')
  expect(await screen.findByRole('dialog')).toHaveTextContent('This cannot be undone.')
  await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete ticket' }))
  await waitFor(() => expect(location.search).toBe('?hat=hat-b'))
  expect(server.sent.some((r) => r.method === 'DELETE')).toBe(true)
})

it('records manual GO through the operator action with a verification note', async () => {
  let gate: Ticket = { ...ticket, manual_gate: true, status: 'paused', next_action: 'Review the gate' }
  const go = base + '/work/tickets/ticket-1/go'
  const server = open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: () => json(200, gate),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, { enabled: false, runner_revision: 4, attempts: [], question: null }),
    ['POST ' + go]: () => {
      gate = { ...gate, version: gate.version + 1, status: 'done', result: 'GO' }
      return json(200, gate)
    },
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Review GO' }))
  expect(screen.queryByRole('button', { name: 'Resume' })).toBeNull()
  expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull()
  const form = screen.getByRole('form', { name: 'Approve GO' })
  expect(within(form).getByRole('button', { name: 'Approve GO' })).toBeDisabled()
  await userEvent.type(within(form).getByLabelText('Verification note'), 'Validated the rollback plan')
  await userEvent.click(within(form).getByRole('button', { name: 'Approve GO' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'POST' && r.path === go)?.body)
    .toMatchObject({ expected_version: ticket.version, note: 'Validated the rollback plan' }))
})

it('requests and stops a single manual run while autostart is off', async () => {
  const exec = base + '/work/tickets/ticket-1'
  const item = base + '/tickets/ticket-1'
  let current: Ticket = { ...ticket, status: 'paused' }
  let manualRun: { state: 'queued' | 'running'; generation?: number } | null = null
  let requests = 0
  const server = open('ticket=ticket-1', {
    ['GET ' + item]: () => json(200, current),
    ['GET ' + exec + '/execution']: () => json(200, {
      enabled: false, runner_revision: 4, attempts: [], manual_run: manualRun, question: null,
      reason: manualRun?.state === 'queued' ? 'Waiting for the configured host to reconnect' : null,
    }),
    ['POST ' + exec + '/run']: () => {
      if (++requests === 1) return json(503, { code: 'unavailable', message: 'Retry later' })
      current = { ...current, status: 'queued', version: 4 }
      manualRun = { state: 'queued' }
      return json(200, current)
    },
    ['PATCH ' + item]: () => {
      current = { ...current, status: 'paused', version: 6 }
      manualRun = null
      return json(200, current)
    },
  })

  await pick('Run now')
  expect(await screen.findByRole('alert')).toHaveTextContent('Retry later')
  await userEvent.click(screen.getByRole('button', { name: 'Run now' }))
  expect(await screen.findByText('Manual run queued')).toBeVisible()
  expect(screen.getByText('Waiting for the configured host to reconnect')).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull()
  const runs = server.sent.filter((r) => r.method === 'POST' && r.path === exec + '/run')
  expect(runs.map((r) => r.body)).toEqual([
    { expected_version: 3, runner_revision: 4, request_key: expect.any(String) },
    runs[0].body,
  ])
  expect(server.sent.some((r) => r.method === 'PUT')).toBe(false)

  current = { ...current, status: 'working', version: 5 }
  manualRun = { state: 'running', generation: 1 }
  await act(async () => { window.dispatchEvent(new Event('focus')) })
  expect(await screen.findByText('Manual run in progress')).toBeVisible()
  expect(screen.queryByText('Automatic execution is disabled.')).toBeNull()
  await userEvent.click(screen.getByRole('button', { name: /^Stop$/ }))
  const form = screen.getByRole('form', { name: 'Stop manual run' })
  await userEvent.type(within(form).getByLabelText('Reason or next move'), 'Stop this attempt')
  await userEvent.click(within(form).getByRole('button', { name: 'Confirm' }))
  await waitFor(() => expect(server.sent.find((r) => r.method === 'PATCH' && r.path === item)?.body).toMatchObject({
    expected_version: 5, status: 'paused', next_action: 'Stop this attempt', request_key: expect.any(String),
  }))
})

it('explains why a paused ticket cannot run when a dependency still needs its GO', async () => {
  open('ticket=ticket-1', {
    ['GET ' + base + '/tickets/ticket-1']: json(200, {
      ...ticket, status: 'paused', dependencies: ['gate'],
      dependency_blockers: [{ id: 'gate', title: 'Review prerequisite', status: 'paused' }],
    }),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, {
      enabled: false, runner_revision: 4, manual_run_blocker: 'Waiting for prerequisites', attempts: [], question: null,
    }),
  })
  expect(await screen.findByText('Waiting for Review prerequisite.')).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull()
  await userEvent.click(screen.getByRole('button', { name: 'More actions' }))
  expect(screen.queryByRole('menuitem', { name: 'Run now' })).toBeNull()
})

it('saves project-scoped Codex settings selected from the host catalog', async () => {
  const runner = { revision: 5, enabled: false, concurrency: 1, host_id: 'host-1', cwd: '/srv/app', agent: 'codex' }
  const offer = (id: string, value: string, name: string) => ({
    id, category: id, name, type: 'select', currentValue: value, options: [{ value, name }],
  })
  const server = open('view=rules', {
    ['GET ' + base + '/work/runner?project=default']: json(200, runner),
    ['PUT ' + base + '/work/runner?project=default']: json(200, { ...runner, revision: 6 }),
    'POST /api/hosts/host-1/runtime-catalog?agent=codex&cwd=%2Fsrv%2Fapp': json(200, {
      agent: 'codex', adapter_revision: 'fixture', freshness: 'fresh', defaults: {},
      security: { known: true, axes: {} },
      config_options: [
        offer('model', 'test-model', 'Test model'),
        offer('mode', 'agent-full-access', 'Full Access'),
        offer('reasoning_effort', 'high', 'High'),
      ],
    }),
  })
  const form = await screen.findByRole('form', { name: 'How agents work on tickets' })
  await userEvent.click(within(form).getByRole('button', { name: 'Load runtime options' }))
  await within(form).findByRole('option', { name: 'Full Access' })
  await userEvent.selectOptions(within(form).getByLabelText('Model'), 'test-model')
  await userEvent.selectOptions(within(form).getByLabelText('Permission mode'), 'agent-full-access')
  expect(within(form).getByText(/Access can include other repositories/)).toBeVisible()
  await userEvent.selectOptions(within(form).getByLabelText('Effort'), JSON.stringify({ axis: 'reasoning_effort', value: 'high' }))
  expect(server.sent.some(r => r.method === 'PUT')).toBe(false)
  await userEvent.click(within(form).getByRole('button', { name: 'Save' }))
  await waitFor(() => expect(server.sent.find(r => r.method === 'PUT')?.body).toMatchObject({
    enabled: false, revision: 5, agent: 'codex',
    session_config: { model: 'test-model', mode: 'agent-full-access', effort: { axis: 'reasoning_effort', value: 'high' } },
  }))
})

it('grants and revokes ordinary Work answers for one peer in the selected project', async () => {
  const path = base + '/work/decision-peers?project=lab'
  const session = { id: 'peer-1', title: 'Build review', agent: 'codex', host_id: 'host-1', cwd: '/srv/code', lifecycle: 'parked' }
  const empty = { project_id: 'project-lab', binding: 'binding-7', sessions: [session], grants: [], sessions_truncated: false }
  const active = { id: 'consent-1', session_id: session.id, expires_at: Math.floor(Date.now() / 1000) + 3600, status: 'active' }
  const revoked = { ...active, id: 'consent-2', status: 'revoked' }
  let finish!: (response: Response) => void
  const server = open('view=rules&project=lab', {
    ['GET ' + base + '/ticket-categories?project=lab']: json(200, { labels: [], milestones: [] }),
    ['GET ' + base + '/work/runner?project=lab']: json(200, null),
    ['GET ' + path]: json(200, empty),
    ['POST ' + path]: [
      () => new Promise<Response>((resolve) => { finish = resolve }),
      json(200, { ...empty, grants: [revoked] }),
      json(200, { ...empty, grants: [{ ...active, id: 'consent-3' }] }),
    ],
  })

  await userEvent.click(await screen.findByRole('button', { name: 'Manage session access' }))
  const form = await screen.findByRole('form', { name: 'Grant Work answer access' })
  expect(within(form).getByRole('button', { name: 'Grant answer access' })).toBeDisabled()
  await userEvent.selectOptions(within(form).getByLabelText('Session'), session.id)
  await userEvent.selectOptions(within(form).getByLabelText('Access duration'), '3600')
  expect(form).toHaveTextContent('peer-1 may answer in lab for 1 hour')
  expect(form).toHaveTextContent('/srv/code')
  expect(server.sent.some((request) => request.method === 'POST')).toBe(false)
  await userEvent.dblClick(within(form).getByRole('button', { name: 'Grant answer access' }))
  const writes = () => server.sent.filter((request) => request.method === 'POST' && request.path === path).map((request) => request.body)
  const choice = { project_id: 'project-lab', binding: 'binding-7', session_id: session.id }
  expect(writes()).toEqual([{ ...choice, expected_consent_id: null, action: 'grant', ttl_seconds: 3600 }])
  await act(async () => finish(json(200, { ...empty, grants: [active] })))
  await userEvent.click(await screen.findByRole('button', { name: 'Revoke answer access for peer-1' }))
  expect(await screen.findByText('Answer access revoked.')).toBeVisible()
  expect(screen.getByRole('list', { name: 'Session answer grants' })).toHaveTextContent('Revoked')
  await userEvent.click(within(form).getByRole('button', { name: 'Grant answer access' }))
  await waitFor(() => expect(writes()).toEqual([
    { ...choice, expected_consent_id: null, action: 'grant', ttl_seconds: 3600 },
    { ...choice, expected_consent_id: 'consent-1', action: 'revoke' },
    { ...choice, expected_consent_id: 'consent-2', action: 'grant', ttl_seconds: 3600 },
  ]))
})

it('requires a new read and choice after another operator changes a peer consent', async () => {
  const path = base + '/work/decision-peers?project=default'
  const peer = { id: 'peer-1', title: 'Review', agent: 'codex', host_id: 'host-1', cwd: '/srv/code', lifecycle: 'active' }
  const access = { project_id: 'p1', binding: 'b1', sessions: [peer], grants: [], sessions_truncated: false }
  const server = open('view=rules', {
    ['GET ' + path]: [json(200, access), json(200, { ...access, binding: 'b2' })],
    ['POST ' + path]: json(409, { code: 'stale_binding', message: 'Project binding changed' }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Manage session access' }))
  await userEvent.selectOptions(await screen.findByLabelText('Session'), peer.id)
  await userEvent.click(screen.getByRole('button', { name: 'Grant answer access' }))
  expect(await screen.findByText(/^Project binding changed/)).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Grant answer access' })).toBeNull()
  await userEvent.click(screen.getByRole('button', { name: 'Refresh session access' }))
  expect(await screen.findByRole('button', { name: 'Grant answer access' })).toBeDisabled()
  expect(server.sent.filter((request) => request.method === 'POST' && request.path === path)).toHaveLength(1)
})

it('can revoke a peer by exact ID outside the recent access page', async () => {
  const path = base + '/work/decision-peers?project=default'
  const exact = path + '&session_id=older-peer'
  const latest = { project_id: 'p1', binding: 'b1', sessions: [], grants: [], sessions_truncated: false, grants_truncated: true }
  const peer = { id: 'older-peer', title: null, agent: 'codex', host_id: 'host-1', cwd: '/srv/code', lifecycle: 'active' }
  const consent = { id: 'older-consent', session_id: peer.id, expires_at: Math.floor(Date.now() / 1000) + 3600, status: 'active' }
  const found = { ...latest, sessions: [peer], grants: [consent], grants_truncated: false }
  const server = open('view=rules', {
    ['GET ' + path]: json(200, latest),
    ['GET ' + exact]: json(200, found),
    ['POST ' + exact]: json(200, { ...found, grants: [{ ...consent, id: 'revoked-consent', status: 'revoked' }] }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Manage session access' }))
  await userEvent.type(await screen.findByLabelText('Exact session ID'), peer.id)
  await userEvent.click(screen.getByRole('button', { name: 'Find session' }))
  expect(await screen.findByRole('option', { name: 'Untitled session · older-peer' })).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Revoke answer access for older-peer' }))
  expect(await screen.findByText('Answer access revoked.')).toBeVisible()
  expect(server.sent.find((request) => request.method === 'POST' && request.path === exact)?.body).toEqual({
    project_id: 'p1', binding: 'b1', session_id: peer.id, expected_consent_id: consent.id, action: 'revoke',
  })
})

it('finds an imported key on a later page without fetching card execution individually', async () => {
  const projection = { external_key: 'OFF-029', ticket_version: 3, label: 'Waiting for the configured host to reconnect' }
  const late = { ...ticket, id: 'later', title: 'Check simulator', projection }
  const server = open('', {
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, { tickets: [ticket], next_cursor: ticket.id }),
    ['GET ' + base + '/tickets?limit=100&daily=true&after=' + ticket.id]: json(200, { tickets: [late], next_cursor: null }),
  })
  await screen.findByText(late.title)
  await userEvent.type(screen.getByLabelText('Find tickets'), 'off-029')
  expect(screen.getByText(late.title)).toBeVisible()
  expect(screen.queryByText(ticket.title)).toBeNull()
  expect(screen.getByText(projection.label)).toBeVisible()
  expect(server.sent.some(r => r.path.endsWith('/execution'))).toBe(false)
})

it('separates evidence, admission, live permission, worker and config from ordinary waits', async () => {
  const shape = (key: string, reason: string, state: string, extras = {}) => ({
    ...ticket, id: key, title: 'Card ' + key, projection: { primary_reason: reason, execution_state: state, label: reason, worker_question: key === 'worker' }, ...extras,
  })
  const tickets = [
    shape('worker', 'operator.answer', 'waiting', { status: 'blocked' }),
    shape('pending', 'operator.runtime', 'waiting', { status: 'blocked' }),
    shape('live', 'attempt.running', 'running', { status: 'working' }),
    shape('go', 'operator.go', 'waiting', { manual_gate: true, status: 'paused' }),
    shape('locked', 'dependency.open', 'waiting', { manual_gate: true, status: 'paused' }),
    shape('ready', 'queue.ready', 'queued'),
    shape('ci', 'wait.unspecified', 'waiting', { status: 'waiting' }),
    shape('offline', 'wait.host', 'waiting'),
    shape('capacity', 'capacity.project', 'queued'),
    shape('delivery', 'wait.delivery', 'waiting'),
    shape('proof', 'ticket.closed', 'stopped', { status: 'done', proof: { total: 3, recorded: 3, verified: true } }),
    shape('legacy', 'ticket.closed', 'stopped', { status: 'done' }),
  ]
  const common = { hat_id: ticket.hat_id, session_id: 'session', project: ticket.project, at: 2 }
  open('', {
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, { tickets, next_cursor: null, inbox: { items: [
      { ...common, id: 'perm', subject: 'permission', kind: 'runtime', ticket_id: 'pending' },
      { ...common, id: 'cfg', subject: 'runner', kind: 'config' },
      { ...common, id: 'foreign', subject: 'hidden', kind: 'config', hat_id: 'wrong' },
    ] } }),
  })
  const needs = await screen.findByRole('region', { name: 'Needs you' })
  expect(within(needs).getAllByRole('link')).toHaveLength(3)
  for (const [section, count] of [['Running', 1], ['Ready to run', 1], ['Awaiting external', 4], ['Verified outcomes', 1], ['Other tasks', 2]] as const) {
    expect(within(screen.getByRole('region', { name: section })).getAllByRole('link')).toHaveLength(count)
  }
  await userEvent.click(screen.getByRole('button', { name: 'Inbox 4' }))
  expect(screen.getByRole('link', { name: /Live request/ })).toHaveAttribute('href', '/sessions/session?pending=perm')
  expect(screen.getByRole('link', { name: /Review runner/ })).toHaveAttribute('href', '/work?hat=hat-b&decision=config&target=cfg')
  expect(screen.getByRole('link', { name: /Manual GO/ })).toHaveAttribute('href', '/work?hat=hat-b&decision=go&target=go')
  expect(screen.queryByText(/hidden|offline|delivery|locked/)).toBeNull()
  await userEvent.selectOptions(screen.getByLabelText('Risk'), 'question')
  expect(screen.getByRole('link', { name: /Card worker/ })).toBeVisible()
  expect(screen.queryByRole('link', { name: /Manual GO/ })).toBeNull()
})

it('preserves successful hats and blocks actions on a stale read', async () => {
  let failed = false
  open('', {
    'GET /api/hats': json(200, [hat(), hat({ id: 'other', name: 'Other' })]),
    'GET /api/hats/other/tickets?limit=100&daily=true': json(403, { code: 'denied', message: 'Unavailable scope' }),
    ['GET ' + base + '/tickets?limit=100&daily=true']: () => failed ? json(503, { code: 'failed', message: 'No data' }) : json(200, { tickets: [ticket], next_cursor: null }),
  })
  expect(await screen.findByText(/^Other · Unavailable · Unavailable scope/)).toBeVisible()
  await userEvent.click(await screen.findByRole('link', { name: /Collect results/ }))
  await screen.findByRole('heading', { name: ticket.title })
  failed = true
  await act(async () => { window.dispatchEvent(new Event('focus')) })
  await screen.findByText(/^Stale · Refresh before acting/)
  expect(screen.queryByRole('button', { name: 'More actions' })).toBeNull()
  expect(screen.queryByLabelText('Quick request')).toBeNull()
  expect(screen.getByRole('heading', { name: ticket.title })).toBeVisible()
})

it('shows a privileged proposal only for fresh explicit review and never retries a conflict', async () => {
  const path = base + '/work/decisions/config/change'
  const snapshot = { nonce: 'one-use', expires_at: Math.floor(Date.now() / 1000) + 60,
    decision: { id: 'change', subject: 'runner', kind: 'config', project: 'Lab', hat_id: ticket.hat_id, session_id: 'author',
      current: { agent: 'before' }, proposed: { agent: 'after' } } }
  const server = open('decision=config&target=change', {
    ['GET ' + path]: json(200, snapshot), ['POST ' + path]: json(409, { code: 'work_conflict', message: 'Reload settings' }),
  })
  await screen.findByText('before')
  expect(screen.getByText('after')).toBeVisible()
  await userEvent.click(screen.getByRole('button', { name: 'Apply Work settings' }))
  await screen.findByText(/^Reload settings/)
  expect(screen.getByRole('button', { name: 'Apply Work settings' })).toBeDisabled()
  expect(server.sent.filter(r => r.method === 'POST' && r.path === path).map(r => r.body)).toEqual([
    { nonce: 'one-use', expires_at: snapshot.expires_at, choice: 'accept' },
  ])
})

it('opens the full stopped-worker question without a transcript and submits only the reviewed choice', async () => {
  const path = base + '/work/decisions/answer/' + ticket.id
  const prompt = 'May I implement the simulator after a paused import?'
  const snapshot = { nonce: 'one-shot', expires_at: Math.floor(Date.now() / 1000) + 60,
    decision: { id: ticket.id, title: ticket.title, kind: 'answer', project: ticket.project, hat_id: ticket.hat_id, generation: 1, phase: 'stopped', version: 4, next_action: prompt } }
  const server = open('', {
    ['GET ' + base + '/tickets?limit=100&daily=true']: json(200, {
      tickets: [{ ...ticket, version: 4, status: 'blocked', next_action: 'May I implement…', projection: { primary_reason: 'operator.answer', worker_question: true, phase: 'stopped' } }],
      next_cursor: null,
    }),
    ['GET ' + path]: json(200, snapshot), ['POST ' + path]: json(200, { status: 'queued', version: 5 }),
  })
  await userEvent.click(await screen.findByRole('button', { name: 'Inbox 1' }))
  await userEvent.click(screen.getByRole('link', { name: /Question · Collect results/ }))
  await screen.findByText(prompt)
  expect(screen.getByRole('link', { name: /Inspect ticket and proof · attempt 1 · stopped/ })).toHaveAttribute('href', '/work?hat=hat-b&ticket=ticket-1')
  await userEvent.type(screen.getByLabelText('Answer'), 'Implement this simulator only')
  await userEvent.dblClick(screen.getByRole('button', { name: 'Send and continue' }))
  await screen.findByText(/queued · v5$/)
  expect(server.sent.filter(r => r.method === 'POST' && r.path === path).map(r => r.body)).toEqual([
    { nonce: snapshot.nonce, expires_at: snapshot.expires_at, choice: 'answer', note: 'Implement this simulator only' },
  ])
  expect(server.sent.some(r => r.path.includes('/transcript'))).toBe(false)
})

it('requires explicit observer selection for each GitHub target and shows changed facts without applying them', async () => {
  const url = 'https://github.com/fake/widget/pull/7'
  const facts = { url, provider: 'github', state: 'open', kind: 'pull', head: 'a'.repeat(40), body: 'old requirements' }
  const server = open('view=delegate', {
    'GET /api/hosts': json(200, [host({ capabilities: ['work_github_read'] }),
      host({ name: 'Lab observer', host_id: 'pair', default_hat_id: 'hat-b', capabilities: ['work_github_read'] })]),
    ['POST ' + base + '/work/origins']: json(200, ticket),
    ['GET ' + base + '/work/tickets/ticket-1/execution']: json(200, { enabled: false, attempts: [], origin: {
      observer: 'pair', checked: 1, attempted: 2, expires: 901, epoch: 3, changes: ['body', 'head'],
      baseline: facts, latest: { ...facts, head: 'b'.repeat(40), body: 'new requirements', checks: 'SUCCESS' },
      contract: { title: 'Test', scope: 'Local only', finish: 'Tests pass' },
    } }),
  })
  const input = await screen.findByLabelText('Issue or pull request URL')
  await userEvent.type(input, url)
  const select = screen.getByLabelText('Read once with GitHub CLI')
  expect(within(select).queryByText('laptop')).toBeNull()
  const button = screen.getByRole('button', { name: 'Read once and delegate' })
  expect(button).toBeDisabled()
  await userEvent.selectOptions(select, 'pair')
  const verify = screen.getByRole('checkbox', { name: /Require passing CI/ })
  expect(verify).not.toBeChecked()
  await userEvent.click(verify)
  expect(screen.getByRole('button', { name: 'Delegate with finish checks' })).toBeVisible()
  await userEvent.type(input, '8')
  expect(verify).not.toBeChecked()
  expect(button).toBeDisabled()
  await userEvent.type(input, '{Backspace}')
  await userEvent.selectOptions(select, 'pair')
  await userEvent.type(screen.getByLabelText('Local task'), 'Test')
  await userEvent.type(screen.getByLabelText('Scope of work'), 'Local only')
  await userEvent.type(screen.getByLabelText('Done when'), 'Tests pass')
  await userEvent.click(button)
  const panel = await screen.findByRole('region', { name: 'External source' })
  expect(panel).toHaveTextContent('GitHub · open · stale')
  expect(panel).toHaveTextContent('Review changes to body, head')
  await userEvent.click(within(panel).getByText('Compare source and local scope'))
  expect(panel).toHaveTextContent('old requirements')
  expect(panel).toHaveTextContent('new requirements')
  expect(panel).toHaveTextContent('Local proof is unverified')
  await userEvent.click(within(panel).getByRole('button', { name: 'Read once via Lab observer' }))
  await waitFor(() => expect(server.sent.filter(r => r.method === 'POST' && r.path.endsWith('/origins')).map(r => r.body)).toEqual([
    expect.objectContaining({ url, observer: 'pair', action: { kind: 'delegate', title: 'Test', scope: 'Local only', finish: 'Tests pass' } }),
    expect.objectContaining({ url, observer: 'pair', action: { kind: 'refresh', ticket_id: ticket.id, epoch: 3 } }),
  ]))
})
