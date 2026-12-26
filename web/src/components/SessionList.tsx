// The session list (redesign 2026-12 §4): a bar of status tabs, search,
// sort and filters; then, in "All", a "Needs you" box with the question
// in each row; then a section per hat (or per host) holding a box per
// project of rows. The rail names the page; a phone has its own header
// with the hat switch under it. Rows are windowed (`PAGE_ROWS` at a
// time); families fold under their root.
import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode } from 'react'
import { useNow } from '../hooks/useNow'
import type { SessionSummary } from '../generated/view'
import type { HatItem } from '../generated/protocol'
import { BUCKET_ORDER, basename, bucketOf, type Bucket } from '../lib/time'
import { compareStarted, overviewGroups, projectLabel, withFamilyParents } from '../lib/sessionGroups'
import { matchesStatus, needsOperator } from '../lib/status'
import { Link, useLocation } from '../router'
import { useMediaQuery } from '../hooks/useMediaQuery'
import { useAccentStyle } from '../lib/theme'
import { Icon, useModalLayer } from './ui'
import { useRegisterAction } from '../app-actions'
import SessionRow, { type RowSelection } from './SessionRow'
import SessionListActions from './SessionListActions'
import SessionBulkActions from './SessionBulkActions'
import HatSwitch from './HatSwitch'
import SessionFilters, { FilterPanel, StatusTabs } from './SessionFilters'
import { useSessionScope } from './SessionScope'
import { AttentionPreviews } from './AttentionPreview'
import FirstSteps from './FirstSteps'
export const PAGE_ROWS = 50
export const CLOCK_MS = 60_000
const EXPANDED_KEY = 'hennery.expandedFamilies'
const COLLAPSED_KEY = 'hennery.collapsedProjects'
function rememberedSet(key: string): Set<string> {
  try { const value: unknown = JSON.parse(sessionStorage.getItem(key) ?? '[]'); return new Set(Array.isArray(value) ? value.filter((id): id is string => typeof id === 'string') : []) } catch { return new Set() }
}
function childPriority(s: SessionSummary) { return needsOperator(s) ? 0 : s.activity === 'running' ? 1 : 2 }
function childPreview(children: SessionSummary[], sort: string) {
  return [...children].sort((a, b) => (sort === 'attention' ? childPriority(a) - childPriority(b) : 0) || (sort !== 'started' ? (Date.parse(b.last_event_at) || 0) - (Date.parse(a.last_event_at) || 0) : 0) || compareStarted(a, b)).slice(0, 5)
}
// Retained for consumers of the old calendar helper; overview uses hats/hosts.
export function byDay(rows: readonly SessionSummary[], now: number): [Bucket, SessionSummary[]][] {
  const days = new Map<Bucket, SessionSummary[]>()
  for (const row of rows) { const key = bucketOf(row.last_event_at, now); const group = days.get(key) ?? []; group.push(row); days.set(key, group) }
  return BUCKET_ORDER.filter(key => days.has(key)).map(key => [key, days.get(key)!])
}
/** Local J/K only: focus moves within visible links, never activates them. */
export function moveListFocus(event: KeyboardEvent<HTMLElement>) {
  if (event.defaultPrevented || event.repeat || event.nativeEvent.isComposing || event.altKey || event.metaKey || event.ctrlKey || event.shiftKey || !['j', 'k'].includes(event.key)) return
  if ((event.target as HTMLElement).closest('input, textarea, select, [contenteditable], [role="textbox"], [role="combobox"], [role="searchbox"]')) return
  const links = [...event.currentTarget.querySelectorAll<HTMLElement>('[data-session-link]')].filter(link => !link.closest('[hidden]'))
  const index = links.indexOf(document.activeElement as HTMLElement)
  if (index < 0) return
  const next = links[index + (event.key === 'j' ? 1 : -1)]
  if (next) { event.preventDefault(); next.focus() }
}
function FilterDialog({ children, close }: { children: ReactNode; close: () => void }) {
  const ref = useRef<HTMLDivElement>(null)
  const { trap, holdFocus } = useModalLayer(ref)
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null
    ref.current?.querySelector<HTMLSelectElement>('select')?.focus()
    return () => { if (before?.isConnected) before.focus() }
  }, [])
  return <div className="overlay" onMouseDown={holdFocus}><div ref={ref} className="modal filter-sheet" role="dialog" aria-modal="true" aria-label="Session filters" tabIndex={-1} onKeyDown={event => trap(event, close)}><header className="overview-head"><h2>Session filters</h2><button type="button" className="btn btn-ghost" onClick={close}>Close filters</button></header>{children}</div></div>
}
/** A hat's section: its colour is the section's accent (the project
 *  headers' wash, the rows' letters). */
