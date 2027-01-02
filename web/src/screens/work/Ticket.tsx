// A ticket (redesign §7, boards TicketHere, WorkRunning, TicketDone,
// TicketPhone): a card with the strip of its sources, its state, id, title
// and meta; then what it waits for (a decision, a running session, a free
// place); then Overview / Activity / Scope and permissions. The editor is a
// dialog (board WorkNew).
import { OriginPanel, originLabel } from './Origin'
import WorkMarkdown from './WorkMarkdown'
import { SourceLink, SourceObservation } from './WorkSource'
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { useClient } from '../../app-client'
import {
  ago,
  execApi,
  priorityLabels,
  shortId,
  sourceRef,
  statusLabel,
  ticketsApi,
  workApi,
  when,
  workLink,
  type Criterion,
  type Execution,
  type OperatorInstruction,
  type Ticket,
  type TicketFields,
  type TicketStatus,
} from '../../api/work'
import { Button, Icon, Input, Select, StatusBadge, Textarea } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { useResource } from '../../hooks/useResource'
import { clockTime } from '../../lib/time'
import { Link, navigate } from '../../router'
import ConfirmDialog from '../../components/ConfirmDialog'
import { useWorkMutation } from './useWorkMutation'
import { ResultPanel, externalDelivery } from './Results'
import Dialog from '../../components/Dialog'
import { SourceMark, ticketState } from './WorkList'

export function TicketBadge({ status }: { status: TicketStatus }) {
  return <StatusBadge status={ticketState[status].status}>{statusLabel[status]}</StatusBadge>
}

function AttemptSession({ sessionId, label = 'Open session', className }: { sessionId: string | null; label?: string; className?: string }) {
  return sessionId ? (
    <Link className={className} to={'/sessions/' + encodeURIComponent(sessionId)}>{label}</Link>
  ) : (
    <span className="wk-muted">Session deleted</span>
  )
}

const splitLines = (s: string) =>
  s
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)

/** New ticket, new sub-ticket or edit, as a dialog over the page. */
export function TicketDialog(props: Parameters<typeof TicketEditor>[0]) {
  const title = props.ticket ? 'Edit ticket' : props.parent ? 'New sub-ticket' : 'New ticket'
  const [busy, setBusy] = useState(false)
  return (
    <Dialog title={title} busy={busy} onClose={props.cancel}>
      <TicketEditor {...props} onBusy={setBusy} />
    </Dialog>
  )
}

