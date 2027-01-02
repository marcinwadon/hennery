import { useCallback, useEffect, useRef, useState } from 'react'
import { useClient } from '../../app-client'
import { ApiFailure, Unauthenticated, messageOf } from '../../api/errors'
import { ticketsApi, workApi, type Ticket } from '../../api/work'
import type { Client } from '../../api/client'

export interface Prompt {
  kind: 'config' | 'runtime'
  id: string
  session_id: string
  project: string
  subject: string
  hat_id: string
  ticket_id: string | null
  at: number
}
interface Inbox { items: Prompt[]; after: string | null }
interface Page { tickets: Ticket[]; next_cursor: string | null; pulse?: string; inbox?: Inbox }
interface Read { tickets: Ticket[]; prompts: Prompt[]; pulse?: string; checked: number; partial: boolean }
interface Scope { read?: Read; failure?: string; denied?: boolean }

async function readHat(client: Client, hat: string, pages: number): Promise<Read> {
  const tickets = new Map<string, Ticket>()
  const prompts = new Map<string, Prompt>()
  let after = ''
  let pulse: string | undefined
  let inbox: Inbox | undefined
  let partial = false
  for (let i = 0; i < pages; i++) {
    const params = new URLSearchParams({ limit: '100', daily: 'true', ...(after ? { after } : {}) })
    const page: Page = await client.request('GET', ticketsApi(hat) + '?' + params)
    if (!i) { pulse = page.pulse; inbox = page.inbox }
    for (const ticket of page.tickets) if (ticket.hat_id === hat) tickets.set(ticket.id, ticket)
    after = page.next_cursor ?? ''
    if (!after) break
  }
  partial = Boolean(after)
  for (let i = 0; inbox; i++) {
    for (const p of inbox.items) if (p.hat_id === hat) prompts.set(JSON.stringify([p.kind, p.session_id, p.id]), p)
    if (!inbox.after) break
    if (i + 1 >= pages) { partial = true; break }
    inbox = await client.request<Inbox>('GET', workApi(hat) + '/work/inbox?' + new URLSearchParams({ after: inbox.after }))
  }
  return { tickets: [...tickets.values()], prompts: [...prompts.values()], pulse, partial, checked: Date.now() }
}

// The parent keys this hook by the operator's selected hat set. Each hat
// completes independently. Ignore late responses after a newer refresh.
export function useDaily(ids: string[]) {
  const client = useClient()
  const [scopes, set] = useState(new Map<string, Scope>())
  const cache = useRef(new Map<string, Scope>())
  const generations = useRef(new Map<string, number>())
  const pending = useRef(new Set<string>())
  const pages = useRef(new Map<string, number>())
  const key = JSON.stringify(ids)
  const refresh = useCallback(async (hat: string, poll = false) => {
    if (poll && pending.current.has(hat)) return
    pending.current.add(hat)
    const before = cache.current.get(hat)
    const n = (generations.current.get(hat) ?? 0) + 1
    generations.current.set(hat, n)
    let result: Scope
    try {
      const read = before?.read
      if (poll && read?.pulse && !before?.failure && Date.now() - read.checked < 60000 &&
        (await client.request<{ pulse: string }>('GET', workApi(hat) + '/work/pulse')).pulse === read.pulse) return
      result = { read: await readHat(client, hat, pages.current.get(hat) ?? 5) }
    } catch (e) {
      const denied = e instanceof Unauthenticated || e instanceof ApiFailure && [401, 403, 404, 410].includes(e.status)
      result = { failure: messageOf(e), denied, read: denied ? undefined : before?.read }
    } finally {
      if (n === generations.current.get(hat)) pending.current.delete(hat)
    }
    if (n !== generations.current.get(hat)) return
    cache.current.set(hat, result)
    set(new Map(cache.current))
  }, [client])
  const reload = useCallback(() => {
    for (const hat of JSON.parse(key) as string[]) void refresh(hat)
  }, [key, refresh])
  useEffect(() => {
    reload()
    const timer = window.setInterval(() => {
      if (!document.hidden) for (const hat of JSON.parse(key) as string[]) void refresh(hat, true)
    }, 15000)
    const offline = () => {
      for (const id of JSON.parse(key) as string[]) {
        generations.current.set(id, (generations.current.get(id) ?? 0) + 1)
        pending.current.delete(id)
        cache.current.set(id, { ...cache.current.get(id), failure: 'Offline' })
      }
      set(new Map(cache.current))
    }
    window.addEventListener('focus', reload)
    window.addEventListener('online', reload)
    window.addEventListener('offline', offline)
    return () => {
      clearInterval(timer)
      window.removeEventListener('focus', reload)
      window.removeEventListener('online', reload)
      window.removeEventListener('offline', offline)
    }
  }, [key, refresh, reload])
  const values = [...scopes.values()]
  const tickets = values.flatMap(s => s.read?.tickets ?? []).sort((a, b) => a.priority - b.priority || b.updated_at - a.updated_at || a.id.localeCompare(b.id))
  return { scopes, data: scopes.size ? tickets : null, prompts: values.flatMap(s => s.read?.prompts ?? []),
    reload, refresh, more(hat: string) { pages.current.set(hat, (pages.current.get(hat) ?? 5) + 5); void refresh(hat) } }
}
