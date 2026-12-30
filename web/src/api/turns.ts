// What the session view asks of a session (ACP core §9): a prompt, a
// cancel, a config switch, a resume (the footer's, and the composer's
// "Resume and send"), and the header menu's park, close and delete. Every id
// in a path is encoded: ids are server data, never trusted to be path-safe.
import type { Client, RequestOptions } from './client'
import type { ProtocolPreference } from '../lib/protocol'
import type {
  CancelResponse,
  ConfigValue,
  DeleteResult,
  EditScheduledTurn,
  LifecycleResponse,
  PromptResponse,
  QueuedPromptResponse,
  QueuedPrompt,
  ScheduledTurn,
  SessionCatalog,
} from '../generated/protocol'

const enc = encodeURIComponent

/** One ACP content block of a prompt, in order: a run of text, or an image
 *  as base64 (ACP core §7). */
export type PromptBlock = { type: 'text'; text: string } | { type: 'image'; mimeType: string; data: string } | { type: 'file'; name: string; mimeType: string; data: string }

/** An immediate turn returns its turn ID. A durable follow-up returns its queue ID. */
export function prompt(client: Client, id: string, content: PromptBlock[], requestKey?: string, options?: RequestOptions): Promise<PromptResponse | QueuedPromptResponse> {
  return client.request<PromptResponse | QueuedPromptResponse>('POST', `/api/sessions/${enc(id)}/prompt`, { content, ...(requestKey === undefined ? {} : { request_key: requestKey }) }, options)
}

/** `POST /api/sessions/{id}/cancel` → 202 with the open turn's real outcome. */
export function cancel(client: Client, id: string): Promise<CancelResponse> {
  return client.request<CancelResponse>('POST', `/api/sessions/${enc(id)}/cancel`)
}

/** `POST /api/sessions/{id}/config` → 202 with the session's catalogue as the
 *  agent now reports it. */
export function setConfig(client: Client, id: string, configId: string, value: ConfigValue): Promise<SessionCatalog> {
  return client.request<SessionCatalog>('POST', `/api/sessions/${enc(id)}/config`, { config_id: configId, value })
}

/** `POST /api/sessions/{id}/resume` → 202 once the session has started again. */
export function resume(client: Client, id: string, protocol?: ProtocolPreference): Promise<LifecycleResponse> {
  return client.request<LifecycleResponse>('POST', `/api/sessions/${enc(id)}/resume`, protocol === undefined ? undefined : { protocol })
}

/** `POST /api/sessions/{id}/park` → 202 once the session is parked. */
export function park(client: Client, id: string): Promise<LifecycleResponse> {
  return client.request<LifecycleResponse>('POST', `/api/sessions/${enc(id)}/park`)
}

/** `POST /api/sessions/{id}/close` → 202 once the session is closed. */
export function close(client: Client, id: string, options?: RequestOptions, archive = false): Promise<LifecycleResponse> {
  return client.request<LifecycleResponse>('POST', `/api/sessions/${enc(id)}/close`, archive ? { archive: true } : undefined, options)
}

/** `DELETE /api/sessions/{id}` → 200 `DeleteResult` (a server from before
 *  it answers 204: `undefined`). Step-up: the client asks for it. */
export function deleteSession(client: Client, id: string): Promise<DeleteResult | undefined> {
  return client.request<DeleteResult | undefined>('DELETE', `/api/sessions/${enc(id)}`)
}

/** Durable collector queue; acceptance does not mean the agent has read it. */
export function promptQueue(client: Client, id: string): Promise<QueuedPrompt[]> {
  return client.request('GET', `/api/sessions/${enc(id)}/queue`)
}
export function editQueuedPrompt(client: Client, id: string, queueId: string, text: string): Promise<QueuedPrompt[]> {
  return client.request('PATCH', `/api/sessions/${enc(id)}/queue/${enc(queueId)}`, { text })
}
export function removeQueuedPrompt(client: Client, id: string, queueId: string): Promise<QueuedPrompt[]> {
  return client.request('DELETE', `/api/sessions/${enc(id)}/queue/${enc(queueId)}`)
}

export function retryQueuedPrompt(client: Client, id: string, queueId: string): Promise<QueuedPrompt[]> {
  return client.request('POST', `/api/sessions/${enc(id)}/queue/${enc(queueId)}/retry`)
}

/** Inject a stored queued message into the active turn; the server owns fallback. */
export function steerQueuedPrompt(client: Client, id: string, queueId: string): Promise<QueuedPrompt[]> {
  return client.request('POST', `/api/sessions/${enc(id)}/queue/${enc(queueId)}/steer`)
}

export function continueAt(client: Client, id: string, eventId: number, at: number): Promise<void> {
  return client.request('POST', `/api/sessions/${enc(id)}/continue-at`, { event_id: eventId, at_ms: at })
}

/** The turns this session scheduled for itself, the nearest first; each
 *  change answers with what is left. */
export function scheduledTurns(client: Client, id: string): Promise<ScheduledTurn[]> {
  return client.request('GET', `/api/sessions/${enc(id)}/scheduled-turns`)
}
export function editScheduledTurn(client: Client, id: string, turn: string, edit: EditScheduledTurn): Promise<ScheduledTurn[]> {
  return client.request('PATCH', `/api/sessions/${enc(id)}/scheduled-turns/${enc(turn)}`, edit)
}
export function runScheduledTurn(client: Client, id: string, turn: string): Promise<ScheduledTurn[]> {
  return client.request('POST', `/api/sessions/${enc(id)}/scheduled-turns/${enc(turn)}/run`)
}
export function cancelScheduledTurn(client: Client, id: string, turn: string): Promise<ScheduledTurn[]> {
  return client.request('DELETE', `/api/sessions/${enc(id)}/scheduled-turns/${enc(turn)}`)
}
