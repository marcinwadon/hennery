import { useEffect, useState } from 'react'
import { when, workApi } from '../../api/work'
import { useClient } from '../../app-client'
import { Button, Input } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { useResource } from '../../hooks/useResource'
import { useWorkMutation } from './useWorkMutation'

interface Scope {
  key: string
  id: string
  title: string
  version: number
  description: string
  criteria: string[]
  resources: string[]
  requires: string[]
}
interface Review {
  hat_id: string
  project: string
  revision: number
  reason: string
  runner?: { host: string; agent: string; cwd: string; revision: number; config?: { model?: string; mode?: string } }
  online?: boolean
  members: Scope[]
  excluded?: number
  nonce?: string
  review_expires?: number
  run?: { id: string; revision: number; used: number; budget: number; starts: number; expires: number; stopped?: string; occupied: number }
  progress?: { key: string; status: string | null }[]
}

const reasons: Record<string, string> = {
  work_draining: 'Work admission paused for maintenance.',
  'plan.required': 'Apply a new paused plan before enabling autopilot.',
  'runner.disabled': 'Review the project runner and host. Autopilot requires an enabled runner. Enabling a runner separately can start other queued work.',
  'plan.empty': 'No eligible additions. Use a new plan with criteria and explicit software resource labels.',
  'plan.review': 'Off. Review the exact tasks before starting.',
  'plan.scheduled': 'Scheduled. No admissions before the start time.',
  'plan.waiting': 'Waiting for eligible work. Check prerequisites, retry times and host availability.',
  'plan.running': 'A worker holds the project checkout. Stop waits for confirmed release.',
  'plan.decision': 'New starts are on hold. Review the blocked task in Work.',
  'plan.budget': 'The attempt budget is spent. No further automatic starts.',
  'plan.stopping': 'Admission closed. Reconciling worker state.',
  'plan.stopped': 'Off. Review remaining tasks for manual Run now or apply a new plan.',
  'capacity.simulator': 'Waiting for the simulator on this host.',
  'capacity.global': 'Waiting for a global Work slot.',
  'capacity.host': 'Waiting for a Work slot on the runner host.',
  'capacity.checkout': 'Waiting for the runner folder to be released.',
  'stop.verify': 'Confirm the earlier session stopped before starting new work.',
}

const endings: Record<string, string> = {
  operator: 'Stopped by operator', expired: 'Time window expired', policy_changed: 'Plan or runner policy changed',
  complete: 'Selected tasks finished', budget: 'Attempt limit reached', ticket_changed: 'Task paused or scope changed',
  ticket_deleted: 'A task was deleted',
}

interface Props { hat: string; project: string; stale: boolean; reload: () => void }

