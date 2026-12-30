import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import { json } from '../../test-server'
import { open, PERSONAL, WORK } from './hats-harness'
import type { UsageAccounts } from '../../generated/protocol'
import { POLL_MS } from './Usage'

const at = (hours: number) => new Date(Date.now() + hours * 3600_000).toISOString()
const USAGE: UsageAccounts = {
  accounts: [
    { id: 'claude:robot@example.com', agent: 'claude', account: { label: 'Claude Team', email: 'robot@example.com', plan: 'team' }, pools: [
      { pool_id: 'plan', label: 'Plan usage', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 91, window: 'PT5H', resets_at: at(2) }, { meter_id: 'seven_day', label: 'Weekly limit', used_percent: 58, window: 'P7D', resets_at: at(72) }] },
      { pool_id: 'seven_day_opus', label: 'Opus weekly', meters: [{ meter_id: 'seven_day', label: 'Weekly limit', used_percent: 74, window: 'P7D', resets_at: at(72) }] },
    ], reported_at: at(-2 / 60), hats: [{ hat_id: WORK.id, host_ids: ['host-1'] }] },
    { id: 'claude:me@example.com', agent: 'claude', account: { label: 'Claude Max', email: 'me@example.com', plan: 'max' }, pools: [
      { pool_id: 'plan', label: 'Plan usage', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 62, window: 'PT5H', resets_at: at(3) }] },
    ], reported_at: at(-4 / 60), hats: [{ hat_id: PERSONAL.id, host_ids: ['host-1'] }] },
    { id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus', email: 'me@example.com' }, pools: [
      { pool_id: 'codex', meters: [{ meter_id: 'primary', used_percent: 18, window: 'PT5H', resets_at: at(1) }, { meter_id: 'secondary', used_percent: 44, window: 'P7D', resets_at: at(100) }] },
    ], reported_at: at(-3), hats: [{ hat_id: PERSONAL.id, host_ids: ['host-1'] }] },
  ],
  hats: [
    { hat_id: WORK.id, host_id: 'host-1', agent: 'claude', account_id: 'claude:robot@example.com', session_id: 's1', observed_at: at(-2 / 60) },
    // Read from the host itself, outside any session.
    { hat_id: PERSONAL.id, host_id: 'host-1', agent: 'claude', account_id: 'claude:me@example.com', observed_at: at(-4 / 60) },
    { hat_id: PERSONAL.id, host_id: 'host-1', agent: 'codex', account_id: 'codex:me@example.com', session_id: 's3', observed_at: at(-3) },
    { hat_id: WORK.id, host_id: 'host-2', agent: 'codex', session_id: 's4', observed_at: at(-1) },
  ],
  hosts: [
    { host_id: 'host-2', hat_ids: [WORK.id], agents: [{ agent: 'claude', account_id: 'claude:robot@example.com' }, { agent: 'codex' }, { agent: 'grok' }] },
    { host_id: 'host-1', hat_ids: [PERSONAL.id, WORK.id], agents: [{ agent: 'claude', account_id: 'claude:me@example.com' }, { agent: 'codex', account_id: 'codex:me@example.com' }] },
    { host_id: 'host-3', hat_ids: [PERSONAL.id], agents: [] },
  ],
  hosts_without_quota: ['host-1'], generated_at: at(0),
}
/** The same data as the hosts answer a refresh: nothing read again. */
const FRESH: UsageAccounts = { ...USAGE, reads: [{ host_id: 'host-1', agent: 'claude', outcome: 'fresh' }, { host_id: 'host-1', agent: 'codex', outcome: 'fresh' }] }
const REFRESH = 'POST /api/usage/accounts/refresh'

