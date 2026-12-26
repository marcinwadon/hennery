import { describe, expect, it } from 'vitest'
import type { AccountUsage } from '../generated/protocol'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import type { QuotaPool } from '../generated/protocol'
import { accountTitle, byAgent, fullest, headline, level, limitWord, meters, planWord, reportedAgo, resetShort, resetWhen, ring, shownBalance, tileLabel, warning, windowWord } from './accountUsage'

/** The cases the collector's `fullest` is tested against too, read from the repository at run time: a build of `web` alone (Nix) does not hold them, so this is no import. */
const shared = JSON.parse(readFileSync(join(process.cwd(), '../crates/hennery-sessions/tests/fixtures/quota_cases.json'), 'utf8')) as { cases: { name: string; pools: QuotaPool[]; fullest: number | null }[] }

const NOW = Date.parse('2026-12-22T15:00:00Z')
const at = (hours: number) => new Date(NOW + hours * 3600_000).toISOString()
function account(over: Partial<AccountUsage> = {}): AccountUsage {
  return {
    id: 'claude:me@example.com', agent: 'claude', account: { label: 'Claude Max', email: 'me@example.com', plan: 'max' },
    pools: [
      { pool_id: 'plan', label: 'Plan usage', meters: [
        { meter_id: 'five_hour', label: '5-hour limit', used_percent: 62, window: 'PT5H', resets_at: at(2) },
        { meter_id: 'seven_day', label: 'Weekly limit', used_percent: 31, window: 'P7D', resets_at: at(3 * 24) },
      ] },
      { pool_id: 'seven_day_opus', label: 'Opus weekly', meters: [{ meter_id: 'seven_day', label: 'Weekly limit', used_percent: 40, window: 'P7D', resets_at: at(3 * 24) }] },
    ],
    reported_at: at(-4 / 60), hats: [{ hat_id: 'acme', host_ids: ['dev'] }], ...over,
  }
}

