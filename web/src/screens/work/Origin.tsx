import { useState } from 'react'
import { execApi, when, workApi, type Origin, type OriginSummary, type Ticket } from '../../api/work'
import Dialog from '../../components/Dialog'
import { useSessionScope } from '../../components/SessionScope'
import { Button, Input, Select, Textarea } from '../../components/ui'
import type { HatItem } from '../../generated/protocol'
import { useNow } from '../../hooks/useNow'
import { useWorkMutation } from './useWorkMutation'

export function originLabel(o: OriginSummary, now: number) {
  if (o.latest.provider === 'jira') return 'Jira · link only · unverified'
  const stale = o.problem || !o.checked || !o.expires || now >= o.expires * 1000
  return 'GitHub · ' + o.latest.state + (stale ? ' · stale' : ' · checked ' + when(o.checked!))
}

export function Delegate({ hat, project, open, cancel }: {
  hat: HatItem; project: string; open: (t: Ticket) => void; cancel: () => void
}) {
  const action = useWorkMutation()
  const hosts = useSessionScope()?.hosts?.filter(h => !h.revoked_at && h.default_hat_id === hat.id && h.capabilities.includes('work_github_read')) ?? []
  const [url, setUrl] = useState('')
  const [destination, setDestination] = useState(project)
  const [host, setHost] = useState('')
  const [verify, setVerify] = useState(false)
  const [title, setTitle] = useState('')
  const [scope, setScope] = useState('')
  const [finish, setFinish] = useState('')
  const github = /^https:\/\/github\.com\//i.test(url.trim())
  const jira = /^https:\/\/[a-z\d-]+\.atlassian\.net\/browse\//i.test(url.trim())
  const pull = github && /\/pull\/\d+\/?$/i.test(url.trim())
  const ready = jira || (github && hosts.some(h => h.host_id === host && h.connected))
  return <Dialog title="Delegate linked work" busy={action.busy} onClose={cancel}>
    <form className="wk-editor" onSubmit={async event => {
      event.preventDefault()
      if (!ready) return
      const ticket = await action.send<Ticket>('POST', workApi(hat.id) + '/work/origins', {
        project: destination.trim(), url: url.trim(), ...(github ? { observer: host } : {}),
        action: { kind: 'delegate', title: title.trim(), scope: scope.trim(), finish: finish.trim(), ...(pull && verify ? { verify_on_finish: true } : {}) },
      })
      if (ticket) open(ticket)
    }}>
      <p className="wk-muted">Hat · {hat.name}. New tickets start paused. An existing delegation opens unchanged. No source updates or automatic runs.</p>
      <Input label="Project" required value={destination} onChange={e => setDestination(e.target.value)} />
      <Input label="Issue or pull request URL" type="url" required value={url} onChange={e => { setUrl(e.target.value); setHost(''); setVerify(false) }} />
      {github ? <>
        <Select label="Read once with GitHub CLI" value={host} onChange={e => { setHost(e.target.value); setVerify(false) }}>
          <option value="">Select an observer for {hat.name}</option>
          {hosts.map(h => <option key={h.host_id} value={h.host_id} disabled={!h.connected}>{h.name}{h.connected ? '' : ' · offline'}</option>)}
        </Select>
        {pull && <label><input type="checkbox" checked={verify} disabled={!ready} onChange={e => setVerify(e.target.checked)} /> Require passing CI and approval on the exact PR head
          <span className="wk-muted wk-plain-text">Allow the selected observer one extra PR read at finish per attempt for 24 hours, up to 12 attempts. You can revoke reads. Expiry or withdrawal blocks worker completion.</span>
        </label>}
        {!hosts.length && <p>No GitHub observer is paired with this hat.</p>}
        <p>Allow one read of this issue or PR using the selected host. Source text stays in operator review. Only your task and scope go to the ticket.</p>
      </> : <p>{jira ? 'Jira link only. No connection or status check.' : 'Use a github.com issue or pull request, or an Atlassian Cloud /browse/ link without query parameters.'}</p>}
      <Input label="Local task" required value={title} onChange={e => setTitle(e.target.value)} />
      <Textarea label="Scope of work" required rows={2} value={scope} onChange={e => setScope(e.target.value)} />
      <Input label="Done when" required value={finish} onChange={e => setFinish(e.target.value)} />
      {action.error && <p role="alert">{action.error}</p>}
      <div className="wk-actions wk-actions-end">
        <Button onClick={cancel} disabled={action.busy}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={!ready || action.busy}>{pull && verify ? 'Delegate with finish checks' : github ? 'Read once and delegate' : 'Delegate paused'}</Button>
      </div>
    </form>
  </Dialog>
}

