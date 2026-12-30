// One row of the session list (redesign 2026-12 §4; frontend spec §5): a
// state icon, the title with the branch under it (and the hat's letter
// when the list spans hats), what the session does now, its host, agent
// and model, and when it last changed. A phone (`phone`) has two lines of
// its own: the title with a short time, then the agent, the model, the
// host where it tells rows apart, and a state only when it says
// something (a parked session's pause icon is enough; no "Resume"); its
// family chip counts the children, their states stay in its description. The
// title is the link to the session, so a new tab works; the row's other
// cells belong to the same link by its stretched hit area. Unseen rows
// carry a bold title. A failed session's reason is on the icon's hover,
// and a tap on "Why it failed" beside the link shows it (a button inside
// the link would open the session).
import { memo, useState, type ReactNode } from 'react'
import type { SessionSummary } from '../generated/view'
import type { HatItem } from '../generated/protocol'
import { agentLabel, modelLabel } from '../lib/agent'
import { BackgroundCount } from './BackgroundTasks'
import { needsOperator, statusOf, type Marker } from '../lib/status'
import { dueTime } from '../lib/scheduled'
import { basename, relTime, relTimeShort } from '../lib/time'
import { Link } from '../router'
import { StatusIcon } from './StatusIcon'
import { Icon as Glyph } from './ui'
import { useSessionName } from './SessionNames'
import SessionRowMenu from './SessionRowMenu'
import { useListSessionActions } from './SessionListActions'
import { HatLetter } from './HatSwitch'
import { AttentionLine } from './AttentionPreview'

export function sessionPath(id: string): string {
  return `/sessions/${encodeURIComponent(id)}`
}

/** The row's title and its second line's place. */
export function rowText(s: SessionSummary): { title: string; where: string } {
  const dir = basename(s.cwd)
  const title = s.title || dir || s.session_id
  const where = s.git_branch || dir
  return { title, where: where === title ? '' : where }
}

/** What a phone's second line says of a state: nothing of idle, of parked
 *  (the pause icon says it) or of background work (the counter says it). */
export function phoneState(status: Marker): string | undefined {
  if (status.tone === 'background') return undefined
  if (status.tone === 'idle' && (status.label === 'Idle' || status.label === 'Parked')) return undefined
  return status.label
}

export interface RowSelection { checked: boolean; disabled: boolean; onCheckedChange: (checked: boolean) => void }
interface Props {
  session: SessionSummary
  selected: boolean
  selection?: RowSelection
  /** The host's name; a phone passes it only where the group spans hosts. */
  hostName?: string
  /** The session's hat, shown as its letter when the list spans hats. */
  hat?: HatItem
  /** The list's clock (`useNow`): the relative time moves with it. */
  now: number
  /** The phone's two-line row (the list's media query, `max-width: 767px`). */
  phone?: boolean
  indent?: boolean
  childrenCount?: number
  childrenStatus?: string
  expanded?: boolean
  onToggleChildren?: (id: string) => void
}

