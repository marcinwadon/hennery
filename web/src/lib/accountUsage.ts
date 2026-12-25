// Usage per account (redesign 2026-12 §8): what the rail's rings and the
// Usage page say about an account's limits, from the collector's
// `UsageAccounts`. The numbers are the provider's own readings.
import type { AccountUsage, QuotaMeter, QuotaPool } from '../generated/protocol'

/** How full a meter is, as a band: 1 under 50%, 2 under 75%, 3 under 90%, 4 from 90%. */
export type Level = 1 | 2 | 3 | 4
export function level(percent: number): Level { return percent >= 90 ? 4 : percent >= 75 ? 3 : percent >= 50 ? 2 : 1 }

/** A report older than this is shown faded, with its age in the tooltip. */
export const OLD_AFTER_MS = 60 * 60 * 1000

export function agentName(agent: string): string {
  if (agent === 'claude') return 'Claude'
  if (agent === 'codex') return 'Codex'
  return agent ? agent[0].toLocaleUpperCase() + agent.slice(1) : 'Agent'
}

/** The plan word without the agent: "Claude Max" is "Max", "ChatGPT Plus" is "Plus"; the raw plan, capitalised, when the label is the agent's name alone. */
export function planWord(account: AccountUsage): string {
  const label = account.account.label.trim()
  const agent = agentName(account.agent)
  const stripped = label.replace(new RegExp(`^(${agent}|ChatGPT|Claude Code)\\s+`, 'i'), '').trim()
  if (stripped && stripped !== label) return stripped
  const plan = account.account.plan?.trim()
  if (plan && label.toLocaleLowerCase() === agent.toLocaleLowerCase()) return plan[0].toLocaleUpperCase() + plan.slice(1)
  return label
}

/** The account as a heading: its label, or the agent's name and the plan when the label lacks one. */
export function accountTitle(account: AccountUsage): string {
  const label = account.account.label.trim()
  return label || `${agentName(account.agent)} ${account.account.plan ?? ''}`.trim()
}

/** The percentage a limit meter stands at: its own, else used of limit; an exceeded meter without one counts as full. */
export function percentOf(meter: QuotaMeter): number | null {
  if (meter.used_percent != null && isFinite(meter.used_percent)) return Math.min(meter.used_percent, 999)
  if (meter.used != null && meter.limit != null && meter.limit > 0) return Math.min(meter.used / meter.limit * 100, 999)
  if (meter.status === 'exceeded') return 100
  return null
}
export function exceeded(meter: QuotaMeter): boolean { return meter.status === 'exceeded' || (percentOf(meter) ?? 0) >= 100 }

/** Whether a meter is a balance: what the account has left to spend, not a limit (codex-acp's `credits` pool: `{meterId: "balance", unit: "credits", remaining}`, `status: "exceeded"` when there are none). Known by its shape, an amount remaining with no window, percentage or limit, never by the agent's name; a spend cap (`used`, `limit`) is a limit. */
export function isBalance(meter: QuotaMeter): boolean {
  return meter.remaining != null && meter.window == null && meter.used_percent == null && meter.limit == null
}

export interface Balance { pool: QuotaPool; meter: QuotaMeter; remaining: number; unit: string; /** Nothing is left: the adapter says so, or the amount is zero. */ exhausted: boolean; /** The line the cards show: "Credits: 120 left". */ line: string; /** The same inside a sentence: "120 credits left". */ words: string }

const amount = new Intl.NumberFormat('en', { maximumFractionDigits: 2 })
/** The account's balance, when it reports one. */
export function balance(account: AccountUsage): Balance | null {
  for (const pool of account.pools) for (const meter of pool.meters) {
    if (!isBalance(meter) || meter.remaining == null || !isFinite(meter.remaining)) continue
    const remaining = Math.max(0, meter.remaining)
    const unit = meter.unit ?? pool.label ?? meter.label ?? 'balance'
    const n = amount.format(remaining)
    return { pool, meter, remaining, unit, exhausted: meter.status === 'exceeded' || remaining === 0, line: `${unit[0].toLocaleUpperCase()}${unit.slice(1)}: ${n} left`, words: `${n} ${unit} left` }
  }
  return null
}

