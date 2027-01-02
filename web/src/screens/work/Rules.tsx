// Project rules (redesign §7, board WorkRules): a page per project with how
// agents work on its tickets, what quick requests may do, where tickets come
// from (rules with a switch each) and its labels and milestones. A rule is
// edited in the New source dialog (board RuleNew) with the first check as a
// preview. Add source (take over existing work) is a dialog too.
import { useEffect, useState, type FormEvent } from 'react'
import { useClient } from '../../app-client'
import { ago, workApi, workLink, type Runner, type RunnerSessionConfig, type Ticket, type WorkRule } from '../../api/work'
import { navigate } from '../../router'
import { runtimeCatalog } from '../../api/delegation'
import { messageOf } from '../../api/errors'
import { fieldsOf } from '../../lib/defaults'
import type { HostCatalog } from '../../generated/protocol'
import { Link } from '../../router'
import { useSessionScope } from '../../components/SessionScope'
import { Button, Icon, Input, Select, StatusBadge, Textarea } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { useResource, type Resource } from '../../hooks/useResource'
import { useWorkMutation } from './useWorkMutation'
import Dialog from '../../components/Dialog'
import WorkMarkdown from './WorkMarkdown'
import { sourceIcons } from './WorkList'
import PeerAnswerAccess from './PeerAnswerAccess'

export function SourceDialog(props: Parameters<typeof TakeOver>[0]) {
  const [busy, setBusy] = useState(false)
  return (
    <Dialog title="Add source" busy={busy} onClose={props.cancel}>
      <TakeOver {...props} onBusy={setBusy} />
    </Dialog>
  )
}

