// Prompts retain their plain text and attachments.
// Messages from other sessions and marked automation start collapsed.
import { useState } from 'react'
import { Link } from '../../router'
import { sessionPath } from '../SessionRow'
import { USER_LABEL } from '../../lib/agent'
import { Icon } from '../../lib/ui'
import { clockTime } from '../../lib/time'
import { Icon as Glyph } from '../ui'
import { CutNote, Speaker } from './parts'
import type { ItemEnv, ItemOf } from './types'

/** The image types a page shows; anything else is named, not loaded. */
export const SHOWN_IMAGE_TYPES: ReadonlySet<string> = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])

/** The attachment store's address for an image, or `null` when the hash is
 *  not one (64 lowercase hex digits): then nothing is loaded. */
export function attachmentHref(sha256: unknown): string | null {
  return typeof sha256 === 'string' && /^[0-9a-f]{64}$/.test(sha256) ? `/api/attachments/${sha256}` : null
}

function Attachment({ mimeType, sha256 }: { mimeType: string; sha256: unknown }) {
  const href = attachmentHref(sha256)
  if (href === null) {
    return (
      <p className="item-note">
        An image of type <bdi>{mimeType}</bdi>, not shown: its reference is not one the attachment store makes.
      </p>
    )
  }
  return <img className="user-image" src={href} alt="An attached image" />
}

/** A turn the session scheduled for itself, after it ran: closed, so the
 *  operator's own messages stand out in a loop. */
function RanScheduled({ item, env }: { item: ItemOf<'user_turn'>; env: ItemEnv }) {
  const text = item.content.filter(block => block.type === 'text').map(block => block.text).join('\n')
  return (
    <details className="sched sched-ran">
      <summary>
        <Glyph name="clock" size={18} />
        <strong>{clockTime(item.ts)}</strong>
        <em>Scheduled turn</em>
        <span className="sched-start"><bdi>{text}</bdi></span>
        <Glyph name="chevron-down" size={16} />
      </summary>
      <div>
        <p><bdi>{text}</bdi></p>
        {item.truncated && <CutNote sessionId={env.sessionId}>This prompt was cut.</CutNote>}
      </div>
    </details>
  )
}

export default function UserTurn({ item, env }: { item: ItemOf<'user_turn'>; env: ItemEnv }) {
  const [open, setOpen] = useState(false)
  const origin = item.origin
  if (origin?.kind === 'scheduled') return <RanScheduled item={item} env={env} />
  // `inbox_worker` is a server-written marker (never derived from the
  // message text) identifying an explicitly registered automation, such as
  // the assistant inbox watch/worker; an ordinary external_client message
  // still renders in full.
  const source = origin?.kind === 'parent' || origin?.kind === 'peer' ? origin.session_id : origin?.kind === 'child_report' ? origin.child_id : undefined
  const collapsible = source !== undefined || (origin?.kind === 'external_client' && origin.inbox_worker)
  const label = origin?.kind === 'external_client' ? 'External MCP client' : origin?.kind === 'peer' ? 'Peer session message' : origin?.kind === 'parent' ? 'Parent instruction' : origin?.kind === 'child_report' ? 'Child report' : origin?.kind === 'plugin_context' ? 'Plug-in context' : USER_LABEL
  return (
    <Speaker who={source ? 'agent' : 'user'} label={label} ts={item.ts}>
      {source && <Link className="item-note" to={sessionPath(source)}>Source session</Link>}
      {collapsible && (
        <button type="button" className="tool-line" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          <Icon.Branch size={16} />
          <span className="tool-name">{open ? 'Hide message' : 'Show message'}</span>
        </button>
      )}
      {(!collapsible || open) && <div className="bubble user">
        {item.content.map((block, i) =>
          block.type === 'text' ? (
            <p key={i} className="user-text">
              {block.text}
            </p>
          ) : block.type === 'file' ? (
            <a key={i} className="file-download" href={attachmentHref(block.sha256) ?? undefined} download={block.name}><bdi>{block.name}</bdi> · Download</a>
          ) : block.type === 'image' && SHOWN_IMAGE_TYPES.has(block.mimeType) ? (
            <Attachment key={i} mimeType={block.mimeType} sha256={block.sha256} />
          ) : (
            <p key={i} className="item-note">
              An attachment of type <bdi>{block.type === 'image' ? block.mimeType : String((block as { type?: unknown }).type)}</bdi>, not shown.
            </p>
          ),
        )}
      </div>}
      {item.truncated && <CutNote sessionId={env.sessionId}>{origin?.kind === 'child_report' ? 'This report was cut.' : origin?.kind === 'parent' ? 'This instruction was cut.' : 'This prompt was cut.'}</CutNote>}
    </Speaker>
  )
}