/** Whether the account reports a limit at all, read or not: with one, its balance is never the account's state. */
export function hasLimit(account: AccountUsage): boolean { return account.pools.some(p => p.meters.some(m => !isBalance(m))) }

/** The balance the cards show: one with something left; one that is gone only when the account has no other limit, where it is the account's state. */
export function shownBalance(account: AccountUsage): Balance | null {
  const b = balance(account)
  if (!b) return null
  return !b.exhausted || !hasLimit(account) ? b : null
}

/** An ISO 8601 duration as the window's word: `PT5H` is "5 hours", `P7D` "Week", `P1M` "Month". */
export function windowWord(window: string | undefined, short = false): string | null {
  if (!window) return null
  const m = /^P(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?)?$/i.exec(window.trim())
  if (!m) return null
  const [, months, weeks, days, hours] = m.map(v => (v ? Number(v) : 0))
  if (months) return months === 1 ? 'Month' : `${months} months`
  if (weeks === 1 || days === 7) return 'Week'
  if (weeks) return `${weeks} weeks`
  if (days) return days === 1 ? (short ? '1d' : 'Day') : short ? `${days}d` : `${days} days`
  if (hours) return short ? `${hours}h` : hours === 1 ? 'Hour' : `${hours} hours`
  return null
}

/** A window's limit as a phrase: "5-hour limit", "weekly limit", "monthly limit". */
export function limitWord(word: string | null): string | null {
  if (!word) return null
  if (word === 'Week') return 'weekly limit'
  if (word === 'Month') return 'monthly limit'
  if (word === 'Day') return 'daily limit'
  if (word === 'Hour') return 'hourly limit'
  return `${word.replace(/ (hours?|days?|weeks?|months?)$/, '-$1').replace(/s$/, '')} limit`
}

export interface Meter { pool: QuotaPool; meter: QuotaMeter; name: string; short: string; limit: string; percent: number | null; level: Level | null; exceeded: boolean; resetsAt: string | null; /** The reset has passed: the reading is from before the limit renewed, and no newer report came. */ renewed: boolean }

/** Whether a meter's reset has passed by `now`: its reading says nothing about the account any more. */
export function renewed(meter: QuotaMeter, now: number): boolean {
  if (!meter.resets_at) return false
  const t = Date.parse(meter.resets_at)
  return !isNaN(t) && t < now
}

/** Every limit of an account that has a reading, as the page shows them: the plan's windows first, then the per-model weeks, then the rest; each named by its window ("5 hours", "Week, all models", "Week, Opus"). A meter whose reset has passed is kept, with no reading. A balance is no limit and is not here (`balance`). */
export function meters(account: AccountUsage, now: number = Date.now()): Meter[] {
  const pools = account.pools
  const modelWeeks = pools.filter(p => /^seven_day_/.test(p.pool_id) || / weekly$/i.test(p.label ?? ''))
  const out: Meter[] = []
  for (const pool of pools) for (const meter of pool.meters) {
    if (isBalance(meter)) continue
    const stale = renewed(meter, now)
    const percent = stale ? null : percentOf(meter)
    if (percent === null && !stale) continue
    const word = windowWord(meter.window)
    const model = modelWeeks.includes(pool) ? (pool.label ?? pool.pool_id).replace(/\s+weekly$/i, '').replace(/^seven_day_/, '') : null
    const base = word ?? meter.label ?? meter.meter_id
    const name = model ? `${word ?? 'Week'}, ${model[0].toLocaleUpperCase()}${model.slice(1)}` : word === 'Week' && modelWeeks.length > 0 && pool.pool_id === 'plan' ? 'Week, all models' : pools.length > 1 && !modelWeeks.includes(pool) && pool.pool_id !== 'plan' && pool.label ? `${pool.label}, ${base[0].toLocaleLowerCase()}${base.slice(1)}` : base
    const short = model ? `${windowWord(meter.window, true) ?? 'Week'} ${model[0].toLocaleUpperCase()}${model.slice(1)}` : windowWord(meter.window, true) ?? meter.label ?? meter.meter_id
    const limit = meter.label ?? limitWord(word) ?? meter.meter_id
    out.push({ pool, meter, name, short, limit, percent, level: percent === null ? null : level(percent), exceeded: !stale && exceeded(meter), resetsAt: meter.resets_at ?? null, renewed: stale })
  }
  return out
}