export function TicketEditor({
  hat,
  ticket,
  project,
  parent,
  tickets,
  saved,
  cancel,
  onBusy,
}: {
  hat: string
  ticket?: Ticket
  project: string
  parent: string | null
  tickets: Ticket[]
  saved: (t: Ticket) => void
  cancel: () => void
  /** Told when a save starts and ends, so a dialog around it stays until it ends. */
  onBusy?: (busy: boolean) => void
}) {
  const action = useWorkMutation()
  useEffect(() => { onBusy?.(action.busy) }, [action.busy, onBusy])
  const [title, setTitle] = useState(ticket?.title ?? '')
  const [description, setDescription] = useState(ticket?.description ?? '')
  const [authority, setAuthority] = useState(ticket?.authority ?? '')
  const [verifyAccess, setVerifyAccess] = useState(
    Boolean(ticket?.require_operator_access || tickets.find((t) => t.id === parent)?.require_operator_access)
  )
  const [criteria, setCriteria] = useState(ticket?.criteria.map((c) => c.text).join('\n') ?? '')
  const [steps, setSteps] = useState(ticket?.steps.map((s) => s.text).join('\n') ?? '')
  const [labels, setLabels] = useState(ticket?.labels.join(', ') ?? '')
  const [milestone, setMilestone] = useState(ticket?.milestone ?? '')
  const [projectName, setProjectName] = useState(ticket?.project ?? project)
  const client = useClient()
  const [catalogProject, setCatalogProject] = useState(projectName)
  const catalog = useResource(
    () =>
      client.request<{ labels: string[]; milestones: string[] }>(
        'GET',
        workApi(hat) + '/ticket-categories?' + new URLSearchParams({ project: catalogProject })
      ),
    [hat, catalogProject]
  )
  const [parentId, setParent] = useState(ticket?.parent_id ?? parent ?? '')
  const [priority, setPriority] = useState(ticket?.priority ?? 2)
  const [dependencies, setDependencies] = useState<string[]>(ticket?.dependencies ?? [])
  const scopeChanged =
    ticket &&
    (verifyAccess !== Boolean(ticket.require_operator_access) ||
      authority.trim() !== ticket.authority ||
      title.trim() !== ticket.title ||
      description.trim() !== ticket.description ||
      JSON.stringify(splitLines(criteria)) !== JSON.stringify(ticket.criteria.map((c) => c.text)))
  const [confirmed, setConfirmed] = useState(false)
  const ancestors = new Map(tickets.map((t) => [t.id, t.parent_id]))
  const ids = useId()
  function eligibleParent(t: Ticket) {
    if (t.project !== projectName) return false
    const seen = new Set<string>()
    let next: string | null = t.id
    while (next) {
      if (next === ticket?.id || seen.has(next)) return false
      seen.add(next)
      next = ancestors.get(next) ?? null
    }
    return true
  }
  async function submit(e: FormEvent) {
    e.preventDefault()
    const value: TicketFields = {
      title: title.trim(),
      description: description.trim(),
      project: projectName.trim() || 'default',
      priority,
      dependencies,
      parent_id: parentId || null,
      milestone: milestone.trim() || null,
      labels: [
        ...new Set(
          labels
            .split(',')
            .map((s) => s.trim())
            .filter(Boolean)
        ),
      ],
      criteria: splitLines(criteria).map((text) => ticket?.criteria.find((c) => c.text === text) ?? { text }),
      steps: splitLines(steps).map((text) => ticket?.steps.find((s) => s.text === text) ?? { text, done: false }),
    }
    const { project: targetProject, ...editable } = value
    const result = await action.send<Ticket>(ticket ? 'PATCH' : 'POST', ticketsApi(hat, ticket?.id), {
      ...editable,
      authority: authority.trim(),
      require_operator_access: verifyAccess,
      ...(ticket
        ? { expected_version: ticket.version, scope_confirmed: Boolean(scopeChanged && confirmed) }
        : { project: targetProject }),
    })
    if (result) saved(result)
  }
  const moreOpen = Boolean(ticket || parent || steps || labels || dependencies.length)
  const pickedLabels = labels.split(',').map((s) => s.trim())
  return (
    <form className="wk-editor" onSubmit={submit}>
      <Input label="What should be done?" autoFocus required value={title} onChange={(e) => setTitle(e.target.value)} />
      <Textarea label="Details" rows={3} value={description} onChange={(e) => setDescription(e.target.value)} />
      <Textarea label="Done when" hint="One condition per line. The agent shows proof for each." rows={3} value={criteria} onChange={(e) => setCriteria(e.target.value)} />
      <div className="wk-editor-row">
        <div className="field">
          <label className="field-label" htmlFor={ids + '-project'}>Project</label>
          <input id={ids + '-project'} className="text-input" list={ids + '-projects'} disabled={Boolean(ticket || parent)} value={projectName}
            onBlur={() => setCatalogProject(projectName.trim() || 'default')}
            onChange={(e) => { setProjectName(e.target.value); setParent('') }} />
          <datalist id={ids + '-projects'}>{[...new Set(tickets.map((t) => t.project))].map((s) => <option key={s}>{s}</option>)}</datalist>
        </div>
        <div className="field">
          <label className="field-label" htmlFor={ids + '-milestone'}>Milestone</label>
          <input id={ids + '-milestone'} className="text-input" list={ids + '-milestones'} value={milestone} onChange={(e) => setMilestone(e.target.value)} />
          <datalist id={ids + '-milestones'}>{catalog.data?.milestones.map((m) => <option key={m}>{m}</option>)}</datalist>
        </div>
        <div className="field wk-field-fixed">
          <span className="field-label" id={ids + '-priority'}>Priority</span>
          <div className="ui-seg" role="group" aria-labelledby={ids + '-priority'}>
            {priorityLabels.map((s, i) => <button key={s} type="button" aria-pressed={priority === i} onClick={() => setPriority(i)}>{s}</button>)}
          </div>
        </div>
      </div>
      <Textarea label="What agents may do without asking" hint="Leave empty to ask before any external action." rows={2} value={authority} onChange={(e) => setAuthority(e.target.value)} />
      <label className="wk-check">
        <input type="checkbox" className="ui-box" checked={verifyAccess} onChange={(e) => setVerifyAccess(e.target.checked)} />
        Require me to verify access to external results
      </label>
      <details className="wk-more" open={moreOpen || undefined}>
        <summary>Steps, labels, parent and dependencies</summary>
        <div className="wk-editor">
          <Textarea label="Steps" hint="One step per line." rows={3} value={steps} onChange={(e) => setSteps(e.target.value)} />
          <Input label="Labels" hint="Separate labels with commas." value={labels} onChange={(e) => setLabels(e.target.value)} />
          {catalog.data?.labels.some((l) => !pickedLabels.includes(l)) && (
            <div className="wk-chips" role="group" aria-label="Project labels">
              {catalog.data.labels.filter((l) => !pickedLabels.includes(l)).map((l) => (
                <button key={l} type="button" className="ui-label wk-chip-add" onClick={() => setLabels([labels.trim(), l].filter(Boolean).join(', '))}>+ {l}</button>
              ))}
            </div>
          )}
          <Select label="Parent ticket" value={parentId} onChange={(e) => setParent(e.target.value)}>
            <option value="">None</option>
            {tickets.filter(eligibleParent).map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
          </Select>
          <Select label="Dependencies" hint="Hold Ctrl or ⌘ to pick several." multiple value={dependencies} onChange={(e) => setDependencies(Array.from(e.target.selectedOptions, (option) => option.value))}>
            {tickets.filter((t) => t.id !== ticket?.id).map((t) => <option key={t.id} value={t.id}>{t.title}</option>)}
          </Select>
        </div>
      </details>
      {scopeChanged && (
        <label className="wk-check">
          <input type="checkbox" className="ui-box" checked={confirmed} onChange={(e) => setConfirmed(e.target.checked)} />
          Confirm the updated scope, authority and acceptance criteria
        </label>
      )}
      {action.error && <p className="form-error" role="alert">{action.error}</p>}
      <div className="wk-actions wk-actions-end">
        <Button disabled={action.busy} onClick={cancel}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={action.busy || !title.trim() || Boolean(scopeChanged && !confirmed)}>
          {ticket ? 'Save changes' : 'Create ticket'}
        </Button>
      </div>
    </form>
  )
}

function SectionHead({ title, count, children }: { title: string; count?: string; children?: ReactNode }) {
  return (
    <div className="wk-sec-h">
      <h3>{title}{count && <> <span>{count}</span></>}</h3>
      {children}
    </div>
  )
}

function Criteria({
  version,
  entries,
  disabled,
  update,
}: {
  version: number
  entries: Criterion[]
  disabled: boolean
  update: (v: Criterion[], expectedVersion: number) => Promise<boolean>
}) {
  const [editing, setEditing] = useState<{ index: number; version: number } | null>(null)
  const [value, setValue] = useState('')
  const met = entries.filter((c) => c.evidence).length
  return (
    <section className="wk-sec" aria-label="Done when">
      <SectionHead title="Done when" count={entries.length ? `${met} of ${entries.length}` : undefined} />
      {entries.length === 0 ? (
        <p className="wk-muted">No conditions yet. Add them under Edit ticket.</p>
      ) : (
        <ul className="checks">
          {entries.map((c, i) => (
            <li key={i} className={c.evidence ? 'ok' : undefined}>
              <Icon name={c.evidence ? 'check-circle' : 'minus-circle'} variant="16/solid" size={16} />
              <span>
                <WorkMarkdown inline>{c.text}</WorkMarkdown>
                {c.evidence && editing?.index !== i && <small><WorkMarkdown>{c.evidence}</WorkMarkdown></small>}
                {editing?.index === i ? (
                  <form
                    className="wk-inline-form"
                    onSubmit={async (e) => {
                      e.preventDefault()
                      if (editing.version !== version) return
                      if (await update(entries.map((item, j) => (j === i ? { ...item, evidence: value.trim() || null } : item)), editing.version)) setEditing(null)
                    }}
                  >
                    <Textarea label="Evidence" value={value} onChange={(e) => setValue(e.target.value)} />
                    {editing.version !== version && <p className="ui-callout ui-callout-warn">This ticket changed. Cancel and select the current condition.</p>}
                    <div className="wk-actions">
                      <Button small type="submit" disabled={disabled || editing.version !== version}>Save evidence</Button>
                      <Button small onClick={() => setEditing(null)}>Cancel</Button>
                    </div>
                  </form>
                ) : (
                  <button type="button" className="btn btn-link wk-link-sm" disabled={disabled} onClick={() => { setEditing({ index: i, version }); setValue(c.evidence ?? '') }}>
                    {c.evidence ? 'Edit evidence' : 'Add evidence'}
                  </button>
                )}
              </span>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

function NextRoundInstructions({
  hat,
  ticket,
  instructions,
  accepted,
}: {
  hat: string
  ticket: Ticket
  instructions: OperatorInstruction[]
  accepted: (t: Ticket) => void
}) {
  const action = useWorkMutation()
  const [text, setText] = useState('')
  const [writing, setWriting] = useState(false)
  const [startNow, setStartNow] = useState(false)
  const [baseVersion, setBaseVersion] = useState<number | null>(null)
  const canStart = !ticket.manual_gate && (ticket.status === 'waiting' || ticket.status === 'paused')
  const stale = baseVersion !== null && baseVersion !== ticket.version
  async function send(mode: 'append' | 'replace') {
    const updated = await action.send<Ticket>('POST', execApi(hat, ticket.id) + '/instruction', {
      expected_version: baseVersion ?? ticket.version,
      mode,
      text: text.trim(),
      start_now: canStart && startNow,
    })
    if (updated) {
      setText('')
      setStartNow(false)
      setBaseVersion(null)
      setWriting(false)
      accepted(updated)
    }
  }
  return (
    <section className="wk-sec" aria-labelledby="next-round-heading">
      <SectionHead title="Next round">
        {!writing && <button type="button" className="btn btn-link" onClick={() => setWriting(true)}>{instructions.length ? 'Change instruction' : 'Add instruction'}</button>}
      </SectionHead>
      <span id="next-round-heading" className="sr-only">Next round</span>
      {instructions.length > 0 ? (
        <ol className="wk-instructions">{instructions.map((i) => <li key={i.version}><WorkMarkdown>{i.text}</WorkMarkdown></li>)}</ol>
      ) : (
        <p className="wk-muted">No instructions yet. The next session follows the ticket and its last checkpoint.</p>
      )}
      {writing && (
        <div className="wk-inline-form">
          {action.error && <p className="form-error" role="alert">{action.error}</p>}
          <Textarea
            label="Instruction"
            hint={ticket.status === 'working' ? 'The working session picks this up at its next report. Later sessions always receive it.' : 'The next session receives this with the ticket.'}
            value={text}
            autoFocus
            onChange={(e) => { setText(e.target.value); if (baseVersion === null) setBaseVersion(ticket.version) }}
          />
          {canStart && (
            <label className="wk-check">
              <input type="checkbox" className="ui-box" checked={startNow} onChange={(e) => setStartNow(e.target.checked)} />
              Queue the next round
            </label>
          )}
          {stale ? (
            <div className="wk-actions">
              <p className="ui-callout ui-callout-warn">The ticket changed while you were writing. Review it, then send again.</p>
              <Button onClick={() => setBaseVersion(ticket.version)}>Keep my text</Button>
            </div>
          ) : (
            <div className="wk-actions">
              <Button variant="primary" disabled={action.busy || !text.trim()} onClick={() => void send('append')}>Add to next round</Button>
              {instructions.length > 0 && <Button disabled={action.busy || !text.trim()} onClick={() => void send('replace')}>Replace instructions</Button>}
              <Button variant="ghost" disabled={action.busy} onClick={() => { setWriting(false); setText(''); setBaseVersion(null) }}>Cancel</Button>
            </div>
          )}
        </div>
      )}
    </section>
  )
}

/** The "…" menu of a ticket: edit and the state changes. */
function TicketMenu({ items }: { items: { label: string; run: () => void; disabled?: boolean; danger?: boolean }[] }) {
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!open) return
    const away = (e: MouseEvent) => { if (!root.current?.contains(e.target as Node)) setOpen(false) }
    const key = (e: KeyboardEvent) => { if (e.key === 'Escape') setOpen(false) }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', key)
    return () => { document.removeEventListener('mousedown', away); document.removeEventListener('keydown', key) }
  }, [open])
  return (
    <div className="wk-menu-root" ref={root}>
      <button type="button" className="btn btn-secondary btn-icon" aria-label="More actions" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen((o) => !o)}><Icon name="ellipsis-horizontal" size={18} /></button>
      {open && (
        <div className="wk-menu" role="menu">
          {items.map((item) => (
            <button key={item.label} type="button" role="menuitem" className={item.danger ? 'danger' : undefined} disabled={item.disabled} onClick={() => { setOpen(false); item.run() }}>{item.label}</button>
          ))}
        </div>
      )}
    </div>
  )
}

interface SourceRow {
  url: string
  external_owner: string | null
  observation: string
  issue?: string | null
  coverage_gap_since?: number | null
  last_checked_at?: number | null
  handoff_required?: boolean
  can_take_over?: boolean
  snapshot?: string
}
/** One line of a source's state for the strip: a GitHub observation in words, or its first sentence. */
function sourceState(s: SourceRow): string {
  if (s.issue) return s.issue
  const fields = /^State: (\w+)\. Merge: (\w+)\. Review: (\w+)\. Checks: (\w+)\./.exec(s.observation)
  if (fields) {
    const [, state, merge, review, checks] = fields
    const words = [state === 'MERGED' ? 'Merged' : state === 'CLOSED' ? 'Closed' : 'Open']
    if (review === 'CHANGES_REQUESTED') words.push('changes requested')
    else if (review === 'APPROVED') words.push('approved')
    if (checks === 'SUCCESS') words.push('checks passed')
    else if (checks === 'FAILURE') words.push('checks failed')
    else if (checks === 'PENDING') words.push('CI running')
    if (merge === 'CONFLICTING') words.push('conflicts')
    return words.join(', ')
  }
  if (s.observation) return s.observation.split(/[.\n]/)[0].slice(0, 80)
  return 'Status is not tracked'
}

export function TicketDetail({
  hat, hatName, stale,
  id,
  list,
  onChange,
}: {
  hatName?: string
  stale?: boolean
  hat: string
  id: string
  list: Ticket[]
  onChange: () => void
}) {
  const client = useClient()
  const now = useNow(60_000)
  const ticket = useResource(() => client.request<Ticket>('GET', ticketsApi(hat, id)), [hat, id], true, true)
  const execution = useResource(() => client.request<Execution>('GET', execApi(hat, id) + '/execution'), [hat, id], true, true)
  const sources = useResource(() => client.request<{ sources: SourceRow[] }>('GET', ticketsApi(hat, id) + '/sources'), [hat, id], true, true)
  const [edit, setEdit] = useState<Ticket | null>(null)
  const [tab, setTab] = useState<'Overview' | 'Activity' | 'Scope and permissions'>('Overview')
  const [answer, setAnswer] = useState('')
  const [resolution, setResolution] = useState('')
  const [stop, setStop] = useState<{ generation: number; version: number; evidence: string; confirmed: boolean } | null>(null)
  const [baseVersion, setBaseVersion] = useState<number | null>(null)
  const [transition, setTransition] = useState<{ status: TicketStatus; version: number; stopRun?: boolean } | null>(null)
  const [reason, setReason] = useState('')
  const [gateVersion, setGateVersion] = useState<number | null>(null)
  const [gateNote, setGateNote] = useState('')
  const [verification, setVerification] = useState('')
  const [expiry, setExpiry] = useState('')
  const [notice, setNotice] = useState('')
  const [handoff, setHandoff] = useState<{ url: string; version: number; snapshot: string } | null>(null)
  const [deleting, setDeleting] = useState<number | null>(null)
  const action = useWorkMutation(Boolean(stale || ticket.error || execution.error || sources.error))
  const { reload } = ticket
  const reloadExecution = execution.reload
  const reloadSources = sources.reload
  useEffect(() => {
    const refresh = () => {
      if (!document.hidden) {
        reload()
        reloadExecution()
        reloadSources()
      }
    }
    const timer = window.setInterval(refresh, 12000)
    window.addEventListener('focus', refresh)
    return () => {
      clearInterval(timer)
      window.removeEventListener('focus', refresh)
    }
  }, [reload, reloadExecution, reloadSources])
  function accepted(t: Ticket) {
    ticket.set(t)
    reload()
    reloadExecution()
    onChange()
    setEdit(null)
    setNotice('Ticket updated.')
  }
  async function patch(t: Ticket, fields: object, version = t.version) {
    const updated = await action.send<Ticket>('PATCH', ticketsApi(hat, id), { ...fields, expected_version: version })
    if (updated) accepted(updated)
    return updated
  }
  const t = ticket.data
  if (!t)
    return (
      <p role="status" className="list-note wk-note">
        {ticket.error || 'Loading ticket…'} {ticket.error && <Button small onClick={reload}>Retry</Button>}
      </p>
    )
  const projection = execution.data?.projection
  const mismatch = projection && projection.ticket_version !== t.version
  const refresh = () => { reload(); reloadExecution(); reloadSources(); onChange() }
  if (execution.accessDenied || sources.accessDenied) return <p role="alert">Access unavailable. <Button onClick={refresh}>Refresh</Button></p>
  if (stale || ticket.error || execution.error || sources.error || mismatch) return <>
    <p role="alert">Stale · {ticket.error || execution.error || sources.error || 'Refresh before acting.'} <Button onClick={refresh}>Refresh</Button></p>
    <h2>{t.title}</h2><p>{hatName} / {t.project} · v{t.version}</p><p>{t.next_action}</p>
  </>
  const children = list.filter((child) => child.hat_id === hat && child.parent_id === id)
  const parent = list.find((item) => item.id === t.parent_id)
  const attempts = [...(execution.data?.attempts ?? [])].sort((a, b) => b.generation - a.generation)
  const current = attempts[0]
  const proofAttempt = attempts.find(a => a.session_id && t.delivery?.actor === 'session:' + a.session_id)
  const uncertain = Boolean(execution.data?.uncertain_effect)
  const previousAnswer = execution.data?.previous_answer
  const sessionActive = t.status === 'working' || ['reserved', 'starting', 'running', 'stopping'].includes(current?.phase ?? '')
  const resolvingPause = t.status === 'paused' && uncertain
  const question = projection?.primary_reason === 'wait.delivery' ? '' : t.status === 'blocked' ? t.next_action : resolvingPause ? 'Verify the outcome of the previous external action before resuming.' : ''
  const finished = t.status === 'done' || t.status === 'cancelled'
  const state = ticketState[t.status]
  const manualRun = execution.data?.manual_run
  const runnerRevision = execution.data?.runner_revision
  const runBlocker = execution.data?.manual_run_blocker
  const runnableState = !t.manual_gate && !t.archived && (t.status === 'paused' || t.status === 'queued')
  const canRun = runnableState && !manualRun && !sessionActive && !uncertain && !runBlocker &&
    !t.dependency_blockers?.length && typeof runnerRevision === 'number'
  const canStopRun = Boolean(manualRun && manualRun.state !== 'stopping' && !finished)
  async function runNow() {
    if (!canRun) return
    const updated = await action.send<Ticket>('POST', execApi(hat, id) + '/run', {
      expected_version: t!.version,
      runner_revision: runnerRevision,
    })
    if (updated) {
      accepted(updated)
      setNotice('Manual run requested.')
    }
  }
  function startTransition(status: TicketStatus, stopRun = false) {
    setTransition({ status, version: t!.version, stopRun })
    setReason('')
    setVerification('')
    setExpiry('')
  }
  const menu = [
    { label: 'Edit ticket', run: () => setEdit(t) },
    ...(canRun ? [{ label: 'Run now', run: runNow, disabled: action.busy }] : []),
    ...(canStopRun ? [{ label: 'Stop', run: () => startTransition('paused', true), disabled: action.busy }] : []),
    ...(!manualRun && !finished && t.status !== 'paused' ? [{ label: 'Pause', run: () => startTransition('paused'), disabled: action.busy }] : []),
    ...(!t.manual_gate && ['paused', 'done', 'cancelled'].includes(t.status) && !resolvingPause ? [{ label: t.status === 'paused' ? 'Resume' : 'Reopen', run: () => startTransition('queued'), disabled: action.busy }] : []),
    ...(!finished && !t.manual_gate ? [{ label: 'Complete', run: () => startTransition('done'), disabled: action.busy }] : []),
    ...(!finished ? [{ label: 'Cancel ticket', run: () => startTransition('cancelled'), disabled: action.busy }] : []),
    ...(finished && t.manual_gate ? [{ label: 'Reopen gate', run: () => startTransition('paused'), disabled: action.busy }] : []),
    ...(finished ? [{ label: t.archived ? 'Restore from archive' : 'Archive', run: () => void patch(t, { archived: !t.archived }), disabled: action.busy }] : []),
    { label: 'Delete ticket', run: () => setDeleting(t.version), disabled: action.busy, danger: true },
  ]
  const linked: SourceRow[] = sources.data?.sources ?? (t.source ? [{ url: t.source.url, external_owner: null, observation: '' }] : [])
  const checkpoint = current?.checkpoint?.split(/\n\s*\n/)[0] ?? ''
  const tabs = ['Overview', 'Activity', 'Scope and permissions'] as const
  return (
    <>
      <header className="tk-card">
        <section className="tk-srcs" aria-label="Sources">
          <ul>
            {linked.length === 0 && (
              <li><SourceMark url={null} /><span className="tk-how">Added {ago(t.created_at, now)}</span></li>
            )}
            {linked.map((s) => {
              const ref = sourceRef(s.url)
              const origin = execution.data?.origin?.latest.url === s.url ? execution.data.origin : null
              return (
                <li key={s.url}>
                  {ref.href ? (
                    <a className="tk-link" href={ref.href} target="_blank" rel="noopener noreferrer" aria-label={`Open ${ref.title} in a new tab`}><SourceMark url={s.url} /><Icon name="arrow-right" size={12} /></a>
                  ) : (
                    <SourceMark url={s.url} />
                  )}
                  <span className="tk-how">{s.url === t.source?.url ? 'Ticket came from here' : 'Linked later'}</span>
                  {projection && <span className="tk-how">{origin ? originLabel(origin, now) : s.last_checked_at ? 'Checked ' + when(s.last_checked_at) : 'Link only · unverified'}</span>}
                  {!origin && <span className={'tk-state' + (s.issue ? ' tk-state-warn' : '')}>{sourceState(s)}</span>}
                </li>
              )
            })}
          </ul>
          <Link className="btn btn-ghost btn-sm" to={workLink(hat, { view: 'take', project: t.project, target: t.id })}><Icon name="plus" size={14} />Add source</Link>
        </section>
        <div className="tk-main">
          <div className="tk-head">
            <div className="tk-line">
              <StatusBadge status={state.status}>{statusLabel[t.status]}</StatusBadge>
              <span className="tk-id" title={id}>{shortId(id)}</span>
              <span className="tk-when">Updated {ago(t.updated_at, now)}</span>
              {t.archived && <span className="tk-when">Archived</span>}
            </div>
            <h2 className="tk-h">{t.title}</h2>
            {execution.data?.projection?.ticket_version === t.version && (
              <div className="tk-line tk-meta-line" aria-label="Execution status">
                {execution.data.projection.external_key && <bdi>{execution.data.projection.external_key}</bdi>}
                <span>{execution.data.projection.manual && 'Manual · '}{execution.data.projection.label}</span>
                {execution.data.projection.host_ready !== null && <span>{execution.data.projection.host_ready ? 'Host online' : 'Host offline'}</span>}
                {execution.data.projection.launch_confirmed !== null && <span>{execution.data.projection.launch_confirmed ? 'Runtime confirmed' : 'Runtime unconfirmed'}</span>}
              </div>
            )}
            <div className="tk-line tk-meta-line">
              <span>{hatName} / {t.project}</span>
              <span>{priorityLabels[t.priority] ?? 'Normal'}</span>
              {t.milestone && <span>{t.milestone}</span>}
              {t.plan_resources?.length ? <span>Planned resources · {t.plan_resources.join(', ')} (unreserved)</span> : null}
              {t.labels.map((l) => <span className="ui-label" key={l}>{l}</span>)}
            </div>
          </div>
          <div className="tk-acts">
            {current?.session_id && <Link className="btn btn-secondary" to={'/sessions/' + encodeURIComponent(current.session_id)}>Open session</Link>}
            <TicketMenu items={menu} />
          </div>
        </div>
      </header>
      {execution.data?.origin && <OriginPanel ticket={t} origin={execution.data.origin} reload={refresh} />}
      {projection && <section className="daily-facts" aria-label="Execution timeline">
        <strong>{projection.task_state} · {projection.execution_state}</strong>
        <span>{projection.primary_reason}{projection.next_check ? ' · Next check ' + when(projection.next_check) : ''}</span>
        <span>Last worker progress · {projection.last_progress_at ? when(projection.last_progress_at) : 'No report yet'}</span>
        {current && <span>Attempt {current.generation} · {current.phase} · {current.host_id || 'Host unavailable'} · {current.agent}</span>}
        {current?.launch && <span>Requested {current.launch.requested.model || 'default'} · Actual {current.launch.actual?.model || 'unknown'} · {current.launch.confirmed ? 'confirmed' : 'unconfirmed'}</span>}
        {t.status === 'done' && t.delivery && <span>Proof recorded {when(t.delivery.at)} · v{t.delivery.version}{proofAttempt ? ' · attempt ' + proofAttempt.generation : ''}</span>}
        {t.criteria.length > 0 && <span>{t.criteria.filter(c => c.evidence?.trim()).length}/{t.criteria.length} criteria with evidence</span>}
        {t.dependency_blockers?.map(b => <Link key={b.id} to={workLink(hat, {ticket: b.id})}>{b.title} · {statusLabel[b.status]}</Link>)}
        <Button small onClick={() => setTab('Activity')}>View attempts and activity</Button>
      </section>}
      {(ticket.error || action.error || execution.error) && (
        <p className="form-error wk-note" role="alert">
          {action.error || ticket.error || execution.error}{' '}
          <Button small onClick={() => { reload(); reloadExecution() }}>Refresh</Button>
        </p>
      )}
      {execution.data?.runtime_question && (
        <section className="ui-group wk-decision" aria-labelledby="dec">
          <div className="wk-dec-head"><Icon name="hand-raised" variant="16/solid" size={16} /><div><h3 id="dec">Your decision</h3><WorkMarkdown>{question}</WorkMarkdown></div></div>
          <div className="wk-dec-body"><Link className="btn btn-primary" to={'/sessions/' + encodeURIComponent(execution.data.runtime_question.session_id) + '?pending=' + encodeURIComponent(execution.data.runtime_question.pending_id)}>Answer in session</Link><span className="ui-hint">The session asked for a permission; it waits there.</span></div>
        </section>
      )}
      {projection?.worker_question && projection.primary_reason === 'operator.answer' && !uncertain
        ? <Link className="btn btn-primary" to={workLink(hat, { decision: 'answer', target: id })}>Review worker question</Link>
        : question && execution.data && !execution.data.runtime_question && !execution.data.stop_verification && (
        <section className="ui-group wk-decision work-question" aria-labelledby="dec">
          <div className="wk-dec-head"><Icon name="hand-raised" variant="16/solid" size={16} /><div><h3 id="dec">Your decision</h3><WorkMarkdown>{question}</WorkMarkdown></div></div>
          <form
            className="wk-dec-body"
            onSubmit={async (e) => {
              e.preventDefault()
              if ((baseVersion !== null && baseVersion !== t.version) || (uncertain && !resolution)) return
              const updated = await action.send<Ticket>('POST', execApi(hat, id) + '/answer', {
                expected_version: baseVersion ?? t.version,
                answer: answer.trim(),
                ...(uncertain ? { effect_resolution: resolution } : {}),
              })
              if (updated) {
                setResolution('')
                setAnswer('')
                setBaseVersion(null)
                accepted(updated)
              }
            }}
          >
            {checkpoint && !resolvingPause && <p className="wk-stands"><strong>Where it stands:</strong> <WorkMarkdown inline>{checkpoint}</WorkMarkdown></p>}
            {uncertain && (
              <Select label="Verified external outcome" required value={resolution} onChange={(e) => { setResolution(e.target.value); if (baseVersion === null) setBaseVersion(t.version) }}>
                <option value="">Choose observed outcome</option>
                <option value="verified_applied">The action took effect</option>
                <option value="verified_not_applied">The action did not take effect</option>
                <option value="verified_safe_retry">Repeating the action is safe</option>
              </Select>
            )}
            {previousAnswer && !uncertain && !answer && baseVersion === null && (
              <div className="wk-previous">
                <span className="field-label">Previous answer</span>
                <WorkMarkdown>{previousAnswer.answer}</WorkMarkdown>
                <Button small type="button" disabled={action.busy} onClick={async () => {
                  const updated = await action.send<Ticket>('POST', execApi(hat, id) + '/answer', { expected_version: t.version, previous_answer_version: previousAnswer.version })
                  if (updated) accepted(updated)
                }}>Resume with previous answer</Button>
              </div>
            )}
            <Textarea label="Answer" value={answer} required onChange={(e) => { setAnswer(e.target.value); if (baseVersion === null) setBaseVersion(t.version) }} />
            {baseVersion !== null && baseVersion !== t.version ? (
              <div className="wk-actions"><Button onClick={() => { setResolution(''); setAnswer(''); setBaseVersion(null) }}>Review changed question</Button></div>
            ) : (
              <div className="wk-actions">
                <Button type="submit" variant="primary" disabled={action.busy || !answer.trim() || Boolean(uncertain && !resolution)}>{resolvingPause ? 'Resolve and resume' : 'Send and continue'}</Button>
                <span className="ui-hint">A new session starts with your answer.</span>
              </div>
            )}
          </form>
        </section>
      )}
      {execution.data?.stop_verification && (
        <section className="ui-group wk-form-group" aria-label="Verify previous session stopped">
          <div className="wk-dec-head"><Icon name="exclamation-triangle" variant="16/solid" size={16} /><div><h3>Verify the previous session stopped</h3><p className="wk-muted">Before the next round starts, confirm the earlier process can no longer act. <AttemptSession sessionId={execution.data.stop_verification.session_id} label="Inspect the previous session" /></p></div></div>
          <div className="wk-dec-body">
            {stop ? (
              <form
                className="wk-inline-form"
                onSubmit={async (e) => {
                  e.preventDefault()
                  if (!stop.confirmed || !stop.evidence.trim() || stop.generation !== execution.data?.stop_verification?.generation || stop.version !== t.version) return
                  const updated = await action.send<Ticket>('POST', execApi(hat, id) + '/confirm-stop', { confirmed: true, generation: stop.generation, expected_version: stop.version, evidence: stop.evidence.trim() })
                  if (updated) { setStop(null); accepted(updated) }
                }}
              >
                <Textarea label="Evidence that the session stopped" required value={stop.evidence} onChange={(e) => setStop({ ...stop, evidence: e.target.value })} />
                <label className="wk-check">
                  <input type="checkbox" className="ui-box" required checked={stop.confirmed} onChange={(e) => setStop({ ...stop, confirmed: e.target.checked })} />
                  I verified the previous process can no longer act
                </label>
                {stop.version !== t.version && <p className="ui-callout ui-callout-warn">The ticket changed. Cancel and review the current attempt.</p>}
                <div className="wk-actions">
                  <Button type="submit" variant="primary" disabled={!stop.confirmed || !stop.evidence.trim() || action.busy || stop.version !== t.version || execution.data.stop_verification.generation !== stop.generation}>Confirm previous session stopped</Button>
                  <Button onClick={() => setStop(null)}>Cancel</Button>
                </div>
              </form>
            ) : (
              <div className="wk-actions"><Button onClick={() => setStop({ generation: execution.data!.stop_verification!.generation, version: t.version, evidence: '', confirmed: false })}>Record stop verification</Button></div>
            )}
          </div>
        </section>
      )}
      {!question && !execution.data?.stop_verification && execution.data && !finished && (
        <div className={`sbar sbar-${t.status}`}>
          <Icon name={state.icon} variant="16/solid" size={18} />
          <div>
            {manualRun?.state === 'stopping' ? (
              <>
                <strong>Stopping manual run</strong>
                <span>{execution.data.reason || 'Waiting for the session to stop.'}</span>
              </>
            ) : manualRun?.state === 'queued' ? (
              <>
                <strong>Manual run queued</strong>
                <span>{execution.data.reason || 'The selected ticket will start when the project runner has a free place.'}</span>
              </>
            ) : t.status === 'working' ? (
              <>
                <strong>{manualRun ? 'Manual run in progress' : checkpoint ? <WorkMarkdown inline>{checkpoint}</WorkMarkdown> : 'A session works on this ticket'}</strong>
                <span>{current ? `Attempt ${current.generation}, ${current.phase}, started ${ago(current.started_at, now)}` : 'Waiting for the session to report'}</span>
              </>
            ) : t.status === 'queued' ? (
              <>
                <strong>Waits for a free place</strong>
                <span>{execution.data.reason || (execution.data.enabled ? 'Starts when a place in the project is free.' : 'Automatic start is off for this project.')}</span>
              </>
            ) : t.status === 'waiting' ? (
              <>
                <strong>{current?.next_check ? `Checks at ${clockTime(new Date(current.next_check * 1000).toISOString())}` : 'Waiting on something outside Hennery'}</strong>
                <span>{execution.data.reason ? <WorkMarkdown inline>{execution.data.reason}</WorkMarkdown> : t.next_action ? <WorkMarkdown inline>{t.next_action}</WorkMarkdown> : 'The next check decides what happens.'}</span>
              </>
            ) : (
              <>
                <strong>{t.manual_gate ? 'Manual GO gate' : 'Paused'}</strong>
                <span>{t.next_action ? <WorkMarkdown inline>{t.next_action}</WorkMarkdown> : t.manual_gate ? 'Waiting for operator approval.' : 'Use Run now for a manual run, or Resume to queue for automatic start.'}</span>
              </>
            )}
            {runnableState && !manualRun && t.dependency_blockers?.length ? (
              <span className="wk-run-reason">Waiting for {t.dependency_blockers.map((blocker) => blocker.title).join(', ')}.</span>
            ) : runnableState && !manualRun && runBlocker ? (
              <span className="wk-run-reason">{runBlocker}</span>
            ) : null}
          </div>
          <div>
            {canRun && <Button small variant="primary" disabled={action.busy} onClick={() => void runNow()}>Run now</Button>}
            {canStopRun && <Button small disabled={action.busy} onClick={() => startTransition('paused', true)}>Stop</Button>}
            {t.status === 'working' && !manualRun && <Button small disabled={action.busy} onClick={() => startTransition('paused')}>Pause</Button>}
            {t.status === 'paused' && !resolvingPause && !t.manual_gate && <Button small disabled={action.busy} onClick={() => startTransition('queued')}>Resume</Button>}
            {t.status === 'queued' && !execution.data.enabled && !manualRun && <Link className="btn btn-secondary btn-sm" to={workLink(hat, { view: 'rules', project: t.project })}>Project rules</Link>}
          </div>
        </div>
      )}
      {execution.data?.enabled === false && !(manualRun || projection?.manual) && ['working', 'waiting'].includes(t.status) && (
        <p className="ui-callout ui-callout-warn">Automatic execution is disabled. <Link to={workLink(hat, { view: 'rules', project: t.project })}>Project rules</Link></p>
      )}
      {t.manual_gate && t.status === 'paused' && (
        projection ? projection.primary_reason === 'operator.go'
          ? <Link className="btn btn-primary" to={workLink(hat, { decision: 'go', target: id })}>Review GO</Link>
          : <p>GO unavailable · {projection.label}</p>
        : gateVersion === null
          ? <Button small disabled={!execution.data || action.busy || Boolean(t.dependency_blockers?.length)} onClick={() => setGateVersion(t.version)}>Review GO</Button>
          : <form className="ui-group wk-form-group" aria-label="Approve GO" onSubmit={async (event) => {
              event.preventDefault()
              const approved = await action.send<Ticket>('POST', execApi(hat, id) + '/go', {
                expected_version: gateVersion, note: gateNote.trim(),
              })
              if (approved) {
                accepted(approved)
                setGateVersion(null)
                setGateNote('')
              }
            }}>
              <label>Verification note<textarea required maxLength={8000} value={gateNote} onChange={(event) => setGateNote(event.target.value)} /></label>
              <Button type="submit" disabled={action.busy || !gateNote.trim()}>Approve GO</Button>
              <Button type="button" onClick={() => setGateVersion(null)}>Back</Button>
            </form>
      )}
      {transition && (
        <form
          className="ui-group wk-form-group"
          aria-label={transition.stopRun ? 'Stop manual run' : statusLabel[transition.status]}
          onSubmit={async (e) => {
            e.preventDefault()
            const update = await patch(
              t,
              {
                status: transition.status,
                ...(transition.status === 'done'
                  ? {
                      result: reason.trim(),
                      ...(externalDelivery(reason) && verification.trim()
                        ? { result_check: { state: 'available', note: verification.trim(), expires_at: expiry ? Math.floor(new Date(expiry).getTime() / 1000) : null } }
                        : {}),
                    }
                  : { next_action: reason.trim() }),
                ...(transition.status === 'queued' ? { archived: false } : {}),
              },
              transition.version
            )
            if (update) setTransition(null)
          }}
        >
          <div className="wk-dec-head"><Icon name={ticketState[transition.status].icon} variant="16/solid" size={16} /><div><h3>{transition.stopRun ? 'Stop manual run' : transition.status === 'queued' ? (t.status === 'paused' ? 'Resume' : 'Send back') : transition.status === 'done' ? 'Complete' : transition.status === 'paused' ? 'Pause' : 'Cancel ticket'}</h3></div></div>
          <div className="wk-dec-body">
            <Textarea required autoFocus label={transition.status === 'done' ? 'Result and evidence' : transition.status === 'queued' ? 'Note for the next round' : 'Reason or next move'} value={reason} onChange={(e) => setReason(e.target.value)} />
            {transition.status === 'done' && externalDelivery(reason) && (
              <>
                <Input label="Confirm access to the external result" hint="A current GitHub observation can confirm access automatically. Otherwise open each link and record what you verified." required={Boolean(t.require_operator_access || expiry)} value={verification} onChange={(e) => setVerification(e.target.value)} />
                <Input label="Known expiry (optional)" type="datetime-local" value={expiry} onChange={(e) => setExpiry(e.target.value)} />
              </>
            )}
            <div className="wk-actions">
              <Button type="submit" variant="primary" disabled={action.busy || !reason.trim()}>Confirm</Button>
              <Button onClick={() => setTransition(null)}>Back</Button>
            </div>
          </div>
        </form>
      )}
      {t.result && (
        <ResultPanel hat={hat} ticket={t} busy={action.busy} update={async (fields, version) => Boolean(await patch(t, fields, version))} />
      )}
      {finished && (
        <div className="wk-actions wk-finish">
          {t.status === 'done' && !t.archived && <Button variant="primary" disabled={action.busy} onClick={() => void patch(t, { archived: true })}>Accept and archive</Button>}
          {!t.manual_gate && !resolvingPause && <Button disabled={action.busy} onClick={() => startTransition('queued')}>{t.status === 'done' ? 'Send back with a note' : 'Reopen'}</Button>}
          {t.status === 'cancelled' && !t.archived && <Button disabled={action.busy} onClick={() => void patch(t, { archived: true })}>Archive</Button>}
          {t.archived && <Button disabled={action.busy} onClick={() => void patch(t, { archived: false })}>Restore from archive</Button>}
        </div>
      )}
      {notice && <p role="status" className="wk-muted">{notice}</p>}
      <div className="ui-tabs wk-tabs" role="group" aria-label="Ticket sections">
        {tabs.map((name) => <button key={name} type="button" className="ui-tab" aria-pressed={tab === name} onClick={() => setTab(name)}>{name}</button>)}
      </div>
      {tab === 'Overview' && (
        <div className="wk-overview wk-cols">
          <div className="wk-main">
          {t.description ? <div className="wk-desc"><WorkMarkdown>{t.description}</WorkMarkdown></div> : <p className="wk-muted">No details beyond the title.</p>}
          <section className="wk-sec" aria-label="Steps">
            <SectionHead title="Steps" count={t.steps.length ? `${t.steps.filter((s) => s.done).length} of ${t.steps.length}` : undefined}>
              <button type="button" className="btn btn-link" onClick={() => setEdit(t)}>Edit</button>
            </SectionHead>
            {t.steps.length === 0 ? (
              <p className="wk-muted">No steps yet. The agent plans its own.</p>
            ) : (
              <ul className="ui-steps">
                {t.steps.map((s, i) => (
                  <li key={i} className={s.done ? 'done' : undefined}>
                    <input type="checkbox" className="ui-box" aria-label={s.text} checked={s.done} disabled={action.busy} onChange={(e) => void patch(t, { steps: t.steps.map((step, j) => (j === i ? { ...step, done: e.target.checked } : step)) })} />
                    <span><WorkMarkdown inline>{s.text}</WorkMarkdown></span>
                  </li>
                ))}
              </ul>
            )}
          </section>
          <Criteria entries={t.criteria} version={t.version} disabled={action.busy} update={async (criteria, version) => Boolean(await patch(t, { criteria }, version))} />
          </div>
          <div className="wk-side">
          {!finished && execution.data && <NextRoundInstructions hat={hat} ticket={t} instructions={execution.data.instructions ?? []} accepted={accepted} />}
          <section className="wk-sec" aria-label="Sub-tickets">
            <SectionHead title="Sub-tickets" count={children.length ? `${children.filter((c) => c.status === 'done').length} of ${children.length}` : undefined}>
              <Link className="btn btn-link" to={workLink(hat, { view: 'new', parent: id, project: t.project })}>Add</Link>
            </SectionHead>
            {t.parent_id && <p className="wk-muted">Part of <Link to={workLink(hat, { ticket: t.parent_id })}>{parent?.title || shortId(t.parent_id)}</Link></p>}
            {children.length > 0 && (
              <ul className="wk-plain">
                {children.map((c) => <li key={c.id}><Icon name={ticketState[c.status].icon} variant="16/solid" size={16} /><Link to={workLink(hat, { ticket: c.id })}>{c.title}</Link><span className="wk-muted">{statusLabel[c.status]}</span></li>)}
              </ul>
            )}
          </section>
          {t.dependencies?.length > 0 && (
            <section className="wk-sec" aria-label="Dependencies">
              <SectionHead title="Depends on" />
              <ul className="wk-plain">
                {t.dependencies.map((dep) => (
                  <li key={dep}><Link to={workLink(hat, { ticket: dep })}>{list.find((other) => other.id === dep)?.title ?? shortId(dep)}</Link>{t.dependency_blockers?.find((b) => b.id === dep) && <span className="wk-muted">Pending</span>}</li>
                ))}
              </ul>
            </section>
          )}
          </div>
        </div>
      )}
      {tab === 'Activity' && (
        <div className="wk-overview">
          <section className="wk-sec" aria-label="Attempts">
            <SectionHead title="Attempts" count={attempts.length ? String(attempts.length) : undefined} />
            {execution.data && <p className="wk-muted">{execution.data.enabled ? 'Automatic execution is on for this project.' : 'Automatic execution is off for this project.'}</p>}
            {execution.data?.projection?.outcome_limit && <p className="wk-muted">Attempts used {execution.data.projection.generation ?? 0} · Automatic limit {execution.data.projection.outcome_limit}. Further attempts require operator Run now.</p>}
            {attempts.length === 0 ? <p className="wk-muted">No session has worked on this ticket yet.</p> : (
              <ol className="wk-plain wk-attempts">
                {attempts.map((a) => (
                  <li key={a.generation}>
                    <div><strong>Attempt {a.generation} · {a.phase}</strong><span className="wk-muted">{when(a.started_at)} · <AttemptSession sessionId={a.session_id} /></span></div>
                    {a.launch && <p className="wk-muted">
                      {a.launch.error ? 'Runtime settings rejected' : a.launch.confirmed ? 'Runtime settings confirmed' : 'Runtime settings awaiting confirmation'}
                      {a.launch.requested.model ? ` · ${a.launch.requested.model}` : ''}
                      {a.launch.requested.mode ? ` · ${a.launch.requested.mode === 'agent-full-access' ? 'Full Access' : a.launch.requested.mode}` : ''}
                      {` · Actual model: ${a.launch.actual?.model || 'unknown'} · Mode: ${a.launch.actual?.mode || 'unknown'}`}
                      {a.launch.error ? ` · ${a.launch.error.replaceAll('_', ' ')}` : ''}
                    </p>}
                    {a.outcome_check && <div className="wk-muted wk-plain-text">
                      <p>GitHub check · {a.outcome_check.state.replaceAll('_', ' ')} · {when(a.outcome_check.at)}</p>
                      <p>Requested head {a.outcome_check.head}</p>
                      {a.outcome_check.observed_head && <p>Observed head {a.outcome_check.observed_head}</p>}
                      {a.outcome_check.revision && <p>Evidence digest {a.outcome_check.revision}</p>}
                      <p>CI {a.outcome_check.ci ?? 'unknown'} · Review {a.outcome_check.review ?? 'unknown'} · Ticket v{a.outcome_check.version}</p>
                    </div>}
                    {a.feedback && <div className="wk-muted wk-plain-text">
                      <p>{{ ci: 'CI', review: 'Review', network: 'Network', provider_limit: 'Provider limit' }[a.feedback.reason]} · {a.feedback.exhausted ? 'Recheck limit reached' : 'Recheck ' + a.feedback.round + ' of 6'}</p>
                      {a.feedback.source && <p>{a.feedback.source}</p>}
                      {a.feedback.observed_head && <p>Worker-reported head {a.feedback.observed_head}</p>}
                      {a.feedback.scheduled_at && <p>Scheduled for {when(a.feedback.scheduled_at)}</p>}
                    </div>}
                    {a.checkpoint && <details><summary aria-label={`Checkpoint for attempt ${a.generation}`}>Checkpoint</summary><WorkMarkdown>{a.checkpoint}</WorkMarkdown></details>}
                  </li>
                ))}
              </ol>
            )}
          </section>
          <TicketHistory hat={hat} ticket={t} />
        </div>
      )}
      {tab === 'Scope and permissions' && (
        <div className="wk-overview">
          <section className="wk-sec" aria-label="Original request"><SectionHead title="Original request" /><WorkMarkdown>{t.original_request || t.title}</WorkMarkdown></section>
          <section className="wk-sec" aria-label="What agents may do"><SectionHead title="What agents may do without asking" /><WorkMarkdown>{t.authority || 'External actions require permission.'}</WorkMarkdown>{t.require_operator_access && <p className="wk-muted">You verify access to external results before the ticket closes.</p>}</section>
          <section className="wk-sec" aria-label="Linked work">
            <SectionHead title="Linked work"><Link className="btn btn-link" to={workLink(hat, { view: 'take', project: t.project, target: t.id })}>Add source</Link></SectionHead>
            {sources.error && <p className="form-error" role="status">{sources.error} <Button small onClick={sources.reload}>Retry sources</Button></p>}
            {linked.length === 0 && <p className="wk-muted">Nothing outside Hennery is linked to this ticket.</p>}
            <ul className="wk-plain wk-linked">
              {linked.map((s) => (
                <li key={s.url}>
                  <div><SourceLink url={s.url} /></div>
                  {s.external_owner && <p>External steward · {s.external_owner}</p>}
                  {s.observation && <SourceObservation url={s.url} text={s.observation} />}
                  {s.issue && <p className="ui-callout ui-callout-warn">{s.issue}{s.coverage_gap_since && ' · Coverage gap since ' + when(s.coverage_gap_since)}</p>}
                  {s.last_checked_at && <p className="wk-muted">Last observed {when(s.last_checked_at)}</p>}
                  {s.handoff_required && !s.can_take_over && <p className="wk-muted">Awaiting external handoff.</p>}
                  {s.can_take_over && s.snapshot && (handoff?.url === s.url ? (
                    <div className="wk-actions">
                      <p>Assign responsibility for this source to this ticket?</p>
                      <Button small disabled={action.busy || handoff.version !== t.version || handoff.snapshot !== s.snapshot} onClick={async () => {
                        const result = await action.send('POST', ticketsApi(hat, id) + '/sources/handoff', { url: s.url, expected_version: handoff.version, snapshot: handoff.snapshot, confirmed: true })
                        if (result !== undefined) { setHandoff(null); reload(); reloadSources(); onChange() }
                      }}>Confirm handoff</Button>
                      <Button small onClick={() => setHandoff(null)}>Back</Button>
                    </div>
                  ) : (
                    <Button small onClick={() => setHandoff({ url: s.url, snapshot: s.snapshot!, version: t.version })}>Take responsibility</Button>
                  ))}
                </li>
              ))}
            </ul>
          </section>
        </div>
      )}
      {edit && (
        <TicketDialog hat={hat} ticket={edit} project={edit.project} parent={edit.parent_id} tickets={list} saved={accepted} cancel={() => setEdit(null)} />
      )}
      {deleting !== null && (
        <ConfirmDialog
          title="Delete this ticket?"
          confirm="Delete ticket"
          danger
          disabled={sessionActive}
          action={async () => {
            await client.request('DELETE', execApi(hat, id) + '?' + new URLSearchParams({ expected_version: String(deleting) }))
            onChange()
            navigate(workLink(hat))
          }}
          onClose={() => setDeleting(null)}
        >
          {sessionActive ? (
            <p>A session is still working on this ticket. Pause it and wait until the session stops.</p>
          ) : (
            <p>Remove <bdi>{t.title}</bdi> with its history, checkpoints and instructions. This cannot be undone. Rules will not recreate a ticket for its linked source; linking that source again resumes tracking.</p>
          )}
        </ConfirmDialog>
      )}
    </>
  )
}

function TicketHistory({ hat, ticket }: { hat: string; ticket: Ticket }) {
  const client = useClient()
  const [before, setBefore] = useState<number | null>(null)
  type Page = { history: NonNullable<Ticket['history']>; next_before: number | null }
  const page = useResource(
    async () =>
      before
        ? client.request<Page>('GET', ticketsApi(hat, ticket.id) + '/history?' + new URLSearchParams({ before: String(before), limit: '100' }))
        : { history: [], next_before: null },
    [hat, ticket.id, before]
  )
  const entries = before ? (page.data?.history ?? []) : (ticket.history ?? [])
  const next = before ? page.data?.next_before : entries.length === 200 ? entries[199].version : null
  return (
    <section className="wk-sec" aria-label="History">
      <SectionHead title="History" />
      {page.error && <p role="alert" className="form-error">{page.error} <Button small onClick={page.reload}>Retry history</Button></p>}
      {entries.length === 0 && <p className="wk-muted">No changes recorded.</p>}
      <ol className="wk-plain wk-history">
        {entries.map((h) => <li key={h.version}><WorkMarkdown>{h.summary}</WorkMarkdown><span className="wk-muted">{h.actor} · {when(h.at)}</span></li>)}
      </ol>
      <div className="wk-actions">
        {next && <Button small onClick={() => setBefore(next)}>Earlier changes</Button>}
        {before && <Button small onClick={() => setBefore(null)}>Latest changes</Button>}
      </div>
    </section>
  )
}
