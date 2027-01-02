// The ticket list (redesign §7): tabs Active / Changed / Archive, the quick
// request box, search and filters, source chips with counts, then a group
// per state with a card per ticket. The card's first line is always where
// the ticket came from.
import { Maintenance } from './Maintenance'
import { Autopilot } from './Autopilot'
import { PlanEditor } from './PlanEditor'
import { originLabel } from './Origin'
import { useState, type ReactNode } from 'react'
import { useClient } from '../../app-client'
import {
  ago,
  groupOf,
  priorityLabels,
  sourceKindLabels,
  sourceRef,
  statusLabel,
  workApi,
  workLink,
  type Runner,
  type SourceKind,
  type Ticket,
  type TicketStatus,
  type WorkRule,
} from '../../api/work'
import type { HatItem } from '../../generated/protocol'
import HatSwitch, { hatLetter } from '../../components/HatSwitch'
import { Button, Icon, Select, type IconName, type Status } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { useResource } from '../../hooks/useResource'
import { useAccentStyle } from '../../lib/theme'
import { Link, navigate } from '../../router'
import { useWorkMutation } from './useWorkMutation'
import { decisions, decisionKind } from './Decisions'
import type { Prompt } from './useDaily'
import { unique } from './Work'

export const sourceIcons: Record<SourceKind, IconName> = { github: 'code-bracket', jira: 'rectangle-stack', feed: 'signal', here: 'pencil-square' }
/** A ticket's state as a badge colour and glyph (the list's title icon). */
export const ticketState: Record<TicketStatus, { status: Status; icon: IconName }> = {
  blocked: { status: 'wait', icon: 'hand-raised' },
  working: { status: 'run', icon: 'play-circle' },
  waiting: { status: 'park', icon: 'clock' },
  paused: { status: 'park', icon: 'pause-circle' },
  queued: { status: 'idle', icon: 'minus-circle' },
  done: { status: 'run', icon: 'check-circle' },
  cancelled: { status: 'fail', icon: 'x-circle' },
}

/** The source line of a card or the detail's strip: icon, kind, reference. */
export function SourceMark({ url, more = 0 }: { url: string | null | undefined; more?: number }) {
  const ref = sourceRef(url)
  return (
    <span className="tk-src" title={ref.title + (more > 0 ? `, ${more} more linked` : '')}>
      <Icon name={sourceIcons[ref.kind]} size={14} />
      <span className="tk-ref">{ref.kind === 'here' ? 'Added here' : <>{sourceKindLabels[ref.kind]} <b>{ref.ref}</b></>}</span>
      {more > 0 && <span className="tk-more">+{more}</span>}
    </span>
  )
}
function HatMark({ hat }: { hat: HatItem }) {
  const style = useAccentStyle(hat.colour)
  return <i className="hl hn-accent-scope" style={style} title={hat.name}><span className="sr-only">{hat.name} </span>{hatLetter(hat.name)}</i>
}

const tabs = ['Active', 'Changed', 'Archive'] as const
const quickRequestAuthority = 'Carry this request to a verified result. For a pull request, address feedback, repair CI and merge only after current required approvals, checks and resolved conversations. Respect narrower instructions and request operator permission for unlisted external actions.'