function Section({ hat, label, children }: { hat?: HatItem; label: string; children: ReactNode }) {
  const style = useAccentStyle(hat?.colour)
  return <section className={'s-hat grp' + (hat ? ' hn-accent-scope' : '')} style={hat ? style : undefined} aria-label={label}>{children}</section>
}
export default function SessionList({ screen = false }: { screen?: boolean }) {
  const scope = useSessionScope(), now = useNow(CLOCK_MS)
  const desktop = useMediaQuery('(min-width: 768px)')
  const { pathname, search } = useLocation()
  const [shownRows, setShownRows] = useState({ query: '', n: PAGE_ROWS })
  const [filters, setFilters] = useState(false)
  const [expanded, setExpanded] = useState(() => rememberedSet(EXPANDED_KEY))
  const [collapsedProjects, setCollapsedProjects] = useState(() => rememberedSet(COLLAPSED_KEY))
  const toggleProject = useCallback((id: string) => setCollapsedProjects(before => {
    const next = new Set(before); if (next.has(id)) next.delete(id); else next.add(id)
    try { sessionStorage.setItem(COLLAPSED_KEY, JSON.stringify([...next])) } catch { /* In-memory collapse still works. */ }
    return next
  }), [])
  const toggleFamily = useCallback((id: string) => setExpanded(before => {
    const next = new Set(before)
    if (next.has(id)) next.delete(id); else next.add(id)
    try { sessionStorage.setItem(EXPANDED_KEY, JSON.stringify([...next])) } catch { /* In-memory expansion still works. */ }
    return next
  }), [])
  // A phone keeps the search box behind "Find sessions" in its header until
  // it is asked for (a tap, ?search, the command), or a query is set.
  const phone = useMediaQuery('(max-width: 767px)')
  const [finding, setFinding] = useState(false)
  const focusSearch = () => requestAnimationFrame(() => document.querySelector<HTMLInputElement>('[aria-label="Search sessions"]')?.focus())
  useEffect(() => { if (new URLSearchParams(search).has('search')) { setFinding(true); focusSearch() } }, [search])
  useEffect(() => { if (finding && phone) focusSearch() }, [finding, phone])
  useRegisterAction('search-sessions', { label: 'Search sessions', enabled: pathname === '/sessions', run: () => {
    setFinding(true)
    focusSearch()
  } })
  // The rows waiting on you, for the "Needs you" tab and, in "All", the
  // box on top; the hat's whatever filter is set, as the count is.
  const waitingRows = useMemo(() => {
    if (!scope) return []
    const { host } = scope
    return scope.attentionRows.filter(s => !scope.isAttentionDismissed(s.session_id) && (!host || s.host_id === host) && (!scope.onlyUnread || !!s.unseen))
  }, [scope])
  const matching = useMemo(() => {
    if (!scope) return []
    const { list, status, host, onlyUnread } = scope
    if (!list.searching && status === 'attention') return waitingRows
    return list.shown.filter(s => list.searching || ((!host || s.host_id === host) && matchesStatus(s, status) && (!onlyUnread || !!s.unseen)))
  }, [scope, waitingRows])
  // In "All" (with no state filter) the waiting rows sit in their own box,
  // out of the groups.
  const boxed = !!scope && !scope.list.searching && scope.status === 'all' && !scope.lifecycle
  const grouped = useMemo(() => {
    if (!scope) return []
    if (!boxed) return matching
    const out = new Set(waitingRows.map(s => s.session_id))
    return matching.filter(s => !out.has(s.session_id))
  }, [scope, boxed, matching, waitingRows])
  const filtered = useMemo(() => !scope ? grouped : withFamilyParents(grouped, scope.list.shown.filter(s => !scope.hat || s.hat_id === scope.hat)), [grouped, scope])
  const allGroups = useMemo(() => overviewGroups(filtered, scope?.group ?? 'hat', scope?.subgroup ?? 'project', scope?.sort ?? 'attention'), [filtered, scope?.group, scope?.subgroup, scope?.sort])
  useEffect(() => {
    // Prune against every loaded group, not only the visible page. Loading
    // and failed reads cannot establish that a remembered project is gone.
    if (!scope || scope.list.loading || scope.list.error) return
    const present = new Set(allGroups.flatMap(group => group.projects.map(project => project.id)))
    setCollapsedProjects(before => {
      const next = new Set([...before].filter(id => present.has(id)))
      if (next.size === before.size) return before
      try { sessionStorage.setItem(COLLAPSED_KEY, JSON.stringify([...next])) } catch { /* In-memory pruning still works. */ }
      return next
    })
  }, [allGroups, scope])
  if (!scope) return null
  const { list, hats, hat, chooseHat, hostNames, group, sort, selectedId } = scope
  const limit = shownRows.query === list.queryKey ? shownRows.n : PAGE_ROWS
  let remaining = limit
  const groups = allGroups.map(g => ({ ...g, projects: g.projects.map(project => {
    if (collapsedProjects.has(project.id)) return { ...project, families: [] }
    const families = project.families.slice(0, remaining)
    remaining -= families.length
    return { ...project, families }
  }).filter(project => project.families.length || collapsedProjects.has(project.id)) })).filter(g => g.projects.length)
  const rootCount = allGroups.reduce((n, g) => n + g.projects.reduce((n, project) => n + (collapsedProjects.has(project.id) ? 0 : project.families.length), 0), 0)
  const more = rootCount > limit || list.hasMore
  const boxedRows = boxed ? waitingRows : []
  const visibleIds = new Set(list.loading ? [] : [...boxedRows.map(s => s.session_id), ...groups.flatMap(group => group.projects.flatMap(project => project.families.flatMap(family => [family.root.session_id, ...(expanded.has(family.root.session_id) ? childPreview(family.members.filter(child => child.family?.parent?.session_id === family.root.session_id), sort).map(child => child.session_id) : [])])))])
  const selectionScope = JSON.stringify([scope.query, hat, scope.host, scope.status, scope.lifecycle, scope.hideClosed, scope.onlyUnread])
  const hosts = scope.hosts?.filter(h => h.revoked_at == null)
  const untouched = hat === '' && !list.searching && scope.status === 'all' && !scope.host && !scope.lifecycle && !scope.onlyUnread
  const firstStart = !list.loading && !list.error && list.all.size === 0 && untouched && hosts !== undefined && hosts !== null
  // Hat letters beside titles, and a heading per section, only when the
  // list spans hats (or is sectioned by host). A phone drops the letter
  // under a hat's own heading.
  const mixed = hat === '' || group === 'host'
  const hatOf = (s: SessionSummary) => hat === '' && (!phone || group !== 'hat') ? hats?.find(h => h.id === s.hat_id) : undefined
  // A phone names a row's host only where its box spans hosts.
  const hostOf = (s: SessionSummary, hosts: readonly string[]) => !phone || hosts.length > 1 ? hostNames.get(s.host_id) : undefined
  // A phone shows a project's path only when another project shares its name.
  const sharedNames = new Set<string>()
  if (phone) {
    const seen = new Set<string>()
    for (const g of allGroups) for (const project of g.projects) if (project.path !== null) { const label = projectLabel(project.path); if (seen.has(label)) sharedNames.add(label); seen.add(label) }
  }
  const boxedHosts = [...new Set(boxedRows.map(s => s.host_id))]
  const row = (s: SessionSummary, bulk: { selectionFor: (s: SessionSummary) => RowSelection | undefined }, hosts: readonly string[], extra: Partial<ComponentProps<typeof SessionRow>> = {}) =>
    <SessionRow key={s.session_id} session={s} selected={s.session_id === selectedId} selection={bulk.selectionFor(s)} hostName={hostOf(s, hosts)} hat={hatOf(s)} now={now} phone={phone} {...extra} />
  return <SessionListActions sessions={list.all} hosts={scope.hosts} onRemoved={list.remove}><SessionBulkActions enabled={pathname === '/sessions'} scopeKey={selectionScope} sessions={list.all} hosts={scope.hosts} visibleIds={visibleIds}>{bulk => <section className={'slist overview' + (screen ? ' slist-screen' : '')} aria-label="Session list" onKeyDown={moveListFocus}>
    <header className="overview-head phone-head"><h1 tabIndex={-1}>Sessions</h1>{phone && <div className="phone-head-actions">
      <button type="button" className="btn btn-ghost btn-icon" aria-label="Find sessions" aria-pressed={finding} onClick={() => setFinding(open => !open)}><Icon name="magnifying-glass" size={20} /></button>
      <button type="button" className="btn btn-ghost btn-icon" aria-label="Filters" aria-expanded={filters} onClick={() => setFilters(open => !open)}><Icon name="adjustments-horizontal" size={20} /></button>
    </div>}</header>
    <div className="list-hats"><HatSwitch hats={hats} hat={hat} onHat={chooseHat} waiting={list.counts.hats} /></div>
    <fieldset className="bulk-filter-controls s-bar" disabled={bulk.busy}>
      <div className="top-row"><div className="s-scroll"><StatusTabs /></div><div className="top-row-actions">{bulk.selectButton}<Link to="/new" className="btn btn-primary"><Icon name="plus" size={16} />New session</Link></div></div>
      {(!phone || finding || scope.query !== '') && <SessionFilters open={filters} onOpen={setFilters} count={matching.length} phone={!desktop} trigger={!phone} />}
      {!desktop && filters && <FilterDialog close={() => setFilters(false)}><FilterPanel sort count={matching.length} /></FilterDialog>}
    </fieldset>
    {bulk.panel}
    {list.error && <p role="alert" className="form-error list-note"><bdi>{list.error}</bdi></p>}
    {!list.loading && (list.stream === 'reconnecting' || list.resynced) && <p className="list-note" role="status">{list.stream === 'reconnecting' ? 'Reconnecting…' : 'Resynced'}</p>}
    {list.loading ? <p className="list-note" role="status">Loading…</p> : firstStart ? <FirstSteps hosts={hosts.length} /> : !groups.length && !boxedRows.length ? <p className="list-note">{list.searching ? 'No matches' : 'No sessions'}</p> : <AttentionPreviews><div className="s-list">
    {boxedRows.length > 0 && <section aria-labelledby="s-needs-you"><h2 id="s-needs-you" className="s-g s-g-wait">Needs you <span className="s-n">{boxedRows.length}</span></h2><div className="s-box s-ny">{boxedRows.map(s => row(s, bulk, boxedHosts))}</div></section>}
    {groups.map(g => {
      const sectionHat = group === 'hat' ? hats?.find(h => h.id === g.id) : undefined
      const name = group === 'hat' ? sectionHat?.name ?? 'Unknown hat' : hostNames.get(g.id) ?? 'Unknown host'
      return <Section key={g.id} hat={sectionHat} label={name}>
      {mixed && <h2 className="s-g grp-head">{sectionHat ? <span className="ui-hat grp-title"><span className="ui-hat-swatch" aria-hidden="true" /><bdi>{name}</bdi></span> : <span className="grp-title"><Icon name="computer-desktop" size={14} /><bdi>{name}</bdi></span>}<span className="grp-count s-n">{(phone ? [g.waiting && `${g.waiting} waiting`, g.running && `${g.running} running`, `${g.count}${list.hasMore ? ' shown' : ''}`] : [g.waiting && `${g.waiting} need you`, g.running && `${g.running} running`, `${g.count} total${list.hasMore ? ' shown' : ''}`]).filter(Boolean).join(' · ')}</span></h2>}
      {g.projects.map(project => <div className="s-box project-group" key={project.id}>
        {project.path !== null && <h3 className="s-p project-heading"><button type="button" className="project-toggle" disabled={bulk.busy} aria-expanded={!collapsedProjects.has(project.id)} onClick={() => toggleProject(project.id)}>
          <Icon name="folder" size={14} /><bdi className="project-name">{projectLabel(project.path)}</bdi>
          {phone
            // The path, when shown, keeps its end in view: the text stays whole for a screen reader.
            ? sharedNames.has(projectLabel(project.path)) && <span className="grp-path t-mono grp-path-end" title={project.path}><bdi>{basename(project.path) ? project.path.slice(0, -basename(project.path).length) : project.path}</bdi></span>
            : <bdi className="grp-path t-mono" title={project.path}>{basename(project.path) ? project.path.slice(0, -basename(project.path).length) : project.path}</bdi>}
          {phone
            ? <span className="project-summary s-n">{project.waiting > 0 && <><span className="project-waiting" aria-label={`${project.waiting} ${project.waiting === 1 ? 'session needs' : 'sessions need'} you`}>{project.waiting} waiting</span>{' · '}</>}{project.running > 0 && `${project.running} running · `}{project.count}{list.hasMore ? ' shown' : ''}</span>
            : <>
              {project.waiting > 0 && <span className="project-waiting" aria-label={`${project.waiting} ${project.waiting === 1 ? 'session needs' : 'sessions need'} you`}>{project.waiting} {project.waiting === 1 ? 'needs' : 'need'} you</span>}
              <span className="project-summary s-n">{project.running > 0 && `${project.running} running · `}{project.count}{list.hasMore ? ' shown' : ''} {project.count === 1 ? 'session' : 'sessions'}</span><span className="grp-host" title={project.hosts.map(id => hostNames.get(id) ?? 'Unknown host').join(', ')}><bdi>{project.hosts.map(id => hostNames.get(id) ?? 'Unknown host').join(', ')}</bdi></span>
            </>}
        </button></h3>}
        {!collapsedProjects.has(project.id) && project.families.map(family => {
        const s = family.root, children = family.members.filter(child => child.family?.parent?.session_id === s.session_id)
        // Every child loaded, boxed on top or not: the count is the family's.
        const known = [...list.all.values()].filter(child => child.family?.parent?.session_id === s.session_id)
        const knownClosed = known.filter(child => child.lifecycle === 'closed').length
        const hideClosed = scope.hideClosed && !list.searching && !scope.lifecycle
        const total = hideClosed && !list.hasMore ? Math.max(children.length, known.length - knownClosed) : Math.max(children.length, (s.family?.child_counts.total ?? 0) - (hideClosed ? knownClosed : 0))
        const running = children.filter(c => c.activity === 'running').length, attention = children.filter(needsOperator).length, done = children.filter(c => c.lifecycle === 'closed').length
        const idle = children.filter(c => c.lifecycle === 'active' && c.activity === 'idle' && !needsOperator(c)).length
        const states = [[attention, 'need you'], [children.filter(c => c.unseen).length, 'unseen'], [running, 'running'], [done, 'done'], [idle, 'idle'], [children.filter(c => c.lifecycle === 'failed').length, 'failed']] as const
        const summary = states.filter(([count]) => count).slice(0, 3).map(([count, label]) => `${count} ${label}`).join(' · ') + (children.length < total && states.some(([count]) => count) ? ' shown' : '')
        const preview = childPreview(children, sort)
        return <Fragment key={s.session_id}>
          {row(s, bulk, project.hosts, { childrenCount: total, childrenStatus: summary, expanded: expanded.has(s.session_id), onToggleChildren: toggleFamily })}
          {expanded.has(s.session_id) && <>{preview.map(child => row(child, bulk, project.hosts, { indent: true }))}
            <p className="family-show-all"><Link to={`/sessions/${encodeURIComponent(s.session_id)}?family=1`}>Show all {total} {total === 1 ? 'child' : 'children'}</Link></p></>}
        </Fragment>
      })}
      </div>)}
    </Section>})}
    </div></AttentionPreviews>}
    {!list.loading && more && <button type="button" className="btn btn-ghost list-more" disabled={list.loadingMore || bulk.busy} onClick={() => { setShownRows({ query: list.queryKey, n: limit + PAGE_ROWS }); if (rootCount <= limit) void list.loadMore() }}>{list.loadingMore ? 'Loading…' : 'Load more'}</button>}
  </section>}</SessionBulkActions></SessionListActions>
}