function SessionRow({ session, selected, selection, hostName, hat, now, phone = false, indent, childrenCount = 0, childrenStatus, expanded = false, onToggleChildren }: Props) {
  const [why, setWhy] = useState(false)
  const actions = useListSessionActions()
  const status = statusOf(session)
  const name = useSessionName(session)
  const title = name.text, place = session.git_branch || basename(session.cwd)
  const where = place === title ? '' : place
  const reason = status.tone === 'fail' ? session.failure_reason : undefined
  const markerTitle = reason ? `${status.label}: ${reason}` : status.label
  const parked = status.resume
  // What an idle or parked session does next by itself. The collector names
  // no time for one the operator parked: that one waits for them.
  const next = status.tone === 'idle' && session.next_scheduled_at !== undefined && !session.presumed_parked && <span className="sess-next"><Glyph name="clock" size={14} />{session.next_scheduled_at > now ? `Next turn ${dueTime(session.next_scheduled_at, now)}` : 'Next turn is due'}</span>
  const rowClass = 'srow sess-item' + (phone ? ' srow-phone' : '') + (session.unseen ? ' new' : '') + (selection ? ' sel sess-selecting' : '') + (selected ? ' on' : '') + (indent ? ' s-child sess-child' : '')
  const onContextMenu = (event: React.MouseEvent<HTMLDivElement>) => {
    const trigger = event.currentTarget.querySelector<HTMLButtonElement>('.session-row-actions button')
    if (actions && trigger) { event.preventDefault(); actions.show(session, trigger) }
  }
  const checkbox = selection && <label className="session-checkbox srow-check"><input type="checkbox" aria-label={`Select ${title}`} checked={selection.checked} disabled={selection.disabled || session.lifecycle === 'closed'} onChange={event => selection.onCheckedChange(event.target.checked)} /></label>
  const row1 = <span className="sess-row1">
    {indent && <span className="sess-branch" aria-hidden="true">↳</span>}
    {session.unseen && <span className="unseen-dot" role="img" aria-label="Unseen" title="New activity you have not seen" />}
    <span className="sess-name"><bdi className={name.provisional ? 'session-name-provisional' : undefined}>{title}</bdi></span>
    {hat && <HatLetter name={hat.name} colour={hat.colour} small />}
  </span>
  const link = (children: ReactNode) => <Link to={sessionPath(session.session_id)} data-session-link className={'sess' + (selected ? ' active' : '') + (session.unseen ? ' session-unseen' : '')} aria-current={selected ? 'page' : undefined}>{children}</Link>
  const chip = (inner: ReactNode) => childrenCount > 0 && <button type="button" className="sess-children" disabled={selection?.disabled} aria-expanded={expanded} aria-label={`↳ ${childrenCount} ${childrenCount === 1 ? 'child' : 'children'}`} aria-description={childrenStatus || undefined} title={childrenStatus || 'Open the family to review child sessions'} onClick={() => onToggleChildren?.(session.session_id)}>{inner}</button>
  const chipText = <><span>↳ {childrenCount} {childrenCount === 1 ? 'child' : 'children'}</span>{childrenStatus && <span className="sess-children-status">{childrenStatus}</span>}</>
  const whyButton = reason && <button type="button" className="sess-why" aria-expanded={why} onClick={() => setWhy(open => !open)}>Why it failed</button>
  const reasonText = reason && why && <p className="sess-reason"><bdi>{reason}</bdi></p>
  if (phone) {
    const said = phoneState(status)
    return <div className={rowClass} data-session-id={session.session_id} onContextMenu={onContextMenu}>
      {checkbox}
      <StatusIcon status={status} title={markerTitle} />
      <span className="s-t">
        {link(row1)}
        <span className="s-l sess-time" title={relTime(session.last_event_at, now)}>{relTimeShort(session.last_event_at, now)}</span>
      </span>
      {chip(<span className="sess-children-pill"><span>↳ {childrenCount} {childrenCount === 1 ? 'child' : 'children'}</span></span>)}
      <span className="s-m sess-meta">
        <span className="sess-meta-agent"><bdi>{agentLabel(session.agent)}</bdi></span>
        <span className="sess-meta-rest">
          {session.model && <><span className="sess-sep">{' · '}</span><span className="sess-meta-model" title={session.model}><bdi>{modelLabel(session.model)}</bdi></span></>}
          {hostName && <><span className="sess-sep">{' · '}</span><span className="sess-meta-host"><bdi>{hostName}</bdi></span></>}
          {next && <><span className="sess-sep">{' · '}</span>{next}</>}
          {said && !next && <><span className="sess-sep">{' · '}</span><span className={'sess-meta-state row-status row-status-' + status.tone + (status.tone === 'attn' ? ' s-ask' : '')}>{status.tone === 'attn' && needsOperator(session) ? <AttentionLine session={session} /> : said}</span></>}
        </span>
        <BackgroundCount value={session.background} stale={session.presumed_parked} />
      </span>
      {whyButton}
      {reasonText}
      {!selection && <SessionRowMenu session={session} />}
    </div>
  }
  return <div className={rowClass} data-session-id={session.session_id} onContextMenu={onContextMenu}>
    {checkbox}
    <StatusIcon status={status} title={markerTitle} />
    <span className="s-t">
      {link(<>
        {row1}
        {where && <small className="sess-where"><bdi>{where}</bdi></small>}
      </>)}
      {chip(chipText)}
      {reason && <>
        {whyButton}
        {reasonText}
      </>}
    </span>
    <span className={'s-d row-status row-status-' + status.tone + (status.tone === 'attn' ? ' s-ask' : '')}>
      {status.tone === 'attn' && needsOperator(session) ? <AttentionLine session={session} /> : next ? next : parked ? <span>{status.label === 'Host offline' ? 'Host offline, resumes when it returns' : 'Parked, resumes when you write'}</span> : <span className={'sess-flag sess-flag-' + status.tone}>{status.label}</span>}
      <BackgroundCount value={session.background} stale={session.presumed_parked} />
      {parked && <span className="sess-resume">Resume</span>}
    </span>
    <span className="s-h sess-machine"><bdi className="sess-cell-truncate" title={hostName}>{hostName || 'Unknown host'}</bdi></span>
    <span className="s-a sess-agent"><bdi className="sess-cell-truncate" title={session.model}>{agentLabel(session.agent)}</bdi>{session.model && <small><bdi>{modelLabel(session.model)}</bdi></small>}</span>
    <span className="s-l sess-time">{relTime(session.last_event_at, now)}</span>
    {!selection && <SessionRowMenu session={session} />}
  </div>
}
export default memo(SessionRow)
