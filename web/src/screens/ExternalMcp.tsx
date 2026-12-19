import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useClient } from '../app-client'
import { messageOf } from '../api/errors'
import { Link, useLocation } from '../router'

interface ScopeOption { id: string; name: string }
interface Pending {
  request: { request_id: string; client_id: string; client_name: string; redirect_uri: string; scope: string; resource: string; expires_at: number }
  hats: ScopeOption[]
  hosts: ScopeOption[]
}
interface GrantScope { hat_ids: string[]; all_hats: boolean; roots: { host_id: string; root: string }[]; all_hosts: boolean }
type Selection = 'selected' | 'current' | 'future'
interface Grant {
  client_id: string; label: string; hat_id: string | null; scope?: GrantScope; roots: { host_id: string; root: string }[]
  read_metadata: boolean; existing_sessions: boolean; expires_at: number; revoked: boolean
  read_transcript?: boolean; control_sessions?: boolean; session_capacity?: number
}
function callbackHost(uri: string): string { try { return new URL(uri).host } catch { return 'Invalid callback' } }

export default function ExternalMcp({ consent = false }: { consent?: boolean }) {
  const client = useClient()
  const { search } = useLocation()
  const requestId = new URLSearchParams(search).get('request') ?? ''
  const [endpoint, setEndpoint] = useState('')
  const [endpointError, setEndpointError] = useState('')
  const [copyStatus, setCopyStatus] = useState('')
  useEffect(() => {
    if (consent) return
    const abort = new AbortController()
    setEndpoint(''); setEndpointError(''); setCopyStatus('')
    void client.request<{ public_url: string }>('GET', '/api/settings', undefined, { signal: abort.signal }).then(settings => {
      if (!abort.signal.aborted) setEndpoint(new URL('/mcp/external/hennery', settings.public_url).href)
    }).catch(err => { if (!abort.signal.aborted) setEndpointError(messageOf(err)) })
    return () => abort.abort()
  }, [client, consent])
  const [pending, setPending] = useState<Pending | null>(null)
  const [grants, setGrants] = useState<Grant[]>([])
  const [after, setAfter] = useState<string | null>(null)
  const [hats, setHats] = useState<string[]>([])
  const [hatMode, setHatMode] = useState<Selection>('selected')
  const [hosts, setHosts] = useState<string[]>([])
  const [hostMode, setHostMode] = useState<Selection>('selected')
  const [allWorkspaces, setAllWorkspaces] = useState(false)
  const [root, setRoot] = useState('')
  const [metadata, setMetadata] = useState(false)
  const [transcript, setTranscript] = useState(false)
  const [control, setControl] = useState(false)
  const [capacity, setCapacity] = useState('32')
  const capacityValue = /^\d+$/.test(capacity) ? Number(capacity) : NaN
  const capacityValid = Number.isInteger(capacityValue) && capacityValue >= 1 && capacityValue <= 1024
  const [existing, setExisting] = useState(false)
  const [days, setDays] = useState(7)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const mutation = useRef<AbortController | null>(null)
  const locked = useRef<number | null>(null)
  const generation = useRef(0)
  useEffect(() => {
    const epoch = ++generation.current
    const abort = new AbortController()
    locked.current = null
    setBusy(false); setPending(null); setGrants([]); setAfter(null); setError(''); setHats([]); setHosts([]); setHatMode('selected'); setHostMode('selected'); setAllWorkspaces(false); setRoot(''); setExisting(false); setMetadata(false); setTranscript(false); setControl(false); setCapacity('32'); setDays(7)
    const operation = consent
      ? client.request<Pending>('GET', '/api/external-oauth/requests/' + encodeURIComponent(requestId), undefined, { signal: abort.signal }).then(p => {
        if (abort.signal.aborted || epoch !== generation.current) return
        setPending(p); setMetadata(p.request.scope.split(' ').includes('hennery:sessions:read'))
      })
      : client.request<Grant[]>('GET', '/api/external-clients', undefined, { signal: abort.signal }).then(rows => { if (!abort.signal.aborted && epoch === generation.current) { setGrants(rows); setAfter(rows.length === 100 ? rows.at(-1)!.client_id : null) } })
    void operation.catch(err => { if (!abort.signal.aborted && epoch === generation.current) setError(messageOf(err)) })
    return () => { abort.abort(); mutation.current?.abort(); generation.current++ }
  }, [client, consent, requestId])

  const decide = async (allow: boolean) => {
    if (locked.current !== null || !pending || pending.request.request_id !== requestId) return
    locked.current = generation.current; setBusy(true); setError('')
    const epoch = generation.current
    const controller = new AbortController(); mutation.current = controller
    try {
      const result = await client.request<{ redirect_uri: string }>('POST', '/api/external-oauth/consent', {
        request_id: requestId, allow,
        ...(allow ? { scope: {
          hat_ids: hatMode === 'future' ? [] : hatMode === 'current' ? pending.hats.map(h => h.id) : hats,
          all_hats: hatMode === 'future',
          roots: hostMode === 'future' ? [] : (hostMode === 'current' ? pending.hosts.map(h => h.id) : hosts).map(host_id => ({ host_id, root: allWorkspaces ? '/' : root })),
          all_hosts: hostMode === 'future',
        } } : {}),
        read_metadata: metadata, existing_sessions: existing && metadata, expires_in_days: days,
        ...(transcript && metadata ? { read_transcript: true } : {}),
        ...(control && metadata ? { control_sessions: true, session_capacity: capacityValue } : {}),
      }, { signal: controller.signal })
      if (!controller.signal.aborted && epoch === generation.current) window.location.assign(result.redirect_uri)
    } catch (err) { if (!controller.signal.aborted && epoch === generation.current) setError(messageOf(err)) }
    finally { if (locked.current === epoch) locked.current = null; if (!controller.signal.aborted && epoch === generation.current) setBusy(false) }
  }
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
  const submit = (event: FormEvent) => { event.preventDefault(); void decide(true) }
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
  return <main className="auth" style={{ alignItems: 'flex-start', overflowY: 'auto', minHeight: 0, flex: 1 }}><section className="auth-card" aria-label="External MCP access" style={{ overflowWrap: 'anywhere' }}>
    <div className="brand-name">hennery</div>
    <h1>{consent ? 'Connect an external MCP client' : 'External MCP clients'}</h1>
    <p>Choose whether this client may inspect sessions, read conversations, or create and control agents within the selected scope. Permissions requested by agents still require your approval in Hennery.</p>
    {!consent && <section aria-label="MCP server connection">
      <label className="field"><span className="field-label">MCP server URL</span><input className="text-input" readOnly value={endpoint} /></label>
      <p>Use this URL to connect ChatGPT, Claude, or another remote MCP client. Sign in with OAuth to choose its access.</p>
      <button type="button" className="btn btn-ghost" disabled={!endpoint} onClick={() => {
        void Promise.resolve().then(() => navigator.clipboard.writeText(endpoint)).then(() => setCopyStatus('URL copied.'), () => setCopyStatus('Copy unavailable. Select the URL above to copy it.'))
      }}>Copy MCP server URL</button>
      {copyStatus && <p role="status">{copyStatus}</p>}
      {endpointError && <p role="alert">Could not load MCP server URL: {endpointError}</p>}
    </section>}
    {error && <p role="alert">{error}</p>}
    {consent && !pending && !error && <p role="status">Loading request…</p>}
    {consent && pending && pending.request.request_id === requestId && <>
      <h2><bdi>{pending.request.client_name}</bdi></h2>
      <p>Application identity: <bdi>{pending.request.client_id}</bdi></p>
      <p>Returns authorization to: <strong><bdi>{callbackHost(pending.request.redirect_uri)}</bdi></strong></p>
      <p><bdi>{pending.request.redirect_uri}</bdi></p>
      {pending.request.redirect_uri.startsWith('http:') && <p>Loopback callback: another local process could be using this port. Confirm you started this connection.</p>}
      <p>Requested scopes: <bdi>{pending.request.scope}</bdi></p>
      <p>Only continue if you started this connection and recognize its destination. Application names are supplied by the client.</p>
      <form onSubmit={submit}>
        <label className="field"><span className="field-label">Hat access</span><select aria-label="Hat access" disabled={busy} value={hatMode} onChange={e => setHatMode(e.target.value as Selection)}>
          <option value="selected">Selected hats</option><option value="current">All current hats</option><option value="future">All current and future hats</option>
        </select></label>
        {hatMode === 'selected' && <label className="field"><span className="field-label">Hat</span><select multiple aria-label="Hat" required disabled={busy} value={hats} onChange={e => setHats(Array.from(e.target.selectedOptions, o => o.value))}>{pending.hats.map(h => <option key={h.id} value={h.id}>{h.name}</option>)}</select></label>}
        {hatMode === 'current' && <p>Includes these hats only: {pending.hats.map(h => h.name).join(', ')}. New hats need a new consent.</p>}
        {hatMode === 'future' && <p>Allows every hat you own, including hats created later.</p>}
        <label className="field"><span className="field-label">Host access</span><select aria-label="Host access" disabled={busy} value={hostMode} onChange={e => setHostMode(e.target.value as Selection)}>
          <option value="selected">Selected hosts</option><option value="current">All current hosts</option><option value="future">All current and future hosts</option>
        </select></label>
        {hostMode === 'selected' && <label className="field"><span className="field-label">Host</span><select multiple aria-label="Host" required disabled={busy} value={hosts} onChange={e => setHosts(Array.from(e.target.selectedOptions, o => o.value))}>{pending.hosts.map(h => <option key={h.id} value={h.id}>{h.name}</option>)}</select></label>}
        {hostMode === 'current' && <p>Includes these hosts only: {pending.hosts.map(h => h.name).join(', ')}. Newly paired hosts need a new consent.</p>}
        {hostMode === 'future' ? <p>Allows all workspaces on every paired host you own, including hosts paired later. Access is still limited to the allowed hats.</p> : <>
          <label className="field"><span><input type="checkbox" checked={allWorkspaces} disabled={busy} onChange={e => setAllWorkspaces(e.target.checked)} /> All workspaces on selected hosts</span></label>
          {!allWorkspaces && <label className="field"><span className="field-label">Workspace root</span><input className="text-input" required disabled={busy} value={root} onChange={e => setRoot(e.target.value)} placeholder="/workspace/project" /></label>}
          <p>{allWorkspaces ? 'All directories on the selected hosts, within the allowed hats.' : 'This root and its subdirectories apply to each selected host, within the allowed hats.'}</p>
        </>}
        <label className="field"><span className="field-label">Access expires in</span><select aria-label="Access expires in" disabled={busy} value={days} onChange={e => setDays(Number(e.target.value))}>{[1, 7, 30, 90].map(d => <option key={d} value={d}>{d} days</option>)}</select></label>
        <label className="field"><span><input type="checkbox" checked={metadata} disabled={busy || !pending.request.scope.split(' ').includes('hennery:sessions:read')} onChange={e => { setMetadata(e.target.checked); if (!e.target.checked) { setExisting(false); setTranscript(false); setControl(false) } }} /> Read session metadata</span></label>
        <label className="field"><span><input type="checkbox" checked={transcript} disabled={busy || !metadata || !pending.request.scope.split(' ').includes('hennery:sessions:transcript')} onChange={e => setTranscript(e.target.checked)} /> Read session conversations</span></label>
        <label className="field"><span><input type="checkbox" checked={control} disabled={busy || !metadata || !pending.request.scope.split(' ').includes('hennery:sessions:control')} onChange={e => setControl(e.target.checked)} /> Create, prompt and control sessions</span></label>
        {control && <p>Session control includes changing the model and permission mode, answering ordinary forms, sending images, editing queued prompts, and renaming, pinning or cloning sessions. Agent actions follow that mode; permission requests still require approval in Hennery.</p>}
        {control && <>
          <label className="field"><span className="field-label">Live sessions this client may hold</span><input className="text-input" type="number" min={1} max={1024} aria-label="Live sessions this client may hold" disabled={busy} value={capacity} onChange={e => setCapacity(e.target.value)} /></label>
          <p>Parked sessions count. Closed sessions do not.</p>
        </>}
        <label className="field"><span><input type="checkbox" checked={existing} disabled={busy || !metadata} onChange={e => setExisting(e.target.checked)} /> Also allow existing sessions within the selected scope</span></label>
        <p>By default, access is limited to sessions created by this client. Including existing sessions also allows the selected read and control actions on those sessions.</p>
        <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void decide(false)}>Deny</button>
        <button type="submit" className="btn btn-primary" disabled={busy || (hatMode === 'selected' && !hats.length) || (hostMode === 'selected' && !hosts.length) || (hostMode !== 'future' && !allWorkspaces && !root.startsWith('/')) || (control && !capacityValid)}>Allow selected access</button>
      </form>
    </>}
    {!consent && <ul aria-label="Client grants">{grants.map(g => <li key={g.client_id}>
      <h2><bdi>{g.label}</bdi></h2>
      <p>Hats: {g.scope?.all_hats ? 'All current and future hats' : (g.scope?.hat_ids ?? (g.hat_id ? [g.hat_id] : [])).map(id => <bdi key={id}>{id} </bdi>)}</p>
      {g.scope?.all_hosts && <p>All workspaces on all current and future hosts.</p>}
      {g.roots.map(r => <p key={r.host_id + r.root}><bdi>{r.host_id}: {r.root}</bdi></p>)}
      <p>{g.existing_sessions ? 'Existing sessions included' : 'Created by this client only'}; {g.read_metadata ? 'metadata enabled' : 'discovery only'}.</p>
      <p>{g.read_transcript ? 'Conversation access enabled' : 'No conversation access'}; {g.control_sessions ? `session control enabled, up to ${g.session_capacity ?? 32} live sessions` : 'no session control'}.</p>
      <p>Expires: {new Date(g.expires_at * 1000).toLocaleString()}</p>
      {g.revoked ? <p>Revoked</p> : <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void revoke(g.client_id)}>Revoke access to {g.label}</button>}
    </li>)}</ul>}
    {!consent && after && <button type="button" className="btn btn-ghost" disabled={busy} onClick={() => void more()}>Load more clients</button>}
    <p><Link to="/external-mcp">Manage external client grants</Link> · <Link to="/settings">Settings</Link></p>
  </section></main>
}
