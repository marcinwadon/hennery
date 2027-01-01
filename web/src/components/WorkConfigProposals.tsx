import { Fragment, useEffect, useState } from 'react'
import { useClient } from '../app-client'
import { messageOf } from '../api/errors'
import { useResource } from '../hooks/useResource'
import { Text } from '../lib/text'
import { Button } from './ui'

interface Proposal {
  id: string
  session_id: string
  turn_id?: string | null
  hat_id: string
  project: string
  kind: 'runner' | 'rule' | 'categories'
  target_id: string | null
  config: Record<string, unknown>
  status: string
}

const settings = { runner: 'Proposed project runner', rule: 'Proposed discovery rule', categories: 'Proposed ticket categories' }
const labels: Record<string, string> = {
  host_id: 'Runner host', observer_host_id: 'Observation host', agent: 'Agent', cwd: 'Working directory',
  concurrency: 'Concurrent sessions', enabled: 'Enabled', quick_request_authority: 'Quick request authority',
  name: 'Name', project: 'Project', provider: 'Provider', source: 'Source', repositories: 'Repositories',
  author: 'Author filter', finish: 'Finish condition', authority: 'Authority', include_existing: 'Include existing work',
  expected_version: 'Current version', expected_revision: 'Current revision', expected: 'Current categories',
  session_config: 'Runtime overrides', model: 'Model', mode: 'Permission mode', effort: 'Effort', axis: 'Runtime setting', value: 'Value',
  labels: 'Labels', milestones: 'Milestones', change: 'Proposed change', action: 'Action', kind: 'Category', new_name: 'New name',
}

function ConfigValue({ field, value }: { field: string; value: unknown }) {
  if (Array.isArray(value)) {
    if (!value.length) return 'None'
    return <ul>{value.map((entry, i) => <li key={i}><ConfigValue field={field} value={entry} /></li>)}</ul>
  }
  if (field === 'mode' && value === 'agent-full-access') return 'Full Access (agent-full-access)'
  if (field === 'session_config' && value !== null && typeof value === 'object' && !Object.keys(value).length) return 'From Settings'
  if (value !== null && typeof value === 'object') return <ConfigFields values={value as Record<string, unknown>} />
  if (typeof value === 'boolean') return value ? 'Yes' : 'No'
  if (field === 'quick_request_authority' && value === '') return 'Project default'
  if (field === 'quick_request_authority' && value === null) return 'Keep current authority'
  if (value === null || value === '') return 'None'
  return <Text>{String(value)}</Text>
}

export function ConfigFields({ values }: { values: Record<string, unknown> }) {
  return <dl>{Object.entries(values).map(([field, value]) => <Fragment key={field}>
    <dt><Text>{labels[field] ?? field}</Text></dt>
    <dd><ConfigValue field={field} value={value} /></dd>
  </Fragment>)}</dl>
}

export default function WorkConfigProposals({ sessionId, hatId, hatName }: {
  sessionId: string; hatId: string; hatName: string
}) {
  const client = useClient()
  const path = '/api/sessions/' + encodeURIComponent(sessionId) + '/work-config-proposals'
  const proposals = useResource(() => client.request<{ proposals: Proposal[] }>('GET', path), [sessionId, hatId], true)
  const { reload } = proposals
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  useEffect(() => {
    const refresh = () => { if (!document.hidden) reload() }
    const timer = window.setInterval(refresh, 10000)
    window.addEventListener('focus', refresh)
    document.addEventListener('visibilitychange', refresh)
    return () => {
      clearInterval(timer)
      window.removeEventListener('focus', refresh)
      document.removeEventListener('visibilitychange', refresh)
    }
  }, [reload])
  const pending = proposals.data?.proposals.filter(p =>
    p.session_id === sessionId && p.hat_id === hatId && p.status === 'pending')
  const groups = new Map<string, Proposal[]>()
  for (const proposal of pending ?? []) {
    const key = JSON.stringify([proposal.project, proposal.turn_id || proposal.id])
    const group = groups.get(key)
    if (group) group.push(proposal)
    else groups.set(key, [proposal])
  }
  async function decide(selected: Proposal[], decision: 'accept' | 'dismiss') {
    setBusy(true); setError(''); setNotice('')
    const ids = selected.map(p => p.id)
    try {
      if (selected.length > 1) {
        await client.request('POST', path + '/accept-batch', { project: selected[0].project, proposal_ids: ids })
      } else {
        await client.request('POST', path + '/' + encodeURIComponent(ids[0]) + '/' + decision, {})
      }
      proposals.set(current => current && { proposals: current.proposals.filter(p => !ids.includes(p.id)) })
      setNotice(decision === 'accept' ? 'Work settings applied.' : 'Work settings proposal dismissed.')
    } catch (e) {
      setError(messageOf(e))
    } finally { setBusy(false); reload() }
  }
  if (!pending?.length && !error && !notice && !proposals.error) return null
  return <section className="work-config-proposals" aria-label="Proposed Work settings">
    {Array.from(groups, ([key, group]) => <section key={key} aria-label={'Work settings for ' + group[0].project}>
      <p>Hat <Text>{hatName}</Text> · Project <Text>{group[0].project}</Text></p>
      {group.map(p => <article key={p.id}>
        <h3>{settings[p.kind]}</h3>
        {p.target_id && <p>Rule <Text>{p.target_id}</Text></p>}
        <ConfigFields values={p.config} />
        <div className="work-config-decisions">
          <Button small variant={group.length > 1 ? 'secondary' : 'primary'} disabled={busy} onClick={() => void decide([p], 'accept')}>Apply Work settings</Button>
          <Button small disabled={busy} onClick={() => void decide([p], 'dismiss')}>Dismiss proposal</Button>
        </div>
      </article>)}
      {group.length > 1 && <Button variant="primary" disabled={busy} onClick={() => void decide(group, 'accept')}>
        Apply these {group.length} changes together
      </Button>}
    </section>)}
    {notice && <p role="status">{notice}</p>}
    {(error || proposals.error) && <p role="alert">{error || proposals.error} <Button small onClick={reload}>Refresh proposals</Button></p>}
  </section>
}
