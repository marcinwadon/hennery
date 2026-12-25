// The rail's rings (redesign 2026-12 §8): one per account, grouped by
// agent, with the letters of the hats that use it; the current hat's
// account framed. Dashed with no reading, faded when the report is over an
// hour old, the reset time in place of the percentage once a limit is
// reached. Hover or focus opens a small card with the account's meters and
// its credits; a tap (a coarse pointer) opens it too, with the way to the
// Usage page.
import { useEffect, useRef, useState, type CSSProperties, type MouseEvent } from 'react'
import type { AccountUsage, HatItem, HostItem, UsageAccounts } from '../generated/protocol'
import { accountTitle, agentName, byAgent, headline, isOld, meters, planWord, reportedAgo, resetShort, ring, shownBalance, tileLabel, windowWord } from '../lib/accountUsage'
import { safeColour } from '../lib/manage'
import { visible } from '../lib/text'
import { Link } from '../router'
import { HatLetter } from './HatSwitch'
import { HatChip } from './ui'
import '../styles/account-usage.css'

export const USAGE_PATH = '/settings/usage'
/** The ring's circumference at r=11 (2π·11), the dash array's whole. */
const RING = 69.1

/** The hats that use an account, in the hats' order, by name. */
function hatsOf(account: AccountUsage, hats: HatItem[] | null): HatItem[] {
  const ids = new Set(account.hats.map(h => h.hat_id))
  return (hats ?? []).filter(h => ids.has(h.id))
}

export function Ring({ percent, level, none = false, old = false }: { percent: number; level: number | null; none?: boolean; old?: boolean }) {
  const arc = none ? 0 : Math.max(0, Math.min(100, percent)) * RING / 100
  // Not `ring`: that is a Tailwind utility (a one-pixel box shadow), and it framed the svg.
  return <svg className={'use-ring' + (level ? ` l${level}` : '') + (none ? ' none' : '') + (old ? ' old' : '')} width="28" height="28" viewBox="0 0 28 28" fill="none" strokeWidth="4" aria-hidden="true">
    <circle cx="14" cy="14" r="11" className="track" />
    {!none && <circle cx="14" cy="14" r="11" className="arc" strokeDasharray={`${arc.toFixed(1)} ${RING}`} transform="rotate(-90 14 14)" />}
  </svg>
}

function Tile({ account, hats, current, open, onOpen, onClose, now }: { account: AccountUsage; hats: HatItem[]; current: boolean; open: boolean; onOpen: (touch: boolean) => void; onClose: () => void; now: number }) {
  const view = ring(account, now)
  const old = isOld(account.reported_at, now)
  const label = tileLabel(account, hats.map(h => visible(h.name)), now)
  const shown = hats.length > 3 ? hats.slice(0, 2) : hats
  const click = (event: MouseEvent) => {
    // A tap opens the card first; a second tap, or a mouse click, goes to the page.
    if (!open && window.matchMedia?.('(pointer: coarse)').matches) { event.preventDefault(); onOpen(true) }
  }
  return <Link to={USAGE_PATH} className={'use-dot' + (current ? ' cur' : '')} aria-label={label} title={label} aria-describedby={open ? `use-pop-${account.id}` : undefined}
    onMouseEnter={() => onOpen(false)} onMouseLeave={onClose} onFocus={() => onOpen(false)} onBlur={onClose} onClick={click}>
    <Ring percent={view.percent ?? 0} level={view.level} none={view.percent === null} old={old} />
    <span className="use-n">{view.value}</span>
    {hats.length > 0 && <span className="use-c" aria-hidden="true">{shown.map(h => <HatLetter key={h.id} name={visible(h.name)} colour={safeColour(h.colour)} small />)}{hats.length > 3 && <b>+{hats.length - 2}</b>}</span>}
  </Link>
}

/** Where the card goes: fixed, so the rail's own overflow cannot clip it. */
export function cardPlace(section: HTMLElement, collapsed: boolean): CSSProperties {
  const rect = section.getBoundingClientRect()
  if (collapsed) return { left: rect.right, bottom: Math.max(8, window.innerHeight - rect.bottom) }
  return { left: rect.left + 10, bottom: Math.max(8, window.innerHeight - rect.top - 16) }
}

