// Operator preview only. The collector supplies already scoped, canonical
// records and conflict paths. A render never resolves keys or grants authority.
export interface Definition {
  title: string
  description: string
  milestone: string | null
  criteria: string[]
  manual_gate: boolean
  resources: string[]
  dependencies: string[]
}

interface Row {
  key: string
  current?: { version: number; definition: Definition }
  proposed: Definition
  conflicts: string[]
}

export interface Review {
  hat: string
  project: string
  revision: number
  digest: string
  rows: Row[]
}

const fields = {
  title: 'Title',
  description: 'Scope',
  milestone: 'Milestone',
  criteria: 'Criteria',
  manual_gate: 'Manual GO',
  resources: 'Resources',
  dependencies: 'Requires',
} satisfies Record<keyof Definition, string>

function display(value: Definition[keyof Definition]) {
  if (typeof value === 'boolean') return value ? 'Yes' : 'No'
  if (Array.isArray(value)) return value.length ? <ul>{value.map((text, i) => <li key={i}>{text}</li>)}</ul> : 'None'
  return value || 'None'
}

function compare(row: Row) {
  const prior = row.current?.definition
  const changes = (Object.keys(fields) as (keyof Definition)[]).filter(key =>
    !prior || JSON.stringify(prior[key]) !== JSON.stringify(row.proposed[key]))
  const kind = !prior ? 'Added' : changes.length ? 'Changed' : 'Unchanged'
  return { ...row, changes, kind }
}

export function PlanReview({ review, stale }: { review: Review; stale: boolean }) {
  const rows = review.rows.map(compare)
  const conflicts = rows.filter(row => row.conflicts.length).length
  const counts = new Map<string | null, number>()
  for (const { proposed } of rows) counts.set(proposed.milestone, (counts.get(proposed.milestone) ?? 0) + 1)
  const count = (kind: string) => rows.filter(row => row.kind === kind).length
  return <section className="daily-facts" aria-label="Plan review" key={review.digest}>
    <h2>{review.hat} / {review.project} · Preview v{review.revision}</h2>
    <p>{count('Added')} added · {count('Changed')} changed · {count('Unchanged')} unchanged · {conflicts} with conflicts</p>
    <p>New tasks stay paused. Omitted tasks stay as they are. No starts or GO approvals.</p>
    {stale && <p role="alert">This preview is stale. Refresh before reviewing changes.</p>}
    {conflicts > 0 && <p role="alert">Resolve all conflicts before applying this plan.</p>}
    <ul aria-label="Milestones">
      {[...counts].map(([name, count]) => <li key={JSON.stringify(name)}>{name ?? 'No milestone'} · {count}</li>)}
    </ul>
    {rows.map(({ key, kind, current, proposed, conflicts, changes }) =>
      <article key={key} aria-label={key}>
        <strong>{key} · {kind} · {proposed.title}</strong>
        {proposed.manual_gate && <p>Manual GO · human decision required</p>}
        <div>Requires {display(proposed.dependencies)}</div>
        {conflicts.map((reason, i) => <p key={i}>{reason}</p>)}
        <details open={kind === 'Changed' || conflicts.length > 0}>
          <summary>{current ? 'Compare with v' + current.version : 'Inspect proposed task'}</summary>
          {current && !changes.length && <p>Matches the current task.</p>}
          <dl>{changes.map(field => <div key={field}>
            <dt>{fields[field]}</dt>
            {current && <dd>Current · {display(current.definition[field])}</dd>}
            <dd>Proposed · {display(proposed[field])}</dd>
          </div>)}</dl>
        </details>
      </article>)}
  </section>
}
