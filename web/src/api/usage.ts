// Usage per account (redesign 2026-12 §11.8), and reading it again from the
// hosts on demand (plan 2026-12-25): `refreshAccountUsage` asks every
// connected host for its agents' limits, except readings younger than
// `maxAgeSecs`, and answers as the GET does, with what each read came to.
// What one screen read, every screen shows: `announceAccountUsage` hands a
// fresh answer to the rail (`useAccountUsage`).
import type { RefreshUsageRequest, UsageAccounts } from '../generated/protocol'
import type { Client, RequestOptions } from './client'

export function accountUsage(client: Client, options?: RequestOptions): Promise<UsageAccounts> {
  return client.request('GET', '/api/usage/accounts', undefined, options)
}

export function refreshAccountUsage(client: Client, maxAgeSecs?: number, options?: RequestOptions): Promise<UsageAccounts> {
  const body: RefreshUsageRequest = maxAgeSecs === undefined ? {} : { max_age_secs: maxAgeSecs }
  return client.request('POST', '/api/usage/accounts/refresh', body, options)
}

const listeners = new Set<(usage: UsageAccounts) => void>()

/** Hand an answer to every `onAccountUsage` listener. */
export function announceAccountUsage(usage: UsageAccounts): void {
  for (const listener of listeners) listener(usage)
}

/** Hear every answer announced; returns the way to stop. */
export function onAccountUsage(listener: (usage: UsageAccounts) => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}
