import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'
import { hat, host, preview } from '../../test-fixtures'
import { json } from '../../test-server'
import { navigate } from '../../router'
import { open, PERSONAL, sent, stepUp, WORK } from './hats-harness'

const STEP_UP = json(403, { code: 'step_up_required', message: 'm' })
const RULES = [{ id: 'r-1', prefix: '/home/me/work', hat_id: 'hat-b', verified: true }, { id: 'r-2', prefix: '/home/me/old', hat_id: 'hat-b', verified: false }, { id: 'r-3', prefix: '/home/me/life', hat_id: 'hat-a', verified: true }]
/** The host's set as the API answers it: the rules with the set's revision. */
const set = (rules: typeof RULES, revision = 'rev-1') => ({ rules, revision })

afterEach(() => history.replaceState(null, '', '/'))

describe('a hat’s name, colour and folders', () => {
  it('renames and recolours after a step-up, sending the same change again', async () => {
    // The server as it is: the list answers with the hat as renamed once it is.
    let renamed = false
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats': () => json(200, [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), renamed ? hat({ name: 'Job', colour: '#0f7b1f' }) : hat()]),
      'PATCH /api/hats/hat-b': [STEP_UP, () => { renamed = true; return json(200, hat({ name: 'Job', colour: '#0f7b1f' })) }],
    })
    const form = await screen.findByRole('form', { name: 'Look' })
    const name = within(form).getByLabelText('Name')
    expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled()
    await userEvent.clear(name); await userEvent.type(name, 'Job')
    await userEvent.click(within(form).getByRole('button', { name: 'Colour 2' }))
    await userEvent.click(within(form).getByRole('button', { name: 'Save' }))
    await stepUp()
    await waitFor(() => expect(sent(server, 'PATCH', '/api/hats/hat-b')).toHaveLength(2))
    expect(sent(server, 'PATCH', '/api/hats/hat-b').map(row => row.body)).toEqual([{ name: 'Job', colour: '#0f7b1f' }, { name: 'Job', colour: '#0f7b1f' }])
    expect(await within(form).findByRole('status')).toHaveTextContent('Saved.')
    expect(screen.getByRole('navigation', { name: 'Where you are' })).toHaveTextContent('Job')
  })
  it('cannot save a name of spaces only', async () => {
    const form = await (open('/settings/hats/hat-b/edit'), screen.findByRole('form', { name: 'Look' }))
    const name = within(form).getByLabelText('Name')
    await userEvent.clear(name); await userEvent.type(name, '   ')
    expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled()
  })
  it('makes the hat the one for new hosts, which cannot be undone here', async () => {
    // The shell reads the hats again after the change: the list says so too.
    let made = false
    const server = open('/settings/hats/hat-b/edit', {
      'PATCH /api/hats/hat-b': () => { made = true; return json(200, hat({ default_for_new_hosts: true })) },
      'GET /api/hats': () => json(200, made ? [hat({ id: 'hat-a', name: 'Personal' }), hat({ default_for_new_hosts: true })] : [PERSONAL, WORK]),
    })
    const toggle = await screen.findByRole('switch', { name: 'For new hosts' })
    await userEvent.click(toggle)
    await waitFor(() => expect(screen.getByRole('switch', { name: 'For new hosts' })).toBeChecked())
    expect(sent(server, 'PATCH', '/api/hats/hat-b')[0].body).toEqual({ default_for_new_hosts: true })
    expect(screen.getByRole('switch', { name: 'For new hosts' })).toBeDisabled()
  })
  it('shows this hat’s folders, unverified ones marked, and other hats’ in a line', async () => {
    open('/settings/hats/hat-b/edit', { 'GET /api/hosts/host-1/path-rules': json(200, set(RULES)) })
    const folders = await screen.findByRole('region', { name: 'Folders' })
    expect(await within(folders).findByText('/home/me/work')).toBeVisible()
    expect(within(folders).getByText('/home/me/old')).toBeVisible()
    expect(within(folders).getByText('Unverified')).toBeVisible()
    expect(within(folders).queryByRole('button', { name: 'Remove /home/me/life' })).toBeNull()
    expect(within(folders).getByText(/Other hats' folders: \/home\/me\/life \(Personal, laptop\)/)).toBeVisible()
  })
  it('sends the host’s whole set with a folder added, after a step-up, and shows the set as stored', async () => {
    const stored = [...RULES, { id: 'r-4', prefix: '/home/me/club', hat_id: 'hat-b', verified: true }]
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hosts/host-1/path-rules': json(200, set(RULES)),
      'PUT /api/hosts/host-1/path-rules': [STEP_UP, json(200, set(stored, 'rev-2'))],
    })
    const form = await screen.findByRole('form', { name: 'Add folder' })
    await screen.findByText('/home/me/work')
    await userEvent.type(within(form).getByLabelText('Folder'), '/home/me/club')
    await userEvent.click(within(form).getByRole('button', { name: 'Add folder' }))
    await stepUp()
    await waitFor(() => expect(sent(server, 'PUT', '/api/hosts/host-1/path-rules')).toHaveLength(2))
    expect(sent(server, 'PUT', '/api/hosts/host-1/path-rules')[1].body).toEqual({ rules: RULES.map(r => ({ prefix: r.prefix, hat_id: r.hat_id })).concat({ prefix: '/home/me/club', hat_id: 'hat-b' }), revision: 'rev-1' })
    expect(await screen.findByRole('button', { name: 'Remove /home/me/club' })).toBeVisible()
    expect(within(form).getByLabelText('Folder')).toHaveValue('')
  })
  it('removes a folder by sending the set without it', async () => {
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hosts/host-1/path-rules': json(200, set(RULES)),
      'PUT /api/hosts/host-1/path-rules': json(200, set(RULES.filter(r => r.id !== 'r-2'), 'rev-2')),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Remove /home/me/old' }))
    await waitFor(() => expect(screen.queryByText('/home/me/old')).toBeNull())
    expect(sent(server, 'PUT', '/api/hosts/host-1/path-rules')[0].body).toEqual({ rules: [{ prefix: '/home/me/work', hat_id: 'hat-b' }, { prefix: '/home/me/life', hat_id: 'hat-a' }], revision: 'rev-1' })
  })
  it('moves the focus to the next folder when one is removed, and to the Folder field after the last', async () => {
    open('/settings/hats/hat-b/edit', {
      'GET /api/hosts/host-1/path-rules': json(200, set(RULES)),
      'PUT /api/hosts/host-1/path-rules': [json(200, set(RULES.filter(r => r.id !== 'r-1'), 'rev-2')), json(200, set(RULES.filter(r => r.hat_id !== 'hat-b'), 'rev-3'))],
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Remove /home/me/work' }))
    await waitFor(() => expect(screen.queryByText('/home/me/work')).toBeNull())
    await waitFor(() => expect(screen.getByRole('button', { name: 'Remove /home/me/old' })).toHaveFocus())
    await userEvent.click(screen.getByRole('button', { name: 'Remove /home/me/old' }))
    await waitFor(() => expect(screen.queryByText('/home/me/old')).toBeNull())
    await waitFor(() => expect(within(screen.getByRole('form', { name: 'Add folder' })).getByLabelText('Folder')).toHaveFocus())
  })
  it('says why a set was refused, and keeps the folders shown', async () => {
    open('/settings/hats/hat-b/edit', {
      'GET /api/hosts/host-1/path-rules': json(200, set(RULES)),
      'PUT /api/hosts/host-1/path-rules': json(422, { code: 'invalid_prefix', message: 'A folder must be an absolute path.' }),
    })
    const form = await screen.findByRole('form', { name: 'Add folder' })
    await screen.findByText('/home/me/work')
    await userEvent.type(within(form).getByLabelText('Folder'), 'relative')
    await userEvent.click(within(form).getByRole('button', { name: 'Add folder' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('A folder must be an absolute path.')
    expect(screen.getByText('/home/me/work')).toBeVisible()
  })
  it('says when the folders changed from another page, saves nothing over them, and reads them again on request', async () => {
    const elsewhere = [RULES[0], { id: 'r-5', prefix: '/home/me/garden', hat_id: 'hat-a', verified: true }]
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hosts/host-1/path-rules': [json(200, set(RULES)), json(200, set(elsewhere, 'rev-9'))],
      'PUT /api/hosts/host-1/path-rules': json(409, { code: 'rules_changed', message: 'changed' }),
    })
    const form = await screen.findByRole('form', { name: 'Add folder' })
    await screen.findByText('/home/me/work')
    await userEvent.type(within(form).getByLabelText('Folder'), '/home/me/club')
    await userEvent.click(within(form).getByRole('button', { name: 'Add folder' }))
    const dialog = await screen.findByRole('dialog', { name: 'These folders changed meanwhile' })
    expect(dialog).toHaveTextContent('The folders of laptop were changed from another page since this one read them. Your change was not saved')
    expect(sent(server, 'PUT', '/api/hosts/host-1/path-rules')[0].body).toEqual({ rules: RULES.map(r => ({ prefix: r.prefix, hat_id: r.hat_id })).concat({ prefix: '/home/me/club', hat_id: 'hat-b' }), revision: 'rev-1' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Read them again' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'These folders changed meanwhile' })).toBeNull())
    // What is stored now, and the folder typed still waits in its field.
    await waitFor(() => expect(screen.queryByText('/home/me/old')).toBeNull())
    expect(screen.getByText(/Other hats' folders: \/home\/me\/garden \(Personal, laptop\)/)).toBeVisible()
    expect(within(screen.getByRole('form', { name: 'Add folder' })).getByLabelText('Folder')).toHaveValue('/home/me/club')
    expect(sent(server, 'GET', '/api/hosts/host-1/path-rules')).toHaveLength(2)
  })
})

describe('the folder tester', () => {
  it('asks the host once typing pauses, and says which hat and why', async () => {
    const server = open('/settings/hats/hat-b/edit', { 'POST /api/hats/resolve': json(200, { canonical: '/home/me/work/app', exists: true, is_dir: true, hat_id: 'hat-b', rule_id: 'r-1' }) })
    await userEvent.type(await screen.findByLabelText('Test a path'), '~/work/app')
    const out = await screen.findByRole('status', {}, { timeout: 2000 })
    expect(out).toHaveTextContent('Work')
    expect(out).toHaveTextContent('because of a folder rule')
    expect(out).toHaveTextContent('/home/me/work/app')
    const asked = sent(server, 'POST', '/api/hats/resolve')
    expect(asked).toHaveLength(1)
    expect(asked[0].body).toEqual({ host_id: 'host-1', path: '~/work/app' })
  })
  it('names the host’s default hat when no rule decided, and a path that is missing', async () => {
    open('/settings/hats/hat-b/edit', { 'POST /api/hats/resolve': json(200, { canonical: '/srv/x', exists: false, is_dir: false, hat_id: 'hat-a' }) })
    await userEvent.type(await screen.findByLabelText('Test a path'), '/srv/x')
    const out = await screen.findByRole('status', {}, { timeout: 2000 })
    expect(out).toHaveTextContent('Personal')
    expect(out).toHaveTextContent("the host's default hat")
    expect(out).toHaveTextContent('This path does not exist on the host.')
    expect(out).toHaveTextContent('Not Work.')
  })
  it('shows a host’s refusal as text', async () => {
    open('/settings/hats/hat-b/edit', { 'POST /api/hats/resolve': json(409, { code: 'host_offline', message: '<b>x</b>' }) })
    await userEvent.type(await screen.findByLabelText('Test a path'), '/srv/x')
    const alert = await screen.findByRole('alert', {}, { timeout: 2000 })
    expect(alert).toHaveTextContent('The host is offline: it resolves the path.')
    expect(document.querySelector('.sp-try-out b')).toBeNull()
  })
})

describe('MCP sources and deleting', () => {
  it('saves only the changed source policy', async () => {
    const initial = hat({ mcp_source_overrides: { claude: { policy: 'managed_only', revision: 1 } } })
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats': json(200, [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), initial]),
      'GET /api/hosts': json(200, [host({ mcp_source_policies: { claude: ['managed_only', 'managed_plus_native'] } })]),
      'PATCH /api/hats/hat-b': json(200, hat({ mcp_source_overrides: { claude: { policy: 'managed_plus_native', revision: 2 } } })),
    })
    const form = await screen.findByRole('form', { name: 'MCP sources' })
    expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled()
    await userEvent.selectOptions(within(form).getByRole('combobox', { name: 'Claude MCP sources' }), 'managed_plus_native')
    await userEvent.click(within(form).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(sent(server, 'PATCH', '/api/hats/hat-b')).toHaveLength(1))
    expect(sent(server, 'PATCH', '/api/hats/hat-b')[0].body).toEqual({ mcp_source_overrides: { claude: 'managed_plus_native' } })
    await waitFor(() => expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled())
  })
  it('shows what goes, then deletes after a step-up, and leaves for the hats', async () => {
    const result = { sessions: 3, rules: 2, unconfirmed: ['s-9'], host_transcripts: { removed: 2, partial: 0, pending: 1, pending_sessions: ['s-9'] } }
    let gone = false
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats/hat-b/purge': json(200, preview()),
      'POST /api/hats/hat-b/purge': [STEP_UP, () => { gone = true; return json(200, result) }],
      'GET /api/hats': () => json(200, gone ? [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true })] : [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), hat()]),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete Work for good?' })
    expect(dialog).toHaveTextContent('3 sessions with their conversations')
    expect(dialog).toHaveTextContent('2 folders of this hat')
    expect(dialog).toHaveTextContent('1 recent project')
    expect(dialog).toHaveTextContent('Files and branches on your hosts are not touched.')
    expect(sent(server, 'POST', '/api/hats/hat-b/purge')).toHaveLength(0)
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete hat' }))
    await stepUp()
    await waitFor(() => expect(sent(server, 'POST', '/api/hats/hat-b/purge')).toHaveLength(2))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    await waitFor(() => expect(location.pathname).toBe('/settings/hats/hat-a'))
    // Something is left: the summary stays on the page until dismissed.
    const summary = await screen.findByRole('status', { name: 'Deleted Work' })
    expect(summary).toHaveTextContent('Deleted Work: 3 sessions and 2 folders.')
    expect(summary).toHaveTextContent('1 session closed when its host is back: s-9.')
    expect(summary).toHaveTextContent('2 removed, 0 removed in part, 1 still to remove (s-9)')
    expect(JSON.parse(sessionStorage.getItem('hennery.hat-deleted') ?? 'null')).toMatchObject({ name: 'Work' })
    await userEvent.click(within(summary).getByRole('button', { name: 'Dismiss' }))
    expect(screen.queryByRole('status', { name: 'Deleted Work' })).toBeNull()
    expect(sessionStorage.getItem('hennery.hat-deleted')).toBeNull()
  })
  it('ignores a deletion preview that arrives after moving to another hat', async () => {
    let answer!: () => void
    open('/settings/hats/hat-b/edit', {
      'GET /api/hats/hat-b/purge': () => new Promise<Response>(resolve => { answer = () => resolve(json(200, preview())) }),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    await waitFor(() => expect(answer).toBeDefined())
    act(() => navigate('/settings/hats/hat-a/edit'))
    expect(await screen.findByRole('heading', { level: 1, name: 'Name, colour and folders' })).toBeVisible()
    await waitFor(() => expect(screen.getByRole('navigation', { name: 'Where you are' })).toHaveTextContent('Personal'))
    await act(async () => answer())
    await new Promise(resolve => setTimeout(resolve, 20))
    expect(screen.queryByRole('dialog')).toBeNull()
  })
  it('puts the focus on the next hat\'s title once the deleted one is gone', async () => {
    let gone = false
    open('/settings/hats/hat-b/edit', {
      'GET /api/hats/hat-b/purge': json(200, preview()),
      'POST /api/hats/hat-b/purge': () => { gone = true; return json(200, { sessions: 0, rules: 0, unconfirmed: [], host_transcripts: { removed: 0, partial: 0, pending: 0, pending_sessions: [] } }) },
      'GET /api/hats': () => json(200, gone ? [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true })] : [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), hat()]),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete Work for good?' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete hat' }))
    await waitFor(() => expect(location.pathname).toBe('/settings/hats/hat-a'))
    const title = await screen.findByRole('heading', { level: 1, name: 'Personal' })
    await waitFor(() => expect(document.activeElement).toBe(title))
  })
  it('keeps the dialog with the reason when a deletion fails, so it can be tried again', async () => {
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats/hat-b/purge': json(200, preview()),
      'POST /api/hats/hat-b/purge': [json(500, { code: 'internal', message: 'The host did not answer.' }), json(200, { sessions: 3, rules: 2, unconfirmed: [], host_transcripts: { removed: 2, partial: 0, pending: 0, pending_sessions: [] } })],
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete Work for good?' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete hat' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('The host did not answer.')
    expect(within(dialog).getByRole('button', { name: 'Delete hat' })).toBeEnabled()
    expect(location.pathname).toBe('/settings/hats/hat-b/edit')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete hat' }))
    await waitFor(() => expect(sent(server, 'POST', '/api/hats/hat-b/purge')).toHaveLength(2))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })
  it('reads the hat, its folders and the preview again when a deletion fails, so it can be finished', async () => {
    let failed = false
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats': () => json(200, failed ? [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), hat({ purging: true })] : [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), hat()]),
      'GET /api/hosts/host-1/path-rules': () => json(200, failed ? set(RULES.filter(r => r.hat_id !== 'hat-b'), 'rev-2') : set(RULES)),
      'GET /api/hats/hat-b/purge': () => json(200, preview({ purging: failed, rules: failed ? 0 : 2 })),
      'POST /api/hats/hat-b/purge': () => { failed = true; return json(500, { code: 'internal', message: 'stopped half way' }) },
    })
    await screen.findByText('/home/me/work')
    const reads = sent(server, 'GET', '/api/hosts/host-1/path-rules').length
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete Work for good?' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete hat' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('stopped half way')
    await waitFor(() => expect(screen.getByRole('dialog', { name: 'Finish deleting Work?' })).toBeInTheDocument())
    expect(within(screen.getByRole('dialog')).getByRole('button', { name: 'Finish deleting' })).toBeEnabled()
    await waitFor(() => expect(sent(server, 'GET', '/api/hosts/host-1/path-rules').length).toBeGreaterThan(reads))
    await waitFor(() => expect(screen.queryByText('/home/me/work')).toBeNull())
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(await screen.findByRole('button', { name: 'Resume deletion' })).toBeVisible()
  })
  it('cannot delete while a session runs, and names it', async () => {
    open('/settings/hats/hat-b/edit', { 'GET /api/hats/hat-b/purge': json(200, preview({ running: ['s-1'] })) })
    await userEvent.click(await screen.findByRole('button', { name: 'Delete hat' }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete Work for good?' })
    expect(dialog).toHaveTextContent('1 session is running.')
    expect(within(dialog).getByRole('link', { name: 's-1' })).toHaveAttribute('href', '/sessions/s-1')
    expect(within(dialog).getByRole('button', { name: 'Delete hat' })).toBeDisabled()
  })
  it('cannot delete the hat hosts default to', async () => {
    open('/settings/hats/hat-a/edit')
    await screen.findByRole('form', { name: 'Look' })
    expect(screen.getByRole('button', { name: 'Delete hat' })).toBeDisabled()
    expect(screen.getByText(/Personal is used for new hosts/)).toBeVisible()
  })
  it('resumes a deletion that began', async () => {
    const server = open('/settings/hats/hat-b/edit', {
      'GET /api/hats': json(200, [hat({ id: 'hat-a', name: 'Personal', default_for_new_hosts: true }), hat({ purging: true })]),
      'GET /api/hats/hat-b/purge': json(200, preview({ purging: true, sessions: 0, rules: 0, recents: 0 })),
      'POST /api/hats/hat-b/purge': json(200, { sessions: 0, rules: 0, unconfirmed: [], host_transcripts: { removed: 0, partial: 0, pending: 0, pending_sessions: [] } }),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Resume deletion' }))
    const dialog = await screen.findByRole('dialog', { name: 'Finish deleting Work?' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Finish deleting' }))
    await waitFor(() => expect(sent(server, 'POST', '/api/hats/hat-b/purge')).toHaveLength(1))
  })
})

describe('the hosts a hat may be used on', () => {
  const HOSTS = [host(), host({ host_id: 'host-2', name: 'studio' })]
  const NO_RULES = json(200, set([]))
  const base = { 'GET /api/hosts': json(200, HOSTS), 'GET /api/hosts/host-2/path-rules': NO_RULES }
  const pressed = (form: HTMLElement, name: string) => within(form).getByRole('button', { name })

  it('limits the hat to the ticked hosts after a step-up, and then offers only them for a folder', async () => {
    let limited = false
    const only = hat({ allowed_host_ids: ['host-2'] })
    const server = open('/settings/hats/hat-b/edit', {
      ...base,
      'GET /api/hats': () => json(200, [PERSONAL, limited ? only : WORK]),
      'PUT /api/hats/hat-b/hosts': [STEP_UP, () => { limited = true; return json(200, only) }],
    })
    const form = await screen.findByRole('form', { name: 'Hosts' })
    expect(pressed(form, 'All hosts')).toHaveAttribute('aria-pressed', 'true')
    expect(pressed(form, 'Save')).toBeDisabled()
    await userEvent.click(pressed(form, 'Selected hosts'))
    const laptop = within(form).getByRole('switch', { name: 'laptop' }), studio = within(form).getByRole('switch', { name: 'studio' })
    expect(laptop).toBeChecked(); expect(studio).toBeChecked()
    await userEvent.click(laptop); await userEvent.click(studio)
    expect(within(form).getByText('Choose at least one host.')).toBeVisible()
    expect(pressed(form, 'Save')).toBeDisabled()
    await userEvent.click(studio)
    await userEvent.click(pressed(form, 'Save'))
    await stepUp()
    expect(await within(form).findByRole('status')).toHaveTextContent('Saved.')
    expect(sent(server, 'PUT', '/api/hats/hat-b/hosts').map(row => row.body)).toEqual([{ host_ids: ['host-2'] }, { host_ids: ['host-2'] }])
    const folder = within(screen.getByRole('form', { name: 'Add folder' })).getByLabelText('Host')
    expect(within(folder).getAllByRole('option').map(o => o.textContent)).toEqual(['studio'])
    expect(screen.getByRole('switch', { name: 'For new hosts' })).toBeDisabled()
  })
  it('allows every host again', async () => {
    const server = open('/settings/hats/hat-b/edit', { ...base, 'GET /api/hats': json(200, [PERSONAL, hat({ allowed_host_ids: ['host-2'] })]), 'PUT /api/hats/hat-b/hosts': json(200, WORK) })
    const form = await screen.findByRole('form', { name: 'Hosts' })
    expect(within(form).getByRole('switch', { name: 'laptop' })).not.toBeChecked()
    await userEvent.click(pressed(form, 'All hosts'))
    await userEvent.click(pressed(form, 'Save'))
    await waitFor(() => expect(sent(server, 'PUT', '/api/hats/hat-b/hosts').map(row => row.body)).toEqual([{ host_ids: null }]))
  })
  it('says where the hat is still used when the server refuses, and keeps the choice', async () => {
    open('/settings/hats/hat-b/edit', { ...base, 'PUT /api/hats/hat-b/hosts': json(409, { code: 'hat_in_use', message: 'the hat is still used on hosts you left out, change that first: 1 folder on laptop' }) })
    const form = await screen.findByRole('form', { name: 'Hosts' })
    await userEvent.click(pressed(form, 'Selected hosts'))
    await userEvent.click(within(form).getByRole('switch', { name: 'laptop' }))
    await userEvent.click(pressed(form, 'Save'))
    expect(await within(form).findByRole('alert')).toHaveTextContent('1 folder on laptop')
    expect(within(form).getByRole('switch', { name: 'laptop' })).not.toBeChecked()
  })
  it('cannot limit the hat new hosts start with', async () => {
    open('/settings/hats/hat-a/edit', base)
    const form = await screen.findByRole('form', { name: 'Hosts' })
    expect(pressed(form, 'Selected hosts')).toBeDisabled()
    expect(within(form).getByText(/New hosts start with this hat/)).toBeVisible()
  })
})
