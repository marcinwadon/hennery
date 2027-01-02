import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useClient } from '../../app-client'
import { messageOf } from '../../api/errors'
import { workApi } from '../../api/work'
import { useSessionScope } from '../../components/SessionScope'
import { Button, Input, Select } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { useResource } from '../../hooks/useResource'
import { visible } from '../../lib/text'

interface PeerSession {
  id: string
  title: string | null
  host_id: string
  agent: string
  cwd: string
  lifecycle: string
}

interface PeerGrant {
  id: string
  session_id: string
  expires_at: number
  status: 'active' | 'expired' | 'stale' | 'revoked'
}

interface PeerAccess {
  project_id: string
  binding: string
  sessions: PeerSession[]
  grants: PeerGrant[]
  sessions_truncated: boolean
  grants_truncated?: boolean
}

const duration = { 900: '15 minutes', 3600: '1 hour', 86400: '24 hours' } as const
const statusLabel = { active: 'Active', expired: 'Expired', stale: 'Scope changed', revoked: 'Revoked' } as const

export default function PeerAnswerAccess({ hat, project }: { hat: string; project: string }) {
  const [open, setOpen] = useState(false)
  return (
    <section>
      <div className="ui-group-head">
        <h2>Work answers from sessions</h2>
        <p>Let a specific session read and answer ordinary ticket questions in this project for a limited time.</p>
        <p>Send your request directly in that session. Connected apps use their own Work project permissions.</p>
        <Button small aria-expanded={open} onClick={() => setOpen(!open)}>{open ? 'Hide session access' : 'Manage session access'}</Button>
      </div>
      {open && <PeerGrants key={hat + '/' + project} hat={hat} project={project} />}
    </section>
  )
}

