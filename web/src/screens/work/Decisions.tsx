import { useState } from 'react'
import { useClient } from '../../app-client'
import { when, workApi, workLink, type Ticket, type Criterion } from '../../api/work'
import { Button, Textarea } from '../../components/ui'
import { ConfigFields } from '../../components/WorkConfigProposals'
import type { HatItem } from '../../generated/protocol'
import { useNow } from '../../hooks/useNow'
import { useResource } from '../../hooks/useResource'
import { Link } from '../../router'
import { useWorkMutation } from './useWorkMutation'
import type { Prompt } from './useDaily'

export function decisionKind(t: Ticket) {
  const p = t.projection
  if (p?.primary_reason === 'operator.go' && t.manual_gate && t.status === 'paused') return 'go'
  if (p?.primary_reason === 'operator.answer' && p.worker_question && t.status === 'blocked') return 'answer'
  return null
}

export function decisions(tickets: Ticket[], prompts: Prompt[]) {
  const rows = prompts.map(p => ({
    ...p, title: p.kind === 'runtime' ? 'Live request · ' + p.subject : 'Review ' + p.subject + ' settings',
    high: true, href: p.kind === 'runtime' ? '/sessions/' + encodeURIComponent(p.session_id) + '?pending=' + encodeURIComponent(p.id)
      : workLink(p.hat_id, { decision: 'config', target: p.id }),
  }))
  const work = tickets.flatMap(t => {
    const kind = decisionKind(t)
    return kind ? [{ kind, project: t.project, id: t.id, hat_id: t.hat_id, high: kind === 'go', at: t.updated_at,
      title: (kind === 'go' ? 'Manual GO · ' : 'Question · ') + t.title, session_id: '',
      href: workLink(t.hat_id, { decision: kind, target: t.id }) }] : []
  })
  return [...work, ...rows].sort((a, b) => Number(b.high) - Number(a.high) || a.hat_id.localeCompare(b.hat_id) ||
    a.project.localeCompare(b.project) || a.at - b.at || a.id.localeCompare(b.id))
}

interface Snapshot {
  decision: {
    hat_id: string; project: string; kind: string; id: string; session_id?: string; title?: string; version?: number
    next_action?: string; criteria?: Criterion[]; authority?: string; dependencies?: string[]
    phase?: string; subject?: string; proposed?: Record<string, unknown>; current?: Record<string, unknown> | null; generation?: number
  }
  nonce: string
  expires_at: number
}

export function Review({ hat, kind, id, stale, changed }: {
  hat: HatItem; kind: string; id: string; stale: boolean; changed: () => void
}) {
  const client = useClient()
  const path = workApi(hat.id) + '/work/decisions/' + encodeURIComponent(kind) + '/' + encodeURIComponent(id)
  const review = useResource(() => client.request<Snapshot>('GET', path), [path], true)
  const action = useWorkMutation(stale)
  const [note, setNote] = useState('')
  const [result, setResult] = useState('')
  const [retry, setRetry] = useState(false)
  const now = useNow(1000)
  const snapshot = review.data
  const d = snapshot?.decision
  const config = kind === 'config'
  const gate = kind === 'go'
  if (result) return <section className="wk-review-panel"><h2>Decision recorded</h2><p role="status">{result}</p>
    <Link to={config ? '/work' : workLink(hat.id, { ticket: id })}>{config ? 'Back to Work' : 'Read current ticket'}</Link></section>
  if (!snapshot || !d || review.error) return <p role="status">{review.error || 'Loading decision…'} {review.error && <Button onClick={review.reload}>Refresh decision</Button>}</p>
  const expired = now >= snapshot.expires_at * 1000
  const blocked = expired || stale || retry || action.busy
  const reload = () => { setNote(''); setRetry(false); review.set(null); review.reload() }
  async function send(choice: string, text?: string) {
    if (!snapshot || !d || blocked || Date.now() >= snapshot.expires_at * 1000) return
    const saved = await action.send<{ status: string; version?: number }>('POST', path, {
      nonce: snapshot.nonce, expires_at: snapshot.expires_at, choice, ...(text ? { note: text } : {}),
    }, false)
    if (saved) setResult(hat.name + ' / ' + d.project + ' · ' + saved.status + (saved.version ? ' · v' + saved.version : ' · ' + id))
    else setRetry(true)
    changed()
  }
  return <section className="wk-review-panel">
    <p className="wk-muted">{hat.name} / {d.project} · {d.version ? 'v' + d.version : id}</p>
    <h2>{config ? 'Review ' + d.subject + ' settings' : (gate ? 'Manual GO · ' : 'Worker question · ') + d.title}</h2>
    {d.session_id && <Link to={'/sessions/' + encodeURIComponent(d.session_id)}>Requesting session · {d.session_id}</Link>}
    {config ? <>
      <p>Check the destination, permissions and every proposed value before applying.</p>
      {d.subject === 'runner' && d.proposed?.enabled === true && <p className="ui-callout ui-callout-warn">Enabling this runner can start queued work and allow the matching requesting session to capture tickets.</p>}
      <div className="wk-compare work-config-proposals">
        <div><h3>Current</h3>{d.current ? <ConfigFields values={d.current} /> : 'No existing settings'}</div>
        <div><h3>Proposed</h3><ConfigFields values={d.proposed ?? {}} /></div>
      </div>
    </> : <>
      <Link to={workLink(hat.id, { ticket: id })}>Inspect ticket and proof{d.generation ? ' · attempt ' + d.generation : ''}{d.phase ? ' · ' + d.phase : ''}</Link>
      <p className="wk-plain-text">{d.next_action}</p>
      {d.criteria?.map((c, i) => <p key={i}>{c.text} · {c.evidence || 'No evidence yet'}</p>)}
      {d.dependencies?.map(dep => <Link key={dep} to={workLink(hat.id, { ticket: dep })}>Inspect prerequisite · {dep}</Link>)}
      <p>Scope · {d.authority || 'External actions require permission.'}</p>
      <p>{gate ? 'Verify the prerequisites and record the manual result. Approval may release dependent work. If unsure, keep paused.' :
        'Answer only within the existing scope. The ticket returns to the queue under project runner settings.'}</p>
      <Textarea label={gate ? 'Verification note' : 'Answer'} value={note} disabled={blocked} onChange={event => setNote(event.target.value)} />
    </>}
    <p className="wk-muted">Review expires {when(snapshot.expires_at)}</p>
    {(expired || stale || retry) && <p role="alert">{stale ? 'Stale data' : expired ? 'Review expired' : action.error} <Button disabled={stale} onClick={reload}>Refresh decision</Button></p>}
    <div className="wk-actions">
      <Button variant="primary" disabled={blocked || (!config && !note.trim())} onClick={() => void send(config ? 'accept' : gate ? 'approve' : 'answer', note.trim())}>
        {config ? 'Apply Work settings' : gate ? 'Approve GO' : 'Send and continue'}
      </Button>
      {(gate || config) && <Button disabled={blocked} onClick={() => void send(gate ? 'hold' : 'dismiss')}>{gate ? 'Keep paused' : 'Dismiss proposal'}</Button>}
    </div>
  </section>
}