function QuickRequest({ hat, hatName, allHats, project, saved, phone }: { hat: string; hatName: string; allHats: boolean; project: string; saved: (t: Ticket) => void; phone: boolean }) {
  const client = useClient()
  const policy = useResource(async () => ({
    runner: await client.request<Runner | null>('GET', workApi(hat) + '/work/runner?' + new URLSearchParams({ project })),
  }), [hat, project])
  const authority = policy.data?.runner?.quick_request_authority || quickRequestAuthority
  const [request, setRequest] = useState('')
  const action = useWorkMutation()
  const ready = Boolean(policy.data && !policy.error)
  const hint = allHats ? `Added to ${hatName}. Project · ${project}` : ''
  return (
    <form className="wk-quick" onSubmit={async (event) => {
      event.preventDefault()
      const original = request.trim()
      if (!original || !ready) return
      const title = Array.from(original.split(/\r?\n/, 1)[0]).slice(0, 100).join('')
      const ticket = await action.send<Ticket>('POST', workApi(hat) + '/tickets', {
        title, original_request: original, provisional_title: true, authority, project, expected_runner_revision: policy.data!.runner?.revision ?? 0,
      })
      if (ticket) saved(ticket)
      else policy.reload()
    }}>
      <div className="wk-quick-row">
        <textarea className="text-input wk-quick-text" aria-label="Quick request" placeholder="Describe a task or paste a link" title={policy.data ? `Agents may: ${authority}` : undefined} required rows={1} value={request} onChange={(e) => setRequest(e.target.value)}
          onKeyDown={(e) => {
            // Enter sends; Shift+Enter starts another line.
            if (e.key !== 'Enter' || e.shiftKey || e.nativeEvent.isComposing) return
            e.preventDefault()
            const form = e.currentTarget.form
            if (form?.requestSubmit) form.requestSubmit(); else form?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
          }} />
        {phone
          ? <button type="submit" className="btn btn-primary btn-icon" aria-label="Add to Work" disabled={action.busy || !request.trim() || !ready}><Icon name="plus" size={18} /></button>
          : <Button type="submit" disabled={action.busy || !request.trim() || !ready}>Add</Button>}
      </div>
      {hint && <span className="ui-hint">{hint}</span>}
      {policy.error && <p role="alert" className="form-error">{policy.error} <Button small onClick={policy.reload}>Reload project settings</Button></p>}
      {action.error && <p role="alert" className="form-error">{action.error}</p>}
    </form>
  )
}

const sections = ['Needs you', 'Ready to run', 'Running', 'Awaiting external', 'Verified outcomes', 'Other tasks', 'In progress', 'Queued', 'Waiting', 'Finished'] as const
export function section(t: Ticket): string {
  const p = t.projection
  if (!p?.primary_reason) return groupOf(t)
  if (decisionKind(t) || ['operator.runtime', 'effect.uncertain', 'stop.verify', 'budget.exhausted'].includes(p.primary_reason)) return 'Needs you'
  if (['running', 'assigned', 'stopping'].includes(p.execution_state)) return 'Running'
  if (p.primary_reason === 'queue.ready') return 'Ready to run'
  if (t.status === 'done' && t.proof?.verified && (t.proof.total > 0 || t.manual_gate) && t.proof.recorded === t.proof.total) return 'Verified outcomes'
  if (p.primary_reason.startsWith('wait.') || ['retry.scheduled', 'capacity.project'].includes(p.primary_reason)) return 'Awaiting external'
  return 'Other tasks'
}