export function OriginPanel({ origin: o, ticket, reload }: { origin: Origin; ticket: Ticket; reload: () => void }) {
  const action = useWorkMutation()
  const now = useNow(10000)
  const host = useSessionScope()?.hosts?.find(h => h.default_hat_id === ticket.hat_id && h.host_id === o.observer && !h.revoked_at && h.capabilities.includes('work_github_read'))
  const latest = o.latest
  const contract = o.contract
  return <section className="daily-facts wk-origin" aria-label="External source">
    <strong>{originLabel(o, now)}</strong>
    <span>Business status belongs to the source. Local proof is unverified for this revision. A single check cannot close the ticket.</span>
    {o.checked && <span>Last complete read {when(o.checked)} · {latest.kind}</span>}
    {o.problem && <p role="alert">Last read incomplete · {o.problem} · {when(o.attempted!)}. Showing the previous snapshot.</p>}
    {latest.head && <span>Observed head {latest.head} · Reported checks {latest.checks || 'unknown'} · Review {latest.review || 'unknown'}</span>}
    {latest.head_evidence && <span className="wk-plain-text">{o.problem || !o.expires || now >= o.expires * 1000 ? 'Historical check' : 'At last read'} · CI {latest.head_evidence.ci ?? 'unknown'} · Review {latest.head_evidence.review ?? 'unknown'}</span>}
    {o.finish_check && <>
      <strong>PR check required at completion</strong>
      <span>{o.finish_check.revoked ? 'Read permission revoked' : now >= o.finish_check.expires * 1000 ? 'Read permission expired' : 'Read permission until ' + when(o.finish_check.expires)}</span>
      {!o.finish_check.revoked && now < o.finish_check.expires * 1000 && <Button small disabled={action.busy} onClick={async () => {
        const updated = await action.send<Ticket>('POST', workApi(ticket.hat_id) + '/work/origins', {
          url: latest.url, observer: o.observer, project: ticket.project,
          action: { kind: 'revoke_checks', ticket_id: ticket.id, epoch: o.epoch },
        })
        if (updated) reload()
      }}>Revoke finish reads</Button>}
    </>}
    {o.changes.length > 0 && <p className="ui-callout ui-callout-warn">Review changes to {o.changes.join(', ')} before starting. The local scope is unchanged by this read.</p>}
    <details>
      <summary>Compare source and local scope</summary>
      <h4>Original task · {contract.title}</h4>
      <p>{contract.scope}</p><p>Done when {contract.finish}</p>
      <p>Review scope changes or external actions separately. No restricted execution profile is attached.</p>
      <h4>Current task · {ticket.title}</h4>
      <p>{ticket.description}</p>{ticket.criteria.map((c,i) => <p key={i}>{c.text}</p>)}
      {o.checked && (['baseline', 'latest'] as const).map(key => {
        const f = o[key]
        return <div key={key}>
          <h4>{key === 'baseline' ? 'At delegation' : 'Last complete read'} · {f.state}</h4>
          <p>Revision {f.revision}</p>{f.head && <p>Head {f.head}</p>}
          <p>Assigned · {f.assigned?.join(', ') || 'unassigned'}</p>
          <strong>{f.title}</strong><p className="wk-plain-text">{f.body}</p>
        </div>
      })}
    </details>
    {o.verification && latest.kind === 'pull' &&
      <PackageProof key={JSON.stringify([ticket.id, ticket.version, o.epoch, o.verification.sequence])}
        o={o} ticket={ticket} reload={reload} host={host?.name} />}
    {o.observer && <Button small disabled={!host?.connected || action.busy} onClick={async () => {
      const result = await action.send<Ticket>('POST', workApi(ticket.hat_id) + '/work/origins', {
        url: latest.url, observer: o.observer, project: ticket.project,
        action: { kind: 'refresh', ticket_id: ticket.id, epoch: o.epoch },
      })
      if (result) reload()
    }}>Read once via {host?.name ?? 'unavailable observer'}</Button>}
    {action.error && <p role="alert">{action.error} <Button small onClick={reload}>Reload ticket</Button></p>}
  </section>
}

