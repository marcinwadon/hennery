// Updates outside the structured item union retain their collapsed raw JSON.
// Session rename metadata has a known label even on this view protocol version.
import Markdown from '../Markdown'
import { CutNote } from './parts'
import type { ItemEnv, ItemOf } from './types'

export default function Unrecognised({ item, env }: { item: ItemOf<'unrecognised'>; env: ItemEnv }) {
  if (item.update_kind === 'acp_update/compaction_update') {
    try {
      const update = JSON.parse(item.raw)?.payload?.update
      const label = ({ started: 'Compacting conversation…', in_progress: 'Compacting conversation…', completed: 'Conversation compacted', failed: 'Conversation compaction failed' } as Record<string, string>)[update?.status]
      if (label) {
        const summary = Array.isArray(update.summary) ? update.summary.filter((block: unknown): block is { type: 'text'; text: string } => typeof block === 'object' && block !== null && 'type' in block && block.type === 'text' && 'text' in block && typeof block.text === 'string').map((block: { text: string }) => block.text).join('\n\n') : ''
        return <details className="unrec fade-in">
          <summary>{label}</summary>
          {summary && <Markdown>{summary}</Markdown>}
          <details><summary>Technical details</summary><pre className="tool-io">{item.raw}</pre></details>
          {item.truncated && <CutNote sessionId={env.sessionId}>This update was cut.</CutNote>}
        </details>
      }
    } catch { /* Truncated or malformed evidence retains the raw fallback. */ }
  }
  return (
    <details className="unrec fade-in">
      <summary>
        {item.update_kind === 'session_renamed' ? 'Session name changed' : <>Unsupported update (<bdi>{item.update_kind}</bdi>)</>}
      </summary>
      <pre className="tool-io">{item.raw}</pre>
      {item.truncated && <CutNote sessionId={env.sessionId}>This update was cut.</CutNote>}
    </details>
  )
}