describe('the Usage page', () => {
  it('shows a card per account, closest to the limit first, with the meters, its hosts with their hats and the table of accounts by host', async () => {
    open('/settings/usage', { 'GET /api/usage/accounts': json(200, USAGE), [REFRESH]: json(200, FRESH) })
    expect(await screen.findByRole('heading', { name: 'Usage', level: 1 })).toBeVisible()
    expect(screen.getByText('How much of each plan is used. An account is signed in on a host, and the hats of that host share its limit. Closest to the limit first.')).toBeVisible()
    const cards = await screen.findAllByRole('region', { name: /^(Claude Team|Claude Max|ChatGPT Plus)$/ })
    expect(cards.map(c => c.getAttribute('aria-label'))).toEqual(['Claude Team', 'Claude Max', 'ChatGPT Plus'])
    const team = cards[0]
    expect(within(team).getByText('robot@example.com')).toBeVisible()
    expect(within(team).getByText('Reported 2 min ago')).toBeVisible()
    expect(within(team).getByText(/^Close to the 5-hour limit\. New work in Work may stop before /)).toBeVisible()
    expect(within(team).getAllByRole('meter').map(m => [m.getAttribute('aria-label'), m.getAttribute('aria-valuenow')])).toEqual([['5 hours', '91'], ['Week, all models', '58'], ['Week, Opus', '74']])
    expect(within(team).getAllByText(/^Resets /)).toHaveLength(3)
    // Each host once, with the hats that can run there.
    const hostsOf = (card: HTMLElement) => within(within(card).getByRole('list', { name: /^Hosts signed in to / })).getAllByRole('listitem').map(li => [...li.querySelectorAll('.use-host, .use-host-hats > *')].map(e => e.textContent))
    expect(hostsOf(team)).toEqual([['host-2', 'Work']])
    expect(hostsOf(cards[1])).toEqual([['laptop', 'Personal', 'Work']])
    expect(within(cards[1]).queryByText(/^Close to the /)).toBeNull()
    expect(within(cards[2]).getByText('Reported 3 h ago')).toBeVisible()
    // The host runs an older version: said once, by name.
    expect(screen.getByText('laptop runs an older host and reports no limits.')).toBeVisible()
    const table = screen.getByRole('table', { name: 'Accounts by host' })
    expect(within(table).getAllByRole('columnheader').map(h => h.textContent)).toEqual(['Agent', 'Account'])
    // A group per host with its hats, and a row in it for every agent seen anywhere.
    const groups = within(table).getAllByRole('rowgroup').slice(1).map(g => [
      [...g.querySelectorAll('.use-host, .use-host-hats > *')].map(e => e.textContent),
      ...within(g).getAllByRole('row').slice(1).map(r => [...r.children].map(c => c.textContent)),
    ])
    expect(groups).toEqual([
      [['host-2', 'Work'], ['Claude', 'Team, robot@example.com'], ['Codex', 'Not signed in'], ['Grok', 'Not signed in']],
      [['host-3', 'Personal'], ['Claude', 'No reading yet'], ['Codex', 'No reading yet'], ['Grok', 'No reading yet']],
      [['laptop', 'Personal', 'Work'], ['Claude', 'Max, me@example.com'], ['Codex', 'Plus, me@example.com'], ['Grok', 'No reading yet']],
    ])
    // Nothing failed: once the read on opening is over, the status line is
    // empty and the button is at rest.
    expect(await screen.findByRole('button', { name: 'Refresh' })).toBeEnabled()
    expect(screen.getByRole('status')).toBeEmptyDOMElement()
    // The rail shows the same accounts as rings.
    const rail = screen.getByRole('region', { name: 'Usage by account' })
    expect(within(rail).getAllByRole('link').map(a => a.getAttribute('aria-label'))).toEqual([
      'Claude Team, 91% of 5-hour limit used. Work',
      'Claude Max, 62% of 5-hour limit used. Personal',
      'ChatGPT Plus, 44% of weekly limit used, reported 3 h ago. Personal',
    ])
  })
  it('reads again from the hosts when opened, shows what came back, and names the agent and host that could not be read', async () => {
    const read: UsageAccounts = {
      ...USAGE,
      accounts: USAGE.accounts.map(a => a.id === 'claude:me@example.com' ? { ...a, pools: [{ ...a.pools[0], meters: [{ ...a.pools[0].meters[0], used_percent: 70 }] }], reported_at: at(0) } : a),
      reads: [{ host_id: 'host-1', agent: 'claude', outcome: 'read' }, { host_id: 'host-2', agent: 'codex', outcome: 'failed', code: 'adapter_failed' }, { host_id: 'host-1', agent: 'grok', outcome: 'unsupported' }],
    }
    const server = open('/settings/usage', { 'GET /api/usage/accounts': json(200, USAGE), [REFRESH]: json(200, read) })
    expect(await screen.findByText('Could not read Codex on host-2.')).toBeVisible()
    expect(screen.getByRole('status')).toHaveTextContent('Could not read Codex on host-2.')
    // Opening asks for what is older than a quarter of an hour.
    expect(server.sent.filter(s => s.method === 'POST').map(s => s.body)).toEqual([{ max_age_secs: 900 }])
    const max = screen.getByRole('region', { name: 'Claude Max' })
    expect(within(max).getByRole('meter', { name: '5 hours' })).toHaveAttribute('aria-valuenow', '70')
    expect(within(max).getByText('Reported just now')).toBeVisible()
    // The rail took the same reading.
    const rail = screen.getByRole('region', { name: 'Usage by account' })
    expect(within(rail).getByRole('link', { name: 'Claude Max, 70% of 5-hour limit used. Personal' })).toBeVisible()
  })
  it('shows Refresh running, then the fresh data, and keeps the cards when a read fails', async () => {
    let answer: (usage: UsageAccounts) => void = () => {}
    const pending = new Promise<UsageAccounts>(resolve => { answer = resolve })
    const server = open('/settings/usage', { 'GET /api/usage/accounts': json(200, USAGE), [REFRESH]: [json(200, FRESH), () => pending.then(usage => json(200, usage))] })
    const button = await screen.findByRole('button', { name: 'Refresh' })
    await screen.findAllByRole('region', { name: /^Claude / })
    await userEvent.click(button)
    expect(await screen.findByRole('button', { name: 'Refreshing…' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Refreshing…' })).toHaveAttribute('aria-busy', 'true')
    expect(screen.getByRole('status')).toHaveTextContent('Reading the limits from the hosts…')
    // Refresh asks for everything, whatever its age.
    expect(server.sent.filter(s => s.method === 'POST').map(s => s.body)).toEqual([{ max_age_secs: 900 }, {}])
    answer({ ...USAGE, reads: [{ host_id: 'host-1', agent: 'claude', outcome: 'failed', code: 'timeout' }, { host_id: 'host-1', agent: 'codex', outcome: 'failed', code: 'busy' }] })
    expect(await screen.findByRole('button', { name: 'Refresh' })).toBeEnabled()
    expect(screen.getByRole('status')).toHaveTextContent('Could not read Claude on laptop and Codex on laptop.')
    expect(screen.getAllByRole('region', { name: /^(Claude Team|Claude Max|ChatGPT Plus)$/ })).toHaveLength(3)
    expect(within(screen.getByRole('region', { name: 'Claude Max' })).getByText('Reported 4 min ago')).toBeVisible()
  })
  it('shows what the hosts have answered so far while a slow refresh runs, and never an older answer over a newer one', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTimeAsync })
      const withMax = (percent: number, generated: string): UsageAccounts => ({
        ...USAGE,
        accounts: USAGE.accounts.map(a => a.id === 'claude:me@example.com' ? { ...a, pools: [{ ...a.pools[0], meters: [{ ...a.pools[0].meters[0], used_percent: percent }] }] } : a),
        generated_at: generated,
      })
      const first = withMax(62, '2026-12-25T12:00:00.000Z')
      const meanwhile = withMax(70, '2026-12-25T12:00:04.000Z')
      const late = withMax(70, '2026-12-25T12:00:04.000Z')
      const done = { ...withMax(75, '2026-12-25T12:00:09.000Z'), reads: [{ host_id: 'host-1', agent: 'claude', outcome: 'read' as const }] }
      let answer: (usage: UsageAccounts) => void = () => {}
      const pending = new Promise<UsageAccounts>(resolve => { answer = resolve })
      let release: () => void = () => {}
      const held = new Promise<void>(resolve => { release = resolve })
      // What GET answers, by phase: the page and the rail both ask at first.
      let phase: 'first' | 'meanwhile' | 'held' = 'first'
      const server = open('/settings/usage', {
        'GET /api/usage/accounts': () => phase === 'first' ? json(200, first) : phase === 'meanwhile' ? json(200, meanwhile) : held.then(() => json(200, late)),
        [REFRESH]: [json(200, { ...first, reads: [] }), () => pending.then(usage => json(200, usage))],
      })
      await screen.findByRole('region', { name: 'Claude Max' })
      // The read on opening is over: the button is at rest.
      const button = await screen.findByRole('button', { name: 'Refresh' })
      const max = () => within(screen.getByRole('region', { name: 'Claude Max' })).getByRole('meter', { name: '5 hours' })
      expect(max()).toHaveAttribute('aria-valuenow', '62')
      await user.click(button)
      await screen.findByRole('button', { name: 'Refreshing…' })
      phase = 'meanwhile'
      // Three seconds in, the page asks what has come so far and shows it.
      await vi.advanceTimersByTimeAsync(POLL_MS + 50)
      await waitFor(() => expect(max()).toHaveAttribute('aria-valuenow', '70'))
      expect(screen.getByRole('status')).toHaveTextContent('Reading the limits from the hosts…')
      // The next poll is held up; the refresh answers first and wins.
      phase = 'held'
      await vi.advanceTimersByTimeAsync(POLL_MS + 50)
      answer(done)
      await screen.findByRole('button', { name: 'Refresh' })
      expect(max()).toHaveAttribute('aria-valuenow', '75')
      // The held-up poll lands late with the older answer: nothing changes.
      release()
      await vi.advanceTimersByTimeAsync(50)
      expect(max()).toHaveAttribute('aria-valuenow', '75')
      // Polling stopped with the refresh.
      const polls = () => server.sent.filter(s => s.method === 'GET' && s.path === '/api/usage/accounts').length
      const seen = polls()
      await vi.advanceTimersByTimeAsync(POLL_MS * 2)
      expect(polls()).toBe(seen)
    } finally {
      vi.useRealTimers()
    }
  })
  it('shows a balance as a line, never as a meter, and the credits as the state of an account with no other limit', async () => {
    // A report of 2026-12-25: Codex at 4% of the week with no bought
    // credits, as codex-acp 2.18.0 reports it.
    const gone = { pool_id: 'credits', label: 'Credits', state: 'exhausted', meters: [{ meter_id: 'balance', unit: 'credits', remaining: 0, status: 'exceeded' }] }
    const week = { pool_id: 'codex', meters: [{ meter_id: 'primary', label: 'Weekly limit', used_percent: 4, window: 'P7D', resets_at: at(72) }] }
    const usage: UsageAccounts = { ...USAGE, accounts: [
      { id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus', email: 'me@example.com' }, pools: [week, gone], reported_at: at(-1 / 60), hats: [{ hat_id: PERSONAL.id, host_ids: ['host-1'] }] },
      { id: 'codex:pro', agent: 'codex', account: { label: 'ChatGPT Pro' }, pools: [week, { ...gone, state: 'available', meters: [{ meter_id: 'balance', unit: 'credits', remaining: 120 }] }], reported_at: at(-1 / 60), hats: [] },
      { id: 'codex:team', agent: 'codex', account: { label: 'ChatGPT Team' }, pools: [gone], reported_at: at(-1 / 60), hats: [{ hat_id: WORK.id, host_ids: ['host-1'] }] },
    ] }
    open('/settings/usage', { 'GET /api/usage/accounts': json(200, usage), [REFRESH]: json(200, { ...usage, reads: [] }) })
    const plus = await screen.findByRole('region', { name: 'ChatGPT Plus' })
    expect(within(plus).getAllByRole('meter').map(m => [m.getAttribute('aria-label'), m.getAttribute('aria-valuenow')])).toEqual([['Week', '4']])
    expect(within(plus).getByText('4%')).toBeVisible()
    expect(plus).not.toHaveTextContent(/balanc|credits|Limit reached/i)
    const pro = screen.getByRole('region', { name: 'ChatGPT Pro' })
    expect(within(pro).getAllByRole('meter')).toHaveLength(1)
    expect(within(pro).getByText('Credits: 120 left')).toBeVisible()
    const team = screen.getByRole('region', { name: 'ChatGPT Team' })
    expect(within(team).queryByRole('meter')).toBeNull()
    expect(within(team).getByText('No credits left')).toBeVisible()
    expect(within(team).getByRole('heading', { name: 'Not signed in on any host now' })).toBeVisible()
    expect(within(team).getByText('No credits left. New work in Work waits.')).toBeVisible()
    expect(team).not.toHaveTextContent(/^No limit read yet/)
  })
  it('says so when no account has reported, and when the read fails', async () => {
    const empty = { ...USAGE, accounts: [], hats: [], hosts: [{ host_id: 'host-1', hat_ids: [PERSONAL.id], agents: [] }], hosts_without_quota: [] }
    open('/settings/usage', { 'GET /api/usage/accounts': json(200, empty), [REFRESH]: json(200, empty) })
    expect(await screen.findByText(/^No account has reported its limits yet/)).toBeVisible()
    expect(screen.getByRole('table', { name: 'Accounts by host' })).toBeVisible()
    expect(screen.getAllByText('No reading yet')).toHaveLength(2)
    expect(screen.queryByRole('region', { name: 'Usage by account' })).toBeNull()
  })
  it('shows the error and keeps the way to try again', async () => {
    open('/settings/usage', { 'GET /api/usage/accounts': json(500, { code: 'internal', message: 'db locked' }), [REFRESH]: json(500, { code: 'internal', message: 'db locked' }) })
    expect(await screen.findByRole('alert')).toHaveTextContent('Usage could not be read.')
    expect(await screen.findByRole('status')).toHaveTextContent('The limits could not be read now.')
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeVisible()
  })
})
