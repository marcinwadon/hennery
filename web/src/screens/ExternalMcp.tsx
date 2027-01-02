// Connected apps (Settings): the address an MCP client connects to, and the
// apps with access, each with what it can do, where, and until when. The
// consent itself is the Consent screen.
import { Fragment, useEffect, useRef, useState } from 'react'
import { useClient } from '../app-client'
import { messageOf } from '../api/errors'
import { hats as listHats, hosts as listHosts } from '../api/manage'
import { Icon } from '../components/ui'
import { useResource } from '../hooks/useResource'
import { visible } from '../lib/text'
import { Group, Outcome, SettingsPage } from './settings/shared'
import '../styles/connections.css'

interface GrantScope { hat_ids: string[]; all_hats: boolean; roots: { host_id: string; root: string }[]; all_hosts: boolean }
interface Grant {
  client_id: string; label: string; hat_id: string | null; scope?: GrantScope; roots: { host_id: string; root: string }[]
  read_metadata: boolean; existing_sessions: boolean; expires_at: number | null; never_expires?: boolean; revoked: boolean
  read_transcript?: boolean; read_events?: boolean; control_sessions?: boolean; session_capacity?: number
}

/** What a grant lets the app do, in one sentence. */
export function grantCan(g: Grant): string {
  const verbs = [g.read_metadata ? 'See' : 'Discover', ...(g.read_transcript ? ['read'] : []), ...(g.control_sessions ? ['control'] : [])]
  const list = verbs.length === 1 ? verbs[0] : `${verbs.slice(0, -1).join(', ')} and ${verbs[verbs.length - 1]}`
  const what = g.existing_sessions ? 'all sessions' : 'sessions it started'
  const cap = g.control_sessions ? `, up to ${g.session_capacity ?? 32} at once` : ''
  return `${list} ${what}${cap}.${g.read_events ? ' Gets session events.' : ''}`
}

/** When a grant ends: "Never, until revoked" for one with no end date; with
 *  the hour when it is today or tomorrow by the local calendar ("Today at
 *  11:00"); "In 3 days" within the week; else the date. */
export function grantEnds(g: Pick<Grant, 'expires_at' | 'never_expires'>, now = Date.now()): string {
  // No end date comes as `never_expires` with a `null` date.
  if (g.never_expires || g.expires_at === null) return 'Never, until revoked'
  const at = g.expires_at * 1000
  if (at <= now) return 'Ended'
  // Calendar days apart, not 24-hour spans: an end at 11:00 seen at 9:00 is today.
  const midnight = (ms: number) => { const d = new Date(ms); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() }
  const days = Math.round((midnight(at) - midnight(now)) / 86_400_000)
  const hour = new Date(at).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
  if (days === 0) return `Today at ${hour}`
  if (days === 1) return `Tomorrow at ${hour}`
  if (days < 7) return `In ${days} days`
  return new Date(at).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' })
}