describe('usage per account', () => {
  it('bands a percentage at 50, 75 and 90', () => {
    expect([0, 49.9, 50, 74, 75, 89, 90, 140].map(level)).toEqual([1, 1, 2, 2, 3, 3, 4, 4])
  })
  it('names a window from its ISO 8601 duration', () => {
    expect(windowWord('PT5H')).toBe('5 hours'); expect(windowWord('PT5H', true)).toBe('5h')
    expect(windowWord('P7D')).toBe('Week'); expect(windowWord('P1W')).toBe('Week'); expect(windowWord('P1M')).toBe('Month')
    expect(windowWord('P3D')).toBe('3 days'); expect(windowWord('nonsense')).toBeNull(); expect(windowWord(undefined)).toBeNull()
    expect(['5 hours', 'Week', 'Month', '3 days', null].map(limitWord)).toEqual(['5-hour limit', 'weekly limit', 'monthly limit', '3-day limit', null])
  })
  it('names the meters the way the page shows them and picks the fullest as the headline', () => {
    const rows = meters(account(), NOW)
    expect(rows.map(m => [m.name, m.short, m.percent, m.level])).toEqual([['5 hours', '5h', 62, 2], ['Week, all models', 'Week', 31, 1], ['Week, Opus', 'Week Opus', 40, 1]])
    expect(headline(account(), NOW)?.name).toBe('5 hours')
    const codex = account({ id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus' }, pools: [{ pool_id: 'codex', meters: [{ meter_id: 'primary', used_percent: 18, window: 'PT5H' }, { meter_id: 'secondary', used_percent: 44, window: 'P7D' }] }] })
    expect(meters(codex, NOW).map(m => m.name)).toEqual(['5 hours', 'Week'])
    expect(headline(codex, NOW)?.percent).toBe(44)
  })
  it('puts an exceeded meter first, counting one without a percentage as full', () => {
    const over = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', used_percent: 30, window: 'PT5H' }, { meter_id: 'seven_day', window: 'P7D', status: 'exceeded', resets_at: at(20) }] }] })
    const head = headline(over, NOW)
    expect(head?.exceeded).toBe(true); expect(head?.percent).toBe(100); expect(head?.name).toBe('Week')
  })
  it('treats a meter past its reset as no reading: never the headline, never exhausted, named as renewed', () => {
    const stale = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', used_percent: 100, status: 'exceeded', window: 'PT5H', resets_at: at(-1) }, { meter_id: 'seven_day', used_percent: 31, window: 'P7D', resets_at: at(72) }] }] })
    const rows = meters(stale, NOW)
    expect(rows.map(m => [m.name, m.renewed, m.percent, m.level, m.exceeded])).toEqual([['5 hours', true, null, null, false], ['Week', false, 31, 1, false]])
    expect(headline(stale, NOW)?.name).toBe('Week')
    expect(warning(stale, ['Acme'], NOW)).toBeNull()
    const only = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', used_percent: 100, status: 'exceeded', window: 'PT5H', resets_at: at(-1) }] }] })
    expect(headline(only, NOW)).toBeNull()
    expect(tileLabel(only, ['Acme'], NOW)).toBe('Claude Max, limit renewed, no new report yet. Acme')
    // One second before the reset it still counts.
    expect(headline(account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', used_percent: 95, window: 'PT5H', resets_at: new Date(NOW + 1000).toISOString() }] }] }), NOW)?.percent).toBe(95)
  })
  it('says when a meter resets relative to today', () => {
    expect(resetWhen(at(2), NOW)).toMatch(/^today /)
    expect(resetWhen(at(26), NOW)).toMatch(/^tomorrow /)
    expect(resetWhen(at(3 * 24), NOW)).toMatch(/^[A-Z][a-z]{2} /)
    expect(resetWhen(at(10 * 24), NOW)).toMatch(/^(\d+ [A-Z][a-z]{2}|[A-Z][a-z]{2} \d+) /)
    expect(resetWhen(null, NOW)).toBeNull(); expect(resetWhen('garbage', NOW)).toBeNull()
    expect(resetShort(at(2), NOW)).not.toMatch(/today/); expect(resetShort(null, NOW)).toBe('—')
  })
  it('says how long ago a report was taken', () => {
    expect(reportedAgo(at(-0.005), NOW)).toBe('just now')
    expect(reportedAgo(at(-4 / 60), NOW)).toBe('4 min ago')
    expect(reportedAgo(at(-3), NOW)).toBe('3 h ago')
    expect(reportedAgo(at(-50), NOW)).toBe('2 d ago')
  })
  it('reads the plan word off the label, else the raw plan', () => {
    expect(planWord(account())).toBe('Max')
    expect(planWord(account({ agent: 'codex', account: { label: 'ChatGPT Plus' } }))).toBe('Plus')
    expect(planWord(account({ account: { label: 'Claude', plan: 'team' } }))).toBe('Team')
    expect(planWord(account({ account: { label: 'API key' } }))).toBe('API key')
    expect(accountTitle(account({ account: { label: '  ', plan: 'max' } }))).toBe('Claude max')
  })
  it('labels a ring for a screen reader in each state', () => {
    expect(tileLabel(account(), ['Acme', 'Private'], NOW)).toBe('Claude Max, 62% of 5-hour limit used. Acme, Private')
    expect(tileLabel(account({ pools: [] }), [], NOW)).toBe('Claude Max, no usage reported.')
    const over = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 100, status: 'exceeded', window: 'PT5H', resets_at: at(2) }] }] })
    expect(tileLabel(over, ['Robot'], NOW)).toMatch(/^Claude Max, limit reached, works again \d/)
    expect(tileLabel(account({ reported_at: at(-3) }), [], NOW)).toBe('Claude Max, 62% of 5-hour limit used, reported 3 h ago.')
  })
  it('warns from 90% and when a limit is reached, naming the hats', () => {
    expect(warning(account(), ['Acme'], NOW)).toBeNull()
    const near = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 91, window: 'PT5H', resets_at: at(2) }] }] })
    expect(warning(near, ['Robot'], NOW)).toMatch(/^Close to the 5-hour limit\. New work in Robot may stop before \d/)
    expect(warning(near, ['Acme', 'Private', 'Robot'], NOW)).toContain('New work in Acme, Private and Robot may stop')
    const over = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', status: 'exceeded', window: 'PT5H', resets_at: at(2) }] }] })
    expect(warning(over, [], NOW)).toMatch(/^The 5-hour limit is reached\. New work waits until \d/)
  })
  it('groups accounts by agent, agents by name', () => {
    const groups = byAgent([account({ id: 'codex:x', agent: 'codex' }), account(), account({ id: 'claude:y' })])
    expect(groups.map(g => [g.name, g.accounts.length])).toEqual([['Claude', 2], ['Codex', 1]])
  })
  it('a reached limit without a reset time is said in words, never a dash', () => {
    const over = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'five_hour', label: '5-hour limit', used_percent: 100, status: 'exceeded', window: 'PT5H' }] }] })
    expect(ring(over, NOW)).toEqual({ percent: 100, level: 4, full: true, value: 'Full' })
    expect(tileLabel(over, ['Robot'], NOW)).toBe('Claude Max, limit reached, no reset time reported. Robot')
    expect(warning(over, [], NOW)).toBe('The 5-hour limit is reached. New work waits.')
    expect(ring(account(), NOW)).toEqual({ percent: 62, level: 2, full: false, value: '62%' })
    expect(ring(account({ pools: [] }), NOW)).toEqual({ percent: null, level: null, full: false, value: '—' })
  })
  it('never cuts a short name mid-word', () => {
    const named = account({ pools: [{ pool_id: 'plan', meters: [{ meter_id: 'tokens_day', label: 'Daily tokens', used_percent: 10 }] }] })
    expect(meters(named, NOW)[0].short).toBe('Daily tokens')
  })
})

