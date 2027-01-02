import type { SessionConfig } from '../generated/protocol'
import type { Client } from './client'

export type TicketStatus = 'queued' | 'working' | 'waiting' | 'blocked' | 'paused' | 'done' | 'cancelled'
export interface Criterion {
  text: string
  evidence?: string | null
}
export interface Step {
  text: string
  done: boolean
}
export interface TicketFields {
  require_operator_access?: boolean
  title: string
  project: string
  description: string
  criteria: Criterion[]
  steps: Step[]
  priority: number
  milestone: string | null
  plan_resources?: string[]
  labels: string[]
  dependencies: string[]
  parent_id: string | null
}
export interface WorkProjection {
  outcome_limit?: number
  last_progress_at?: number | null
  worker_question?: boolean
  next_check?: number | null
  phase?: string | null
  external_key: string | null
  task_state: string
  execution_state: string
  primary_reason: string
  label: string
  host_ready: boolean | null
  manual: boolean
  launch_confirmed: boolean | null
  generation: number | null
  ticket_version: number
}

interface HeadEvidence {
  revision?: string
  observed_head?: string
  state: string
  ci?: string
  review?: string
  head?: string
}
interface SourceFacts {
  head_evidence?: HeadEvidence
  provider: 'github' | 'jira'
  kind: 'link' | 'issue' | 'pull'
  revision?: string
  state?: string
  head?: string | null
  checks?: string | null
}
export interface OriginSummary {
  provider_state?: 'jira.link_only' | 'github.stale' | 'github.head_passed' | 'github.unverified'
  finish_check?: { expires: number; revoked: boolean }
  latest: SourceFacts
  epoch: number
  checked: number | null
  attempted: number | null
  expires: number | null
  problem: string | null
  changes: string[]
  proof: 'unverified'
  proof_reason: 'source.unverified' | 'source.stale' | 'source.changed' | 'proof.no_attestation' | 'proof.criterion_only'
}
type Observation = SourceFacts & {
  url: string
  identity: string
  title?: string
  body?: string
  assigned?: string[]
  review?: string | null
}
export interface Verification {
  criterion: 'root.package_json.version'
  name: string
  availability: string
  sequence: number
  launch: false
  state?: string
  expected?: string
  expires?: number
  finished?: number | null
  binding?: string
  evidence?: { repository: string; number: number; head: string; base: string; tree: string; blob: string; sha256: string; passed: boolean }
}

export interface Origin extends OriginSummary {
  verification?: Verification
  observer: string | null
  latest: Observation
  baseline: Observation
  contract: { title: string; scope: string; finish: string; head?: string | null; revision?: string | null }
}

export interface Ticket extends TicketFields {
  origin?: OriginSummary
  projection?: WorkProjection
  id: string
  hat_id: string
  proof?: { recorded: number; total: number; verified: boolean }
  delivery?: { actor: string; version: number; at: number }
  original_request: string
  authority: string
  version: number
  dependency_blockers?: { id: string; status: TicketStatus; title: string }[]
  reviewed_version: number
  status: TicketStatus
  manual_gate?: boolean
  next_action: string
  result: string
  archived: boolean
  source: { url: string; provider: string; external_id?: string } | null
  /** Objects linked to the ticket besides `source`; the list fills it in. */
  linked_sources?: number
  created_at: number
  updated_at: number
  history?: { version: number; actor: string; at: number; summary: string }[]
}
export interface Attempt {
  outcome_check?: HeadEvidence & { at: number; version: number; epoch: number }
  feedback?: { reason: 'ci' | 'review' | 'network' | 'provider_limit'; round: number; source: string; observed_head: string | null; scheduled_at: number | null; exhausted: boolean }
  host_id?: string
  agent?: string
  generation: number
  session_id: string | null
  phase: string
  checkpoint: string
  next_check: number | null
  started_at: number
  launch?: { requested: SessionConfig; actual: SessionConfig | null; confirmed: boolean; error: string | null }
}
export interface OperatorInstruction {
  version: number
  at: number
  mode: 'append' | 'replace'
  text: string
}
export interface Execution {
  origin?: Origin | null
  projection?: WorkProjection
  /** The operator's direction the next round follows: the latest replacement and later additions. */
  instructions?: OperatorInstruction[]
  previous_answer?: { version: number; answer: string } | null
  stop_verification?: { generation: number; session_id: string | null } | null
  uncertain_effect?: boolean
  reason?: string | null
  runner_revision?: number | null
  manual_run?: { state: 'queued' | 'running' | 'stopping'; generation?: number | null } | null
  manual_run_blocker?: string | null
  runtime_question?: { session_id: string; pending_id: string; kind: string } | null
  enabled: boolean
  question: string | null
  attempts: Attempt[]
}
export interface WorkRule {
  id: string
  version: number
  project: string
  name: string
  provider: 'github' | 'feed'
  source: string
  repositories?: string[]
  observer_host_id?: string | null
  author: string
  finish: string
  authority: string
  include_existing: boolean
  enabled: boolean
  next_check_at?: number | null
  last_attempted_at?: number | null
  coverage_through?: number | null
  coverage_gap_since?: number | null
  last_checked_at: number | null
  issue: string | null
  has_token: boolean
}
export interface RunnerSessionConfig {
  model?: string
  mode?: string
  effort?: { axis: 'effort' | 'reasoning_effort'; value: string }
}
export interface Runner {
  session_config?: RunnerSessionConfig
  quick_request_authority?: string | null
  revision: number
  host_id: string
  cwd: string
  agent: string
  concurrency: number
  enabled: boolean
}

