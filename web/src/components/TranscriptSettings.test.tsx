import { fireEvent, render, screen, act } from '@testing-library/react'
import { beforeEach, expect, it } from 'vitest'
import TranscriptSettings from './TranscriptSettings'
import Transcript, { groupToolCallRuns } from './Transcript'
import type { Item } from '../generated/view'
import { TOOL_DISPLAY_KEY } from '../lib/toolDisplay'

const env = { sessionId: 's1', agent: 'Codex' }
const terminal = { id: 'terminal', kind: 'terminal', version: 1, ts: '', turn_id: 'turn', terminal_id: 'term', command: 'echo example', cwd: null, output: 'example output', exit_code: 0, signal: null } satisfies Item
const tool = { id: 'tool', kind: 'tool_call', version: 1, ts: '', turn_id: 'turn', tool_call_id: 'call', title: 'Run command', input: { command: 'echo example' }, status: 'completed' } as Item
beforeEach(() => localStorage.clear())

it('groups terminal evidence with adjacent tools, respecting turns and intervening messages', () => {
  expect(groupToolCallRuns([tool, terminal, tool])).toEqual([[tool, terminal, tool]])
  expect(groupToolCallRuns([terminal, tool])).toEqual([[terminal, tool]])
  for (const other of [{ ...terminal, turn_id: 'other' }, { ...terminal, turn_id: undefined }]) {
    expect(groupToolCallRuns([tool, other])).toEqual([[tool], [other]])
  }
  const message = { id: 'message', kind: 'message', text: 'Done', turn_id: 'turn' } as Item
  expect(groupToolCallRuns([tool, message, terminal])).toEqual([[tool], [message], [terminal]])
})

it('defaults to collapsed, saves expanded display, and restores it after remount', () => {
  const { container, unmount } = render(<><TranscriptSettings /><Transcript items={[tool, terminal]} env={env} /></>)
  expect(screen.getByRole('button', { name: '1 tool call · 1 terminal', expanded: false })).toBeInTheDocument()
  expect(container.querySelector('.terminal-output')).toBeNull()
  fireEvent.click(screen.getByRole('radio', { name: 'Expanded' }))
  expect(localStorage.getItem(TOOL_DISPLAY_KEY)).toBe('expanded')
  expect(screen.getByRole('button', { name: 'Hide tools and terminals', expanded: true })).toBeInTheDocument()
  expect(container.querySelector('details')).toHaveAttribute('open')
  expect(screen.getByText('example output')).toBeVisible()
  expect(container.querySelector('.tool-detail')).not.toBeNull()
  unmount()
  const restored = render(<Transcript items={[terminal]} env={env} />)
  expect(restored.container.querySelector('details')).toHaveAttribute('open')
})

it('preserves a manual toggle during streaming, and applies preference changes from another tab', () => {
  const { container, rerender } = render(<Transcript items={[terminal]} env={env} />)
  const details = container.querySelector('details')!
  expect(details).not.toHaveAttribute('open')
  act(() => { details.open = true; fireEvent(details, new Event('toggle')) })
  rerender(<Transcript items={[{ ...terminal, version: 2, output: 'more output' }]} env={env} />)
  expect(details).toHaveAttribute('open')
  act(() => {
    localStorage.setItem(TOOL_DISPLAY_KEY, 'expanded')
    window.dispatchEvent(new StorageEvent('storage', { key: TOOL_DISPLAY_KEY }))
  })
  act(() => {
    localStorage.removeItem(TOOL_DISPLAY_KEY)
    window.dispatchEvent(new StorageEvent('storage', { key: null }))
  })
  expect(details).not.toHaveAttribute('open')
})

it('keeps turn completion after a mixed group', () => {
  render(<Transcript items={[tool, terminal]} env={env} turnEnds={new Map([['turn', '2026-12-10T10:00:00Z']])} waiting />)
  expect(screen.getByText(/Turn complete — waiting for input/)).toBeVisible()
})