// A balance (codex-acp 2.18.0's `credits` pool) is what is left to spend,
// not a limit: known by its shape, never by the agent's name.
describe('a balance beside the limits', () => {
  const codex = (pools: QuotaPool[]) => account({ id: 'codex:me@example.com', agent: 'codex', account: { label: 'ChatGPT Plus' }, pools })
  const week = (percent: number, status?: string): QuotaPool => ({ pool_id: 'codex', meters: [{ meter_id: 'primary', label: 'Weekly limit', used_percent: percent, window: 'P7D', resets_at: at(72), ...(status ? { status } : {}) }] })
  const credits = (remaining: number): QuotaPool => ({ pool_id: 'credits', label: 'Credits', state: remaining > 0 ? 'available' : 'exhausted', meters: [{ meter_id: 'balance', unit: 'credits', remaining, ...(remaining > 0 ? {} : { status: 'exceeded' }) }] })

  it('agrees with the collector on every shared case', () => {
    expect(shared.cases.length).toBeGreaterThanOrEqual(10)
    for (const c of shared.cases) expect(fullest(codex(c.pools), NOW), c.name).toBe(c.fullest)
  })
  it("is no meter, no headline, no warning and not shown when gone: the report of 2026-12-25, 4% of the week with no bought credits", () => {
    const a = codex([week(4), credits(0)])
    expect(meters(a, NOW).map(m => [m.name, m.short, m.percent])).toEqual([['Week', 'Week', 4]])
    expect(ring(a, NOW)).toEqual({ percent: 4, level: 1, full: false, value: '4%' })
    expect(tileLabel(a, ['Neura'], NOW)).toBe('ChatGPT Plus, 4% of Weekly limit used. Neura')
    expect(warning(a, ['Neura'], NOW)).toBeNull()
    expect(shownBalance(a)).toBeNull()
  })
  it('is a line of text when something is left', () => {
    const a = codex([week(4), credits(120)])
    expect(meters(a, NOW)).toHaveLength(1)
    expect(shownBalance(a)).toMatchObject({ remaining: 120, unit: 'credits', exhausted: false, line: 'Credits: 120 left' })
    expect(tileLabel(a, [], NOW)).toBe('ChatGPT Plus, 4% of Weekly limit used, 120 credits left.')
    expect(shownBalance(codex([{ pool_id: 'credits', meters: [{ meter_id: 'balance', unit: 'USD', remaining: 12.5 }] }]))?.line).toBe('USD: 12.5 left')
  })
  it('keeps a reached limit full, and the warning says work goes on with the credits', () => {
    const a = codex([week(100, 'exceeded'), credits(120)])
    expect(ring(a, NOW).full).toBe(true)
    expect(meters(a, NOW)[0].exceeded).toBe(true)
    const warn = warning(a, ['Neura'], NOW)
    expect(warn).toMatch(/^The Weekly limit is reached until \w.*\. New work in Neura goes on with the credits, 120 left\.$/)
    expect(warn).not.toContain('waits')
    expect(warning(codex([week(95), credits(120)]), ['Neura'], NOW)).toMatch(/^Close to the Weekly limit, which resets \w.*\. Past it, new work in Neura goes on with the credits, 120 left\.$/)
  })
  it('is the account\'s state when there is no other limit', () => {
    const gone = codex([credits(0)])
    expect(meters(gone, NOW)).toEqual([])
    expect(ring(gone, NOW)).toEqual({ percent: 100, level: 4, full: true, value: 'Empty' })
    expect(tileLabel(gone, ['Neura'], NOW)).toBe('ChatGPT Plus, no credits left. Neura')
    expect(warning(gone, ['Neura'], NOW)).toBe('No credits left. New work in Neura waits.')
    expect(shownBalance(gone)?.exhausted).toBe(true)
    const some = codex([credits(120)])
    expect(ring(some, NOW)).toEqual({ percent: null, level: null, full: false, value: '—' })
    expect(warning(some, [], NOW)).toBeNull()
    expect(tileLabel(some, [], NOW)).toBe('ChatGPT Plus, 120 credits left, no other limit reported.')
    expect(shownBalance(some)?.line).toBe('Credits: 120 left')
  })
  it('leaves a spend cap a limit, at used of limit', () => {
    const a = codex([{ pool_id: 'credits', label: 'Credits', state: 'exhausted', meters: [{ meter_id: 'balance', unit: 'credits', remaining: 0, status: 'exceeded' }, { meter_id: 'spend_cap', label: 'Monthly spend limit', window: 'P1M', unit: 'USD', used: 30, limit: 100, resets_at: at(200) }] }])
    expect(meters(a, NOW).map(m => [m.name, m.short, m.limit, m.percent])).toEqual([['Month', 'Month', 'Monthly spend limit', 30]])
    expect(ring(a, NOW).percent).toBe(30)
    expect(shownBalance(a)).toBeNull()
  })
})