export function Autopilot({ hat, project, stale, reload }: Props) {
  const client = useClient()
  const path = workApi(hat) + '/work/autopilot'
  const state = useResource(() => client.request<Review>('GET', path + '?project=' + encodeURIComponent(project)), [hat, project], true, true)
  const data = state.data
  const run = data?.run
  const active = !!run && !run.stopped
  const [open, setOpen] = useState(false)
  const action = useWorkMutation(false, state.reload)
  const refresh = state.reload
  useEffect(() => {
    if (!active && !run?.occupied) return
    const id = window.setInterval(() => { if (!document.hidden) refresh() }, 5000)
    return () => clearInterval(id)
  }, [active, run?.occupied, refresh])
  async function send(command: object) {
    if (await action.send('POST', path, { project, action: command })) {
      refresh()
      reload()
      setOpen(false)
    }
  }
  if (!data && !state.error) return null
  return <section className="wk-plan" aria-label="Plan autopilot">
    <Button small aria-expanded={open} onClick={() => { if (!open) refresh(); setOpen(!open) }}>
      Autopilot · {state.error ? 'Check status' : active ? 'On' : 'Off'}
    </Button>
    {run && (active || !!run.occupied || open) && <>
      <strong>Plan v{run.revision} · {run.used}/{run.budget} attempts · {run.occupied} reserved</strong>
      <p>{when(run.starts)} – {when(run.expires)}</p>
      {run.stopped && <p>{endings[run.stopped] ?? run.stopped}</p>}
      {run.occupied > 0 && run.stopped && <p>Awaiting confirmed stop. Reservations are still held.</p>}
      {active && <Button disabled={action.busy} onClick={() => send({ kind: 'stop', run_id: run.id })}>Stop autopilot</Button>}
    </>}
    {(state.error || action.error) && <p role="alert">{state.error || action.error}</p>}
    {data && (open || active) && <>
      <p>{reasons[data.reason] ?? data.reason}</p>
      {data.runner && <p>{data.runner.host} · {data.online ? 'Online' : 'Offline'} · {data.runner.cwd} · {data.runner.agent} · {data.runner.config?.model || 'Default model'} · {data.runner.config?.mode || 'Configured permissions'}</p>}
      {open && data.progress && <ul>{data.progress.map(task => <li key={task.key}>{task.key} · {task.status ?? 'deleted'}</li>)}</ul>}
      {open && data.nonce && <Approval key={data.nonce} review={data} busy={action.busy} disabled={stale || !!state.error} send={send} />}
    </>}
    {open && <Button small disabled={action.busy} onClick={refresh}>Refresh autopilot</Button>}
  </section>
}

function Approval({ review, busy, disabled, send }: {
  review: Review; busy: boolean; disabled: boolean; send: (action: object) => Promise<void>
}) {
  const [confirmed, setConfirmed] = useState(false)
  const [budget, setBudget] = useState(Math.min(64, review.members.length))
  const [minutes, setMinutes] = useState(60)
  const [delay, setDelay] = useState(0)
  const now = useNow(1000)
  const expired = disabled || now >= (review.review_expires ?? 0) * 1000
  return <form className="wk-plan" onSubmit={event => {
    event.preventDefault()
    if (!expired && confirmed && !busy) void send({ kind: 'start', nonce: review.nonce, review_expires: review.review_expires,
      budget, duration_minutes: minutes, delay_minutes: delay })
  }}>
    <strong>Plan v{review.revision} · {review.members.length} selected · {review.excluded} excluded</strong>
    <p>Only these tasks and retries may start. Shared folders run one at a time. Two Work slots per host, four overall. Hardware and manual GO stay out.</p>
    <p>Workers keep configured access across repositories. No new permission to merge, deploy or write back. The window ends active work too.</p>
    {review.members.map(t => <article key={t.id}>
      <strong>{t.key} · v{t.version} · {t.title}</strong>
      <p>{t.description}</p>
      <p>{t.resources.join(', ')} · Requires {t.requires.join(', ') || 'none'}</p>
      <ul>{t.criteria.map((c, i) => <li key={i}>{c}</li>)}</ul>
    </article>)}
    <Input label="Total attempts" type="number" min={1} max={64} required disabled={busy} value={budget} onChange={e => { setBudget(Number(e.target.value)); setConfirmed(false) }} />
    <Input label="Start delay (minutes)" type="number" min={0} max={60} required disabled={busy} value={delay} onChange={e => { setDelay(Number(e.target.value)); setConfirmed(false) }} />
    <Input label="Run window (minutes)" type="number" min={1} max={240} required disabled={busy} value={minutes} onChange={e => { setMinutes(Number(e.target.value)); setConfirmed(false) }} />
    {expired && <p role="alert">Refresh the review before approving.</p>}
    <label><input type="checkbox" disabled={expired || busy} checked={confirmed} onChange={e => setConfirmed(e.target.checked)} /> I approve these tasks, runner, time window and attempt limit.</label>
    <Button type="submit" disabled={!confirmed || expired || busy}>Enable autopilot for this plan</Button>
  </form>
}
