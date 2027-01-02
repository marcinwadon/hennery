import { useEffect, useState } from 'react'
import { useClient } from '../../app-client'
import { Button } from '../../components/ui'
import { useResource } from '../../hooks/useResource'
import { useWorkMutation } from './useWorkMutation'

interface Gate {
  revision: number
  draining: boolean
  rollout_ready: boolean
  queued: number
  waiting: number
  blocked: number
  plans: number
  starting: number
  running: number
  stopping: number
  verify_stop: number
  pending_prompts: number
  pending_effects: number
}

const path = '/api/work/maintenance'

export function Maintenance({ reload }: { reload: () => void }) {
  const client = useClient()
  const state = useResource(() => client.request<Gate>('GET', path), [], true, true)
  const [open, setOpen] = useState(false)
  const [confirmed, setConfirmed] = useState<number>()
  const gate = state.data
  const refresh = state.reload
  const action = useWorkMutation(!!state.error, refresh)
  useEffect(() => {
    const timer = window.setInterval(() => { if (!document.hidden) refresh() }, open || gate?.draining ? 5000 : 30000)
    return () => clearInterval(timer)
  }, [open, gate?.draining, refresh])
  async function change(g: Gate) {
    if (confirmed !== g.revision || state.error || (g.draining && !g.rollout_ready)) return
    setConfirmed(undefined)
    if (await action.send('POST', path, { expected_revision: g.revision, draining: !g.draining })) reload()
    refresh()
  }
  return <section className="wk-plan" aria-label="Work maintenance">
    <Button small aria-expanded={open} onClick={() => { setOpen(!open); setConfirmed(undefined); refresh() }}>
      {state.error ? 'Check Work queue' : gate?.draining ? 'Work paused for maintenance' : 'Work queue'}
    </Button>
    {gate?.draining && !state.error && <strong>{gate.rollout_ready ? 'Work drained' : 'Waiting for Work to drain'}</strong>}
    {open && <>
      {(state.error || action.error) && <p role="alert">{state.error || action.error}</p>}
      {gate && !state.error && <>
        <strong>All hats and projects · revision {gate.revision}</strong>
        <p>{gate.queued} queued · {gate.waiting} waiting · {gate.blocked} blocked · {gate.plans} open plans</p>
        <p>{gate.starting} starting · {gate.running} running · {gate.stopping} stopping · {gate.pending_prompts} pending prompts</p>
        <p>{gate.verify_stop} stops to verify · {gate.pending_effects} unresolved effects</p>
        {gate.draining
          ? <p>Verify any uncertain stops or effects on the ticket. Resume only after maintenance. Queued work and unexpired plans can start immediately.</p>
          : <p>Drain suspends new Work starts across all hats. Already issued turns can finish. Reserved tasks awaiting their first prompt are paused and their plans close. Other sessions continue.</p>}
        {(!gate.draining || gate.rollout_ready) && <>
          <label><input type="checkbox" checked={confirmed === gate.revision} disabled={action.busy}
            onChange={event => setConfirmed(event.target.checked ? gate.revision : undefined)} /> I reviewed the Work queue across all hats.</label>
          <Button disabled={action.busy || confirmed !== gate.revision} onClick={() => change(gate)}>
            {gate.draining ? 'Resume Work admission' : 'Drain Work'}
          </Button>
        </>}
      </>}
      <Button small onClick={refresh}>Refresh queue</Button>
    </>}
  </section>
}
