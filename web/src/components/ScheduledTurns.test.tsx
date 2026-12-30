import '@testing-library/jest-dom/vitest'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { ClientContext } from '../app-client'
import { Client } from '../api/client'
import type { ScheduledTurn } from '../generated/protocol'
import type { DueState } from '../lib/scheduled'
import ScheduledTurns from './ScheduledTurns'

const MIN = 60_000
const turn = (id: string, minutes: number, over: Partial<ScheduledTurn> = {}): ScheduledTurn => ({ id, at: Date.now() + minutes * MIN + 5000, created_at: Date.now(), text: `Check ${id}`, in_a_row: 1, edited: false, ...over })
const IDLE: DueState = { lifecycle: 'active', activity: 'idle' }

function mount(turns: ScheduledTurn[], { state = IDLE, refuse }: { state?: DueState; refuse?: string } = {}) {
  const fetch = vi.fn(async () => new Response(JSON.stringify(refuse ? { code: 'scheduled_turn_gone', message: refuse } : []), { status: refuse ? 409 : 200, headers: { 'Content-Type': 'application/json' } }))
  const changed = vi.fn(async () => {})
  const client = new Client({ fetch: fetch as typeof globalThis.fetch, navigate: vi.fn(), here: () => ({ pathname: '/sessions/s1', search: '' }), stepUp: async () => {} })
  const view = (next: ScheduledTurn[]) => <ClientContext.Provider value={client}><ScheduledTurns sessionId="s/1" turns={next} state={state} changed={changed} /></ClientContext.Provider>
  const rendered = render(view(turns))
  return { ...rendered, fetch, changed, show: (next: ScheduledTurn[]) => rendered.rerender(view(next)) }
}
const blocks = () => [...document.querySelectorAll('details')]

describe('scheduled turns above the message field', () => {
  it('shows nothing where nothing waits', () => {
    expect(mount([]).container).toBeEmptyDOMElement()
  })
  it('starts closed, with the time ahead and the start of the prompt as plain text', () => {
    mount([turn('a', 12, { text: 'Check <b>CI</b> again' })])
    expect(blocks()[0]).not.toHaveAttribute('open')
    expect(blocks()[0].querySelector('summary')).toHaveTextContent('in 12 min')
    expect(blocks()[0].querySelector('summary')).toHaveTextContent('Check <b>CI</b> again')
    expect(blocks()[0].querySelector('b')).toBeNull()
  })
  it('says how long the loop runs without the operator', () => {
    mount([turn('a', 12, { in_a_row: 2 })])
    expect(blocks()[0]).toHaveTextContent('Second scheduled turn in a row since your last message.')
  })
  it('shows the two nearest, and the rest on demand', () => {
    mount([turn('a', 10), turn('b', 20), turn('c', 30), turn('d', 40)])
    expect(blocks()).toHaveLength(2)
    fireEvent.click(screen.getByRole('button', { name: /^2 more, next / }))
    expect(blocks()).toHaveLength(4)
    fireEvent.click(screen.getByRole('button', { name: 'Show fewer' }))
    expect(blocks()).toHaveLength(2)
  })
  it('outlines one that is due and says what it waits for', () => {
    mount([turn('a', -5)], { state: { lifecycle: 'active', activity: 'running' } })
    expect(blocks()[0]).toHaveClass('sched-late')
    expect(blocks()[0]).toHaveTextContent('after this turn')
    expect(within(blocks()[0]).queryByRole('button', { name: 'Run now' })).toBeNull()
  })
  it.each([['Run now', '/run', 'POST'], ['Cancel this turn', '', 'DELETE']])('%s asks the collector and reads again', async (name, path, method) => {
    const m = mount([turn('t/1', 12)])
    fireEvent.click(blocks()[0].querySelector('summary')!)
    fireEvent.click(screen.getByRole('button', { name, hidden: true }))
    await waitFor(() => expect(m.changed).toHaveBeenCalledOnce())
    expect(m.fetch).toHaveBeenCalledExactlyOnceWith(`/api/sessions/s%2F1/scheduled-turns/t%2F1${path}`, expect.objectContaining({ method }))
  })
  it('edits the text and keeps an untouched time to the second', async () => {
    const one = turn('a', 12)
    const m = mount([one])
    fireEvent.click(screen.getByRole('button', { name: 'Edit', hidden: true }))
    fireEvent.change(screen.getByRole('textbox', { name: 'Scheduled message' }), { target: { value: 'Check both' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(screen.queryByRole('textbox')).toBeNull())
    expect(m.fetch).toHaveBeenCalledExactlyOnceWith('/api/sessions/s%2F1/scheduled-turns/a', expect.objectContaining({ method: 'PATCH', body: JSON.stringify({ at: one.at, text: 'Check both' }) }))
  })
  it('sends the time the operator chose', async () => {
    const m = mount([turn('a', 12)])
    fireEvent.click(screen.getByRole('button', { name: 'Edit', hidden: true }))
    fireEvent.change(screen.getByLabelText('Day'), { target: { value: '2099-03-04' } })
    fireEvent.change(screen.getByLabelText('Time'), { target: { value: '07:30' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(m.fetch).toHaveBeenCalledOnce())
    const [, init] = m.fetch.mock.calls[0] as unknown as [string, { body: string }]
    expect(JSON.parse(init.body).at).toBe(new Date(2099, 2, 4, 7, 30).getTime())
  })
  it('keeps an edit whose turn started meanwhile, and says it was not applied', () => {
    const m = mount([turn('a', 12)])
    fireEvent.click(screen.getByRole('button', { name: 'Edit', hidden: true }))
    fireEvent.change(screen.getByRole('textbox', { name: 'Scheduled message' }), { target: { value: 'My words' } })
    m.show([])
    expect(screen.getByRole('textbox', { name: 'Scheduled message' })).toHaveValue('My words')
    expect(screen.getByRole('status')).toHaveTextContent('Your edit was not applied.')
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss edit' }))
    expect(m.container).toBeEmptyDOMElement()
  })
  it('keeps the edit and says why when the collector refuses it', async () => {
    const m = mount([turn('a', 12)], { refuse: 'This turn has started or was cancelled.' })
    fireEvent.click(screen.getByRole('button', { name: 'Edit', hidden: true }))
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('This turn has started or was cancelled.')
    expect(screen.getByRole('textbox', { name: 'Scheduled message' })).toBeVisible()
    await waitFor(() => expect(m.changed).toHaveBeenCalledOnce())
  })
})
