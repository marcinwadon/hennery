import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import UsageTiles, { cardPlace } from './UsageTiles'
import type { AccountUsage, UsageAccounts } from '../generated/protocol'
import { hat } from '../test-fixtures'

const NOW = Date.parse('2026-12-22T15:00:00Z')
const at = (hours: number) => new Date(NOW + hours * 3600_000).toISOString()
const HATS = [hat({ id: 'acme', name: 'Acme', colour: '#295eca' }), hat({ id: 'private', name: 'Private', colour: '#0f7b1f' }), hat({ id: 'robot', name: 'Robot', colour: '#a94c00' }), hat({ id: 'club', name: 'Club', colour: '#333333' })]
function account(over: Partial<AccountUsage>): AccountUsage {
  return { id: 'claude:me@example.com', agent: 'claude', account: { label: 'Claude Max', email: 'me@example.com', plan: 'max' }, pools: [{ pool_id: 'plan', label: 'Plan usage', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 62, window: 'PT5H', resets_at: at(2) }, { meter_id: 'seven_day', label: 'Weekly limit', used_percent: 31, window: 'P7D', resets_at: at(72) }] }], reported_at: at(-4 / 60), hats: [{ hat_id: 'acme', host_ids: ['dev'] }, { hat_id: 'private', host_ids: ['studio'] }], ...over }
}
const USAGE: UsageAccounts = {
  accounts: [
    account({ id: 'claude:robot@example.com', account: { label: 'Claude Team', email: 'robot@example.com' }, pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 91, window: 'PT5H', resets_at: at(2) }] }], hats: [{ hat_id: 'robot', host_ids: ['robot-dev'] }] }),
    account({}),
    account({ id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus', email: 'me@example.com' }, pools: [{ pool_id: 'codex', meters: [{ meter_id: 'secondary', used_percent: 44, window: 'P7D' }] }], reported_at: at(-3), hats: [{ hat_id: 'acme', host_ids: ['dev'] }, { hat_id: 'private', host_ids: ['studio'] }, { hat_id: 'robot', host_ids: ['robot-dev'] }, { hat_id: 'club', host_ids: ['dev'] }] }),
    account({ id: 'codex:new', agent: 'codex', account: { label: 'ChatGPT Pro' }, pools: [], hats: [] }),
    account({ id: 'claude:over', account: { label: 'Claude Pro' }, pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 100, status: 'exceeded', window: 'PT5H', resets_at: at(2) }] }], hats: [] }),
    account({ id: 'claude:stale', account: { label: 'Claude Stale' }, pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 100, status: 'exceeded', window: 'PT5H', resets_at: at(-1) }] }], reported_at: at(-2), hats: [] }),
  ],
  hats: [], hosts: [], hosts_without_quota: [], generated_at: at(0),
}