const messages: Record<string, string> = {
  'wait.host': 'Waiting for the observation host.',
  'wait.source_refresh': 'Read the source again before checking.',
  'source.changed': 'Review the changed source. The original contract no longer matches.',
  'contract.changed': 'Requires a paused task with its original scope and one criterion.',
  'source.ownership': 'Check source ownership before proceeding.',
  'profile.host_unsupported': 'Host lacks the package version verifier.',
  'profile.observer_unavailable': 'The authorised observer is unavailable.',
  'profile.checkout_unavailable': 'Could not verify a regular package.json at this head.',
  'profile.provider_denied': 'The provider denied this read.',
  'proof.running': 'Checking the pinned file…',
  'wait.provider_limit': 'Provider limit reached. Retry after reset.',
  'wait.provider': 'Provider busy. Retry later.',
  'proof.expired': 'Check expired.',
  'proof.revoked': 'Check revoked.',
  'proof.stale': 'Source or ticket changed. Evidence is stale.',
  'criterion.passed': 'Package version matched.',
  'criterion.failed': 'Package version did not match.',
}

function PackageProof({ o, ticket, reload, host }: { o: Origin; ticket: Ticket; reload: () => void; host?: string }) {
  const v = o.verification!
  const now = useNow(1000)
  const [expected, setExpected] = useState('')
  const check = useWorkMutation()
  const revoke = useWorkMutation()
  const path = execApi(ticket.hat_id, ticket.id) + '/proof'
  const availability = o.expires && now >= o.expires * 1000 ? 'wait.source_refresh' : v.availability
  const state = v.state !== 'proof.revoked' && v.expires && now >= v.expires * 1000 ? 'proof.expired' : v.state
  const ready = availability === 'ready' && v.name === 'github.package_version.v1' && v.criterion === 'root.package_json.version' && v.launch === false && host
  const evidence = ready && (state === 'criterion.passed' || state === 'criterion.failed') ? v.evidence : null
  return <section className="daily-facts wk-proof" aria-label="Package version check">
    <strong>Package version check</strong>
    {availability !== 'ready' && <span>{messages[availability] ?? availability}</span>}
    {state && <span role="status">{messages[state] ?? state} · {v.expected}</span>}
    {evidence && <details>
      <summary>Inspect proof</summary>
      <p>Check {v.sequence} · {evidence.repository} #{evidence.number} · {when(v.finished!)}</p>
      <p>Head {evidence.head}</p><p>Base {evidence.base}</p>
      <p>Tree {evidence.tree}</p><p>Blob {evidence.blob}</p><p>SHA-256 {evidence.sha256}</p>
      <p>Binding {v.binding}</p>
    </details>}
    {v.sequence > 0 && state !== 'proof.revoked' && state !== 'proof.expired' && <>
      <span>Expires {when(v.expires!)}</span>
      <Button small disabled={revoke.busy} onClick={async () => {
        await revoke.send('POST', path + '/' + v.sequence + '/revoke', {}, false)
        reload()
      }}>Revoke check</Button>
    </>}
    {ready && state !== 'proof.running' && <>
      <p>Task outcome · {o.contract.finish}</p>
      <p>Allow {host} to read the PR and compare only the root package.json version once at this head. No scripts, agent or writes. A new check replaces the last result.</p>
      <Input label="Expected package version" value={expected} disabled={check.busy} onChange={event => setExpected(event.target.value)} />
      <Button small disabled={check.busy || revoke.busy || !/^[a-zA-Z0-9.+-]{1,96}$/.test(expected)} onClick={async () => {
        await check.send('POST', path, {
          profile: v.name, expected, project: ticket.project, version: ticket.version, epoch: o.epoch,
          observer: o.observer, revision: o.latest.revision, head: o.latest.head, previous: v.sequence,
        })
        reload()
      }}>Verify package version once</Button>
    </>}
    {(check.error || revoke.error) && <p role="alert">{check.error || revoke.error}</p>}
  </section>
}
