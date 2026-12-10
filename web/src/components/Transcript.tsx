// A session's items, in the order the store holds them (the collector folds
// the events, D1): one renderer per kind, each in its own error boundary
// keyed by the item's id.
//
// A row renders again only when its item (a new object for each version the
// store takes) or the session's environment changes: an upsert at the tail
// does not parse every message's Markdown again.
import { Fragment, memo } from 'react'
import { useToolDisclosure } from '../lib/toolDisplay'
import { clockTime } from '../lib/time'
import type { Item, ReviewResult } from '../generated/view'
import ResultReadObserver from './ResultReadObserver'
import ResultReview from './ResultReview'
import ItemBoundary from './ItemBoundary'
import AgentMessage from './items/AgentMessage'
import Marker from './items/Marker'
import PlanItem from './items/PlanItem'
import PluginContext from './items/PluginContext'
import QuestionCard from './items/QuestionCard'
import Thinking from './items/Thinking'
import ToolCall from './items/ToolCall'
import Terminal from './items/Terminal'
import Unrecognised from './items/Unrecognised'
import UserTurn from './items/UserTurn'
import { ArtifactCard } from './SessionFiles'
import { Icon } from '../lib/ui'
import type { ItemEnv, ItemOf } from './items/types'

export function ItemView({ item, env }: { item: Item; env: ItemEnv }) {
  switch (item.kind) {
    case 'artifact': return <ArtifactCard artifact={item.artifact} />
    case 'plugin_context':
      return <PluginContext item={item} />
    case 'user_turn':
      return <UserTurn item={item} env={env} />
    case 'message':
      return <AgentMessage item={item} env={env} />
    case 'thinking':
      return <Thinking item={item} env={env} />
    case 'terminal':
      return <Terminal item={item} />
    case 'tool_call':
      return <ToolCall item={item} env={env} />
    case 'plan':
      return <PlanItem item={item} env={env} />
    case 'question':
      return <QuestionCard item={item} env={env} />
    case 'marker':
      return <Marker item={item} env={env} />
    case 'unrecognised':
      return <Unrecognised item={item} env={env} />
    default: {
      // A kind from a newer server: named, never dropped.
      const kind = String((item as { kind?: unknown }).kind)
      return (
        <details className="unrec fade-in">
          <summary>
            Unsupported item (<bdi>{kind}</bdi>)
          </summary>
        </details>
      )
    }
  }
}

/** A tool call's `fabricated` as text, read outside its renderer so the
 *  boundary can show it whatever the renderer does. */
export function fabricatedOf(item: Item): string | undefined {
  if (item.kind !== 'tool_call') return undefined
  const fabricated = (item as { fabricated?: unknown }).fabricated
  if (fabricated === undefined) return undefined
  return typeof fabricated === 'string' ? fabricated : ''
}

const Row = memo(function Row({ item, env }: { item: Item; env: ItemEnv }) {
  return (
    <ItemBoundary version={item.version} fabricated={fabricatedOf(item)}>
      <ItemView item={item} env={env} />
    </ItemBoundary>
  )
})

/** Runs of adjacent tool calls and terminal evidence from the same turn;
 *  everything else stays its own group of one. A turn-less item (no
 *  `turn_id`) never joins a run — there is nothing to confirm it belongs. */
export function groupToolCallRuns(items: Item[]): Item[][] {
  const groups: Item[][] = []
  for (const item of items) {
    const head = groups[groups.length - 1]?.[0]
    if ((item.kind === 'tool_call' || item.kind === 'terminal') && (head?.kind === 'tool_call' || head?.kind === 'terminal') && item.turn_id !== undefined && item.turn_id === head.turn_id) {
      groups[groups.length - 1].push(item)
    } else {
      groups.push([item])
    }
  }
  return groups
}

/** Tools and terminal evidence, collapsed behind one line by default; expanding
 *  shows every call exactly as it renders on its own. */
function ToolCallGroup({ items, env }: { items: Array<ItemOf<'tool_call'> | ItemOf<'terminal'>>; env: ItemEnv }) {
  const [open, setOpen] = useToolDisclosure()
  const tools = items.filter(item => item.kind === 'tool_call').length
  const terminals = items.length - tools
  const summary = [tools ? `${tools} tool call${tools === 1 ? '' : 's'}` : '', terminals ? `${terminals} terminal${terminals === 1 ? '' : 's'}` : ''].filter(Boolean).join(' · ')
  return (
    <div className="tool-group fade-in">
      <button type="button" className="tool-line" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon.Wrench size={16} />
        <span className="tool-name">{open ? terminals ? 'Hide tools and terminals' : 'Hide tool calls' : summary}</span>
      </button>
      {open && items.map((item) => <Row key={item.id} item={item} env={env} />)}
    </div>
  )
}

export default function Transcript({ items, env, turnEnds, waiting = false, review }: { items: Item[]; env: ItemEnv; turnEnds?: ReadonlyMap<string, string>; waiting?: boolean; review?: ReviewResult }) {
  if (items.length === 0) return <p className="transcript-empty">Nothing in this session yet.</p>
  const groups = groupToolCallRuns(items)
  return (
    <>
      {groups.map((group, index) => {
        const first = group[0]
        const last = group[group.length - 1]
        const next = groups[index + 1]?.[0]
        const end = last.turn_id && last.turn_id !== next?.turn_id ? turnEnds?.get(last.turn_id) : undefined
        const reviewEnd = review && last.turn_id === review.turn_id && last.turn_id !== next?.turn_id
        return <Fragment key={first.id}>
          {group.length > 1 ? <ToolCallGroup items={group as Array<ItemOf<'tool_call'> | ItemOf<'terminal'>>} env={env} /> : <Row item={first} env={env} />}
          {end && <div className="divider turn-complete"><span>Turn complete{waiting && index === groups.length - 1 ? ' — waiting for input' : ''} · <time dateTime={end}>{clockTime(end)}</time></span></div>}
          {reviewEnd && <div className="result-review-footer">
            <ResultReview key={review.event_id} id={env.sessionId} review={review} />
            <ResultReadObserver key={review.event_id} id={env.sessionId} review={review} lastItem={last} />
          </div>}
        </Fragment>
      })}
    </>
  )
}