function Card({ account, hats, touch, now, id, style }: { account: AccountUsage; hats: HatItem[]; touch: boolean; now: number; id: string; style?: CSSProperties }) {
  const rows = meters(account, now).slice(0, 3)
  const head = headline(account, now)
  const credits = shownBalance(account)
  const reset = head?.resetsAt ? `${windowWord(head.meter.window, true) ?? head.short} resets ${resetShort(head.resetsAt, now)}` : null
  return <div role="dialog" id={id} aria-label={accountTitle(account)} className="use-tile use-pop" style={style}>
    <span className="use-h"><strong>{agentName(account.agent)}</strong><span>{planWord(account)}</span></span>
    {hats.length > 0 && <span className="use-hats">{hats.map(h => <HatChip key={h.id} colour={safeColour(h.colour)}>{visible(h.name)}</HatChip>)}</span>}
    {rows.length === 0 && !credits && <span className="use-f">No usage reported yet.</span>}
    {rows.map(m => <span key={`${m.pool.pool_id}/${m.meter.meter_id}`} className="use-mini"><span>{m.short}</span>{m.renewed
      ? <><span className="meter none" aria-hidden="true"><span /></span><span className="use-v" title="The limit renewed. No new report yet.">Renewed</span></>
      : <><span className={`meter l${m.level}`} role="meter" aria-label={m.limit} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(m.percent ?? 0)}><span style={{ width: `${Math.min(100, m.percent ?? 0)}%` }} /></span><span className={`use-v l${m.level}`}>{m.exceeded ? 'Full' : `${Math.round(m.percent ?? 0)}%`}</span></>}</span>)}
    {credits && <span className={'use-bal' + (credits.exhausted ? ' use-v l4' : '')}>{credits.exhausted ? 'No credits left' : credits.line}</span>}
    <span className="use-f">{[reset, `Reported ${reportedAgo(account.reported_at, now)}`].filter(Boolean).join(' · ')}</span>
    {touch && <Link to={USAGE_PATH} className="use-go">Usage</Link>}
  </div>
}

export default function UsageTiles({ usage, hats, hosts: _hosts, hat, now = Date.now() }: { usage: UsageAccounts | null; hats: HatItem[] | null; hosts: HostItem[] | null; hat: string; now?: number }) {
  const [open, setOpen] = useState<{ id: string; touch: boolean } | null>(null)
  const [place, setPlace] = useState<CSSProperties | undefined>(undefined)
  const section = useRef<HTMLElement>(null)
  const closing = useRef<number | null>(null)
  useEffect(() => () => { if (closing.current) clearTimeout(closing.current) }, [])
  if (!usage || usage.accounts.length === 0) return null
  const show = (id: string, touch: boolean) => {
    if (closing.current) { clearTimeout(closing.current); closing.current = null }
    if (section.current) setPlace(cardPlace(section.current, section.current.closest('.rail-collapsed') !== null))
    setOpen({ id, touch })
  }
  // Leaving a tile closes its card a moment later, so the card itself can be reached.
  const hide = () => { if (closing.current) clearTimeout(closing.current); closing.current = window.setTimeout(() => { setOpen(current => current?.touch ? current : null); closing.current = null }, 120) }
  const current = (account: AccountUsage) => hat !== '' && account.hats.some(h => h.hat_id === hat)
  const opened = open ? usage.accounts.find(a => a.id === open.id) : undefined
  return <section ref={section} className="use" aria-label="Usage by account" onKeyDown={e => { if (e.key === 'Escape') setOpen(null) }} onMouseEnter={() => { if (closing.current) { clearTimeout(closing.current); closing.current = null } }} onMouseLeave={hide}>
    {opened && open && <Card account={opened} hats={hatsOf(opened, hats)} touch={open.touch} now={now} id={`use-pop-${opened.id}`} style={place} />}
    {byAgent(usage.accounts).map(group => <div key={group.agent} className="use-g"><span>{group.name}</span><div>
      {group.accounts.map(account => <Tile key={account.id} account={account} hats={hatsOf(account, hats)} current={current(account)} open={open?.id === account.id} onOpen={touch => show(account.id, touch)} onClose={hide} now={now} />)}
    </div></div>)}
  </section>
}
