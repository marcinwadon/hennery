// The turns this session scheduled for itself (design `ScheduledStates`),
// above the message field: closed, the time and the start of the prompt;
// open, the whole prompt and what the operator may do with it. The two
// nearest show, the rest behind one line. Writing a message changes none.
import { useRef, useState, type FormEvent } from 'react'
import { useClient } from '../app-client'
import { messageOf } from '../api/errors'
import { cancelScheduledTurn, editScheduledTurn, runScheduledTurn } from '../api/turns'
import type { ScheduledTurn } from '../generated/protocol'
import { useNow } from '../hooks/useNow'
import { dateFields, dueIn, dueTime, dueWaits, fromFields, inARow, type DueState } from '../lib/scheduled'
import { clockTime } from '../lib/time'
import { Icon } from './ui'

const SHOWN = 2

interface Draft { turn: ScheduledTurn; day: string; time: string; text: string }

interface Props {
  sessionId: string
  turns: ScheduledTurn[]
  state: DueState
  /** After a change of the operator's, also a refused one: read them again. */
  changed: () => Promise<void>
}

export default function ScheduledTurns({ sessionId, turns, state, changed }: Props) {
  const client = useClient()
  const now = useNow(1000)
  const [all, setAll] = useState(false)
  const [drafts, setDrafts] = useState<Record<string, Draft>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const pending = useRef(false)

  const drop = (id: string) => setDrafts(({ [id]: _, ...rest }) => rest)
  const change = (id: string, part: Partial<Draft>) => setDrafts(drafts => ({ ...drafts, [id]: { ...drafts[id], ...part } }))

  async function mutate(work: () => Promise<unknown>): Promise<boolean> {
    if (pending.current) return false
    pending.current = true
    setBusy(true)
    setError(null)
    try {
      await work()
      return true
    } catch (err) {
      setError(messageOf(err))
      return false
    } finally {
      try { await changed() } finally { pending.current = false; setBusy(false) }
    }
  }

  // One that started or was cancelled under an edit keeps its text here.
  const lost = Object.values(drafts).filter(draft => !turns.some(turn => turn.id === draft.turn.id))
  if (!turns.length && !lost.length) return null

  async function save(event: FormEvent, draft: Draft) {
    event.preventDefault()
    const { turn } = draft
    const same = dateFields(turn.at)
    // The fields hold minutes: an untouched time keeps its seconds.
    const at = draft.day === same.day && draft.time === same.time ? turn.at : fromFields(draft.day, draft.time)
    if (at === null) return setError('Give a day and a time.')
    if (await mutate(() => editScheduledTurn(client, sessionId, turn.id, { at, text: draft.text }))) drop(turn.id)
  }

  const shown = all ? turns : turns.slice(0, SHOWN)
  const more = turns.length - shown.length

  const editor = (draft: Draft, gone: boolean) => <form key={draft.turn.id} className="sched sched-edit" aria-label="Edit scheduled turn" onSubmit={event => void save(event, draft)}>
    <Icon name="clock" size={18} />
    <div>
      <div className="sched-fields">
        <label>Day <input type="date" required disabled={busy || gone} value={draft.day} min={dateFields(now).day} onChange={event => change(draft.turn.id, { day: event.target.value })} /></label>
        <label>Time <input type="time" required disabled={busy || gone} value={draft.time} onChange={event => change(draft.turn.id, { time: event.target.value })} /></label>
      </div>
      <textarea aria-label="Scheduled message" readOnly={gone} disabled={busy} value={draft.text} onChange={event => change(draft.turn.id, { text: event.target.value })} />
      {gone && <small role="status">This turn has started or was cancelled. Your edit was not applied.</small>}
      <footer>
        {gone
          ? <button type="button" className="btn btn-ghost btn-sm" onClick={() => drop(draft.turn.id)}>Dismiss edit</button>
          : <><button type="submit" className="btn btn-primary btn-sm" disabled={busy || !draft.text.trim()}>Save</button>
            <button type="button" className="btn btn-ghost btn-sm" disabled={busy} onClick={() => { setError(null); drop(draft.turn.id) }}>Keep as it was</button></>}
      </footer>
    </div>
  </form>

  return <section className="sched-list" aria-label="Scheduled turns">
    {lost.map(draft => editor(draft, true))}
    {shown.map(turn => {
      const draft = drafts[turn.id]
      if (draft) return editor(draft, false)
      const late = turn.at <= now
      return <details key={turn.id} className={'sched' + (late ? ' sched-late' : '')}>
        <summary>
          <Icon name="clock" size={18} />
          <strong>{dueTime(turn.at, now)}</strong>
          <em>{late ? dueWaits(turn.at, now, state) : dueIn(turn.at, now)}</em>
          <span className="sched-start"><bdi>{turn.text}</bdi></span>
          <Icon name="chevron-down" size={16} />
        </summary>
        <div>
          <p><bdi>{turn.text}</bdi></p>
          <small>{turn.edited ? 'Written by the agent' : `Written by the agent at ${clockTime(new Date(turn.created_at).toISOString())}`}{turn.edited && ', edited by you'}. {inARow(turn.in_a_row)}</small>
          <footer>
            {!late && <button type="button" className="btn btn-secondary btn-sm" disabled={busy} onClick={() => void mutate(() => runScheduledTurn(client, sessionId, turn.id))}>Run now</button>}
            <button type="button" className="btn btn-secondary btn-sm" disabled={busy} onClick={() => { setError(null); setDrafts(drafts => ({ ...drafts, [turn.id]: { turn, ...dateFields(turn.at), text: turn.text } })) }}>Edit</button>
            <button type="button" className="btn btn-ghost btn-sm" disabled={busy} onClick={() => void mutate(() => cancelScheduledTurn(client, sessionId, turn.id))}>Cancel this turn</button>
          </footer>
        </div>
      </details>
    })}
    {(more > 0 || (all && turns.length > SHOWN)) && <button type="button" className="btn btn-ghost btn-sm" aria-expanded={all} onClick={() => setAll(!all)}>
      {all ? 'Show fewer' : `${more} more, ${more > 1 ? 'next ' : ''}${dueTime(turns[SHOWN].at, now)}`}
    </button>}
    {error && <p className="form-error" role="alert"><bdi>{error}</bdi></p>}
  </section>
}
