// Hosts (frontend spec §8, kernel spec §4, redesign 2026-12 §9): every
// paired host, revoked ones included, with its online state, version and
// the hat its sessions get when no folder rule fits; pairing a new one;
// and renaming, re-hatting or revoking one, each confirmed, then stepped
// up.
import { useCallback, useEffect, useRef, useState } from 'react'
import { messageOf } from '../api/errors'
import { hats as listHats, hosts as listHosts, mintPairingCode, revokeHost, settings, updateHost } from '../api/manage'
import { useClient } from '../app-client'
import ConfirmDialog from '../components/ConfirmDialog'
import Pairing, { type Minted } from '../components/Pairing'
import { useSessionScope } from '../components/SessionScope'
import { Button, Icon, type IconName } from '../components/ui'
import type { HatItem, HostItem } from '../generated/protocol'
import { useResource } from '../hooks/useResource'
import { agentLabel } from '../lib/agent'
import { agentsRunning } from '../lib/agents'
import { hatAllowedOn, HOST_STATE_LABEL, hostState, platformLabel, whenLabel, type HostState } from '../lib/manage'
import { Text, visible } from '../lib/text'
import { navigate, useLocation } from '../router'
import { Callout, Outcome, SettingsPage } from './settings/shared'
import '../styles/connections.css'

/** Each carries where focus goes when the confirmation closes and what
 *  opened it is gone. */
type Pending =
  | { kind: 'rename'; host: HostItem; name: string; back: () => HTMLElement | null }
  | { kind: 'default_hat'; host: HostItem; hat: HatItem; back: () => HTMLElement | null }
  | { kind: 'revoke'; host: HostItem; back: () => HTMLElement | null }

/** The pairing dialog: a new one per code (`n`), and the code itself
 *  until it is spent. */
interface Panel {
  n: number
  minted: Minted | null
}

/** What a current host announces (host spec §3). A host without these
 *  runs an older Hennery: worktrees and file attachments are off there. */
const CURRENT = ['workspaces', 'files'] as const

