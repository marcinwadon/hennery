// The words for a turn a session scheduled for itself: when it runs, how
// long until then, and what it waits for once its time has come. Times are
// the reader's own, in the browser's zone.
import { clockTime } from './time'

const DAY = 86_400_000

function dayOf(ms: number): number {
  const d = new Date(ms)
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
}

let date: Intl.DateTimeFormat | undefined

/** "18:45" today, "tomorrow 09:00", else "15 Jan 09:00". */
export function dueTime(at: number, now: number): string {
  const time = clockTime(new Date(at).toISOString())
  // Rounded: a day with a clock change is 23 or 25 hours.
  const days = Math.round((dayOf(at) - dayOf(now)) / DAY)
  if (days === 0) return time
  if (days === 1) return `tomorrow ${time}`
  date ??= new Intl.DateTimeFormat([], { day: 'numeric', month: 'short' })
  return `${date.format(at)} ${time}`
}

/** "in 12 min", "in 1 h 27 min", "in 3 days"; under a minute "in a moment". */
export function dueIn(at: number, now: number): string {
  const minutes = Math.round((at - now) / 60_000)
  if (minutes < 1) return 'in a moment'
  if (minutes < 60) return `in ${minutes} min`
  const hours = Math.floor(minutes / 60), rest = minutes % 60
  if (hours < 24) return `in ${hours} h${rest ? ` ${rest} min` : ''}`
  const days = Math.round(minutes / 1440)
  return `in ${days} ${days === 1 ? 'day' : 'days'}`
}

/** What the session says of itself, for a turn whose time has come. */
export interface DueState {
  lifecycle?: string
  activity?: string
  hostAway?: boolean
  hostName?: string
  /** A message is ahead of it. */
  queued?: boolean
}

/** Why a due turn has not started. The collector starts one within a second,
 *  so right after its time nothing is said to hold it. */
export function dueWaits(at: number, now: number, s: DueState): string {
  if (now - at < 3000) return 'now'
  if (s.hostAway) return `when ${s.hostName ?? 'the host'} is back`
  if (s.lifecycle === 'parked' || s.lifecycle === 'failed') return 'when you resume'
  if (s.activity === 'blocked') return 'after your answer'
  if (s.activity !== undefined && s.activity !== 'idle') return 'after this turn'
  if (s.queued) return 'after the queue'
  return 'now'
}

const ORDINALS = ['Second', 'Third', 'Fourth', 'Fifth', 'Sixth', 'Seventh', 'Eighth', 'Ninth', 'Tenth']

/** Said from the second on: a loop nobody has looked at. */
export function inARow(n: number): string {
  if (n < 2) return ''
  const word = ORDINALS[n - 2]
  return word ? `${word} scheduled turn in a row since your last message.` : `${n} scheduled turns in a row since your last message.`
}

const two = (n: number) => String(n).padStart(2, '0')

/** The values of a date and a time field, in the browser's zone. */
export function dateFields(at: number): { day: string; time: string } {
  const d = new Date(at)
  return { day: `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`, time: `${two(d.getHours())}:${two(d.getMinutes())}` }
}

/** Back to a time, or null for a field left empty. */
export function fromFields(day: string, time: string): number | null {
  const at = new Date(`${day}T${time}`).getTime()
  return day && time && !Number.isNaN(at) ? at : null
}
