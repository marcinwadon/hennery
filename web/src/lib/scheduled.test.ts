import { describe, expect, it } from 'vitest'
import { dateFields, dueIn, dueTime, dueWaits, fromFields, inARow } from './scheduled'
import { clockTime } from './time'

const NOW = new Date(2027, 0, 15, 18, 33).getTime()
const MIN = 60_000
const at = (day: number, hour: number, minute = 0) => new Date(2027, 0, day, hour, minute).getTime()
const clock = (ms: number) => clockTime(new Date(ms).toISOString())

describe('the words of a scheduled turn', () => {
  it('names the day only when it is not today', () => {
    expect(dueTime(at(15, 18, 45), NOW)).toBe(clock(at(15, 18, 45)))
    expect(dueTime(at(16, 9), NOW)).toBe(`tomorrow ${clock(at(16, 9))}`)
    expect(dueTime(at(20, 9), NOW)).toMatch(/20/)
    expect(dueTime(at(20, 9), NOW)).toContain(clock(at(20, 9)))
  })
  it.each([[0.2, 'in a moment'], [12, 'in 12 min'], [59.6, 'in 1 h'], [87, 'in 1 h 27 min'], [120, 'in 2 h'], [1440, 'in 1 day'], [4320, 'in 3 days']])('%d minutes ahead reads %s', (minutes, words) => {
    expect(dueIn(NOW + minutes * MIN, NOW)).toBe(words)
  })
  it('says what a due turn waits for, and nothing in the moment it is due', () => {
    const due = NOW - MIN
    expect(dueWaits(NOW, NOW, { lifecycle: 'parked' })).toBe('now')
    expect(dueWaits(due, NOW, { lifecycle: 'active', activity: 'running' })).toBe('after this turn')
    expect(dueWaits(due, NOW, { lifecycle: 'active', activity: 'blocked' })).toBe('after your answer')
    expect(dueWaits(due, NOW, { lifecycle: 'active', activity: 'running', hostAway: true, hostName: 'studio' })).toBe('when studio is back')
    expect(dueWaits(due, NOW, { lifecycle: 'parked' })).toBe('when you resume')
    expect(dueWaits(due, NOW, { lifecycle: 'active', activity: 'idle', queued: true })).toBe('after the queue')
  })
  it('counts turns in a row from the second', () => {
    expect([1, 2, 10, 11].map(inARow)).toEqual(['', 'Second scheduled turn in a row since your last message.', 'Tenth scheduled turn in a row since your last message.', '11 scheduled turns in a row since your last message.'])
  })
  it('reads back the fields it fills', () => {
    const { day, time } = dateFields(at(15, 8, 5))
    expect([day, time]).toEqual(['2027-01-15', '08:05'])
    expect(fromFields(day, time)).toBe(at(15, 8, 5))
    expect(fromFields('', time)).toBeNull()
  })
})
