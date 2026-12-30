// The hats tests' harness: the app opened at a settings path over a stub
// server, with the step-up dialog's answer and a filter over what was sent.
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import App from '../../App'
import { hat, host } from '../../test-fixtures'
import { FULL, json, stubServer, type Answer } from '../../test-server'

export const PERSONAL = hat({ id: 'hat-a', name: 'Personal', colour: '#4c5fd5', default_for_new_hosts: true })
export const WORK = hat()

export function open(path: string, routes: Record<string, Answer | Answer[]> = {}, features: string[] = []) {
  history.replaceState(null, '', path)
  const server = stubServer({
    'GET /api/capabilities': json(200, { ...FULL, features }),
    'GET /api/hats': json(200, [PERSONAL, WORK]),
    'GET /api/hosts': json(200, [host()]),
    'GET /api/mcp/connections': json(200, []),
    'GET /api/hosts/host-1/path-rules': json(200, { rules: [], revision: 'rev-0' }),
    'GET /api/hats/hat-a/auto-continue': json(200, { enabled: false }),
    'GET /api/hats/hat-b/auto-continue': json(200, { enabled: false }),
    'GET /api/hats/hat-a/scheduled-turns': json(200, { enabled: false }),
    'GET /api/hats/hat-b/scheduled-turns': json(200, { enabled: false }),
    'GET /api/hats/hat-b/session-tools': json(200, { hat_id: 'hat-b', delegation_enabled: false, revision: 1 }),
    'GET /api/hats/hat-b/peer-access': json(200, { hat_id: 'hat-b', access: 'off', revision: 0 }),
    'GET /api/hats/hat-a/session-tools': json(200, { hat_id: 'hat-a', delegation_enabled: true, revision: 1 }),
    'GET /api/hats/hat-a/peer-access': json(200, { hat_id: 'hat-a', access: 'read', revision: 0 }),
    'GET /api/hats/hat-b/history': json(200, { entries_per_turn: null }),
    'GET /api/hats/hat-a/history': json(200, { entries_per_turn: null }),
    'POST /api/auth/step-up/password': new Response(null, { status: 204 }),
    ...routes,
  })
  render(<App fetchImpl={server.fetch} />)
  return server
}

export async function stepUp() {
  const dialog = await screen.findByRole('dialog', { name: 'Confirm it is you' })
  await userEvent.type(within(dialog).getByLabelText('Password'), 'correct horse battery')
  await userEvent.click(within(dialog).getByRole('button', { name: 'Confirm' }))
}

export const sent = (server: ReturnType<typeof stubServer>, method: string, path: string) =>
  server.sent.filter((s) => s.method === method && s.path === path)