export default function WorkList({ refreshHat, prompts, coverage, stale, remember, hat, hats, writeHat, tickets, error, rules, rulesError, reload, selected, phone, chooseHat }: {
  refreshHat: (hat: string) => void
  prompts: Prompt[]
  coverage: ReactNode
  stale: Set<string>
  remember: (node: HTMLElement) => void
  /** The rail's hat, `''` for every hat. */
  hat: string
  hats: HatItem[]
  /** Where a quick request or a new ticket goes. */
  writeHat: HatItem
  tickets: Ticket[] | null
  error: string | null
  rules: WorkRule[]
  rulesError: string | null
  reload: () => void
  selected: string | null
  phone: boolean
  chooseHat: (hat: string) => void
}) {
  const now = useNow(60_000)
  const [tab, setTab] = useState<(typeof tabs)[number]>('Active')
  const [kind, setKind] = useState<SourceKind | ''>('')
  const [mode, setMode] = useState<'work' | 'inbox' | 'projects'>('work')
  const [risk, setRisk] = useState('')
  const [projectHat, setProjectHat] = useState('')
  const [project, setProject] = useState('')
  const [label, setLabel] = useState('')
  const [milestone, setMilestone] = useState('')
  const [status, setStatus] = useState('')
  const [priority, setPriority] = useState('')
  const [query, setQuery] = useState('')
  const [filters, setFilters] = useState(false)
  const [reviewMessage, setReviewMessage] = useState('')
  const action = useWorkMutation()
  const all = tickets ?? []
  const projects = unique(all.map((t) => t.project))
  const inProject = all.filter((t) => (!project || t.project === project) && (!projectHat || t.hat_id === projectHat))
  const destination = hats.find(h => h.id === projectHat) ?? writeHat
  const byProject = new Map<string, Ticket[]>()
  for (const t of all) {
    const key = JSON.stringify([t.hat_id, t.project])
    const rows = byProject.get(key) ?? []
    rows.push(t)
    byProject.set(key, rows)
  }
  const text = query.trim().toLocaleLowerCase()
  const matches = inProject.filter(
    (t) =>
      (!status || t.status === status) &&
      (!priority || t.priority === Number(priority)) &&
      (!label || t.labels.includes(label)) &&
      (!milestone || t.milestone === milestone) &&
      (!text || [t.id, t.project, t.source?.url ?? '', sourceRef(t.source?.url).ref, t.projection?.external_key ?? '', t.title, t.original_request, t.description, t.next_action].some((s) => s.toLocaleLowerCase().includes(text)))
  )
  const inTab = (name: typeof tab, t: Ticket) => {
    if (name === 'Archive') return t.archived
    if (name === 'Changed') return !t.archived && t.reviewed_version < t.version
    return !t.archived || Boolean(text)
  }
  const tabbed = matches.filter((t) => inTab(tab, t))
  const kinds = new Map<SourceKind, number>()
  for (const t of tabbed) kinds.set(sourceRef(t.source?.url).kind, (kinds.get(sourceRef(t.source?.url).kind) ?? 0) + 1)
  const shown = tabbed.filter((t) => !kind || sourceRef(t.source?.url).kind === kind)
  const groups = sections.map((name) => [name, shown.filter((t) => section(t) === name)] as [string, Ticket[]]).filter(([, rows]) => rows.length > 0)
  const inbox = decisions(inProject, prompts.filter(p => (!project || project === p.project) && (!projectHat || projectHat === p.hat_id)))
  const filtered = inbox.filter(d => (!risk || d.high === (risk === 'high')) && (!text || [d.title, d.project, d.id, d.session_id].some(value => value.toLocaleLowerCase().includes(text))))
  const hatLabel = (id: string) => hats.find(h => h.id === id)?.name ?? id
  const reset = () => { setTab('Active'); setKind(''); setStatus(''); setQuery(''); setLabel(''); setPriority(''); setMilestone(''); setFilters(false); setRisk('') }
  const activeFilters = [project, status, label, milestone, priority].filter(Boolean).length
  const gaps = destination.id !== writeHat.id ? [] : rules.filter((rule) => rule.enabled && rule.issue && (!project || rule.project === project))
  const rulesPath = workLink(destination.id, { view: 'rules', ...(project ? { project } : {}) })
  const newPath = workLink(destination.id, { view: 'new', ...(project ? { project } : {}) })
  const untouched = tab === 'Active' && !text && !kind && activeFilters === 0
  const hatName = hat ? (hats.find((h) => h.id === hat)?.name ?? 'this hat') : 'any hat'
  async function markReviewed() {
    // Limit each acknowledgement to reviewed rows and versions visible in
    // this snapshot, and send each hat's rows to that hat.
    const byHat = new Map<string, { id: string; version: number }[]>()
    for (const t of shown.slice(0, 200)) byHat.set(t.hat_id, [...(byHat.get(t.hat_id) ?? []), { id: t.id, version: t.version }])
    let marked = 0
    const failed: string[] = []
    for (const [hatId, batch] of byHat) {
      const saved = await action.send('POST', workApi(hatId) + '/tickets/reviewed', { tickets: batch }, false)
      if (saved === undefined) failed.push(hats.find((h) => h.id === hatId)?.name ?? hatId)
      else marked += batch.length
    }
    setReviewMessage(failed.length === 0 ? 'Review list refreshed.' : marked > 0 ? `Marked ${marked} reviewed. Those of ${failed.join(', ')} could not be marked.` : '')
    reload()
  }
  const opened = (ticket: Ticket) => {
    reload()
    navigate(workLink(ticket.hat_id, { ticket: ticket.id }))
  }
  return (
    <section onClickCapture={e => { if ((e.target as HTMLElement).closest('a')) remember(e.currentTarget) }} className={'wk-pane' + (phone ? ' wk-pane-page' : '')} aria-label="Tickets">
      {phone && (
        <>
          <header className="phone-head wk-phone-head"><h1 tabIndex={-1}>Work</h1>
            <div className="phone-head-actions">
              <Link className="btn btn-ghost btn-icon" to={rulesPath} aria-label="Project rules" title="Project rules"><Icon name="adjustments-horizontal" size={20} /></Link>
              <Link className="btn btn-ghost btn-icon" to={newPath} aria-label="New ticket, all fields" title="New ticket, all fields"><Icon name="plus" size={20} /></Link>
            </div>
          </header>
          <div className="list-hats wk-hats"><HatSwitch hats={hats} hat={hat} onHat={chooseHat} /></div>
        </>
      )}
      <div className="daily-nav" role="group" aria-label="My Work views">
        <button type="button" aria-pressed={mode === 'work'} onClick={() => setMode('work')}>My Work</button>
        <button type="button" aria-pressed={mode === 'inbox'} onClick={() => { reset(); setMode('inbox') }}>Inbox <b>{inbox.length}</b></button>
        <button type="button" aria-pressed={mode === 'projects'} onClick={() => { reset(); setMode('projects') }}>Projects</button>
      </div>
      {coverage}
      <Maintenance reload={reload} />
      {mode === 'work' && !stale.has(destination.id) && <Link className="btn btn-link btn-sm" to={workLink(destination.id, { view: 'delegate', project: project || 'default' })}>Delegate linked work</Link>}
      {project && mode !== 'projects' && <div className="daily-scope">
        <strong>{projectHat ? hatLabel(projectHat) + ' / ' : ''}{project}</strong>
        <Button small onClick={() => { setProject(''); setProjectHat(''); reset() }}>All projects</Button>
        <p>{inProject.filter(t => t.status === 'done').length} of {inProject.length} finished · {inProject.filter(t => t.archived).length} archived</p>
        <p>{inProject.some(t => t.source || t.linked_sources) ? 'External links · local execution only. Check each source for its business status.' : 'Native Work · local tickets and dependencies'}</p>
        {mode === 'work' && projectHat && destination.id === projectHat && inProject.length > 0 &&
          <><Autopilot key={JSON.stringify([hat, projectHat, project, inProject.length])} hat={projectHat} project={project} stale={stale.has(projectHat)} reload={() => refreshHat(projectHat)} />
          <PlanEditor key={JSON.stringify([hat, projectHat, project])} hat={projectHat} project={project} stale={stale.has(projectHat)} reload={() => refreshHat(projectHat)} /></>}
        {unique(inProject.flatMap(t => t.milestone ? [t.milestone] : [])).map(m => <Button small key={m} onClick={() => { setMilestone(m === milestone ? '' : m); setMode('work') }}>{m} · {inProject.filter(t => t.milestone === m && t.status === 'done').length}/{inProject.filter(t => t.milestone === m).length}</Button>)}
      </div>}
      {mode === 'projects' ? <div className="wk-groups">
        {[...byProject].map(([key, rows]) => {
          const t = rows[0]
          const linked = rows.filter(r => r.source || r.linked_sources).length
          return <button className="tk daily-project" type="button" key={key} onClick={() => { reset(); setProject(t.project); setProjectHat(t.hat_id); setMode('work') }}>
            <strong>{hatLabel(t.hat_id)} / {t.project}</strong>
            <span>{linked ? linked + ' with external links' : 'Native Work'} · {rows.length} tasks</span>
            <span>{rows.filter(r => section(r) === 'Running').length} running · {rows.filter(r => section(r) === 'Verified outcomes').length} verified</span>
          </button>
        })}
      </div> : mode === 'inbox' ? <div className="wk-groups">
        <input aria-label="Find decision" className="text-input" placeholder="Find decision" value={query} onChange={e => setQuery(e.target.value)} />
        <Select label="Risk" value={risk} onChange={e => setRisk(e.target.value)}><option value="">All risks</option><option value="high">High</option><option value="question">Question</option></Select>
        {filtered.map(d => <Link className="tk" key={JSON.stringify([d.hat_id, d.kind, d.session_id, d.id])} to={d.href}>
          <span>{hatLabel(d.hat_id)} / {d.project} · {d.high ? 'High' : 'Question'} · {ago(d.at, now)}</span>
          <strong>{d.title}</strong>
          <span>{d.kind === 'runtime' ? 'Open exact session request' : 'Review decision'}</span>
        </Link>)}
        {!filtered.length && tickets && <p className="wk-muted">No decisions in this view.</p>}
      </div> : <>
      {!phone && (
        <div className="top-row wk-top">
          <div className="ui-tabs" role="group" aria-label="Ticket views">
            {tabs.map((name) => <Tab key={name} name={name} on={tab === name} count={tickets ? matches.filter((t) => inTab(name, t)).length : undefined} pick={() => { setTab(name); setReviewMessage('') }} />)}
          </div>
          <div className="wk-top-actions">
            <Link className="btn btn-ghost btn-icon" to={rulesPath} aria-label="Project rules" title="Project rules"><Icon name="adjustments-horizontal" size={18} /></Link>
            <Link className="btn btn-ghost btn-icon" to={newPath} aria-label="New ticket, all fields" title="New ticket, all fields"><Icon name="plus" size={18} /></Link>
          </div>
        </div>
      )}
      {!stale.has(destination.id) && <QuickRequest key={destination.id + '/' + project} hat={destination.id} hatName={destination.name} allHats={hat === '' && hats.length > 1} project={project || 'default'} saved={opened} phone={phone} />}
      {phone && (
        <div className="ui-tabs wk-phone-tabs" role="group" aria-label="Ticket views">
          {tabs.map((name) => <Tab key={name} name={name} on={tab === name} count={tickets ? matches.filter((t) => inTab(name, t)).length : undefined} pick={() => { setTab(name); setReviewMessage('') }} />)}
        </div>
      )}
      <div className="wk-tools">
        <label className="ui-search wk-search"><Icon name="magnifying-glass" size={16} /><input type="search" className="text-input" aria-label="Find tickets" placeholder="Find tickets" value={query} onChange={(e) => setQuery(e.target.value)} /></label>
        <button type="button" className="btn btn-secondary filter-trigger" aria-expanded={filters} onClick={() => setFilters((open) => !open)}>Filter{activeFilters > 0 && <span className="ui-count">{activeFilters}</span>}</button>
      </div>
      {filters && (
        <div className="wk-filters fpop-fields" role="group" aria-label="Filters">
          <Select label="Project" value={project} onChange={(e) => { setProject(e.target.value); setProjectHat(''); setLabel(''); setMilestone('') }}>
            <option value="">All projects</option>
            {projects.map((p) => <option key={p}>{p}</option>)}
          </Select>
          <Select label="State" value={status} onChange={(e) => setStatus(e.target.value)}>
            <option value="">All states</option>
            {Object.entries(statusLabel).map(([v, n]) => <option value={v} key={v}>{n}</option>)}
          </Select>
          <Select label="Priority" value={priority} onChange={(e) => setPriority(e.target.value)}>
            <option value="">All priorities</option>
            {priorityLabels.map((s, i) => <option key={s} value={i}>{s}</option>)}
          </Select>
          <Select label="Label" value={label} onChange={(e) => setLabel(e.target.value)}>
            <option value="">All labels</option>
            {unique(inProject.flatMap((t) => t.labels)).map((n) => <option key={n}>{n}</option>)}
          </Select>
          <Select label="Milestone" value={milestone} onChange={(e) => setMilestone(e.target.value)}>
            <option value="">All milestones</option>
            {unique(inProject.flatMap((t) => (t.milestone ? [t.milestone] : []))).map((n) => <option key={n}>{n}</option>)}
          </Select>
          <footer><button type="button" className="btn btn-ghost btn-sm" disabled={activeFilters === 0} onClick={() => { setProject(''); setProjectHat(''); setStatus(''); setPriority(''); setLabel(''); setMilestone('') }}>Clear</button><span role="status">{shown.length} {shown.length === 1 ? 'ticket' : 'tickets'}</span></footer>
        </div>
      )}
      {tickets && tabbed.length > 0 && (
        <div className="tk-fil" role="group" aria-label="Source">
          <button type="button" aria-pressed={kind === ''} onClick={() => setKind('')}>All <span>{tabbed.length}</span></button>
          {(Object.keys(sourceKindLabels) as SourceKind[]).filter((k) => kinds.has(k)).map((k) => (
            <button key={k} type="button" aria-pressed={kind === k} onClick={() => setKind(kind === k ? '' : k)}>{sourceKindLabels[k]} <span>{kinds.get(k)}</span></button>
          ))}
        </div>
      )}
      {milestone && <p className="list-note wk-note">{milestone} · {inProject.filter((t) => t.milestone === milestone && t.status === 'done').length} of {inProject.filter((t) => t.milestone === milestone).length} finished</p>}
      {gaps.length > 0 && <p className="ui-callout ui-callout-warn wk-callout">{gaps[0].issue} <Link to={rulesPath}>Review rule coverage</Link></p>}
      {rulesError && <p className="list-note wk-note" role="status">Rule coverage could not be checked. <Link to={rulesPath}>Project rules</Link></p>}

      {tab === 'Changed' && shown.length > 0 && (
        <div className="wk-review"><button type="button" className="btn btn-link" disabled={action.busy || shown.some(t => stale.has(t.hat_id))} onClick={() => void markReviewed()}>Mark {Math.min(200, shown.length)} reviewed</button></div>
      )}
      {action.error && <p role="alert" className="form-error list-note wk-note">{action.error}</p>}
      {reviewMessage && (!action.error || reviewMessage.startsWith('Marked')) && <p role="status" className="list-note wk-note">{reviewMessage}</p>}
      {!tickets && !error ? (
        <p role="status" className="list-note wk-note">Loading tickets…</p>
      ) : shown.length === 0 && untouched && !stale.size ? (
        <div className="empty wk-empty">
          <span className="gone-i"><Icon name="rectangle-stack" size={22} /></span>
          <h2>No tickets in {hatName}</h2>
          <p>A ticket is work an agent finishes on its own and shows you proof. Write one, or let Hennery open them from GitHub or a feed.</p>
          <div className="gone-a"><Link className="btn btn-primary" to={newPath}>New ticket</Link><Link className="btn btn-secondary" to={workLink(destination.id, { view: 'rules', rule: 'new' })}>Add a source</Link></div>
        </div>
      ) : shown.length === 0 ? (
        <p className="list-note wk-note">{tab === 'Changed' ? 'Nothing changed since you looked.' : 'No tickets in this view.'}</p>
      ) : (
        <div className="wk-groups">
          {groups.map(([name, rows]) => (
            <section key={name} className="wk-group" aria-label={name}>
              <h2 className="t-caption wk-group-h">{name} <span>{rows.length}</span></h2>
              {rows.map((t) => <TicketCard key={t.hat_id + '/' + t.id} ticket={t} hat={hats.find((h) => h.id === t.hat_id)} selected={t.id === selected} now={now} />)}
            </section>
          ))}
        </div>
      )}
    </>}
    </section>
  )
}
function Tab({ name, on, count, pick }: { name: string; on: boolean; count: number | undefined; pick: () => void }) {
  return <button type="button" className="ui-tab" aria-pressed={on} onClick={pick}>{name}{count !== undefined && count > 0 && <span className="ui-count">{count}</span>}</button>
}
function TicketCard({ ticket: t, hat, selected, now }: { ticket: Ticket; hat: HatItem | undefined; selected: boolean; now: number }) {
  const state = ticketState[t.status]
  const next = t.status === 'blocked' && t.next_action ? t.next_action.split(/\n\s*\n/)[0] : ''
  const meta: ReactNode[] = []
  if (t.projection?.external_key) meta.push(<bdi key="import">{t.projection.external_key}</bdi>)
  if (hat) meta.push(<span key="hat"><HatMark hat={hat} /> {hat.name}</span>)
  meta.push(<span key="project">{t.project}</span>)
  if (t.priority !== 2) meta.push(<span key="priority">{priorityLabels[t.priority] ?? 'Normal'}</span>)
  if (t.milestone) meta.push(<span key="milestone">{t.milestone}</span>)
  for (const l of t.labels) meta.push(<span key={'l:' + l} className="ui-label">{l}</span>)
  return (
    <Link className={'tk' + (selected ? ' on' : '')} aria-current={selected ? 'true' : undefined} to={workLink(t.hat_id, { ticket: t.id })}>
      <span className="tk-top"><SourceMark url={t.source?.url} more={t.linked_sources ?? 0} /><span>{ago(t.updated_at, now)}</span></span>
      <span className="tk-title"><span className={`ui-status-${state.status} tk-state-i`}><Icon name={state.icon} variant="16/solid" size={16} /><span className="sr-only">{statusLabel[t.status]}: </span></span><span>{t.title}</span></span>
      {t.projection && <span className="tk-next">{t.projection.manual && 'Manual · '}{t.projection.label}</span>}
      {t.origin && <span className="tk-next">{originLabel(t.origin, now)}{t.origin.changes.length ? ' · Review changes' : ''}</span>}
      {t.projection?.last_progress_at && <span>Last worker progress · {ago(t.projection.last_progress_at, now)}</span>}
      {t.proof && t.proof.total > 0 && <span>{t.proof.recorded}/{t.proof.total} criteria with evidence</span>}
      {next && <span className="tk-next">{next}</span>}
      <span className="tk-meta">{meta}</span>
    </Link>
  )
}
