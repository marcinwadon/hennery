import { useState, useSyncExternalStore } from 'react'

export const TOOL_DISPLAY_KEY = 'hennery.toolDisplay'
export type ToolDisplay = 'collapsed' | 'expanded'
const listeners = new Set<() => void>()
let fallback: ToolDisplay | undefined
function snapshot(): ToolDisplay {
  if (fallback) return fallback
  try { return localStorage.getItem(TOOL_DISPLAY_KEY) === 'expanded' ? 'expanded' : 'collapsed' } catch { return 'collapsed' }
}
function subscribe(notify: () => void) {
  listeners.add(notify)
  const changed = (event: StorageEvent) => { if (event.key === TOOL_DISPLAY_KEY || event.key === null) notify() }
  window.addEventListener('storage', changed)
  return () => { listeners.delete(notify); window.removeEventListener('storage', changed) }
}
export function setToolDisplay(value: ToolDisplay) {
  try { localStorage.setItem(TOOL_DISPLAY_KEY, value); fallback = undefined } catch { fallback = value }
  listeners.forEach(notify => notify())
}
export function useToolDisplay() { return useSyncExternalStore(subscribe, snapshot) }

/** Local toggles survive streaming updates; changing the preference resets them. */
export function useToolDisclosure(): [boolean, (open: boolean) => void] {
  const preference = useToolDisplay()
  const [state, setState] = useState({ preference, open: preference === 'expanded' })
  if (state.preference !== preference) {
    setState({ preference, open: preference === 'expanded' })
  }
  return [state.preference === preference ? state.open : preference === 'expanded', open => setState({ preference, open })]
}
