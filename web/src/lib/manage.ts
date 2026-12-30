// What the Hosts and Hats screens decide from the server's answers. Each
// function is a classifier with one outcome per case the screen shows.
import { visible } from './text'
import type { HatItem, HostItem, PurgePreview } from '../generated/protocol'

export type HostState = 'online' | 'offline' | 'revoked'

/** Revoked wins over everything; then connected (and reconciled) or not. */
export function hostState(host: HostItem): HostState {
  if (host.revoked_at !== undefined) return 'revoked'
  return host.connected ? 'online' : 'offline'
}

export const HOST_STATE_LABEL: Record<HostState, string> = {
  online: 'Online',
  offline: 'Offline',
  revoked: 'Revoked',
}

export type PurgeState = 'default' | 'running' | 'resume' | 'ready'

/** Whether a purge can go ahead (kernel spec §5.5), in the server's order:
 *  a default hat is refused first (409 `hat_is_default`), then running
 *  sessions (409 `sessions_running`); a frozen hat resumes its purge. */
export function purgeState(hat: HatItem, hosts: HostItem[], preview: PurgePreview): PurgeState {
  if (isDefault(hat, hosts)) return 'default'
  if (preview.running.length > 0) return 'running'
  if (preview.purging) return 'resume'
  return 'ready'
}

/** The default for new hosts, or the default hat of any host, revoked ones
 *  included: the server refuses to purge either. */
/** Whether the hat may be used on the host: it has no host list, or the
 *  host is on it. */
export function hatAllowedOn(hat: HatItem, hostId: string): boolean {
  return hat.allowed_host_ids === undefined || hat.allowed_host_ids.includes(hostId)
}

export function isDefault(hat: HatItem, hosts: HostItem[]): boolean {
  return hat.default_for_new_hosts || hosts.some((h) => h.default_hat_id === hat.id)
}

const COLOUR = /^#[0-9a-f]{6}$/

/** A hat's colour as the server guarantees it (`#rrggbb`, lowercase); the
 *  client trusts no more than that before it reaches a style. */
export function safeColour(colour: string): string | undefined {
  return COLOUR.test(colour) ? colour : undefined
}

/** `n thing`, or `n things`. */
/** "linux-x64" → "Linux": the platform as a person says it. */
export function platformLabel(platform: string): string {
  const p = platform.toLowerCase()
  if (p.startsWith('linux')) return 'Linux'
  if (p.startsWith('darwin') || p.startsWith('mac')) return 'macOS'
  if (p.startsWith('win')) return 'Windows'
  return platform
}

/** "3 Oct" this year, "3 Oct 2025" another, "17:20" today. */
export function whenLabel(at: string, now = new Date()): string {
  const d = new Date(at)
  if (Number.isNaN(d.getTime())) return visible(at)
  if (d.toDateString() === now.toDateString()) return d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
  return d.toLocaleDateString(undefined, { day: 'numeric', month: 'short', ...(d.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }) })
}

export function count(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`
}