export default function ExternalMcp() {
  const client = useClient()
  const [endpoint, setEndpoint] = useState('')
  const [endpointError, setEndpointError] = useState('')
  const [copyStatus, setCopyStatus] = useState('')
  useEffect(() => {
    const abort = new AbortController()
    setEndpoint(''); setEndpointError(''); setCopyStatus('')
    void client.request<{ public_url: string }>('GET', '/api/settings', undefined, { signal: abort.signal }).then(settings => {
      if (!abort.signal.aborted) setEndpoint(new URL('/mcp/external/hennery', settings.public_url).href)
    }).catch(err => { if (!abort.signal.aborted) setEndpointError(messageOf(err)) })
    return () => abort.abort()
  }, [client])
  const hatList = useResource(() => listHats(client), [])
  const hostList = useResource(() => listHosts(client), [])
  const [grants, setGrants] = useState<Grant[]>([])
  const [loaded, setLoaded] = useState(false)
  const [after, setAfter] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const mutation = useRef<AbortController | null>(null)
  const locked = useRef<number | null>(null)
  const generation = useRef(0)
  useEffect(() => {
    const epoch = ++generation.current
    const abort = new AbortController()
    locked.current = null
    setBusy(false); setGrants([]); setLoaded(false); setAfter(null); setError('')
    void client.request<Grant[]>('GET', '/api/external-clients', undefined, { signal: abort.signal })
      .then(rows => { if (!abort.signal.aborted && epoch === generation.current) { setGrants(rows); setLoaded(true); setAfter(rows.length === 100 ? rows.at(-1)!.client_id : null) } })
      .catch(err => { if (!abort.signal.aborted && epoch === generation.current) setError(messageOf(err)) })
    return () => { abort.abort(); mutation.current?.abort(); generation.current++ }
  }, [client])

  const revoke = async (id: string) => {
    if (locked.current !== null) return
    locked.current = generation.current; setBusy(true); setError('')
    const epoch = generation.current
    const controller = new AbortController(); mutation.current = controller
    try {
      await client.request('DELETE', '/api/external-clients/' + encodeURIComponent(id), undefined, { signal: controller.signal })
      if (!controller.signal.aborted && epoch === generation.current) setGrants(rows => rows.map(g => g.client_id === id ? { ...g, revoked: true } : g))
    } catch (err) { if (!controller.signal.aborted && epoch === generation.current) setError(messageOf(err)) }
    finally { if (locked.current === epoch) locked.current = null; if (!controller.signal.aborted && epoch === generation.current) setBusy(false) }
  }
  const more = async () => {
    if (locked.current !== null || !after) return
    const epoch = generation.current; locked.current = epoch; setBusy(true); setError('')
    const controller = new AbortController(); mutation.current = controller
    try {
      const rows = await client.request<Grant[]>('GET', '/api/external-clients?after=' + encodeURIComponent(after), undefined, { signal: controller.signal })
      if (!controller.signal.aborted && epoch === generation.current) {
        setGrants(old => [...old, ...rows.filter(r => !old.some(g => g.client_id === r.client_id))])
        setAfter(rows.length === 100 ? rows.at(-1)!.client_id : null)
      }
    } catch (err) { if (!controller.signal.aborted && epoch === generation.current) setError(messageOf(err)) }
    finally { if (locked.current === epoch) locked.current = null; if (!controller.signal.aborted && epoch === generation.current) setBusy(false) }
  }
  const copy = () => {
    void Promise.resolve().then(() => navigator.clipboard.writeText(endpoint)).then(() => setCopyStatus('Address copied.'), () => setCopyStatus('Copy unavailable. Select the address above to copy it.'))
  }
  const hatName = (hatId: string) => hatList.data?.find(h => h.id === hatId)?.name ?? hatId
  const hostName = (hostId: string) => hostList.data?.find(h => h.host_id === hostId)?.name ?? hostId
  // "Every hat and host, also new ones"; "Private, on studio, in /home/dev/notes".
  const where = (g: Grant) => {
    const hatIds = g.scope?.hat_ids ?? (g.hat_id ? [g.hat_id] : [])
    if (g.scope?.all_hats && g.scope.all_hosts) return <span>Every hat and host, also new ones</span>
    const hats = g.scope?.all_hats ? <span>Every hat, also new ones</span> : hatIds.length === 0 ? <span>No hat</span> : <span>{hatIds.map((hid, i) => <Fragment key={hid}>{i > 0 && ', '}<bdi>{visible(hatName(hid))}</bdi></Fragment>)}</span>
    return <>
      {hats}
      {g.scope?.all_hosts
        ? <><br /><span>All workspaces on all current and future hosts.</span></>
        : g.roots.map(r => <Fragment key={r.host_id + r.root}>, on <bdi>{visible(hostName(r.host_id))}</bdi>, in <code>{visible(r.root)}</code></Fragment>)}
    </>
  }
  return <SettingsPage title="Connected apps" lead="Apps outside Hennery that can see or run your sessions. The tools your agents use are under MCP servers." className="apps-page">
    <Outcome error={error || null} />
    <Group title="Connect an app" hint="Paste this address into Claude, ChatGPT or another MCP client. You choose its access when it asks.">
      <div className="ui-row ui-row-stack">
        <div className="cmd"><input aria-label="Server address" readOnly value={endpoint} onFocus={e => e.currentTarget.select()} /><button type="button" className="btn btn-secondary btn-sm" aria-label="Copy server address" disabled={!endpoint} onClick={copy}><Icon name="clipboard-document" size={14} />Copy</button></div>
        {copyStatus && <p role="status" className="ns-note">{copyStatus}</p>}
        {endpointError && <p role="alert" className="sp-outcome form-error">Could not load the server address: {endpointError}</p>}
      </div>
    </Group>
    <Group title="Apps with access" foot={after ? <button type="button" className="btn btn-secondary btn-sm" disabled={busy} onClick={() => void more()}>Load more clients</button> : undefined}>
      {loaded && grants.length === 0 && <p className="sp-empty">No app has access.</p>}
      {grants.length > 0 && <ul className="hlist hlist-plain" aria-label="Client grants">{grants.map(g => <li key={g.client_id} className={`arow${g.revoked ? ' ui-row-off' : ''}`} aria-labelledby={`grant-${g.client_id}`}>
        <div className="hr-id">
          <h2 id={`grant-${g.client_id}`}><bdi>{visible(g.label)}</bdi></h2>
          {!g.revoked && <dl className="facts">
            <dt>Can</dt><dd>{grantCan(g)}</dd>
            <dt>Where</dt><dd>{where(g)}</dd>
            <dt>Ends</dt><dd>{grantEnds(g)}</dd>
          </dl>}
          {!g.revoked && <WorkAccess grant={g} hatName={hatName} />}
        </div>
        <div className="ar-end">
          {g.revoked ? <span className="ui-status ui-status-idle">Revoked</span> : <>
            {g.never_expires && <span className="ui-status ui-status-warn">No end date</span>}
            {g.control_sessions && <span className="ui-status ui-status-warn">High impact</span>}
            <button type="button" className="btn btn-danger btn-sm" disabled={busy} aria-label={`Revoke access to ${visible(g.label)}`} onClick={() => void revoke(g.client_id)}>Revoke</button>
          </>}
        </div>
      </li>)}</ul>}
    </Group>
  </SettingsPage>
}

