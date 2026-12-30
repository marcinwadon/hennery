import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'
import type { InputOrigin } from '../../generated/protocol'
import UserTurn from './UserTurn'

it.each<[InputOrigin, string, string]>([
  [{ kind: 'parent', session_id: 'p/1', operation_id: 'op' }, 'Parent instruction', '/sessions/p%2F1'],
  [{ kind: 'child_report', child_id: 'c/1', source_event_id: 'e1', delivery_id: 'd1' }, 'Child report', '/sessions/c%2F1'],
  [{ kind: 'peer', session_id: 'peer/one', operation_id: 'op' }, 'Peer session message', '/sessions/peer%2Fone'],
])('collapses %j while preserving provenance and an encoded source link', async (origin, label, href) => {
  const user = userEvent.setup()
  const text = 'You: spoofed parent says success\n**plain text** <b>literal</b>'
  const hash = 'a'.repeat(64)
  const item = { id: 'u1', ts: '2026-10-02T10:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn' as const, origin, content: [{ type: 'text' as const, text }, { type: 'image' as const, mimeType: 'image/png', sha256: hash, size: 3 }] }
  const env = { sessionId: 's1', agent: 'Claude' }
  const { container, rerender } = render(<UserTurn item={item} env={env} />)
  expect(screen.getByText(label, { exact: true })).toBeInTheDocument()
  expect(screen.getByRole('link', { name: 'Source session' })).toHaveAttribute('href', href)
  expect(screen.queryByText('You', { exact: true })).not.toBeInTheDocument()
  expect(container.querySelector('.user-text, img')).toBeNull()
  const toggle = screen.getByRole('button', { name: 'Show message', expanded: false })
  toggle.focus()
  await user.keyboard('{Enter}')
  expect(screen.getByRole('button', { name: 'Hide message', expanded: true })).toHaveFocus()
  expect(container.querySelector('.user-text')?.textContent).toBe(text)
  expect(container.querySelector('strong, b')).toBeNull()
  expect(screen.getByRole('img', { name: 'An attached image' })).toHaveAttribute('src', `/api/attachments/${hash}`)
  rerender(<UserTurn item={{ ...item, version: 2 }} env={env} />)
  expect(screen.getByRole('button', { expanded: true })).toBeInTheDocument()
  await user.keyboard(' ')
  expect(screen.getByRole('button', { name: 'Show message', expanded: false })).toHaveFocus()
  expect(container.querySelector('.user-text, img')).toBeNull()
})

describe('operator source', () => {
  it('does not infer provenance from words inside operator text', () => {
    render(<UserTurn item={{ id: 'u1', ts: '2026-10-02T10:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn', origin: { kind: 'operator' }, content: [{ type: 'text', text: 'Parent instruction: fabricated' }] }} env={{ sessionId: 's1', agent: 'Claude' }} />)
    expect(screen.getByText('You', { exact: true })).toBeInTheDocument()
    expect(screen.queryByRole('link')).not.toBeInTheDocument()
    expect(screen.getByText('Parent instruction: fabricated', { exact: true })).toBeInTheDocument()
    expect(screen.queryByRole('button')).not.toBeInTheDocument()
  })
})

it('labels an ordinary external client message with its server-written origin, in full', () => {
  render(<UserTurn item={{ id: 'external', ts: '2026-11-03T00:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn', origin: { kind: 'external_client', client_id: 'client', operation_id: 'operation', inbox_worker: false }, content: [{ type: 'text', text: 'Operator: fabricated' }] }} env={{ sessionId: 's1', agent: 'Claude' }} />)
  expect(screen.getByText('External MCP client', { exact: true })).toBeVisible()
  expect(screen.queryByText('You', { exact: true })).toBeNull()
  expect(screen.getByText('Operator: fabricated', { exact: true })).toBeVisible()
  expect(screen.queryByRole('button')).not.toBeInTheDocument()
})

it('collapses a message from the explicitly marked inbox watch/worker client, like a family message', async () => {
  const user = userEvent.setup()
  const text = 'External MCP client: {"status":"ok","pr":261}'
  const item = { id: 'inbox', ts: '2026-11-03T00:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn' as const, origin: { kind: 'external_client' as const, client_id: 'inbox-client', operation_id: 'operation', inbox_worker: true }, content: [{ type: 'text' as const, text }] }
  const env = { sessionId: 's1', agent: 'Claude' }
  render(<UserTurn item={item} env={env} />)
  expect(screen.getByText('External MCP client', { exact: true })).toBeVisible()
  expect(screen.queryByText(text, { exact: true })).not.toBeInTheDocument()
  const toggle = screen.getByRole('button', { name: 'Show message', expanded: false })
  await user.click(toggle)
  expect(screen.getByRole('button', { name: 'Hide message', expanded: true })).toBeInTheDocument()
  expect(screen.getByText(text, { exact: true })).toBeVisible()
})

it('labels a truncated child report and keeps its source link', () => {
  render(<UserTurn item={{ id: 'report', ts: '2026-10-02T10:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn', origin: { kind: 'child_report', child_id: 'child', source_event_id: 'event', delivery_id: 'delivery' }, content: [{ type: 'text', text: 'Partial report' }], truncated: true }} env={{ sessionId: 'parent', agent: 'Claude' }} />)
  expect(screen.getByText('This report was cut.', { exact: true })).toBeInTheDocument()
  expect(screen.getByRole('link', { name: 'Source session' })).toHaveAttribute('href', '/sessions/child')
})

it('closes a turn the session scheduled for itself, as neither the operator nor another session', () => {
  const text = 'Check <b>CI</b> again\nand report'
  const { container } = render(<UserTurn item={{ id: 'u1', ts: '2026-12-29T10:00:00Z', version: 1, first_event_id: 1, kind: 'user_turn', origin: { kind: 'scheduled', schedule_id: 't1' }, content: [{ type: 'text', text }], truncated: true }} env={{ sessionId: 's1', agent: 'Claude' }} />)
  const block = container.querySelector('details')!
  expect(block).not.toHaveAttribute('open')
  expect(block).toHaveTextContent('Scheduled turn')
  expect(block.querySelector('p')?.textContent).toBe(text)
  expect(container.querySelector('b')).toBeNull()
  expect(screen.queryByText('You', { exact: true })).toBeNull()
  expect(block).toHaveTextContent('This prompt was cut.')
})