/** The limit the ring shows: an exceeded one first (the soonest to reset), else the fullest. A meter past its reset never is. */
export function headline(account: AccountUsage, now: number = Date.now()): Meter | null {
  const all = meters(account, now).filter(m => !m.renewed)
  const over = all.filter(m => m.exceeded).sort((a, b) => (a.resetsAt ?? '').localeCompare(b.resetsAt ?? ''))
  if (over.length) return over[0]
  return all.reduce<Meter | null>((best, m) => (best === null || (m.percent ?? 0) > (best.percent ?? 0) ? m : best), null)
}

export interface RingView { /** How full, 100 when full; null with nothing to show. */ percent: number | null; level: Level | null; /** A limit is reached, or the credits are gone. */ full: boolean; /** The words under the ring: "62%", the reset time, "Full", "Empty", "—". */ value: string }

/** What the ring shows: the headline limit; for an account with no limit but its credits, those, full and red when they are gone; else nothing. */
export function ring(account: AccountUsage, now: number = Date.now()): RingView {
  const head = headline(account, now)
  if (head) {
    if (head.exceeded) { const when = resetWhen(head.resetsAt, now); return { percent: 100, level: 4, full: true, value: when ? when.replace(/^today /, '') : 'Full' } }
    const percent = head.percent ?? 0
    return { percent, level: level(percent), full: false, value: `${Math.round(percent)}%` }
  }
  if (balance(account)?.exhausted && !hasLimit(account)) return { percent: 100, level: 4, full: true, value: 'Empty' }
  return { percent: null, level: null, full: false, value: '—' }
}

/** How full the account is, as the collector's `fullest` orders the cards (`crates/hennery-sessions/src/account_usage.rs`); both are tested against `crates/hennery-sessions/tests/fixtures/quota_cases.json`. */
export function fullest(account: AccountUsage, now: number = Date.now()): number | null { return ring(account, now).percent }

