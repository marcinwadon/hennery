import { useState } from 'react'
import { when, workApi } from '../../api/work'
import { Button, Textarea } from '../../components/ui'
import { useNow } from '../../hooks/useNow'
import { PlanReview, type Review } from './PlanReview'
import { useWorkMutation } from './useWorkMutation'

interface Preview extends Review {
  hat_id: string
  preview_id: string
  expires_at: number
  edits: number
  changes: number
  conflicts: boolean
}

interface Receipt {
  revision: number
  created: number
  edited: number
}

interface Props {
  hat: string
  project: string
  stale: boolean
  reload: () => void
}

export function PlanEditor(props: Props) {
  const [open, setOpen] = useState(false)
  if (!open) return <Button small disabled={props.stale} onClick={() => setOpen(true)}>Review plan</Button>
  return <Editor {...props} close={() => setOpen(false)} />
}

function Editor({ hat, project, stale, reload, close }: Props & { close: () => void }) {
  const now = useNow(1000)
  const [draft, setDraft] = useState('')
  const [preview, setPreview] = useState<Preview>()
  const [receipt, setReceipt] = useState<Receipt>()
  const [confirmed, setConfirmed] = useState(false)
  const [invalid, setInvalid] = useState('')
  const [conflict, setConflict] = useState(false)
  const action = useWorkMutation(stale, () => setConflict(true))
  const base = workApi(hat) + '/work/plans/'
  const expired = stale || conflict || !!preview && preview.expires_at * 1000 <= now
  function reset() {
    setPreview(undefined)
    setInvalid('')
    setConfirmed(false)
    setConflict(false)
  }
  async function inspect() {
    reset()
    if (new TextEncoder().encode(draft).length > 65536) return setInvalid('Plan exceeds 64 KiB. Reduce this batch before review.')
    let input: { schema?: number; project?: string; tickets?: unknown }
    try { input = JSON.parse(draft) } catch { return setInvalid('Paste a valid JSON plan.') }
    if (input?.project !== project || input.schema !== 1 || !Array.isArray(input.tickets))
      return setInvalid('Use schema 1 with tickets for this exact project.')
    const result = await action.send<Preview>('POST', base + 'preview', input, false)
    if (result && result.hat_id === hat && result.project === project) setPreview(result)
  }
  async function apply() {
    if (!preview || expired || preview.conflicts || !preview.changes || (preview.edits && !confirmed)) return
    const result = await action.send<Receipt>('POST', base + 'apply', {
      project, preview_id: preview.preview_id, digest: preview.digest, confirm_changes: true,
    }, false)
    if (result) {
      setReceipt(result)
      setDraft('')
      reset()
      reload()
    }
  }
  return <section className="wk-plan" aria-label="Project plan">
    <Button small disabled={action.busy} onClick={close}>Close plan</Button>
    {receipt ? <p role="status">Applied plan v{receipt.revision} · {receipt.created} created · {receipt.edited} edited · All changes paused</p> : <>
      <p>Review up to 128 tickets in 64 KiB. Use external_key and title for each task. Include expected_version for edits. Never paste secrets.</p>
      <Textarea label="Plan JSON" rows={6} disabled={action.busy} value={draft}
        placeholder={JSON.stringify({ schema: 1, project, tickets: [{ external_key: 'SIM-1', title: 'Build simulator' }] })}
        onChange={event => { reset(); setDraft(event.target.value) }} />
      <Button disabled={action.busy || stale || !draft.trim()} onClick={inspect}>Preview changes</Button>
      {preview && <>
        <PlanReview review={preview} stale={expired} />
        <p>Review expires {when(preview.expires_at)}. Resource labels do not reserve devices or start agents.</p>
        {!preview.conflicts && preview.changes > 0 && <>
          {preview.edits > 0 && <label><input type="checkbox" checked={confirmed} disabled={action.busy || expired}
            onChange={e => setConfirmed(e.target.checked)} /> I reviewed the edits and dependency changes. Edited tickets lose prior criterion evidence.</label>}
          <Button disabled={expired || action.busy || (preview.edits > 0 && !confirmed)} onClick={apply}>Apply {preview.changes} paused</Button>
        </>}
      </>}
      {(invalid || action.error) && <p role="alert">{invalid || action.error}</p>}
    </>}
  </section>
}
