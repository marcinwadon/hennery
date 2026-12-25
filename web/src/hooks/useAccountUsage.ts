// The accounts' limits for the rail (redesign 2026-12 §8): read on mount,
// then every minute while the page is visible, and again when it becomes
// visible; and whatever the Usage page read (`announceAccountUsage`), so
// the rail shows the same data. An error keeps the last reading. `enabled`
// false reads nothing (the gateway has no sessions, so no accounts).
import { useCallback, useEffect, useRef, useState } from 'react'
import { accountUsage, onAccountUsage } from '../api/usage'
import { useClient } from '../app-client'
import type { UsageAccounts } from '../generated/protocol'

export const USAGE_POLL_MS = 60_000

export function useAccountUsage(enabled = true): { data: UsageAccounts | null; reload: () => void } {
  const client = useClient()
  const [data, setData] = useState<UsageAccounts | null>(null)
  const busy = useRef(false)
  const read = useCallback(async () => {
    if (!enabled || busy.current || document.hidden) return
    busy.current = true
    try { setData(await accountUsage(client)) } catch { /* the last reading stays */ } finally { busy.current = false }
  }, [client, enabled])
  useEffect(() => {
    if (!enabled) return
    void read()
    const interval = window.setInterval(() => void read(), USAGE_POLL_MS)
    const visible = () => { if (!document.hidden) void read() }
    document.addEventListener('visibilitychange', visible)
    const announced = onAccountUsage(setData)
    return () => { clearInterval(interval); document.removeEventListener('visibilitychange', visible); announced() }
  }, [enabled, read])
  return { data, reload: () => void read() }
}