const DAY = 86_400_000
function dayStart(ms: number): number { const d = new Date(ms); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() }
let clock: Intl.DateTimeFormat | undefined, weekday: Intl.DateTimeFormat | undefined
export function clockOf(ms: number): string { clock ??= new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit' }); return clock.format(ms) }
/** When a meter resets, in words: "today 17:55", "tomorrow 09:00", "Wed 12:00", "22 Dec 12:00" past a week. */
export function resetWhen(iso: string | null, now: number = Date.now()): string | null {
  if (!iso) return null
  const t = Date.parse(iso)
  if (isNaN(t)) return null
  const days = Math.round((dayStart(t) - dayStart(now)) / DAY)
  const time = clockOf(t)
  if (days <= 0) return `today ${time}`
  if (days === 1) return `tomorrow ${time}`
  if (days < 7) { weekday ??= new Intl.DateTimeFormat([], { weekday: 'short' }); return `${weekday.format(t)} ${time}` }
  return `${new Intl.DateTimeFormat([], { day: 'numeric', month: 'short' }).format(t)} ${time}`
}
/** The reset as the ring shows it in place of a percentage: the time today, else the day and time. */
export function resetShort(iso: string | null, now: number = Date.now()): string {
  const when = resetWhen(iso, now)
  return when ? when.replace(/^today /, '') : '—'
}

/** How long ago a report was taken, in the words the page uses: "just now", "2 min ago", "3 h ago", "2 d ago". */
export function reportedAgo(iso: string, now: number = Date.now()): string {
  const s = Math.floor((now - Date.parse(iso)) / 1000)
  if (isNaN(s)) return ''
  if (s < 60) return 'just now'
  const m = Math.floor(s / 60); if (m < 60) return `${m} min ago`
  const h = Math.floor(m / 60); if (h < 24) return `${h} h ago`
  return `${Math.floor(h / 24)} d ago`
}
export function isOld(iso: string, now: number = Date.now()): boolean { const t = Date.parse(iso); return !isNaN(t) && now - t > OLD_AFTER_MS }

/** The accounts grouped by agent, in the order the agents first appear (the server's order is closest to a limit first). */
export function byAgent(accounts: AccountUsage[]): { agent: string; name: string; accounts: AccountUsage[] }[] {
  const groups: { agent: string; name: string; accounts: AccountUsage[] }[] = []
  for (const account of accounts) {
    const group = groups.find(g => g.agent === account.agent)
    if (group) group.accounts.push(account); else groups.push({ agent: account.agent, name: agentName(account.agent), accounts: [account] })
  }
  return groups.sort((a, b) => a.name.localeCompare(b.name))
}

/** What a ring says to a screen reader: the account, the headline reading, the credits left, the hats that use it. */
export function tileLabel(account: AccountUsage, hatNames: string[], now: number = Date.now()): string {
  const head = headline(account, now)
  const who = hatNames.length ? ` ${hatNames.join(', ')}` : ''
  const title = accountTitle(account)
  const b = shownBalance(account)
  const credits = b && !b.exhausted ? `, ${b.words}` : ''
  if (!head) {
    if (b?.exhausted) return `${title}, no credits left.${who}`
    if (meters(account, now).some(m => m.renewed)) return `${title}, limit renewed, no new report yet${credits}.${who}`
    return b ? `${title}, ${b.words}, no other limit reported.${who}` : `${title}, no usage reported.${who}`
  }
  const old = isOld(account.reported_at, now) ? `, reported ${reportedAgo(account.reported_at, now)}` : ''
  const when = resetWhen(head.resetsAt, now)
  if (head.exceeded) return `${title}, limit reached, ${when ? `works again ${when.replace(/^today /, '')}` : 'no reset time reported'}${credits}${old}.${who}`
  return `${title}, ${Math.round(head.percent ?? 0)}% of ${head.limit} used${credits}${old}.${who}`
}

/** The warning a card shows when a limit is at 90% or reached, or the credits of an account with no other limit are gone, naming the hats whose work may stop. With credits left, work goes on with them, so it never says it waits; without a reset time it names none. */
export function warning(account: AccountUsage, hatNames: string[], now: number = Date.now()): string | null {
  const head = headline(account, now)
  const b = shownBalance(account)
  const work = hatNames.length === 0 ? 'new work' : hatNames.length === 1 ? `new work in ${hatNames[0]}` : `new work in ${hatNames.slice(0, -1).join(', ')} and ${hatNames[hatNames.length - 1]}`
  const who = `N${work.slice(1)}`
  if (!head) return b?.exhausted ? `No credits left. ${who} waits.` : null
  if ((head.level ?? 0) < 4) return null
  const when = resetWhen(head.resetsAt, now)?.replace(/^today /, '')
  const credits = b && !b.exhausted ? `goes on with the credits, ${amount.format(b.remaining)} left` : null
  if (head.exceeded) return credits ? `The ${head.limit} is reached${when ? ` until ${when}` : ''}. ${who} ${credits}.` : `The ${head.limit} is reached. ${who} waits${when ? ` until ${when}` : ''}.`
  return credits ? `Close to the ${head.limit}${when ? `, which resets ${when}` : ''}. Past it, ${work} ${credits}.` : `Close to the ${head.limit}. ${who} may stop${when ? ` before ${when}` : ''}.`
}