export function TakeOver({
  rules,
  hat,
  project,
  tickets,
  target,
  open,
  cancel,
  onBusy,
}: {
  hat: string
  project: string
  tickets: Ticket[]
  rules: WorkRule[]
  target: string
  open: (t: Ticket) => void
  cancel: () => void
  /** Told when a save starts and ends, so a dialog around it stays until it ends. */
  onBusy?: (busy: boolean) => void
}) {
  const action = useWorkMutation()
  useEffect(() => { onBusy?.(action.busy) }, [action.busy, onBusy])
  const [url, setUrl] = useState('')
  const [scope, setScope] = useState(project)
  const [title, setTitle] = useState('')
  const [ticketId, setTicketId] = useState(target)
  const [ruleId, setRuleId] = useState('')
  const [request, setRequest] = useState('')
  const matchingRules = rules.filter((r) => r.enabled && r.project === scope)
  const selectedRule = matchingRules.find((r) => r.id === ruleId)
  async function submit(e: FormEvent) {
    e.preventDefault()
    const ticket = await action.send<Ticket>('POST', workApi(hat) + '/work-intake', {
      url: url.trim(),
      project: scope.trim(),
      ...(ticketId ? { ticket_id: ticketId } : {}),
      ...(ruleId ? { rule_id: ruleId } : {}),
      ...(!ticketId && request.trim() ? { original_request: request.trim() } : {}),
      ...(title.trim() ? { title: title.trim() } : {}),
    })
    if (ticket) open(ticket)
  }
  return (
    <form className="wk-editor" onSubmit={submit}>
      <p className="wk-muted">Link a pull request, issue or feed item. An existing ticket for it is reused; the project's rules say when it is finished and what agents may do.</p>
      <Input label="Source link" type="url" required autoFocus placeholder="https://github.com/acme/platform/pull/854" value={url} onChange={(e) => setUrl(e.target.value)} />
      <Input label="Project" required value={scope} onChange={(e) => { setScope(e.target.value); setTicketId(''); setRuleId('') }} />
      <Select label="Ticket" value={ticketId} onChange={(e) => setTicketId(e.target.value)}>
        <option value="">Find or create from source</option>
        {tickets.filter((t) => t.project === scope && !t.archived).map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
      </Select>
      {matchingRules.length > 0 && (
        <Select label="Project rule" value={ruleId} onChange={(e) => setRuleId(e.target.value)}>
          <option value="">Match automatically</option>
          {matchingRules.map((r) => <option key={r.id} value={r.id}>{r.name}</option>)}
        </Select>
      )}
      {selectedRule && (
        <dl className="wk-facts">
          <dt>Finished when</dt><dd><WorkMarkdown>{selectedRule.finish}</WorkMarkdown></dd>
          <dt>Agents may</dt><dd><WorkMarkdown>{selectedRule.authority}</WorkMarkdown></dd>
        </dl>
      )}
      {!ticketId && <Textarea label="Request (optional)" rows={2} value={request} onChange={(e) => setRequest(e.target.value)} />}
      {!ticketId && <Input label="Title override (optional)" value={title} onChange={(e) => setTitle(e.target.value)} />}
      {action.error && <p role="alert" className="form-error">{action.error}</p>}
      <div className="wk-actions wk-actions-end">
        <Button disabled={action.busy} onClick={cancel}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={action.busy}>{ticketId ? 'Link to ticket' : 'Find or create ticket'}</Button>
      </div>
    </form>
  )
}

export function ProjectRules({
  hat,
  project,
  rules,
  projects,
  openRule,
}: {
  hat: string
  project: string
  rules: Resource<{ rules: WorkRule[] }>
  projects: string[]
  /** `new` or a rule id named by the link: that dialog opens at once. */
  openRule: string | null
}) {
  const client = useClient()
  const now = useNow(60_000)
  const action = useWorkMutation()
  const inventory = useResource(() => client.request<{ projects: string[] }>('GET', workApi(hat) + '/work/projects'), [hat])
  const scope = project
  const [changing, setChanging] = useState(false)
  const [scopeDraft, setScopeDraft] = useState('')
  const [rule, setRule] = useState<{ id: string; initial: WorkRule | null } | null | undefined>(undefined)
  const [manage, setManage] = useState<'label' | 'milestone' | null>(null)
  const all = rules.data?.rules ?? []
  const options = [...new Set(['default', project, ...(inventory.data?.projects ?? []), ...projects, ...all.map((r) => r.project)])].sort()
  const hosts = useSessionScope()?.hosts?.filter((h) => !h.revoked_at) ?? []
  const runnerPath = workApi(hat) + '/work/runner?' + new URLSearchParams({ project: scope })
  // Resource uses null for its loading sentinel; wrap the valid "unconfigured" response.
  const runner = useResource(async () => ({ runner: await client.request<Runner | null>('GET', runnerPath) }), [hat, scope])
  const catalog = useResource(() => client.request<{ labels: string[]; milestones: string[] }>('GET', workApi(hat) + '/ticket-categories?' + new URLSearchParams({ project: scope })), [hat, scope])
  const editing = rule === undefined
    ? openRule === 'new' ? { id: crypto.randomUUID(), initial: null } : openRule && all.find((r) => r.id === openRule) ? { id: openRule, initial: all.find((r) => r.id === openRule)! } : null
    : rule
  const inProject = all.filter((r) => r.project === scope)
  const closeRule = () => {
    setRule(null)
    if (openRule) navigate(workLink(hat, { view: 'rules', project: scope }), { replace: true })
  }
  async function toggle(r: WorkRule) {
    const saved = await action.send('PUT', workApi(hat) + '/work-rules/' + encodeURIComponent(r.id), {
      expected_version: r.version,
      project: r.project,
      name: r.name,
      provider: r.provider,
      source: r.source,
      ...(r.provider === 'github' ? { repositories: r.repositories ?? [r.source], observer_host_id: r.observer_host_id ?? null } : {}),
      author: r.author,
      finish: r.finish,
      authority: r.authority,
      include_existing: r.include_existing,
      enabled: !r.enabled,
    }, false)
    if (saved !== undefined) rules.reload()
  }
  return (
    <section className="wk-page wk-rules" aria-label="Project rules">
      <header className="page-head wk-rules-head">
        <div>
          <nav className="crumb" aria-label="Where you are"><Link to="/work">Work</Link><span>/</span><span aria-current="page">Project rules</span></nav>
          <div className="wk-rules-title">
            <h1>{scope}</h1>
            <button type="button" className="btn btn-ghost btn-sm" aria-expanded={changing} onClick={() => setChanging((c) => !c)}><Icon name="arrow-path" size={14} />Change project</button>
          </div>
          {changing && (
            <form className="wk-project-pick" onSubmit={(e) => { e.preventDefault(); if (scopeDraft.trim()) { navigate(workLink(hat, { view: 'rules', project: scopeDraft.trim() })); setChanging(false); setScopeDraft('') } }}>
              <Select label="Project" value={scope} onChange={(e) => { navigate(workLink(hat, { view: 'rules', project: e.target.value })); setChanging(false) }}>
                {options.map((p) => <option key={p} value={p}>{p}</option>)}
              </Select>
              <Input label="New project name" value={scopeDraft} onChange={(e) => setScopeDraft(e.target.value)} />
              <Button type="submit" disabled={!scopeDraft.trim()}>Use project</Button>
              {inventory.error && <p role="alert" className="form-error">{inventory.error} <Button small onClick={inventory.reload}>Retry projects</Button></p>}
            </form>
          )}
        </div>
      </header>
      <div className="wk-rules-body">
        <section>
          <div className="ui-group-head"><h2>How agents work on tickets</h2><p>Decide where the sessions run and how many at once.</p></div>
          {runner.error && <p className="form-error" role="alert">{runner.error} <Button small onClick={runner.reload}>Retry</Button></p>}
          {runner.data && <RunnerRows key={runnerPath + "#" + (runner.data.runner?.revision ?? 0)} path={runnerPath} value={runner.data.runner} hosts={hosts} reload={runner.reload} />}
        </section>
        <section>
          <div className="ui-group-head"><h2>What quick requests may do</h2><p>Used when you add a task from the box on the Work page.</p></div>
          {runner.data && <QuickRequestPolicy key={'q' + (runner.data.runner?.revision ?? 0)} path={runnerPath} value={runner.data.runner} reload={runner.reload} />}
        </section>
        <PeerAnswerAccess hat={hat} project={scope} />
        <section>
          <div className="wk-sec-row">
            <div className="ui-group-head"><h2>Where tickets come from</h2><p>Hennery checks these places and opens a ticket for each match.</p></div>
            <Button onClick={() => setRule({ id: crypto.randomUUID(), initial: null })}><Icon name="plus" size={16} />New rule</Button>
          </div>
          {rules.error && <p role="alert" className="form-error">{rules.error} <Button small onClick={rules.reload}>Retry</Button></p>}
          {action.error && <p role="alert" className="form-error">{action.error}</p>}
          {rules.data && inProject.length === 0 && <p className="wk-muted">No sources yet. Tickets in {scope} are written by hand.</p>}
          {inProject.length > 0 && (
            <div className="ui-group">
              {inProject.map((r) => (
                <div key={r.id} className={'ui-row' + (r.enabled ? '' : ' ui-row-off')}>
                  <Icon name={sourceIcons[r.provider === 'github' ? 'github' : 'feed']} size={18} />
                  <div className="ui-row-text">
                    <span className="ui-row-title">{r.name}</span>
                    <span className="ui-row-desc">{describeRule(r, now)}</span>
                  </div>
                  <div className="ui-row-end">
                    {r.enabled && r.issue && <StatusBadge status="warn">Gap</StatusBadge>}
                    <input type="checkbox" role="switch" className="plain-switch" aria-label={r.name} checked={r.enabled} disabled={action.busy} onChange={() => void toggle(r)} />
                    <Button small onClick={() => setRule({ id: r.id, initial: r })}>Edit</Button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>
        <section>
          <div className="ui-group-head"><h2>Labels and milestones</h2><p>What you can pick on a ticket in this project.</p></div>
          {catalog.error && <p className="form-error" role="alert">{catalog.error} <Button small onClick={catalog.reload}>Retry</Button></p>}
          <div className="ui-group">
            {(['label', 'milestone'] as const).map((kind) => {
              const values = (kind === 'label' ? catalog.data?.labels : catalog.data?.milestones) ?? []
              return (
                <div key={kind} className="ui-row">
                  <div className="ui-row-text"><span className="ui-row-title">{kind === 'label' ? 'Labels' : 'Milestones'}</span>{values.length === 0 && <span className="ui-row-desc">None yet.</span>}</div>
                  <div className="ui-row-end wk-row-chips">
                    {values.map((v) => <span key={v} className="ui-label">{v}</span>)}
                    <Button small onClick={() => setManage(kind)}>Manage</Button>
                  </div>
                </div>
              )
            })}
          </div>
        </section>
      </div>
      {editing && (
        <RuleDialog key={editing.id} hat={hat} id={editing.id} initial={editing.initial} project={scope} done={() => { closeRule(); rules.reload() }} cancel={closeRule} />
      )}
      {manage && <CategoriesDialog hat={hat} project={scope} kind={manage} values={(manage === 'label' ? catalog.data?.labels : catalog.data?.milestones) ?? []} changed={catalog.reload} onClose={() => setManage(null)} />}
    </section>
  )
}
function describeRule(r: WorkRule, now: number) {
  const where = r.provider === 'github' ? `GitHub, ${r.repositories?.length ? r.repositories.join(', ') : r.source}` : `Feed, ${feedHost(r.source)}`
  const who = r.author ? `, opened by ${r.author}` : ''
  let checked = r.last_checked_at ? `Checked ${ago(r.last_checked_at, now)}.` : 'Not checked yet.'
  if (r.enabled && r.issue) checked = r.coverage_gap_since ? `No answer since ${ago(r.coverage_gap_since, now).replace(' ago', '')} ago.` : 'The last check failed.'
  return `${where}${who}. ${checked}`
}
function feedHost(source: string) {
  try { return new URL(source).hostname } catch { return source }
}

function RunnerRows({ path, value, hosts, reload }: { path: string; value: Runner | null; hosts: { host_id: string; name: string; connected: boolean }[]; reload: () => void }) {
  const action = useWorkMutation()
  const client = useClient()
  const [host, setHost] = useState(value?.host_id ?? '')
  const [cwd, setCwd] = useState(value?.cwd ?? '')
  const [agent, setAgent] = useState(value?.agent ?? '')
  const [enabled, setEnabled] = useState(value?.enabled ?? false)
  const [concurrency, setConcurrency] = useState(value?.concurrency ?? 1)
  const [notice, setNotice] = useState('')
  const [config, setConfig] = useState<RunnerSessionConfig>(value?.session_config ?? {})
  const [catalog, setCatalog] = useState<{ binding: string; value: HostCatalog } | null>(null)
  const [catalogError, setCatalogError] = useState('')
  const [reading, setReading] = useState(false)
  const binding = JSON.stringify([host, cwd.trim(), agent.trim()])
  const bindingChanged = binding !== JSON.stringify([value?.host_id ?? '', value?.cwd ?? '', value?.agent ?? ''])
  const configured = value?.session_config
  const configChanged = config.model !== configured?.model || config.mode !== configured?.mode
    || config.effort?.axis !== configured?.effort?.axis || config.effort?.value !== configured?.effort?.value
  const fields = fieldsOf(catalog?.binding === binding ? catalog.value : null)
  const options = (key: string) => {
    const option = fields.find(field => field.key === key)?.option
    return option?.kind === 'select' ? option.choices : []
  }
  async function loadOptions() {
    setCatalogError('')
    setReading(true)
    try {
      const loaded = await runtimeCatalog(client, host, agent.trim(), cwd.trim(), undefined, true)
      if (loaded.freshness !== 'fresh' || loaded.agent !== agent.trim()) {
        setCatalogError('The host could not confirm the runtime options.')
      } else {
        setCatalog({ binding, value: loaded })
      }
    } catch (error) {
      setCatalogError(messageOf(error))
    } finally { setReading(false) }
  }
  function changeBinding(set: (next: string) => void, next: string) {
    set(next)
    setConfig({})
    setCatalog(null)
    setCatalogError('')
  }
  const dirty = bindingChanged || configChanged || enabled !== (value?.enabled ?? false) || concurrency !== (value?.concurrency ?? 1)
  async function save(e: FormEvent) {
    e.preventDefault()
    setNotice('')
    const saved = await action.send('PUT', path, { revision: value?.revision ?? 0, host_id: host, cwd: cwd.trim(), agent: agent.trim(), enabled, concurrency, ...(value?.quick_request_authority ? { quick_request_authority: value.quick_request_authority } : {}),
      ...(configChanged || (bindingChanged && value?.session_config) ? { session_config: config } : {}) }, false)
    if (saved !== undefined) {
      setNotice('Saved.')
      reload()
    }
  }
  return (
    <form className="ui-group" aria-label="How agents work on tickets" onSubmit={save}>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Start work automatically</span><span className="ui-row-desc">Queued tickets are picked up as soon as a place is free.</span></div>
        <div className="ui-row-end"><input type="checkbox" role="switch" className="plain-switch" aria-label="Start work automatically" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} /></div>
      </div>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Host</span><span className="ui-row-desc">The machine the sessions run on.</span></div>
        <div className="ui-row-end"><select className="ui-select wk-row-select" aria-label="Host" required={enabled} value={host} onChange={(e) => changeBinding(setHost, e.target.value)}>
          <option value="">Choose host</option>
          {hosts.map((h) => <option key={h.host_id} value={h.host_id}>{h.name}{h.connected ? '' : ' · offline'}</option>)}
        </select></div>
      </div>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Folder</span><span className="ui-row-desc">Every session starts here.</span></div>
        <div className="ui-row-end"><input className="text-input wk-row-mono" aria-label="Folder" required={enabled} value={cwd} onChange={(e) => changeBinding(setCwd, e.target.value)} /></div>
      </div>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Agent</span><span className="ui-row-desc">Uses Settings unless you override the runtime options for this project.</span></div>
        <div className="ui-row-end"><input className="text-input wk-row-select" aria-label="Agent" list="wk-agents" required={enabled} value={agent} onChange={(e) => changeBinding(setAgent, e.target.value)} /><datalist id="wk-agents"><option>claude</option><option>codex</option></datalist></div>
      </div>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Runtime options</span><span className="ui-row-desc">Read the available choices from this host and folder.</span></div>
        <Button type="button" small disabled={reading || !host || !cwd.trim() || !agent.trim()} onClick={() => void loadOptions()}>Load runtime options</Button>
      </div>
      {catalogError && <p role="alert" className="form-error wk-group-note">{catalogError}</p>}
      {bindingChanged && value?.session_config && <p className="wk-group-note">Review runtime overrides for the new host, folder or agent before saving.</p>}
      {(['model', 'mode'] as const).map(key => {
        const choices = options(key)
        const selected = config[key] ?? ''
        const label = key === 'model' ? 'Model' : 'Permission mode'
        return <div className="ui-row" key={key}>
          <div className="ui-row-text"><span className="ui-row-title">{label}</span>
            {key === 'mode' && selected === 'agent-full-access' && <span className="ui-row-desc">Codex can access files and the network without sandbox restrictions. Use a trusted host and project. Access can include other repositories. Merge, deploy and manual GO still require their own authority.</span>}
          </div>
          <div className="ui-row-end"><select className="ui-select wk-row-select" aria-label={label} value={selected}
            onChange={(event) => setConfig({ ...config, [key]: event.target.value || undefined })}>
            <option value="">From Settings</option>
            {selected && !choices.some(choice => choice.value === selected) && <option value={selected}>{selected}</option>}
            {choices.map(choice => <option key={choice.value} value={choice.value}>{choice.name}</option>)}
          </select></div>
        </div>
      })}
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Effort</span></div>
        <div className="ui-row-end"><select className="ui-select wk-row-select" aria-label="Effort"
          value={config.effort ? JSON.stringify(config.effort) : ''}
          onChange={(event) => setConfig({ ...config, effort: event.target.value ? JSON.parse(event.target.value) : undefined })}>
          <option value="">From Settings</option>
          {config.effort && !options(config.effort.axis).some(choice => choice.value === config.effort?.value) &&
            <option value={JSON.stringify(config.effort)}>{config.effort.value}</option>}
          {(['reasoning_effort', 'effort'] as const).flatMap(axis => options(axis).map(choice => {
            const value = JSON.stringify({ axis, value: choice.value })
            return <option key={value} value={value}>{choice.name}</option>
          }))}
        </select></div>
      </div>
      <div className="ui-row">
        <div className="ui-row-text"><span className="ui-row-title">Tickets at the same time</span><span className="ui-row-desc">More at once is faster but uses more tokens.</span></div>
        <div className="ui-row-end"><input type="number" className="text-input wk-row-num" aria-label="Tickets at the same time" required min={1} max={8} value={concurrency} onChange={(e) => setConcurrency(Number(e.target.value))} /></div>
      </div>
      {action.error && <p role="alert" className="form-error wk-group-note">{action.error}</p>}
      <div className="ui-row-foot">
        {notice && !dirty && <span role="status" className="wk-muted">{notice}</span>}
        <Button type="submit" variant="primary" disabled={action.busy || (!dirty && Boolean(value))}>Save</Button>
      </div>
    </form>
  )
}

function QuickRequestPolicy({ path, value, reload }: { path: string; value: Runner | null; reload: () => void }) {
  const action = useWorkMutation()
  const saved = value?.quick_request_authority ?? ''
  const [text, setText] = useState(saved)
  const [notice, setNotice] = useState(''), [kept, setKept] = useState('')
  async function save(e: FormEvent) {
    e.preventDefault()
    if (!value) return
    setNotice(''); setKept('')
    // An empty text clears the policy: `null` would keep what is saved.
    const wanted = text.trim()
    const result = await action.send<Runner>('PUT', path, { revision: value.revision, host_id: value.host_id, cwd: value.cwd, agent: value.agent, enabled: value.enabled, concurrency: value.concurrency, quick_request_authority: wanted }, false)
    if (result !== undefined) {
      const stored = result?.quick_request_authority ?? ''
      if (stored === wanted) setNotice('Saved.')
      else { setText(stored); setKept(stored ? 'The collector kept a different text; it is shown now.' : 'The collector kept no text; the field shows what it has.') }
      reload()
    }
  }
  return (
    <form className="ui-group" aria-label="What quick requests may do" onSubmit={save}>
      <div className="wk-group-pad">
        <textarea className="ui-textarea" aria-label="What quick requests may do" disabled={!value} value={text} placeholder="Carry the request to a verified result. For a pull request, address feedback, repair CI and merge only after the required approvals." onChange={(e) => setText(e.target.value)} />
        {!value && <span className="ui-hint">Set up how agents work on tickets first.</span>}
        {action.error && <p role="alert" className="form-error">{action.error}</p>}
        {kept && <p role="alert" className="form-error">{kept}</p>}
      </div>
      <div className="ui-row-foot">
        {notice && text === saved && <span role="status" className="wk-muted">{notice}</span>}
        <Button variant="ghost" disabled={action.busy || text === saved} onClick={() => setText(saved)}>Reset</Button>
        <Button type="submit" variant="primary" disabled={action.busy || !value || text === saved}>Save</Button>
      </div>
    </form>
  )
}

function RuleDialog({
  hat,
  id,
  initial,
  project,
  done,
  cancel,
}: {
  hat: string
  id: string
  initial: WorkRule | null
  project: string
  done: () => void
  cancel: () => void
}) {
  const action = useWorkMutation()
  const [name, setName] = useState(initial?.name ?? '')
  const [source, setSource] = useState(initial?.source ?? '')
  const [provider, setProvider] = useState<WorkRule['provider']>(initial?.provider ?? 'github')
  const hosts = useSessionScope()?.hosts?.filter((h) => !h.revoked_at && h.default_hat_id === hat) ?? []
  const initialRepos = initial?.repositories?.length ? initial.repositories : initial?.source ? [initial.source] : []
  const [repos, setRepos] = useState(initialRepos.join('\n'))
  const repositories = [...new Set(repos.toLowerCase().split(/[\s,]+/).filter(Boolean))]
  const [access, setAccess] = useState(initial && !initial.observer_host_id ? 'token' : hosts[0]?.host_id ? 'host:' + (initial?.observer_host_id ?? hosts[0].host_id) : 'host:')
  const hostAccess = provider === 'github' && access.startsWith('host:')
  const host = hostAccess ? access.slice(5) : ''
  const [author, setAuthor] = useState(initial?.author ?? '')
  const [finish, setFinish] = useState(initial?.finish ?? '')
  const [authority, setAuthority] = useState(initial?.authority ?? '')
  const [token, setToken] = useState('')
  const [clear, setClear] = useState(false)
  const [existing, setExisting] = useState(initial?.include_existing ?? false)
  const [enabled, setEnabled] = useState(initial?.enabled ?? true)
  function fields() {
    return {
      expected_version: initial?.version ?? 0,
      project,
      name: name.trim(),
      provider,
      source: provider === 'github' ? repositories[0] ?? '' : source.trim(),
      ...(provider === 'github' ? { repositories, observer_host_id: hostAccess ? host : null } : {}),
      author: author.trim(),
      finish: finish.trim(),
      authority: authority.trim(),
      include_existing: existing,
      enabled,
      ...(!hostAccess && (clear ? { token: '' } : token ? { token } : {})),
    }
  }
  const [preview, setPreview] = useState<{ signature: string; matches: number; existing: number; examples: string[]; accessible_repositories?: number; issue: string | null } | null>(null)
  const signature = JSON.stringify(fields())
  const freshPreview = preview?.signature === signature ? preview : null
  const needsPreview = enabled && (!initial?.enabled || includeChanges())
  function includeChanges() {
    return (
      (provider === 'github' && (repositories.join(',') !== initialRepos.join(',') || (hostAccess ? host : null) !== (initial?.observer_host_id ?? null))) ||
      existing !== initial?.include_existing ||
      author !== initial?.author ||
      finish !== initial?.finish ||
      authority !== initial?.authority ||
      Boolean(token) ||
      clear
    )
  }
  const [previewing, setPreviewing] = useState(false)
  const previewBlocked = Boolean(freshPreview?.issue && !(provider === 'github' && freshPreview.accessible_repositories))
  let submitLabel = initial ? 'Save' : 'Save, keep off'
  if (previewing) submitLabel = 'Checking the source…'
  else if (needsPreview) {
    if (previewBlocked) submitLabel = 'Check again'
    else if (freshPreview) {
      const opens = Math.max(0, freshPreview.matches - freshPreview.existing)
      submitLabel = initial?.enabled ? 'Save changes' : `Turn on, open ${opens} ${opens === 1 ? 'ticket' : 'tickets'}`
    } else submitLabel = initial ? 'Check the changes' : 'Check the source'
  }
  async function runPreview() {
    setPreviewing(true)
    try {
      const result = await action.send<{ matches: number; existing: number; examples: string[]; accessible_repositories?: number; issue: string | null }>('POST', workApi(hat) + '/work-rules/preview', { id, ...fields() }, false)
      if (result) setPreview({ ...result, signature })
    } finally {
      setPreviewing(false)
    }
  }
  async function save(e: FormEvent) {
    e.preventDefault()
    if (needsPreview && (!freshPreview || previewBlocked)) {
      await runPreview()
      return
    }
    const result = await action.send('PUT', workApi(hat) + '/work-rules/' + encodeURIComponent(id), fields(), false)
    if (result !== undefined) done()
  }
  const formId = 'rule-' + id
  return (
    <Dialog title={initial ? 'Edit source' : 'New source'} onClose={cancel} footer={
      <>
        <Button disabled={action.busy} onClick={cancel}>Cancel</Button>
        <Button type="submit" form={formId} variant="primary" disabled={!project.trim() || action.busy}>{submitLabel}</Button>
      </>
    }>
      <form id={formId} className="wk-editor" onSubmit={save}>
        <Input label="Name" required value={name} onChange={(e) => setName(e.target.value)} />
        <div className="field">
          <span className="field-label" id={formId + '-from'}>Where from</span>
          <div className="ui-seg" role="group" aria-labelledby={formId + '-from'}>
            {(['github', 'feed'] as const).map((p) => <button key={p} type="button" aria-pressed={provider === p} disabled={Boolean(initial)} onClick={() => { setProvider(p); setToken(''); setClear(false) }}>{p === 'github' ? 'GitHub' : 'Feed'}</button>)}
          </div>
        </div>
        {provider === 'github' ? (
          <>
            <Textarea label="Repositories" hint="One per line, as owner/repo." required rows={2} value={repos} onChange={(e) => setRepos(e.target.value)} />
            <div className="wk-editor-row">
              <Select label="Read GitHub with" value={access} onChange={(e) => { setAccess(e.target.value); setToken(''); setClear(false) }}>
                {hosts.map((h) => <option key={h.host_id} value={'host:' + h.host_id}>The GitHub CLI on {h.name}{h.connected ? '' : ' (offline)'}</option>)}
                {hosts.length === 0 && <option value="host:">The GitHub CLI on a host of this hat</option>}
                <option value="token">A read token</option>
              </Select>
              <Input label="Opened by" hint="Leave empty for everyone." value={author} onChange={(e) => setAuthor(e.target.value)} />
            </div>
            {hostAccess && hosts.length === 0 && <p className="ui-callout ui-callout-warn">No paired host has this hat as its default. Pair one, or read with a token.</p>}
          </>
        ) : (
          <>
            <Input label="Feed URL" type="url" disabled={Boolean(initial)} required value={source} onChange={(e) => setSource(e.target.value)} />
            <Input label="Opened by" hint="Leave empty for everyone." value={author} onChange={(e) => setAuthor(e.target.value)} />
          </>
        )}
        <Input label="A ticket is finished when" required value={finish} onChange={(e) => setFinish(e.target.value)} />
        <Input label="What agents may do without asking" required value={authority} onChange={(e) => setAuthority(e.target.value)} />
        {!hostAccess && (
          <Input
            required={provider === 'github' && !initial?.has_token}
            label={initial?.has_token ? 'Replace read token (optional)' : provider === 'github' ? 'GitHub read token' : 'Read token (optional)'}
            type="password" autoComplete="new-password" value={token} disabled={clear} onChange={(e) => setToken(e.target.value)}
          />
        )}
        {!hostAccess && initial?.has_token && (
          <label className="wk-check"><input type="checkbox" className="ui-box" checked={clear} onChange={(e) => setClear(e.target.checked)} />Remove stored token</label>
        )}
        <div className="ui-group wk-switches">
          <div className="ui-row">
            <div className="ui-row-text"><span className="ui-row-title">Also open tickets for what is already open</span><span className="ui-row-desc">Off: only what appears after the first check.</span></div>
            <div className="ui-row-end"><input type="checkbox" role="switch" className="plain-switch" aria-label="Also open tickets for what is already open" checked={existing} onChange={(e) => setExisting(e.target.checked)} /></div>
          </div>
          <div className="ui-row">
            <div className="ui-row-text"><span className="ui-row-title">Turned on</span><span className="ui-row-desc">{initial?.enabled && !enabled ? 'Already accepted tickets keep running.' : 'Hennery checks this place on its own.'}</span></div>
            <div className="ui-row-end"><input type="checkbox" role="switch" className="plain-switch" aria-label="Turned on" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} /></div>
          </div>
        </div>
        {previewing && <p role="status" className="wk-muted">Checking {provider === 'github' ? 'the repositories' : 'the feed'} for matching work…</p>}
        {freshPreview && (
          <section className="prev" aria-label="First check">
            <h3>First check found {freshPreview.matches}</h3>
            <p>{freshPreview.existing} {freshPreview.existing === 1 ? 'is' : 'are'} already a ticket. {Math.max(0, freshPreview.matches - freshPreview.existing)} new {freshPreview.matches - freshPreview.existing === 1 ? 'ticket' : 'tickets'} will open.</p>
            {provider === 'github' && freshPreview.accessible_repositories !== undefined && <p>{freshPreview.accessible_repositories} of {repositories.length} repositories checked</p>}
            {freshPreview.examples.length > 0 && <ul>{freshPreview.examples.map((s) => <li key={s}>{s}</li>)}</ul>}
            {freshPreview.issue && <p className="ui-callout ui-callout-warn" role="alert">{freshPreview.issue}</p>}
          </section>
        )}
        {action.error && <p role="alert" className="form-error">{action.error}</p>}
      </form>
    </Dialog>
  )
}

function CategoriesDialog({ hat, project, kind, values, changed, onClose }: { hat: string; project: string; kind: 'label' | 'milestone'; values: string[]; changed: () => void; onClose: () => void }) {
  const action = useWorkMutation()
  const endpoint = workApi(hat) + '/ticket-categories'
  const [name, setName] = useState('')
  const [renaming, setRenaming] = useState<{ from: string; to: string } | null>(null)
  const [notice, setNotice] = useState('')
  async function send(body: object) {
    setNotice('')
    const saved = await action.send('POST', endpoint, { project, kind, ...body })
    if (saved !== undefined) {
      changed()
      return true
    }
    return false
  }
  const word = kind === 'label' ? 'label' : 'milestone'
  return (
    <Dialog title={kind === 'label' ? 'Labels' : 'Milestones'} onClose={onClose}>
      <form className="wk-editor" onSubmit={async (e) => { e.preventDefault(); if (name.trim() && (await send({ name: name.trim(), action: 'create' }))) { setName(''); setNotice(`Added ${word}.`) } }}>
        <div className="wk-quick-row">
          <input className="text-input" aria-label={`New ${word}`} placeholder={kind === 'label' ? 'backend' : 'Q1 cutover'} value={name} onChange={(e) => setName(e.target.value)} />
          <Button type="submit" disabled={action.busy || !name.trim()}>Add</Button>
        </div>
      </form>
      {values.length === 0 ? <p className="wk-muted">No {word}s in {project} yet.</p> : (
        <ul className="wk-plain wk-cats">
          {values.map((v) => (
            <li key={v}>
              {renaming?.from === v ? (
                <form className="wk-quick-row" onSubmit={async (e) => { e.preventDefault(); if (renaming.to.trim() && (await send({ name: v, action: 'rename', new_name: renaming.to.trim() }))) { setRenaming(null); setNotice(`Renamed ${word}.`) } }}>
                  <input className="text-input" aria-label={`New name for ${v}`} autoFocus value={renaming.to} onChange={(e) => setRenaming({ from: v, to: e.target.value })} />
                  <Button small type="submit" disabled={action.busy || !renaming.to.trim()}>Rename</Button>
                  <Button small onClick={() => setRenaming(null)}>Cancel</Button>
                </form>
              ) : (
                <>
                  <span className="ui-label">{v}</span>
                  <span className="wk-actions">
                    <Button small disabled={action.busy} onClick={() => setRenaming({ from: v, to: v })}>Rename</Button>
                    <Button small disabled={action.busy} onClick={async () => { if (await send({ name: v, action: 'delete' })) setNotice(`Removed ${word} from tickets in ${project}.`) }}>Remove</Button>
                  </span>
                </>
              )}
            </li>
          ))}
        </ul>
      )}
      {action.error && <p role="alert" className="form-error">{action.error}</p>}
      {notice && !action.error && <p role="status" className="wk-muted">{notice}</p>}
    </Dialog>
  )
}