export default function Hosts() {
  const client = useClient()
  const { search } = useLocation()
  const scope = useSessionScope()
  const list = useResource(() => listHosts(client))
  const hatList = useResource(() => listHats(client))
  const [panel, setPanel] = useState<Panel | null>(null)
  const minted = panel?.minted ?? null
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState<string | null>(null)
  const [pending, setPending] = useState<Pending | null>(null)
  const addButton = useRef<HTMLButtonElement>(null)

  // The URL and the hosts already paired are read first: a failed read then
  // spends no code, and a host that pairs is told from the ones before it
  // even when the list above never loaded.
  const add = useCallback(async () => {
    setAdding(true)
    setAddError(null)
    try {
      const s = await settings(client)
      const known = (await listHosts(client)).map((h) => h.host_id)
      const code = await mintPairingCode(client)
      setPanel((p) => ({ n: (p?.n ?? 0) + 1, minted: { code: code.code, publicUrl: s.public_url, known } }))
    } catch (err) {
      setAddError(messageOf(err))
    } finally {
      setAdding(false)
    }
  }, [client])
  const requested = useRef(false)
  useEffect(() => {
    if (new URLSearchParams(search).get('add') !== '1') { requested.current = false; return }
    if (requested.current) return
    requested.current = true
    navigate('/settings/hosts', { replace: true })
    if (!adding && !minted) void add()
  }, [add, search, adding, minted])

  // A page restored from the back-forward cache must not show a code: it
  // is dropped as the page is hidden. Switching tabs to paste it keeps it.
  useEffect(() => {
    const drop = () => setPanel(null)
    window.addEventListener('pagehide', drop)
    return () => window.removeEventListener('pagehide', drop)
  }, [])

  const replace = (host: HostItem) => list.set((prev) => (prev ?? []).map((h) => (h.host_id === host.host_id ? host : h)))
  const hatName = (id: string) => hatList.data?.find((h) => h.id === id)?.name
  const older = (list.data ?? []).filter((h) => !h.revoked_at && CURRENT.some((c) => !h.capabilities.includes(c)))

  return (
    <SettingsPage
      title="Hosts"
      lead="Computers your agents run on. Hennery itself never runs agents."
      action={<button type="button" className="btn btn-primary" ref={addButton} onClick={add} disabled={adding || minted !== null}><Icon name="plus" size={16} />Add host</button>}
    >
      <Outcome error={addError ?? list.error ?? hatList.error} />
      {panel && (
        <Pairing
          key={panel.n}
          minted={panel.minted}
          minting={adding}
          onPaired={list.reload}
          onSpent={() => setPanel((p) => p && { ...p, minted: null })}
          onAgain={add}
          onClose={() => setPanel(null)}
          returnTo={addButton.current}
        />
      )}
      {list.data && list.data.length === 0 && <p className="sp-empty">No host is paired yet.</p>}
      {list.data && list.data.length > 0 && (
        <ul className="hlist" aria-label="Hosts">
          <li className="hh hrow" aria-hidden="true"><span>Host</span><span>Status</span><span className="hh-v">Version</span><span>Hat when no folder rule fits</span><span className="hh-s">Sessions</span><span /></li>
          {list.data.map((host) => (
            <HostRow
              key={host.host_id}
              host={host}
              hats={hatList.data ?? []}
              hatName={hatName(host.default_hat_id)}
              sessions={scope ? scope.list.shown.filter((s) => s.host_id === host.host_id).length : null}
              onRename={(name, back) => setPending({ kind: 'rename', host, name, back })}
              onDefaultHat={(hat, back) => setPending({ kind: 'default_hat', host, hat, back })}
              onRevoke={(back) => setPending({ kind: 'revoke', host, back })}
            />
          ))}
        </ul>
      )}
      {older.length > 0 && (
        <Callout kind="info">
          {older.length === 1 ? <><Text>{older[0].name}</Text> has an older version.</> : <>{older.length} hosts run an older version.</>} Update Hennery there to use worktrees and file attachments.
        </Callout>
      )}
      {pending?.kind === 'rename' && (
        <ConfirmDialog
          title="Rename this host?"
          confirm="Rename"
          action={async () => replace(await updateHost(client, pending.host.host_id, { name: pending.name }))}
          onClose={() => setPending(null)}
          returnFocus={pending.back}
        >
          <p>
            <Text>{pending.host.name}</Text> becomes <Text>{pending.name}</Text>.
          </p>
        </ConfirmDialog>
      )}
      {pending?.kind === 'default_hat' && (
        <ConfirmDialog
          title="Change this host’s default hat?"
          confirm="Change"
          action={async () => replace(await updateHost(client, pending.host.host_id, { default_hat_id: pending.hat.id }))}
          onClose={() => setPending(null)}
          returnFocus={pending.back}
        >
          <p>
            Sessions on <Text>{pending.host.name}</Text> that no folder rule covers will belong to{' '}
            <Text>{pending.hat.name}</Text>.
          </p>
          <p>
            Parked or closed sessions there that no rule covers keep their hat: resuming one is refused until it is
            re-assigned.
          </p>
        </ConfirmDialog>
      )}
      {pending?.kind === 'revoke' && (
        <ConfirmDialog
          title={`Revoke ${visible(pending.host.name)}?`}
          confirm="Revoke"
          danger
          action={async () => replace(await revokeHost(client, pending.host.host_id))}
          onClose={() => setPending(null)}
          returnFocus={pending.back}
        >
          <p>
            It can no longer connect, and its sessions are parked. To use it again you pair it with a new code.
          </p>
          {!pending.host.connected && (
            <Callout kind="warn">
              <Text>{pending.host.name}</Text> is offline. Agents running there stop only when it connects again.
            </Callout>
          )}
          {pending.host.connected && <p>Agents running there stop only when it next connects: it is then told it is revoked.</p>}
        </ConfirmDialog>
      )}
    </SettingsPage>
  )
}

/** Where focus goes when a confirmation closes and what opened it is
 *  gone. */
type Back = () => HTMLElement | null

/** "Runs Claude, Codex": the agents on and ready there, from the host's
 *  own report (redesign 2026-12 §9.1); none says so. */
function runs(host: HostItem): string {
  const agents = agentsRunning(host)
  return agents.length > 0 ? `Runs ${agents.map(agentLabel).join(', ')}` : 'Runs no agent'
}

const STATUS: Record<HostState, { tone: string; icon: IconName | null }> = { online: { tone: 'run', icon: 'play-circle' }, offline: { tone: 'idle', icon: 'minus-circle' }, revoked: { tone: 'fail', icon: null } }

interface RowProps {
  host: HostItem
  hats: HatItem[]
  hatName?: string
  sessions: number | null
  onRename: (name: string, back: Back) => void
  onDefaultHat: (hat: HatItem, back: Back) => void
  onRevoke: (back: Back) => void
}

