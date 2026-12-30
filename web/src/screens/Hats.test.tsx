import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'
import { hat, host } from '../test-fixtures'
import { json } from '../test-server'
import { loadManageCss, shortTargets } from '../test-targets'
import { open, PERSONAL, sent, stepUp, WORK } from './settings/hats-harness'

afterEach(() => history.replaceState(null, '', '/'))

describe('the hats in Settings', () => {
  it('opens the first hat when none is named, and lists each hat in the menu', async () => {
    open('/settings/hats')
    expect(await screen.findByRole('heading', { level: 1, name: 'Personal' })).toBeVisible()
    expect(location.pathname).toBe('/settings/hats/hat-a')
    const menu = screen.getByRole('navigation', { name: 'Settings' })
    expect(within(menu).getByRole('link', { name: 'Personal' })).toHaveAttribute('aria-current', 'page')
    expect(within(menu).getByRole('link', { name: 'Work' })).toHaveAttribute('href', '/settings/hats/hat-b')
    expect(within(menu).getByRole('button', { name: 'New hat' })).toBeVisible()
  })
  it('says so when no hat lives at the address', async () => {
    open('/settings/hats/nope')
    expect(await screen.findByText('No hat lives at this address.')).toBeVisible()
  })
  it('turns child sessions on after a step-up, with no step-up in the write itself', async () => {
    const server = open('/settings/hats/hat-b', { 'PATCH /api/hats/hat-b/session-tools': json(200, { hat_id: 'hat-b', delegation_enabled: true, revision: 2 }) })
    const toggle = await screen.findByRole('switch', { name: 'Start child sessions' })
    expect(toggle).not.toBeChecked()
    await userEvent.click(toggle)
    await stepUp()
    await waitFor(() => expect(screen.getByRole('switch', { name: 'Start child sessions' })).toBeChecked())
    expect(sent(server, 'PATCH', '/api/hats/hat-b/session-tools').map(row => row.body)).toEqual([{ delegation_enabled: true }])
    expect(screen.getByRole('status')).toHaveTextContent('Child sessions saved. Applies at the next start or resume.')
  })
  it('keeps the saved access when the collector refuses', async () => {
    open('/settings/hats/hat-b', { 'PATCH /api/hats/hat-b/peer-access': json(409, { code: 'conflict', message: 'Changed elsewhere.' }) })
    const select = await screen.findByRole('combobox', { name: 'Access to other sessions' })
    await userEvent.selectOptions(select, 'read_write')
    await stepUp()
    expect(await screen.findByRole('alert')).toHaveTextContent('Session access could not be saved. Changed elsewhere.')
    expect(select).toHaveValue('off')
  })
  it('sends no write and keeps the saved value when the confirmation is cancelled', async () => {
    const server = open('/settings/hats/hat-b')
    await userEvent.click(await screen.findByRole('switch', { name: 'Start child sessions' }))
    const dialog = await screen.findByRole('dialog', { name: 'Confirm it is you' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Change cancelled. The saved setting is unchanged.')
    expect(screen.getByRole('switch', { name: 'Start child sessions' })).not.toBeChecked()
    expect(sent(server, 'PATCH', '/api/hats/hat-b/session-tools')).toEqual([])
    // Turning children on never probes the hosts.
    expect(server.sent.some(row => row.path.includes('runtime-catalog'))).toBe(false)
  })
  it('does not report success when the collector saved another value than the one chosen', async () => {
    const server = open('/settings/hats/hat-b', { 'PATCH /api/hats/hat-b/peer-access': json(200, { hat_id: 'hat-b', access: 'off', revision: 2 }) })
    const select = await screen.findByRole('combobox', { name: 'Access to other sessions' })
    await userEvent.selectOptions(select, 'read')
    await stepUp()
    expect(await screen.findByRole('alert')).toHaveTextContent('Session access could not be saved. The collector did not save the requested access.')
    expect(select).toHaveValue('off')
    expect(screen.queryByRole('status')).toBeNull()
    expect(sent(server, 'PATCH', '/api/hats/hat-b/peer-access')).toHaveLength(1)
  })
  it('refuses a second step-up instead of asking again', async () => {
    const server = open('/settings/hats/hat-b', { 'PATCH /api/hats/hat-b/session-tools': json(403, { code: 'step_up_required', message: 'Confirm again' }) })
    await userEvent.click(await screen.findByRole('switch', { name: 'Start child sessions' }))
    await stepUp()
    expect(await screen.findByRole('alert')).toHaveTextContent('Child sessions could not be saved.')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(screen.getByRole('switch', { name: 'Start child sessions' })).not.toBeChecked()
    expect(sent(server, 'PATCH', '/api/hats/hat-b/session-tools')).toHaveLength(1)
  })
  it('does not show a failed read as switched off, and reads again on request', async () => {
    open('/settings/hats/hat-b', { 'GET /api/hats/hat-b/session-tools': [json(500, { code: 'internal', message: 'Temporarily unavailable' }), json(200, { hat_id: 'hat-b', delegation_enabled: true, revision: 1 })] })
    expect(await screen.findByText('Child sessions could not be read')).toBeVisible()
    expect(screen.queryByRole('switch', { name: 'Start child sessions' })).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Retry session tools' }))
    expect(await screen.findByRole('switch', { name: 'Start child sessions' })).toBeChecked()
  })
  it('keeps a hat that is being deleted read-only', async () => {
    const server = open('/settings/hats/hat-b', { 'GET /api/hats': json(200, [PERSONAL, { ...WORK, purging: true }]) })
    expect(await screen.findByRole('alert')).toHaveTextContent('This hat is being deleted. Its settings are read-only.')
    expect(await screen.findByRole('switch', { name: 'Start child sessions' })).toBeDisabled()
    expect(screen.getByRole('combobox', { name: 'Access to other sessions' })).toBeDisabled()
    expect(server.sent.filter(row => row.method === 'PATCH')).toEqual([])
  })
  it('says when an agent\'s saved values could not be read, rather than showing none', async () => {
    open('/settings/hats/hat-b', {
      'GET /api/hats/hat-b/session-defaults?agent=claude': json(500, { code: 'internal', message: 'Temporarily unavailable' }),
      'GET /api/hats/hat-b/session-defaults?agent=codex': json(404, { code: 'not_found', message: 'none' }),
    })
    const agents = await screen.findByRole('region', { name: 'Agents in this hat' })
    expect(await within(agents).findByText('Its saved values could not be read.')).toBeVisible()
    expect(within(agents).getAllByText('Same as all hats')).toHaveLength(1)
  })
  it('names what each agent has set here, and links to its page', async () => {
    open('/settings/hats/hat-b', {
      'GET /api/hosts': json(200, [host({ mcp_delivery: { custom: 'isolated' } })]),
      'GET /api/hats/hat-b/session-defaults?agent=custom': json(200, { hat_id: 'hat-b', agent: 'custom', revision: 2, config: { model: 'stored-model', axes: { fast: false } } }),
      'GET /api/hats/hat-b/session-defaults?agent=claude': json(404, { code: 'not_found', message: 'none' }),
      'GET /api/hats/hat-b/session-defaults?agent=codex': json(404, { code: 'not_found', message: 'none' }),
    })
    const agents = await screen.findByRole('region', { name: 'Agents in this hat' })
    expect(await within(agents).findByText('Set here: Model: stored-model, fast: Off')).toBeVisible()
    expect(within(agents).getAllByText('Same as all hats')).toHaveLength(2)
    expect(within(agents).getByRole('link', { name: 'Open Claude' })).toHaveAttribute('href', '/settings/agents/claude?hat=hat-b')
  })
  it('saves each notification switch as it changes, and previews the result', async () => {
    const server = open('/settings/hats/hat-b', {
      'GET /api/push/policies': json(200, [{ hat_id: 'hat-b', muted: false, details: false, generic_title: false, agent_notifications: false }]),
      'PUT /api/push/policies/hat-b': json(200, { hat_id: 'hat-b', muted: false, details: true, generic_title: false, agent_notifications: false }),
    }, ['web_push'])
    const group = await screen.findByRole('region', { name: 'Notifications for Work' })
    expect(await within(group).findByText('Example project needs your answer')).toBeVisible()
    await userEvent.click(within(group).getByRole('switch', { name: 'Show the question' }))
    await waitFor(() => expect(sent(server, 'PUT', '/api/push/policies/hat-b')).toHaveLength(1))
    expect(sent(server, 'PUT', '/api/push/policies/hat-b')[0].body).toEqual({ muted: false, details: true, generic_title: false, agent_notifications: false })
    expect(await within(group).findByText('Example question text')).toBeVisible()
  })
  it('lets what notifications show be set while they are off', async () => {
    const server = open('/settings/hats/hat-b', {
      'GET /api/push/policies': json(200, [{ hat_id: 'hat-b', muted: true, details: false, generic_title: false, agent_notifications: false }]),
      'PUT /api/push/policies/hat-b': json(200, { hat_id: 'hat-b', muted: true, details: true, generic_title: false, agent_notifications: false }),
    }, ['web_push'])
    const group = await screen.findByRole('region', { name: 'Notifications for Work' })
    expect(await within(group).findByRole('switch', { name: 'Send notifications' })).not.toBeChecked()
    expect(within(group).getByText('No notification')).toBeVisible()
    const question = within(group).getByRole('switch', { name: 'Show the question' })
    expect(question).toBeEnabled()
    await userEvent.click(question)
    await waitFor(() => expect(sent(server, 'PUT', '/api/push/policies/hat-b')).toHaveLength(1))
    expect(sent(server, 'PUT', '/api/push/policies/hat-b')[0].body).toEqual({ muted: true, details: true, generic_title: false, agent_notifications: false })
    await waitFor(() => expect(within(group).getByRole('switch', { name: 'Show the question' })).toBeChecked())
    expect(within(group).getByText('No notification')).toBeVisible()
  })
  it('creates a hat from the menu with no step-up, and opens it', async () => {
    const created = hat({ id: 'hat-c', name: 'Club', colour: '#0f7b1f' })
    let made = false
    const server = open('/settings/hats/hat-b', {
      'POST /api/hats': () => { made = true; return json(201, created) },
      'GET /api/hats': () => json(200, made ? [PERSONAL, WORK, created] : [PERSONAL, WORK]),
      'GET /api/hats/hat-c/session-tools': json(200, { hat_id: 'hat-c', delegation_enabled: false, revision: 1 }),
      'GET /api/hats/hat-c/peer-access': json(200, { hat_id: 'hat-c', access: 'off', revision: 0 }),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'New hat' }))
    const dialog = screen.getByRole('dialog', { name: 'New hat' })
    await userEvent.type(within(dialog).getByLabelText('Name'), 'Club')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Colour 2' }))
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create hat' }))
    await waitFor(() => expect(location.pathname).toBe('/settings/hats/hat-c'))
    expect(await screen.findByRole('heading', { level: 1, name: 'Club' })).toBeVisible()
    expect(sent(server, 'POST', '/api/hats')[0].body).toEqual({ name: 'Club', colour: '#0f7b1f', mcp_source_overrides: { claude: 'managed_only' } })
    expect(screen.queryByRole('dialog', { name: 'Confirm it is you' })).toBeNull()
  })
  it('also saves a folder for the new hat, and says when that part failed', async () => {
    const created = hat({ id: 'hat-c', name: 'Club', colour: '#295eca' })
    const server = open('/settings/hats/hat-b', {
      'POST /api/hats': json(201, created),
      'PUT /api/hosts/host-1/path-rules': json(500, { code: 'host_offline', message: 'The host is offline.' }),
    })
    await userEvent.click(await screen.findByRole('button', { name: 'New hat' }))
    const dialog = screen.getByRole('dialog', { name: 'New hat' })
    await userEvent.type(within(dialog).getByLabelText('Name'), 'Club')
    await userEvent.type(within(dialog).getByLabelText('Folder'), '/home/me/club')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create hat' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('The hat was created, but the folder was not saved.')
    expect(sent(server, 'PUT', '/api/hosts/host-1/path-rules')[0].body).toEqual({ rules: [{ prefix: '/home/me/club', hat_id: 'hat-c' }], revision: 'rev-0' })
    expect(within(dialog).queryByRole('button', { name: 'Create hat' })).toBeNull()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Open hat' }))
    await waitFor(() => expect(location.pathname).toBe('/settings/hats/hat-c'))
  })
  it('has every button, select and colour at least 44 px tall under 768 px', async () => {
    const unload = loadManageCss(['src/manage.css', 'src/styles/settings.css'])
    try {
      open('/settings/hats/hat-b/edit')
      await screen.findByRole('form', { name: 'Look' })
      await screen.findByRole('form', { name: 'Add folder' })
      expect(shortTargets(document.querySelector('.sp')!)).toEqual([])
    } finally { unload() }
  })
})

it('saves Auto continue for the selected hat only', async () => {
  const server = open('/settings/hats/hat-a', {
    'PUT /api/hats/hat-a/auto-continue': json(200, { enabled: true }),
  })
  const toggle = await screen.findByRole('switch', { name: 'Auto continue' })
  await waitFor(() => expect(toggle).toBeEnabled())
  expect(toggle).not.toBeChecked()
  await userEvent.click(toggle)
  await waitFor(() => expect(toggle).toBeChecked())
  expect(sent(server, 'PUT', '/api/hats/hat-a/auto-continue').map(row => row.body)).toEqual([{ enabled: true }])
  await userEvent.click(screen.getByRole('link', { name: 'Work' }))
  await screen.findByRole('heading', { level: 1, name: 'Work' })
  const other = await screen.findByRole('switch', { name: 'Auto continue' })
  await waitFor(() => expect(other).toBeEnabled())
  expect(other).not.toBeChecked()
})

it('lets sessions schedule their own turns only where the operator turns it on', async () => {
  const server = open('/settings/hats/hat-a', {
    'PUT /api/hats/hat-a/scheduled-turns': json(200, { enabled: true }),
  })
  const toggle = await screen.findByRole('switch', { name: 'Sessions can schedule their own turns' })
  await waitFor(() => expect(toggle).toBeEnabled())
  expect(toggle).not.toBeChecked()
  expect(screen.getByText(/Off cancels the turns that wait in Personal\./)).toBeVisible()
  await userEvent.click(toggle)
  await waitFor(() => expect(toggle).toBeChecked())
  expect(sent(server, 'PUT', '/api/hats/hat-a/scheduled-turns').map(row => row.body)).toEqual([{ enabled: true }])
})