function PeerGrants({ hat, project }: { hat: string; project: string }) {
  const client = useClient()
  const scope = useSessionScope()
  const hatName = scope?.hats?.find((item) => item.id === hat)?.name ?? hat
  const now = useNow(30_000)
  const [lookup, setLookup] = useState('')
  const [filter, setFilter] = useState('')
  const path = workApi(hat) + '/work/decision-peers?' + new URLSearchParams({ project, ...(filter ? { session_id: filter } : {}) })
  const resource = useResource(() => client.request<PeerAccess>('GET', path), [path], true)
  const [sessionId, setSessionId] = useState('')
  const [seconds, setSeconds] = useState<keyof typeof duration>(900)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState('')
  const [notice, setNotice] = useState('')
  const mutation = useRef<AbortController | null>(null)
  useEffect(() => () => mutation.current?.abort(), [client, path])
  const access = resource.data
  const selected = access?.sessions.find((session) => session.id === sessionId)
  const current = access?.grants.find((grant) => grant.session_id === sessionId)
  const isActive = (grant: PeerGrant) => grant.status === 'active' && grant.expires_at * 1000 > now

  async function change(action: 'grant' | 'revoke', target: string, previous: string | null) {
    if (!access || mutation.current) return
    const abort = new AbortController()
    mutation.current = abort
    setBusy(true)
    setProblem('')
    setNotice('')
    try {
      const saved = await client.request<PeerAccess>('POST', path, {
        project_id: access.project_id,
        binding: access.binding,
        session_id: target,
        expected_consent_id: previous,
        action,
        ...(action === 'grant' ? { ttl_seconds: seconds } : {}),
      }, { signal: abort.signal })
      if (!abort.signal.aborted) {
        resource.set(saved)
        setNotice(action === 'grant' ? 'Answer access granted.' : 'Answer access revoked.')
      }
    } catch (error) {
      if (!abort.signal.aborted) {
        resource.set(null)
        setSessionId('')
        setProblem(messageOf(error))
      }
    } finally {
      mutation.current = null
      if (!abort.signal.aborted) setBusy(false)
    }
  }

  function grant(event: FormEvent) {
    event.preventDefault()
    if (selected) void change('grant', selected.id, current?.id ?? null)
  }
  function filterBy(id: string) {
    setNotice('')
    setSessionId('')
    if (filter === id) resource.reload()
    else {
      resource.set(null)
      setFilter(id)
    }
  }

  return (
    <div className="ui-group wk-group-pad wk-peer-access">
      {problem || resource.error ? (
        <p role="alert" className="form-error">{problem || resource.error}{' '}
          <Button small onClick={() => { setProblem(''); resource.reload() }}>Refresh session access</Button>
        </p>
      ) : !access ? <p role="status">Loading session access…</p> : (
        <>
          <p>Project <bdi>{visible(hatName)} / {visible(project)}</bdi> <code>{access.project_id}</code></p>
          {(filter || access.sessions_truncated || access.grants_truncated) && (
            <form className="wk-editor" aria-label="Find a session by ID" onSubmit={(event) => {
              event.preventDefault()
              if (lookup.trim()) filterBy(lookup.trim())
            }}>
              <Input label="Exact session ID" value={lookup} maxLength={128} disabled={busy} onChange={(event) => setLookup(event.target.value)} />
              <div className="wk-actions">
                <Button small type="submit" disabled={busy || !lookup.trim()}>Find session</Button>
                {filter && <Button small disabled={busy} onClick={() => { setLookup(''); filterBy('') }}>Show recent sessions</Button>}
              </div>
            </form>
          )}
          {access.sessions.length > 0 ? (
            <form className="wk-editor" aria-label="Grant Work answer access" onSubmit={grant}>
              <Select label="Session" value={selected?.id ?? ''} required disabled={busy} onChange={(event) => setSessionId(event.target.value)}>
                <option value="">Choose a session</option>
                {access.sessions.map((session) => <option key={session.id} value={session.id}>{session.title ? visible(session.title) : 'Untitled session'} · {session.id}</option>)}
              </Select>
              <Select label="Access duration" value={seconds} disabled={busy} onChange={(event) => setSeconds(Number(event.target.value) as keyof typeof duration)}>
                {Object.entries(duration).map(([ttl, label]) => <option key={ttl} value={ttl}>{label}</option>)}
              </Select>
              {selected && (
                <p className="wk-muted">
                  <bdi>{selected.title ? visible(selected.title) : 'Untitled session'}</bdi> · {selected.agent} · {selected.lifecycle}<br />
                  Host <code>{selected.host_id}</code> · Folder <code>{visible(selected.cwd)}</code><br />
                  Session <code>{selected.id}</code> may answer in <bdi>{visible(project)}</bdi> for {duration[seconds]}. Replies are attributed to this session.
                </p>
              )}
              <div className="wk-actions"><Button type="submit" variant="primary" disabled={!selected || busy}>{current && isActive(current) ? 'Replace answer access' : 'Grant answer access'}</Button></div>
            </form>
          ) : <p className="wk-muted">{filter ? 'No eligible session matches this ID.' : 'No eligible sessions in this hat.'}</p>}
          {(access.sessions_truncated || access.grants_truncated) && <p className="wk-muted">Showing recent sessions and grants. Use an exact session ID to find older entries.</p>}
          {access.grants.length > 0 && (
            <ul className="wk-plain" aria-label="Session answer grants">
              {access.grants.map((item) => {
                const title = access.sessions.find((session) => session.id === item.session_id)?.title
                const expiry = new Date(item.expires_at * 1000)
                const status = item.status === 'active' && !isActive(item) ? 'expired' : item.status
                return <li key={item.id}>
                  <div className="wk-peer-grant">
                    <span><bdi>{title ? visible(title) : 'Session'}</bdi> <code>{item.session_id}</code><br />
                      {statusLabel[status]} · expiry <time dateTime={expiry.toISOString()}>{expiry.toLocaleString()}</time></span>
                    {status === 'active' && <Button small variant="danger" disabled={busy} aria-label={'Revoke answer access for ' + item.session_id}
                      onClick={() => void change('revoke', item.session_id, item.id)}>Revoke</Button>}
                  </div>
                </li>
              })}
            </ul>
          )}
          {notice && <p role="status">{notice}</p>}
        </>
      )}
    </div>
  )
}
