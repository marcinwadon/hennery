// The agent's reply, as Markdown.
import { useRef, useState } from 'react'
import Markdown from '../Markdown'
import { messagePlainText } from './messagePlainText'
import { CutNote, Speaker } from './parts'
import type { ItemEnv, ItemOf } from './types'

export default function AgentMessage({ item, env }: { item: ItemOf<'message'>; env: ItemEnv }) {
  const bubble = useRef<HTMLDivElement>(null)
  const [copyResult, setCopyResult] = useState<{ version: number; status: string }>()
  const copyStatus = copyResult?.version === item.version ? copyResult.status : ''

  async function copy() {
    if (!bubble.current) return
    try {
      await navigator.clipboard.writeText(messagePlainText(bubble.current))
      setCopyResult({ version: item.version, status: 'Message copied as plain text.' })
    } catch {
      setCopyResult({ version: item.version, status: 'Clipboard unavailable.' })
    }
  }

  return (
    <Speaker who="agent" label={env.agent} ts={item.ts} action={item.text.trim() && (
      <button type="button" className="btn btn-ghost btn-sm msg-copy" onClick={() => void copy()}>
        Copy plain text
      </button>
    )}>
      <div className="bubble" ref={bubble}>
        <Markdown>{item.text}</Markdown>
      </div>
      <span className={copyStatus ? 'item-note' : 'sr-only'} role="status">{copyStatus}</span>
      {item.truncated && <CutNote sessionId={env.sessionId}>This message was cut.</CutNote>}
    </Speaker>
  )
}