function HostRow({ host, hats, hatName, sessions, onRename, onDefaultHat, onRevoke }: RowProps) {
  const state = hostState(host)
  const [renaming, setRenaming] = useState(false)
  const [name, setName] = useState(host.name)
  const [menu, setMenu] = useState(false)
  const titleId = `host-${host.host_id}`
  // The rename form hides as it closes, taking focus with it: focus goes
  // back to "More". So does a cancelled revoke; a done one takes every
  // button away, and focus goes to the row's title.
  const title = useRef<HTMLHeadingElement>(null)
  const more = useRef<HTMLButtonElement>(null)
  const refocus = useRef(false)
  const toMore = () => more.current
  const toMoreOrTitle = () => more.current ?? title.current

  useEffect(() => {
    if (!renaming && refocus.current) {
      refocus.current = false
      more.current?.focus()
    }
  }, [renaming])

  const closeForm = () => {
    refocus.current = true
    setRenaming(false)
  }

  const since = state === 'revoked' && host.revoked_at
    ? `revoked ${whenLabel(host.revoked_at)}`
    : state === 'online'
      ? `paired ${whenLabel(host.created_at)}`
      : host.last_seen_at ? `last seen ${whenLabel(host.last_seen_at)}` : 'never connected'
  const platform = platformLabel(host.platform)

  return (
    <li className={`hrow${state === 'revoked' ? ' ui-row-off' : ''}`} aria-labelledby={titleId}>
      <div className="hr-id">
        {renaming ? (
          <form
            className="inline-form"
            onSubmit={(e) => {
              e.preventDefault()
              const trimmed = name.trim()
              if (trimmed === '' || trimmed === host.name) {
                closeForm()
                return
              }
              // The confirmation returns focus to "More".
              setRenaming(false)
              onRename(trimmed, toMore)
            }}
          >
            <input className="text-input" aria-label="New name" value={name} maxLength={64} onChange={(e) => setName(e.target.value)} autoFocus />
            <Button small type="submit" variant="primary">Save</Button>
            <Button small variant="ghost" onClick={closeForm}>Cancel</Button>
          </form>
        ) : (
          <h2 id={titleId} ref={title} tabIndex={-1}><Text>{host.name}</Text></h2>
        )}
        <small title={platform === host.platform ? undefined : visible(host.platform)}><Text>{platform}</Text>, {since}</small>
        {state !== 'revoked' && <small className="hr-agents">{runs(host)}</small>}
      </div>
      <span className={`ui-status ui-status-${STATUS[state].tone}`}>{STATUS[state].icon && <Icon name={STATUS[state].icon} size={12} />}{HOST_STATE_LABEL[state]}</span>
      <span className="hr-v"><Text>{host.host_version}</Text></span>
      <div className="hr-hat">
        {state !== 'revoked' ? (
          <select className="ui-select" aria-label={`Default hat on ${visible(host.name)}`} value={host.default_hat_id} onChange={(event) => { const hat = hats.find((h) => h.id === event.target.value); if (hat) onDefaultHat(hat, toMoreOrTitle) }}>
            {hats.filter((h) => (!h.purging && hatAllowedOn(h, host.host_id)) || h.id === host.default_hat_id).map((h) => <option key={h.id} value={h.id}>{visible(h.name)}</option>)}
          </select>
        ) : <small><Text>{hatName ?? host.default_hat_id}</Text></small>}
      </div>
      <span className="hr-s">{sessions ?? '—'}</span>
      <div className="hmenu">
        {state !== 'revoked' && (
          <>
            <button type="button" className="btn btn-ghost btn-icon" ref={more} aria-label={`More for ${visible(host.name)}: rename, revoke`} aria-haspopup="menu" aria-expanded={menu} onClick={() => setMenu((m) => !m)}><Icon name="ellipsis-horizontal" /></button>
            {menu && (
              <Menu onClose={() => { setMenu(false); more.current?.focus() }}>
                <button type="button" role="menuitem" className="btn btn-ghost btn-sm" onClick={() => { setMenu(false); setName(host.name); setRenaming(true) }}>Rename</button>
                <button type="button" role="menuitem" className="btn btn-ghost btn-sm hmenu-danger" onClick={() => { setMenu(false); onRevoke(toMoreOrTitle) }}>Revoke</button>
              </Menu>
            )}
          </>
        )}
      </div>
    </li>
  )
}

/** A small menu under its button: the first item takes focus, arrows move
 *  between items, Escape and a click elsewhere close it. */
function Menu({ children, onClose }: { children: React.ReactNode; onClose: () => void }) {
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    box.current?.querySelector<HTMLElement>('[role=menuitem]')?.focus()
    const away = (e: MouseEvent) => { if (box.current && !box.current.contains(e.target as Node)) onClose() }
    // After this click's own bubbling, so the opening click does not close it.
    const t = setTimeout(() => document.addEventListener('mousedown', away), 0)
    return () => { clearTimeout(t); document.removeEventListener('mousedown', away) }
  }, [onClose])
  const onKeyDown = (e: React.KeyboardEvent) => {
    const items = Array.from(box.current?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])
    const i = items.indexOf(document.activeElement as HTMLElement)
    if (e.key === 'Escape') { e.preventDefault(); onClose() }
    else if (e.key === 'ArrowDown') { e.preventDefault(); items[(i + 1) % items.length]?.focus() }
    else if (e.key === 'ArrowUp') { e.preventDefault(); items[(i - 1 + items.length) % items.length]?.focus() }
  }
  return <div ref={box} className="hmenu-pop" role="menu" onKeyDown={onKeyDown}>{children}</div>
}
