import { describe, expect, it } from 'vitest'
import { json, routed } from '../test-stream'
import { cancel, close, deleteSession, park, prompt, resume, setConfig } from './turns'

describe('turn routes', () => {
  it('keeps an optional request key on the prompt receipt request', async () => {
    const t = routed(() => json({ queue_id: 'q1' }, 202))
    await prompt(t.client, 's1', [{ type: 'text', text: 'queued once' }], 'submit-one')
    expect(JSON.parse(String(t.fetch.mock.calls[0][1]?.body))).toEqual({ content: [{ type: 'text', text: 'queued once' }], request_key: 'submit-one' })
  })
  it('posts the prompt, cancel, config and resume of a session, its id encoded', async () => {
    const t = routed(() => json({ turn_id: 't1' }, 202))
    await prompt(t.client, 'a/b?c', [{ type: 'text', text: 'hi' }])
    await cancel(t.client, 'a/b?c')
    await setConfig(t.client, 'a/b?c', 'model', 'fast')
    await resume(t.client, 'a/b?c')
    const bodies = t.fetch.mock.calls.map((call) => (call[1]?.body === undefined ? undefined : JSON.parse(String(call[1].body))))
    expect(t.calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      'POST /api/sessions/a%2Fb%3Fc/prompt',
      'POST /api/sessions/a%2Fb%3Fc/cancel',
      'POST /api/sessions/a%2Fb%3Fc/config',
      'POST /api/sessions/a%2Fb%3Fc/resume',
    ])
    expect(bodies).toEqual([{ content: [{ type: 'text', text: 'hi' }] }, undefined, { config_id: 'model', value: 'fast' }, undefined])
  })

  it.each(['v1', 'v2', 'v2-v1'] as const)('resumes the same encoded session with explicit protocol %s', async protocol => {
    const t = routed(() => json({ session_id: 'a/b?c', lifecycle: 'active' }, 202))
    await resume(t.client, 'a/b?c', protocol)
    expect(t.calls.map(c => `${c.method} ${c.path}`)).toEqual(['POST /api/sessions/a%2Fb%3Fc/resume'])
    expect(JSON.parse(String(t.fetch.mock.calls[0][1]?.body))).toEqual({ protocol })
  })

  it('parks, closes and deletes a session, its id encoded', async () => {
    const t = routed(() => json({ session_id: 'a/b?c', lifecycle: 'parked' }, 202))
    await park(t.client, 'a/b?c')
    await close(t.client, 'a/b?c')
    await deleteSession(t.client, 'a/b?c')
    expect(t.calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      'POST /api/sessions/a%2Fb%3Fc/park',
      'POST /api/sessions/a%2Fb%3Fc/close',
      'DELETE /api/sessions/a%2Fb%3Fc',
    ])
  })
})
