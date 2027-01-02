import { render, screen, within } from '@testing-library/react'
import { expect, it } from 'vitest'
import { PlanReview, type Definition, type Review } from './PlanReview'

function task(title: string, deps: string[] = [], milestone = 'Simulation'): Definition {
  return {
    title, description: '', dependencies: deps, milestone,
    manual_gate: title === 'GO', resources: title.startsWith('DEV') ? ['device'] : [],
    criteria: ['Synthetic result recorded'],
  }
}

function review(definitions: Definition[]): Review {
  return { hat: 'Lab', project: 'Fixture', revision: 12, digest: 'first',
    rows: definitions.map(proposed => ({ key: proposed.title, proposed, conflicts: [] })) }
}

it('presents 42 paused proposals with prerequisites, milestones and one human gate', () => {
  const sims = ['SIM-A', 'SIM-B']
  const plan = review([
    ...sims.map(key => task(key)),
    ...Array.from({ length: 29 }, (_, i) => task('OFF-' + i, sims, 'Offline')),
    task('GO', sims, 'Bench'),
    ...Array.from({ length: 10 }, (_, i) => task('DEV-' + i, ['GO'], 'Bench')),
  ])
  render(<PlanReview review={plan} stale={false} />)
  expect(screen.getAllByRole('article')).toHaveLength(42)
  expect(screen.getByText('42 added · 0 changed · 0 unchanged · 0 with conflicts')).toBeTruthy()
  expect(screen.getByText('Bench · 11')).toBeTruthy()
  expect(screen.getByText('Manual GO · human decision required')).toBeTruthy()
  const offline = within(screen.getByRole('article', { name: 'OFF-0' }))
  for (const key of sims) expect(offline.getAllByText(key).length).toBeGreaterThan(0)
  expect(within(screen.getByRole('article', { name: 'DEV-0' })).getAllByText('GO').length).toBeGreaterThan(0)
  expect(screen.queryByRole('button')).toBeNull()
})

it('shows old and proposed edges, criteria and a blocking cycle without interpreting markup', () => {
  const plan = review([task('A', ['B']), task('C')])
  const prior = task('A', ['C'])
  plan.rows[0].current = { version: 3, definition: prior }
  plan.rows[0].proposed.criteria = ['<script>GO</script>']
  plan.rows[0].conflicts.push('Cycle A → B → A')
  plan.rows[1].current = { version: 8, definition: task('C') }
  const {container} = render(<PlanReview review={plan} stale />)
  expect(screen.getByText('0 added · 1 changed · 1 unchanged · 1 with conflicts')).toBeTruthy()
  expect(screen.getAllByRole('alert')).toHaveLength(2)
  expect(screen.getByText('Cycle A → B → A')).toBeTruthy()
  expect(screen.getByText('Compare with v3')).toBeTruthy()
  expect(screen.getByText('C')).toBeTruthy()
  expect(screen.getByText('Synthetic result recorded')).toBeTruthy()
  expect(screen.getByText('<script>GO</script>')).toBeTruthy()
  expect(container.querySelector('script')).toBeNull()
})
