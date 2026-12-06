import { fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Item } from '../generated/view'
import Transcript, { groupToolCallRuns } from './Transcript'
import type { ItemEnv } from './items/types'

const env: ItemEnv = { sessionId: 's1', agent: 'Claude' }
const TS = '2026-10-02T10:00:00.000Z'

function tool(id: string, turnId: string | undefined, title = id): Item {
  return { id, version: 1, ts: TS, turn_id: turnId, kind: 'tool_call', tool_call_id: id, title, status: 'completed' } as Item
}
function message(id: string, turnId: string | undefined, text = id): Item {
  return { id, version: 1, ts: TS, turn_id: turnId, kind: 'message', text } as Item
}

describe('groupToolCallRuns', () => {
  it('folds adjacent tool calls that share a turn_id into one run', () => {
    const items = [tool('a', 't1'), tool('b', 't1'), tool('c', 't1')]
    expect(groupToolCallRuns(items)).toEqual([items])
  })

  it('keeps tool calls in different turns apart', () => {
    const items = [tool('a', 't1'), tool('b', 't2')]
    expect(groupToolCallRuns(items)).toEqual([[items[0]], [items[1]]])
  })

  it('breaks a run when another kind of item sits between two tool calls', () => {
    const items = [tool('a', 't1'), message('m', 't1'), tool('b', 't1')]
    expect(groupToolCallRuns(items)).toEqual([[items[0]], [items[1]], [items[2]]])
  })

  it('never joins a run across a missing turn_id', () => {
    const items = [tool('a', undefined), tool('b', undefined)]
    expect(groupToolCallRuns(items)).toEqual([[items[0]], [items[1]]])
  })

  it('leaves a lone tool call its own group of one', () => {
    const items = [message('m', 't1'), tool('a', 't1'), message('n', 't1')]
    expect(groupToolCallRuns(items)).toEqual([[items[0]], [items[1]], [items[2]]])
  })
})

describe('Transcript tool-call accordion', () => {
  let quiet: ReturnType<typeof vi.spyOn>
  beforeEach(() => {
    quiet = vi.spyOn(console, 'error').mockImplementation(() => {})
  })
  afterEach(() => quiet.mockRestore())

  it('collapses a run of five adjacent same-turn tool calls behind one summary, in order', async () => {
    const user = userEvent.setup()
    const items = Array.from({ length: 5 }, (_, i) => tool(`t${i}`, 'turn-1', `Tool ${i}`))
    const { container } = render(<Transcript items={items} env={env} />)
    expect(screen.getByRole('button', { name: '5 tool calls', expanded: false })).toBeInTheDocument()
    for (const i of [0, 1, 2, 3, 4]) expect(screen.queryByText(`Tool ${i}`)).not.toBeInTheDocument()
    expect(container.querySelectorAll('.tool-line')).toHaveLength(1)

    await user.click(screen.getByRole('button', { name: '5 tool calls' }))
    expect(screen.getByRole('button', { name: 'Hide tool calls', expanded: true })).toBeInTheDocument()
    const names = Array.from(container.querySelectorAll('.tool-name')).map((n) => n.textContent)
    expect(names).toEqual(['Hide tool calls', 'Tool 0', 'Tool 1', 'Tool 2', 'Tool 3', 'Tool 4'])

    await user.click(screen.getByRole('button', { name: 'Hide tool calls' }))
    expect(screen.getByRole('button', { name: '5 tool calls', expanded: false })).toBeInTheDocument()
  })

  it('does not wrap a single tool call in an accordion', () => {
    const { container } = render(<Transcript items={[tool('solo', 'turn-1', 'Solo tool')]} env={env} />)
    expect(container.querySelectorAll('.tool-name')).toHaveLength(1)
    expect(container.querySelector('.tool-group')).toBeNull()
    expect(screen.getByText('Solo tool')).toBeInTheDocument()
  })

  it('keeps ordinary messages and a question needing a decision outside any accordion, in order', () => {
    const items: Item[] = [
      message('before', 't1', 'Hello'),
      tool('a', 't1', 'Tool A'),
      tool('b', 't1', 'Tool B'),
      {
        id: 'q', version: 1, ts: TS, turn_id: 't1', kind: 'question',
        pending_id: 'p/1', question_kind: 'permission',
        request: { type: 'permission', title: 'Proceed?', options: [{ option_id: 'a', name: 'Allow', option_kind: 'allow_once' }] },
        answerable: true, state: 'open', answered: false,
      } as Item,
      message('after', 't1', 'Done'),
    ]
    const { container } = render(<Transcript items={items} env={env} />)
    expect(screen.getByText('Proceed?')).toBeInTheDocument()
    const toggle = screen.getByRole('button', { name: '2 tool calls', expanded: false })
    const markers = [screen.getByText('Hello'), toggle, screen.getByText('Proceed?'), screen.getByText('Done')]
    expect(markers.every((el) => container.contains(el))).toBe(true)
    // DOM order check: each marker must precede the next one in document order.
    for (let i = 0; i + 1 < markers.length; i++) {
      expect(markers[i].compareDocumentPosition(markers[i + 1]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    }
  })

  it('places the turn-complete divider after the whole run, not inside it', () => {
    const items = [tool('a', 't1', 'A'), tool('b', 't1', 'B')]
    render(<Transcript items={items} env={env} turnEnds={new Map([['t1', TS]])} waiting />)
    expect(screen.getByText(/Turn complete — waiting for input/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '2 tool calls' })).toBeInTheDocument()
  })

  it('a grouped call keeps its own fabrication banner when it fails to render', () => {
    const broken = { id: 'bad', version: 1, ts: TS, turn_id: 't1', kind: 'tool_call', tool_call_id: 'x', title: { not: 'text' }, fabricated: 'made up' } as unknown as Item
    const items = [tool('a', 't1', 'A'), broken]
    render(<Transcript items={items} env={env} />)
    fireEvent.click(screen.getByRole('button', { name: '2 tool calls' }))
    expect(screen.getByText('A')).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Possible fabricated tool call')
  })
})
