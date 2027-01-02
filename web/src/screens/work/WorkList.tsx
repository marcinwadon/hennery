// The ticket list (redesign §7): tabs Active / Changed / Archive, the quick
// request box, search and filters, source chips with counts, then a group
// per state with a card per ticket. The card's first line is always where
// the ticket came from.
import { useState, type ReactNode } from 'react'
import { useClient } from '../../app-client'
import {
  ago,
  groupLabels,
  groupOf,
  priorityLabels,
  sourceKindLabels,
  sourceRef,
  statusLabel,
  workApi,
  workLink,
  type GroupLabel,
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
  const hint = allHats ? `Added to ${hatName}.` : ''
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

export default function WorkList({ hat, hats, writeHat, tickets, error, rules, rulesError, reload, selected, phone, chooseHat }: {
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
  const inProject = all.filter((t) => !project || t.project === project)
  const text = query.trim().toLocaleLowerCase()
  const matches = inProject.filter(
    (t) =>
      (!status || t.status === status) &&
      (!priority || t.priority === Number(priority)) &&
      (!label || t.labels.includes(label)) &&
      (!milestone || t.milestone === milestone) &&
      (!text || [t.id, t.projection?.external_key ?? '', t.title, t.original_request, t.description, t.next_action].some((s) => s.toLocaleLowerCase().includes(text)))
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
  const groups = groupLabels.map((name) => [name, shown.filter((t) => groupOf(t) === name)] as [GroupLabel, Ticket[]]).filter(([, rows]) => rows.length > 0)
  const activeFilters = [project, status, label, milestone, priority].filter(Boolean).length
  const gaps = rules.filter((rule) => rule.enabled && rule.issue && (!project || rule.project === project))
  const rulesPath = workLink(writeHat.id, { view: 'rules', ...(project ? { project } : {}) })
  const newPath = workLink(writeHat.id, { view: 'new', ...(project ? { project } : {}) })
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
    <section className={'wk-pane' + (phone ? ' wk-pane-page' : '')} aria-label="Tickets">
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
      <QuickRequest key={writeHat.id + '/' + project} hat={writeHat.id} hatName={writeHat.name} allHats={hat === '' && hats.length > 1} project={project || 'default'} saved={opened} phone={phone} />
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
          <Select label="Project" value={project} onChange={(e) => { setProject(e.target.value); setLabel(''); setMilestone('') }}>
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
          <footer><button type="button" className="btn btn-ghost btn-sm" disabled={activeFilters === 0} onClick={() => { setProject(''); setStatus(''); setPriority(''); setLabel(''); setMilestone('') }}>Clear</button><span role="status">{shown.length} {shown.length === 1 ? 'ticket' : 'tickets'}</span></footer>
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
      {error && <p className="form-error list-note wk-note" role="alert">{error} <Button small onClick={reload}>Retry list</Button></p>}
      {tab === 'Changed' && shown.length > 0 && (
        <div className="wk-review"><button type="button" className="btn btn-link" disabled={action.busy} onClick={() => void markReviewed()}>Mark {Math.min(200, shown.length)} reviewed</button></div>
      )}
      {action.error && <p role="alert" className="form-error list-note wk-note">{action.error}</p>}
      {reviewMessage && (!action.error || reviewMessage.startsWith('Marked')) && <p role="status" className="list-note wk-note">{reviewMessage}</p>}
      {!tickets ? (
        <p role="status" className="list-note wk-note">Loading tickets…</p>
      ) : shown.length === 0 && untouched ? (
        <div className="empty wk-empty">
          <span className="gone-i"><Icon name="rectangle-stack" size={22} /></span>
          <h2>No tickets in {hatName}</h2>
          <p>A ticket is work an agent finishes on its own and shows you proof. Write one, or let Hennery open them from GitHub or a feed.</p>
          <div className="gone-a"><Link className="btn btn-primary" to={newPath}>New ticket</Link><Link className="btn btn-secondary" to={workLink(writeHat.id, { view: 'rules', rule: 'new' })}>Add a source</Link></div>
        </div>
      ) : shown.length === 0 ? (
        <p className="list-note wk-note">{tab === 'Changed' ? 'Nothing changed since you looked.' : 'No tickets in this view.'}</p>
      ) : (
        <div className="wk-groups">
          {groups.map(([name, rows]) => (
            <section key={name} className="wk-group" aria-label={name}>
              <h2 className="t-caption wk-group-h">{name} <span>{rows.length}</span></h2>
              {rows.map((t) => <TicketCard key={t.hat_id + '/' + t.id} ticket={t} hat={hat === '' ? hats.find((h) => h.id === t.hat_id) : undefined} selected={t.id === selected} now={now} />)}
            </section>
          ))}
        </div>
      )}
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
  if (hat) meta.push(<HatMark key="hat" hat={hat} />)
  meta.push(<span key="project">{t.project}</span>)
  if (t.priority !== 2) meta.push(<span key="priority">{priorityLabels[t.priority] ?? 'Normal'}</span>)
  if (t.milestone) meta.push(<span key="milestone">{t.milestone}</span>)
  for (const l of t.labels) meta.push(<span key={'l:' + l} className="ui-label">{l}</span>)
  return (
    <Link className={'tk' + (selected ? ' on' : '')} aria-current={selected ? 'true' : undefined} to={workLink(t.hat_id, { ticket: t.id })}>
      <span className="tk-top"><SourceMark url={t.source?.url} more={t.linked_sources ?? 0} /><span>{ago(t.updated_at, now)}</span></span>
      <span className="tk-title"><span className={`ui-status-${state.status} tk-state-i`}><Icon name={state.icon} variant="16/solid" size={16} /><span className="sr-only">{statusLabel[t.status]}: </span></span><span>{t.title}</span></span>
      {t.projection && <span className="tk-next">{t.projection.manual && 'Manual · '}{t.projection.label}</span>}
      {next && <span className="tk-next">{next}</span>}
      <span className="tk-meta">{meta}</span>
    </Link>
  )
}