const permissions = [
  ['intake', 'paused intake', 'Create and import paused tickets, dependencies and manual gates.'],
  ['edit', 'next-step edits', 'Change only the next step on paused tickets with no attempts or manual gate.'],
  ['events', 'change feed', 'Follow ticket, attempt, readiness and proposal changes by polling.'],
  ['answer', 'ordinary Work answers', 'Read and answer ordinary ticket questions. Replies are attributed to this app.'],
  ['run', 'manual Work runs', 'Start one selected eligible ticket with the project’s existing runner settings. Requests are attributed to this app.'],
] as const
type Permission = typeof permissions[number][0]

interface ProjectAccess {
  project_id: string
  project: string
  hat_id: string
  binding: string
  revision: number
  consent_id: string | null
  permissions?: Partial<Record<Permission, string>>
}

function WorkAccess({ grant, hatName }: { grant: Grant; hatName: (id: string) => string }) {
  const client = useClient()
  const [rows, setRows] = useState<ProjectAccess[]>()
  const [problem, setProblem] = useState('')
  const [busy, setBusy] = useState(false)
  const path = '/api/external-clients/' + encodeURIComponent(grant.client_id) + '/work'
  async function load(row?: ProjectAccess, capability?: Permission) {
    setBusy(true)
    setProblem('')
    try {
      const body = row && { project_id: row.project_id, binding: row.binding, revision: row.revision, consent_id: row.consent_id, allow: capability ? !row.permissions?.[capability] : !row.consent_id, ...(capability && { capability }) }
      setRows(await client.request<ProjectAccess[]>(row ? 'POST' : 'GET', path, body))
    } catch (e) {
      setRows(undefined)
      setProblem(messageOf(e))
    } finally { setBusy(false) }
  }
  return <div className="work-access">
    <button type="button" className="btn btn-link btn-sm" aria-expanded={!!rows} disabled={busy}
      onClick={() => rows ? setRows(undefined) : void load()}>Work projects</button>
    {problem && <p role="alert" className="form-error">{problem}</p>}
    {rows && <>
      <p>Connection <bdi>{grant.client_id}</bdi></p>
      <p>Allow <bdi>{visible(grant.label)}</bdi> to read current and future ticket summaries, criteria, evidence, attempt metadata and proposal states in each selected project until this connection ends or you revoke access. This adds no session or write permissions.</p>
      {!rows.length && <p>No available projects.</p>}
      {rows.map(row => <div key={row.project_id} className="work-access-row">
        <bdi>{visible(hatName(row.hat_id))} / {visible(row.project)}</bdi>
        <small>{row.project_id}</small>
        <span>{row.consent_id ? Object.keys(row.permissions ?? {}).length ? 'Read with permissions' : 'Read only' : 'No access'}</span>
        <button type="button" className="btn btn-secondary btn-sm" disabled={busy} onClick={() => void load(row)}>
          {row.consent_id ? 'Remove access' : 'Allow read access'}
        </button>
        {row.consent_id && <div className="work-permissions">
          <p>Each permission applies to this project. Manual starts, GO approval and runner changes require their own authorization. Removing read access removes every permission for this project.</p>
          {permissions.map(([key, label, explanation]) => <div key={key}>
            <span>{explanation}</span>
            <button type="button" className="btn btn-secondary btn-sm" disabled={busy} onClick={() => void load(row, key)}>
              {row.permissions?.[key] ? 'Remove' : 'Allow'} {label}
            </button>
          </div>)}
        </div>}
      </div>)}
    </>}
  </div>
}
