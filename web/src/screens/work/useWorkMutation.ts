import { useEffect, useRef, useState } from 'react'
import { ApiFailure, messageOf } from '../../api/errors'
import { useClient } from '../../app-client'
import { sha256 } from '../../pwa/shell'

/** Repeating the same still-uncertain request reuses its key. Changing its intent starts a new operation. */
export function useWorkMutation(disabled = false, onConflict?: () => void) {
  const blocked = useRef(disabled)
  blocked.current = disabled
  const client = useClient()
  const last = useRef<{ signature: string; key: string } | null>(null)
  const active = useRef(false)
  const mounted = useRef(true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])
  async function send<T>(method: string, path: string, fields: object, keyed = true): Promise<T | null | undefined> {
    if (active.current || blocked.current) return
    active.current = true
    setBusy(true)
    setError('')
    const signature = JSON.stringify([method, path, fields])
    if (last.current?.signature !== signature) last.current = { signature, key: crypto.randomUUID() }
    let storageKey: string | undefined
    try {
      // Only a digest and an opaque key survive a reload. Logout clears the draft-send namespace.
      if (keyed) {
        try {
          storageKey = 'hennery.draft-send.__work__.' + (await sha256(new TextEncoder().encode(signature).buffer))
          if (!mounted.current) return
          const existing = sessionStorage.getItem(storageKey)
          if (existing) last.current.key = existing
          else sessionStorage.setItem(storageKey, last.current.key)
        } catch {
          /* The in-memory key remains usable if browser storage is unavailable. */
        }
      }
      const result = await client.request<T>(
        method,
        path,
        keyed ? { ...fields, request_key: last.current.key } : fields,
        { beforeSend: async () => {
          if (!mounted.current || blocked.current) throw new Error('Review the current Work scope before submitting.')
        } }
      )
      try {
        if (storageKey) sessionStorage.removeItem(storageKey)
      } catch {
        /* Storage is optional. */
      }
      last.current = null
      return mounted.current ? (result ?? null) : undefined
    } catch (e) {
      if (mounted.current && e instanceof ApiFailure && e.status === 409) onConflict?.()
      if (mounted.current)
        setError(
          e instanceof ApiFailure && e.status === 409
            ? messageOf(e) + ' Refresh to review the current version.'
            : messageOf(e)
        )
      return undefined
    } finally {
      active.current = false
      if (mounted.current) setBusy(false)
    }
  }
  return { busy, error, send }
}