describe('the rail\'s usage rings', () => {
  it('shows one ring per account grouped by agent, the current hat\'s framed, with the hats\' letters', () => {
    render(<UsageTiles usage={USAGE} hats={HATS} hosts={null} hat="acme" now={NOW} />)
    const section = screen.getByRole('region', { name: 'Usage by account' })
    expect(within(section).getAllByText(/^(Claude|Codex)$/).map(e => e.textContent)).toEqual(['Claude', 'Codex'])
    const max = within(section).getByRole('link', { name: 'Claude Max, 62% of 5-hour limit used. Acme, Private' })
    expect(max).toHaveClass('cur'); expect(max).toHaveAttribute('href', '/settings/usage')
    expect(max.querySelector('.use-ring')).toHaveClass('l2')
    expect(max.querySelector('.arc')?.getAttribute('stroke-dasharray')).toBe('42.8 69.1')
    expect(max.querySelectorAll('.use-c i')).toHaveLength(2)
    const team = within(section).getByRole('link', { name: 'Claude Team, 91% of 5-hour limit used. Robot' })
    expect(team).not.toHaveClass('cur'); expect(team.querySelector('.use-ring')).toHaveClass('l4'); expect(team).toHaveTextContent('91%')
  })
  it('shows a dashed ring with no reading, a faded one for an old report, the reset time once a limit is reached, and +N past three hats', () => {
    render(<UsageTiles usage={USAGE} hats={HATS} hosts={null} hat="" now={NOW} />)
    const none = screen.getByRole('link', { name: 'ChatGPT Pro, no usage reported.' })
    expect(none.querySelector('.use-ring')).toHaveClass('none'); expect(none).toHaveTextContent('—'); expect(none.querySelector('.arc')).toBeNull()
    const old = screen.getByRole('link', { name: 'ChatGPT Plus, 44% of weekly limit used, reported 3 h ago. Acme, Private, Robot, Club' })
    expect(old.querySelector('.use-ring')).toHaveClass('old')
    expect(old.querySelectorAll('.use-c i')).toHaveLength(2); expect(old.querySelector('.use-c b')).toHaveTextContent('+2')
    const over = screen.getByRole('link', { name: /^Claude Pro, limit reached, works again / })
    expect(over).not.toHaveTextContent('%'); expect(over.querySelector('.arc')?.getAttribute('stroke-dasharray')).toBe('69.1 69.1')
    expect(screen.queryByRole('link', { name: /cur/ })).toBeNull()
    // A limit whose reset has passed: a dashed ring, not red, not "works again" at a past time.
    const stale = screen.getByRole('link', { name: 'Claude Stale, limit renewed, no new report yet.' })
    expect(stale.querySelector('.use-ring')).toHaveClass('none'); expect(stale.querySelector('.use-ring')).not.toHaveClass('l4'); expect(stale).toHaveTextContent('—')
    fireEvent.mouseEnter(stale)
    const card = screen.getByRole('dialog', { name: 'Claude Stale' })
    expect(within(card).getByText('Renewed')).toBeVisible(); expect(within(card).queryByRole('meter')).toBeNull()
  })
  it('on a touch screen the first tap opens the card and the second goes to the usage page', () => {
    vi.stubGlobal('matchMedia', (query: string) => ({ matches: query.includes('coarse'), media: query, addEventListener() {}, removeEventListener() {} }))
    try {
      history.replaceState(null, '', '/sessions')
      render(<UsageTiles usage={USAGE} hats={HATS} hosts={null} hat="" now={NOW} />)
      const max = screen.getByRole('link', { name: /^Claude Max/ })
      fireEvent.click(max)
      expect(screen.getByRole('dialog', { name: 'Claude Max' })).toBeVisible()
      expect(location.pathname).toBe('/sessions')
      fireEvent.click(max)
      expect(location.pathname).toBe('/settings/usage')
    } finally { vi.unstubAllGlobals() }
  })
  it('opens the account\'s card on hover or focus and closes it on Escape', async () => {
    render(<UsageTiles usage={USAGE} hats={HATS} hosts={null} hat="" now={NOW} />)
    const max = screen.getByRole('link', { name: /^Claude Max/ })
    expect(screen.queryByRole('dialog')).toBeNull()
    fireEvent.mouseEnter(max)
    const card = await screen.findByRole('dialog', { name: 'Claude Max' })
    expect(within(card).getByText('Claude')).toBeVisible(); expect(within(card).getByText('Max')).toBeVisible()
    expect(within(card).getAllByText(/^(Acme|Private)$/)).toHaveLength(2)
    expect(within(card).getByRole('meter', { name: '5-hour limit' })).toHaveAttribute('aria-valuenow', '62')
    expect(within(card).getByRole('meter', { name: 'Weekly limit' })).toHaveAttribute('aria-valuenow', '31')
    expect(within(card).getByText(/^5h resets .* · Reported 4 min ago$/)).toBeVisible()
    expect(within(card).queryByRole('link')).toBeNull()
    fireEvent.keyDown(card, { key: 'Escape' })
    expect(screen.queryByRole('dialog')).toBeNull()
    act(() => { max.focus() })
    expect(await screen.findByRole('dialog', { name: 'Claude Max' })).toBeVisible()
  })
  it('shows a balance as a line in the card, never as a ring or a meter', async () => {
    // A report of 2026-12-25: Codex at 4% of the week with no bought
    // credits, as codex-acp 2.18.0 reports it.
    const gone = { pool_id: 'credits', label: 'Credits', state: 'exhausted', meters: [{ meter_id: 'balance', unit: 'credits', remaining: 0, status: 'exceeded' }] }
    const week = { pool_id: 'codex', meters: [{ meter_id: 'primary', label: 'Weekly limit', used_percent: 4, window: 'P7D', resets_at: at(72) }] }
    const usage: UsageAccounts = { ...USAGE, accounts: [
      account({ id: 'codex:a', agent: 'codex', account: { label: 'ChatGPT Plus' }, pools: [week, gone], hats: [{ hat_id: 'acme', host_ids: ['dev'] }] }),
      account({ id: 'codex:b', agent: 'codex', account: { label: 'ChatGPT Pro' }, pools: [{ ...week, meters: [{ ...week.meters[0], used_percent: 100, status: 'exceeded' }] }, { ...gone, state: 'available', meters: [{ meter_id: 'balance', unit: 'credits', remaining: 120 }] }], hats: [] }),
      account({ id: 'codex:c', agent: 'codex', account: { label: 'ChatGPT Team' }, pools: [gone], hats: [] }),
    ] }
    render(<UsageTiles usage={usage} hats={HATS} hosts={null} hat="" now={NOW} />)
    const plus = screen.getByRole('link', { name: 'ChatGPT Plus, 4% of Weekly limit used. Acme' })
    expect(plus.querySelector('.use-ring')).toHaveClass('l1'); expect(plus).toHaveTextContent('4%')
    fireEvent.mouseEnter(plus)
    const card = await screen.findByRole('dialog', { name: 'ChatGPT Plus' })
    expect(within(card).getAllByRole('meter').map(m => [m.getAttribute('aria-label'), m.getAttribute('aria-valuenow')])).toEqual([['Weekly limit', '4']])
    expect(card).not.toHaveTextContent(/balanc|credits/i)
    fireEvent.keyDown(card, { key: 'Escape' })
    // Credits left beside a reached limit: the ring is full, the card has the line.
    const pro = screen.getByRole('link', { name: /^ChatGPT Pro, limit reached, works again \w.*, 120 credits left\.$/ })
    expect(pro.querySelector('.use-ring')).toHaveClass('l4')
    fireEvent.mouseEnter(pro)
    const proCard = await screen.findByRole('dialog', { name: 'ChatGPT Pro' })
    expect(within(proCard).getByText('Full')).toBeVisible()
    expect(within(proCard).getByText('Credits: 120 left')).toBeVisible()
    expect(within(proCard).queryByRole('meter', { name: /balance|credits/i })).toBeNull()
    fireEvent.keyDown(proCard, { key: 'Escape' })
    // No limit and no credits: the account's state, red and in words.
    const team = screen.getByRole('link', { name: 'ChatGPT Team, no credits left.' })
    expect(team.querySelector('.use-ring')).toHaveClass('l4'); expect(team).toHaveTextContent('Empty'); expect(team).not.toHaveTextContent('—')
    fireEvent.mouseEnter(team)
    const teamCard = await screen.findByRole('dialog', { name: 'ChatGPT Team' })
    expect(within(teamCard).getByText('No credits left')).toBeVisible()
    expect(within(teamCard).queryByRole('meter')).toBeNull()
  })
  it('renders nothing without accounts', () => {
    const { container } = render(<UsageTiles usage={{ ...USAGE, accounts: [] }} hats={HATS} hosts={null} hat="" now={NOW} />)
    expect(container).toBeEmptyDOMElement()
  })
  it('places the card above the tiles, and beside them when the rail is collapsed, clear of the rail\'s clipping', () => {
    const section = document.createElement('section')
    section.getBoundingClientRect = () => ({ left: 8, right: 215, top: 700, bottom: 820, width: 207, height: 120, x: 8, y: 700, toJSON: () => ({}) })
    Object.defineProperty(window, 'innerHeight', { value: 900, configurable: true })
    expect(cardPlace(section, false)).toEqual({ left: 18, bottom: 184 })
    expect(cardPlace(section, true)).toEqual({ left: 215, bottom: 80 })
  })
})
