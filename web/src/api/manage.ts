// The routes the Hosts and Hats screens use (kernel spec §4, §5, §8), typed.
// Which of them need a fresh step-up is the server's to say: the client
// opens the dialog on 403 `step_up_required` and retries once.
import type {
  CreateHatRequest,
  HatHistory,
  HatItem,
  HatResolution,
  HostItem,
  PairingCodeResponse,
  PathRuleInput,
  PathRules,
  PurgePreview,
  PurgeResult,
  SettingsResponse,
  UpdateHatRequest,
  UpdateHostRequest,
} from '../generated/protocol'
import type { Client } from './client'

const id = (value: string) => encodeURIComponent(value)

export function hosts(client: Client): Promise<HostItem[]> {
  return client.request('GET', '/api/hosts')
}

export function settings(client: Client): Promise<SettingsResponse> {
  return client.request('GET', '/api/settings')
}

/** Step-up. */
export function mintPairingCode(client: Client): Promise<PairingCodeResponse> {
  return client.request('POST', '/api/hosts/pairing-codes')
}

/** Rename, or change the default hat. Step-up. */
export function updateHost(client: Client, hostId: string, change: UpdateHostRequest): Promise<HostItem> {
  return client.request('PATCH', `/api/hosts/${id(hostId)}`, change)
}

/** Turn an agent on or off for a host (redesign 2026-12 §9.1): the name
 *  and the switch, nothing else. Step-up. */
export function setHostAgent(client: Client, hostId: string, agent: string, enabled: boolean): Promise<HostItem> {
  return client.request('PUT', `/api/hosts/${id(hostId)}/agents/${id(agent)}`, { enabled })
}

/** Step-up. */
export function revokeHost(client: Client, hostId: string): Promise<HostItem> {
  return client.request('DELETE', `/api/hosts/${id(hostId)}`)
}

export function hats(client: Client): Promise<HatItem[]> {
  return client.request('GET', '/api/hats')
}

export function createHat(client: Client, hat: CreateHatRequest): Promise<HatItem> {
  return client.request('POST', '/api/hats', hat)
}

/** Rename, recolour, or make the default for new hosts. Step-up. */
export function updateHat(client: Client, hatId: string, change: UpdateHatRequest): Promise<HatItem> {
  return client.request('PATCH', `/api/hats/${id(hatId)}`, change)
}

/** The only hosts the hat may be used on, or `null` for every host. Step-up. */
export function setHatHosts(client: Client, hatId: string, hostIds: string[] | null): Promise<HatItem> {
  return client.request('PUT', `/api/hats/${id(hatId)}/hosts`, { host_ids: hostIds })
}

/** `GET /api/hats/{id}/history` (redesign 2026-12 §5.1, §9): how many
 *  entries of one turn the transcript loads by itself in the hat's
 *  sessions; `null` without a limit. */
export function hatHistory(client: Client, hatId: string): Promise<HatHistory> {
  return client.request('GET', `/api/hats/${id(hatId)}/history`)
}

/** `PUT /api/hats/{id}/history`: the limit, 100 to 100,000, or `null` for
 *  none; answers it as stored. Step-up. 400 `invalid_limit`, 409
 *  `hat_purging`. */
export function setHatHistory(client: Client, hatId: string, entriesPerTurn: number | null): Promise<HatHistory> {
  return client.request('PUT', `/api/hats/${id(hatId)}/history`, { entries_per_turn: entriesPerTurn })
}

/** The host's rules and the set's revision, for `replacePathRules`. */
export function pathRules(client: Client, hostId: string): Promise<PathRules> {
  return client.request('GET', `/api/hosts/${id(hostId)}/path-rules`)
}

/** The host's whole set, replacing the one read as `revision`; the answer is
 *  the set as stored. A set that changed meanwhile is refused (409
 *  `rules_changed`). Step-up, and the host must be connected. */
export function replacePathRules(client: Client, hostId: string, rules: PathRuleInput[], revision?: string): Promise<PathRules> {
  return client.request('PUT', `/api/hosts/${id(hostId)}/path-rules`, { rules, ...(revision === undefined ? {} : { revision }) })
}

/** Which hat `path` resolves to on the host, under the saved rules. */
export function resolveHat(client: Client, hostId: string, path: string, signal?: AbortSignal): Promise<HatResolution> {
  return client.request('POST', '/api/hats/resolve', { host_id: hostId, path }, { signal })
}

export function purgePreview(client: Client, hatId: string): Promise<PurgePreview> {
  return client.request('GET', `/api/hats/${id(hatId)}/purge`)
}

/** Step-up. */
export function purgeHat(client: Client, hatId: string): Promise<PurgeResult> {
  return client.request('POST', `/api/hats/${id(hatId)}/purge`)
}