export const workApi = (hat: string) => '/api/hats/' + encodeURIComponent(hat)
export const ticketsApi = (hat: string, id?: string) =>
  workApi(hat) + '/tickets' + (id ? '/' + encodeURIComponent(id) : '')
export const execApi = (hat: string, id: string) => workApi(hat) + '/work/tickets/' + encodeURIComponent(id)
export function workLink(hat: string, params: Record<string, string> = {}) {
  return '/work?' + new URLSearchParams({ hat, ...params })
}
/** Tickets of several hats in one list, for the rail's "All hats". */
export async function listTicketsAcross(client: Client, hats: string[]) {
  const lists = await Promise.all(hats.map((hat) => listTickets(client, hat)))
  return lists.flat().sort(
    (a, b) => a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id)
  )
}
export async function listTickets(client: Client, hat: string) {
  const tickets = new Map<string, Ticket>()
  let after = ''
  do {
    const page: { tickets: Ticket[]; next_cursor: string | null } = await client.request(
      'GET',
      ticketsApi(hat) + '?' + new URLSearchParams({ limit: '100', ...(after ? { after } : {}) })
    )
    for (const ticket of page.tickets) tickets.set(ticket.id, ticket)
    after = page.next_cursor ?? ''
  } while (after)
  return [...tickets.values()].sort(
    (a, b) => a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id)
  )
}

export const statusLabel: Record<TicketStatus, string> = {
  queued: 'Queued',
  working: 'In progress',
  waiting: 'Waiting',
  blocked: 'Needs you',
  paused: 'Paused',
  done: 'Finished',
  cancelled: 'Cancelled',
}
/** Where a ticket sits in the list (redesign §7), in list order. */
export const groupLabels = ['Needs you', 'In progress', 'Waiting', 'Queued', 'Finished'] as const
export type GroupLabel = (typeof groupLabels)[number]
export function groupOf(t: Ticket): GroupLabel {
  switch (t.status) {
    case 'blocked': return 'Needs you'
    case 'working': return 'In progress'
    case 'waiting': case 'paused': return 'Waiting'
    case 'queued': return 'Queued'
    default: return 'Finished'
  }
}
/** Which kind of place a ticket came from; `here` is a ticket written in Hennery. */
export type SourceKind = 'github' | 'jira' | 'feed' | 'here'
export const sourceKindLabels: Record<SourceKind, string> = { github: 'GitHub', jira: 'Jira', feed: 'Feed', here: 'Added here' }
export interface SourceRef {
  kind: SourceKind
  /** The short reference shown in monospace: `acme/platform#854`, `BILL-231`, a feed's host. */
  ref: string
  /** The whole thing in words, for a tooltip or an accessible name. */
  title: string
  href: string | null
}
export function sourceRef(url: string | null | undefined): SourceRef {
  const href = url ? externalUrl(url) : null
  if (!href) return { kind: 'here', ref: url ?? '', title: 'Added here', href: null }
  const parsed = new URL(href)
  if (parsed.origin === 'https://github.com') {
    const object = /^\/([\w.-]+)\/([\w.-]+)\/(pull|issues)\/(\d+)\/?$/.exec(parsed.pathname)
    if (object) {
      const ref = `${object[1]}/${object[2]}#${object[4]}`
      return { kind: 'github', ref, title: `GitHub ${object[3] === 'pull' ? 'pull request' : 'issue'} ${ref}`, href }
    }
    const ref = parsed.pathname.replace(/^\/|\/$/g, '') || parsed.hostname
    return { kind: 'github', ref, title: `GitHub ${ref}`, href }
  }
  const jira = parsed.hostname.endsWith('.atlassian.net') && /^\/browse\/([A-Z][A-Z0-9_]*-\d+)\/?$/.exec(parsed.pathname)
  if (jira) return { kind: 'jira', ref: jira[1], title: `Jira ${jira[1]}`, href }
  return { kind: 'feed', ref: parsed.hostname, title: `Feed ${parsed.hostname}`, href }
}
/** How long ago a ticket time (unix seconds) was, in the list's words. */
export function ago(seconds: number, now = Date.now()): string {
  const s = Math.max(0, Math.floor(now / 1000 - seconds))
  if (s < 60) return 'just now'
  const m = Math.floor(s / 60); if (m < 60) return `${m} min ago`
  const h = Math.floor(m / 60); if (h < 24) return `${h} h ago`
  const d = Math.floor(h / 24); if (d === 1) return 'yesterday'
  return `${d} days ago`
}
export const priorityLabels = ['Urgent', 'High', 'Normal', 'Low']
export const when = (seconds: number) => new Date(seconds * 1000).toLocaleString()
export const shortId = (id: string) => (id.length > 16 ? id.slice(-8) : id)
export function externalUrl(text: string): string | null {
  try {
    const url = new URL(text)
    return ['https:', 'http:'].includes(url.protocol) && !url.username && !url.password ? url.href : null
  } catch {
    return null
  }
}
