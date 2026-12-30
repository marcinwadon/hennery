// A hat's name, colour and folders (redesign 2026-12 §9, `HatEdit`,
// `HatPurge`): the look, whether new hosts start with it, the folders on
// each host that give a session this hat (each host's whole set is sent
// back when one changes), a tester that asks the host which hat a folder
// gets, the MCP sources each agent may use, and deleting the hat after
// seeing what goes. Every change but the tester is stepped up when the
// server asks.
import { useEffect, useId, useRef, useState, type FormEvent } from 'react'
import { ApiFailure, messageOf } from '../../api/errors'
import { pathRules, purgeHat, purgePreview, replacePathRules, resolveHat, setHatHosts, updateHat } from '../../api/manage'
import { useClient } from '../../app-client'
import AgentSourcePolicies from '../../components/AgentSourcePolicies'
import Dialog from '../../components/Dialog'
import SessionName from '../../components/SessionNames'
import { Button, Icon, IconButton } from '../../components/ui'
import type { HatItem, HatResolution, HostItem, PathRuleItem, PurgePreview, PurgeResult } from '../../generated/protocol'
import { useResource } from '../../hooks/useResource'
import { count, hatAllowedOn, isDefault, purgeState, safeColour } from '../../lib/manage'
import type { SourcePolicyPatch } from '../../lib/mcpSourcePolicy'
import { Text, visible } from '../../lib/text'
import { Link } from '../../router'
import { ColourChoice } from './NewHatDialog'
import { Callout, Group, Outcome, Row, Seg, SettingsPage, SwitchRow } from './shared'

/** How long typing pauses before the tester asks the host. */
export const TEST_DELAY_MS = 400

export default function HatEdit({ hat, hats, hosts, onChanged, onDeleted, onReload }: { hat: HatItem; hats: HatItem[]; hosts: HostItem[]; onChanged: (hat: HatItem) => void; onDeleted: (result: PurgeResult) => void; onReload: () => void }) {
  const live = hosts.filter(h => !h.revoked_at)
  const [rulesVersion, setRulesVersion] = useState(0), [foldersRead, setFoldersRead] = useState(0)
  // A deletion that failed part way may have frozen the hat and taken some
  // folders: the hats and the folders are read again.
  const failed = () => { onReload(); setRulesVersion(n => n + 1); setFoldersRead(n => n + 1) }
  return <SettingsPage title="Name, colour and folders" lead="Changes apply to new sessions." crumb={{ to: `/settings/hats/${encodeURIComponent(hat.id)}`, label: visible(hat.name), here: 'Name, colour and folders' }}>
    <Look key={hat.id} hat={hat} hosts={hosts} onChanged={onChanged} />
    <AllowedHosts key={`h-${hat.id}`} hat={hat} hosts={live} onChanged={onChanged} />
    <Folders key={`f-${hat.id}`} hat={hat} hats={hats} hosts={live} version={foldersRead} onSaved={() => setRulesVersion(n => n + 1)} />
    {live.length > 0 && <Tester key={`t-${hat.id}`} hat={hat} hats={hats} hosts={live} rules={rulesVersion} />}
    <Sources key={`s-${hat.id}`} hat={hat} hosts={hosts} onChanged={onChanged} />
    <Delete key={`d-${hat.id}`} hat={hat} hosts={hosts} onDeleted={onDeleted} onFailed={failed} />
  </SettingsPage>
}

function Look({ hat, hosts, onChanged }: { hat: HatItem; hosts: HostItem[]; onChanged: (hat: HatItem) => void }) {
  const client = useClient()
  const [name, setName] = useState(hat.name), [colour, setColour] = useState(safeColour(hat.colour) ?? '#64748b')
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null), [notice, setNotice] = useState<string | null>(null)
  const clean = name.trim() === hat.name && colour === hat.colour
  const change = async (body: Parameters<typeof updateHat>[2], done: string) => {
    setBusy(true); setError(null); setNotice(null)
    try { onChanged(await updateHat(client, hat.id, body)); setNotice(done) } catch (err) { setError(messageOf(err)) } finally { setBusy(false) }
  }
  const save = (e: FormEvent) => {
    e.preventDefault()
    if (clean || busy || name.trim() === '') return
    const body: Parameters<typeof updateHat>[2] = {}
    if (name.trim() !== hat.name) body.name = name.trim()
    if (colour !== hat.colour) body.colour = colour
    void change(body, 'Saved.')
  }
  const defaultOn = hosts.filter(h => !h.revoked_at && h.default_hat_id === hat.id).map(h => h.name)
  return <form onSubmit={save} aria-label="Look"><Group title="Look" foot={<Button variant="primary" type="submit" disabled={busy || clean || name.trim() === '' || hat.purging}>Save</Button>}>
    <Row title="Name"><input className="text-input sp-text" aria-label="Name" value={name} maxLength={64} required disabled={busy || hat.purging} onChange={e => setName(e.target.value)} /></Row>
    <Row title="Colour" hint="Used wherever this hat appears. Hennery keeps it readable."><ColourChoice value={colour} onChange={setColour} /></Row>
    <SwitchRow title="For new hosts" hint={hat.default_for_new_hosts ? 'A host you add starts with this hat. Turn it on for another hat to change that.' : hat.allowed_host_ids ? 'Not for a hat limited to selected hosts.' : 'A host you add starts with this hat.'} checked={hat.default_for_new_hosts} disabled={busy || hat.purging || hat.default_for_new_hosts || !!hat.allowed_host_ids} onChange={on => { if (on) void change({ default_for_new_hosts: true }, 'New hosts start with this hat.') }} />
    {defaultOn.length > 0 && <Row title="Default on" hint="The hat of a session no folder rule covers, on these hosts."><span className="sp-value"><Text>{defaultOn.join(', ')}</Text></span></Row>}
    {(error || notice) && <div className="ui-row"><Outcome error={error} notice={notice} /></div>}
  </Group></form>
}

/** The hosts the hat may be used on: every host, or the ticked ones. Saved
 *  as a whole; the server refuses to leave out a host that still uses the
 *  hat, and says where. */
function AllowedHosts({ hat, hosts, onChanged }: { hat: HatItem; hosts: HostItem[]; onChanged: (hat: HatItem) => void }) {
  const client = useClient()
  const saved = hat.allowed_host_ids ? hosts.filter(h => hatAllowedOn(hat, h.host_id)).map(h => h.host_id) : null
  // What is chosen here and not saved yet; `undefined`: nothing.
  const [draft, setDraft] = useState<string[] | null | undefined>(undefined)
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null), [notice, setNotice] = useState<string | null>(null)
  const chosen = draft === undefined ? saved : draft
  const clean = JSON.stringify(chosen && [...chosen].sort()) === JSON.stringify(saved && [...saved].sort())
  const off = busy || hat.purging
  const choose = (next: string[] | null) => { setDraft(next); setError(null); setNotice(null) }
  const save = async (e: FormEvent) => {
    e.preventDefault()
    if (clean || off || chosen?.length === 0) return
    setBusy(true); setError(null); setNotice(null)
    try { onChanged(await setHatHosts(client, hat.id, chosen)); setDraft(undefined); setNotice('Saved.') } catch (err) { setError(messageOf(err)) } finally { setBusy(false) }
  }
  return <form onSubmit={e => void save(e)} aria-label="Hosts"><Group title="Hosts" hint={`Where ${visible(hat.name)} may be used. On other hosts it cannot be the default hat or have folders, and its sessions do not start or resume.`} foot={<><Button variant="ghost" disabled={busy || clean} onClick={() => choose(saved)}>Cancel</Button><Button variant="primary" type="submit" disabled={off || clean || chosen?.length === 0}>Save</Button></>}>
    <Row title="Use this hat on" hint={hat.default_for_new_hosts ? 'New hosts start with this hat, so it stays on all hosts. Make another hat the one for new hosts to limit it.' : undefined} className="sp-choice-row">
      <Seg label="Use this hat on" value={chosen === null ? 'all' : 'some'} disabled={off || hosts.length === 0 || (hat.default_for_new_hosts && chosen === null)} onChange={value => choose(value === 'all' ? null : saved ?? hosts.map(h => h.host_id))} options={[{ value: 'all', label: 'All hosts' }, { value: 'some', label: 'Selected hosts' }]} />
    </Row>
    {chosen !== null && hosts.map(h => <SwitchRow key={h.host_id} title={visible(h.name)} checked={chosen.includes(h.host_id)} disabled={off} onChange={on => choose(on ? [...chosen, h.host_id] : chosen.filter(id => id !== h.host_id))} />)}
    {chosen?.length === 0 && <div className="ui-row"><p className="sp-outcome">Choose at least one host.</p></div>}
    {(error || notice) && <div className="ui-row"><Outcome error={error} notice={notice} /></div>}
  </Group></form>
}

interface Rule { host: HostItem; rule: PathRuleItem }

function Folders({ hat, hats, hosts, version, onSaved }: { hat: HatItem; hats: HatItem[]; hosts: HostItem[]; version: number; onSaved: () => void }) {
  const client = useClient()
  // Each host's set with its revision: a save replaces the set as read here,
  // and one changed from another page meanwhile is refused, not overwritten.
  const rules = useResource(async () => Promise.all(hosts.map(async host => { const read = await pathRules(client, host.host_id); return { host, rules: read.rules, revision: read.revision } })), [client, hosts.map(h => h.host_id).join(','), version])
  const allowed = hosts.filter(h => hatAllowedOn(hat, h.host_id))
  const [path, setPath] = useState(''), [picked, setHostId] = useState('')
  const hostId = (allowed.find(h => h.host_id === picked) ?? allowed[0])?.host_id ?? ''
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null)
  /** The host whose folders changed elsewhere since they were read. */
  const [changed, setChanged] = useState<HostItem | null>(null)
  const mine: Rule[] = (rules.data ?? []).flatMap(row => row.rules.filter(r => r.hat_id === hat.id).map(rule => ({ host: row.host, rule })))
  // After a folder goes, the focus moves to the next one's Remove, or to
  // the Folder field after the last.
  const ids = useId()
  const removeId = (item: Rule) => `${ids}-${item.host.host_id}-${item.rule.id}`
  const [focusNext, setFocusNext] = useState<string | null>(null)
  useEffect(() => {
    if (focusNext === null) return
    const target = focusNext === '' ? document.getElementById(`${ids}-folder`) : document.getElementById(focusNext)
    if (target) { target.focus(); setFocusNext(null) }
  }, [focusNext, mine.length, ids])
  // The host's whole set goes back, this hat's rule added or taken out; the
  // answer is the set as the host stored it.
  const replace = async (host: HostItem, next: PathRuleItem[]) => {
    setBusy(true); setError(null)
    try {
      const read = rules.data?.find(r => r.host.host_id === host.host_id)?.revision
      const stored = await replacePathRules(client, host.host_id, next.map(r => ({ prefix: r.prefix, hat_id: r.hat_id })), read)
      rules.set(rows => (rows ?? []).map(row => row.host.host_id === host.host_id ? { ...row, rules: stored.rules, revision: stored.revision } : row))
      onSaved()
      return true
    } catch (err) {
      // Changed from another page since this one read them: the change made
      // here is not saved over it. The dialog says so; the folder typed stays
      // in its field, and a fresh read shows what is there now.
      if (err instanceof ApiFailure && err.code === 'rules_changed') setChanged(host)
      else setError(messageOf(err))
      return false
    } finally { setBusy(false) }
  }
  const readAgain = () => { setChanged(null); rules.reload() }
  const add = async (e: FormEvent) => {
    e.preventDefault()
    const host = hosts.find(h => h.host_id === hostId), row = rules.data?.find(r => r.host.host_id === hostId)
    if (!host || !row || !path.trim()) return
    if (await replace(host, [...row.rules, { id: '', prefix: path.trim(), hat_id: hat.id, verified: true }])) setPath('')
  }
  const remove = async (item: Rule) => {
    const row = rules.data?.find(r => r.host.host_id === item.host.host_id)
    if (!row) return
    const at = mine.findIndex(m => m.host.host_id === item.host.host_id && m.rule.id === item.rule.id)
    const next = mine[at + 1]
    if (await replace(item.host, row.rules.filter(r => r.id !== item.rule.id))) setFocusNext(next ? removeId(next) : '')
  }
  const hatName = (id: string) => hats.find(h => h.id === id)?.name ?? id
  return <Group title="Folders" hint={`A session that starts in one of these folders belongs to ${visible(hat.name)}. The longest path wins.`}>
    {rules.error && <Row title="The folders could not be read" hint={<Text>{rules.error}</Text>}><Button small variant="ghost" onClick={rules.reload}>Retry folders</Button></Row>}
    {!rules.data && !rules.error && <Row title="Loading folders…" />}
    {rules.data && mine.length === 0 && <Row title="No folder yet" hint="Sessions get this hat only where a host's default hat is it." />}
    {mine.map(item => <div key={`${item.host.host_id}:${item.rule.id}`} className="sp-folder">
      <code><bdi>{item.rule.prefix}</bdi></code>
      {!item.rule.verified && <span className="ui-status ui-status-wait" title="The folder did not exist on the host when the rule was saved.">Unverified</span>}
      <span className="sp-folder-host"><Text>{item.host.name}</Text></span>
      <IconButton id={removeId(item)} icon="x-mark" variant="ghost" small label={`Remove ${item.rule.prefix}`} disabled={busy || hat.purging} onClick={() => void remove(item)} />
    </div>)}
    {hosts.length === 0 ? <Row title="Pair a host to give its folders this hat." /> : <form className="sp-row-form" onSubmit={e => void add(e)} aria-label="Add folder">
      <input id={`${ids}-folder`} className="text-input sp-mono" aria-label="Folder" placeholder="/home/me/projects/club" value={path} disabled={busy || !rules.data || hat.purging} onChange={e => setPath(e.target.value)} />
      <select className="ui-select" aria-label="Host" value={hostId} disabled={busy || hat.purging} onChange={e => setHostId(e.target.value)}>{allowed.map(h => <option key={h.host_id} value={h.host_id}>{visible(h.name)}</option>)}</select>
      <Button type="submit" disabled={busy || !rules.data || !path.trim() || hat.purging}><Icon name="plus" size={14} />Add folder</Button>
    </form>}
    {hosts.some(h => !h.connected) && <div className="ui-row"><p className="sp-outcome">Folders on an offline host can be changed only once it is connected: it resolves each path.</p></div>}
    {error && <div className="ui-row"><Outcome error={error} /></div>}
    {changed && <Dialog title="These folders changed meanwhile" onClose={readAgain} footer={<Button variant="primary" onClick={readAgain}>Read them again</Button>}>
      <p>The folders of <Text>{changed.name}</Text> were changed from another page since this one read them. Your change was not saved, so nothing of theirs is lost. Read them again, then make your change once more if it still applies.</p>
    </Dialog>}
    {rules.data && rules.data.some(row => row.rules.some(r => r.hat_id !== hat.id)) && <div className="ui-row"><p className="sp-outcome">Other hats' folders: {rules.data.flatMap(row => row.rules.filter(r => r.hat_id !== hat.id).map(r => `${r.prefix} (${visible(hatName(r.hat_id))}, ${visible(row.host.name)})`)).join('; ')}.</p></div>}
  </Group>
}

type Verdict = { kind: 'idle' } | { kind: 'asking' } | { kind: 'resolved'; resolution: HatResolution } | { kind: 'failed'; error: string }

/** `rules` counts the saves: a new value asks again, since the answer is under the rules as saved. */
function Tester({ hat, hats, hosts, rules }: { hat: HatItem; hats: HatItem[]; hosts: HostItem[]; rules: number }) {
  const client = useClient()
  const [path, setPath] = useState(''), [hostId, setHostId] = useState(hosts[0]?.host_id ?? '')
  const [verdict, setVerdict] = useState<Verdict>({ kind: 'idle' })
  const host = hosts.find(h => h.host_id === hostId) ?? hosts[0]
  // Each change waits for typing to pause, then asks; a newer path aborts
  // the older question, so an answer never lands on the wrong path.
  useEffect(() => {
    setVerdict({ kind: 'idle' })
    const typed = path.trim()
    if (typed === '' || !host) return
    const abort = new AbortController()
    const timer = setTimeout(() => {
      setVerdict({ kind: 'asking' })
      resolveHat(client, host.host_id, typed, abort.signal).then(
        resolution => { if (!abort.signal.aborted) setVerdict({ kind: 'resolved', resolution }) },
        err => { if (!abort.signal.aborted) setVerdict({ kind: 'failed', error: err instanceof ApiFailure && err.code === 'host_offline' ? 'The host is offline: it resolves the path.' : messageOf(err) }) },
      )
    }, TEST_DELAY_MS)
    return () => { clearTimeout(timer); abort.abort() }
  }, [client, host?.host_id, path, rules])
  const named = (id: string) => hats.find(h => h.id === id)
  return <Group title="Try a folder" hint="Which hat a session that starts there gets, as the host decides under the folders as saved." label="Try a folder">
    <div className="sp-try">
      <div className="sp-try-row">
        <input className="text-input sp-mono" aria-label="Test a path" placeholder="~/work/project" value={path} onChange={e => setPath(e.target.value)} />
        <select className="ui-select" aria-label="Test host" value={host?.host_id ?? ''} onChange={e => setHostId(e.target.value)}>{hosts.map(h => <option key={h.host_id} value={h.host_id}>{visible(h.name)}</option>)}</select>
      </div>
      <div className="sp-try-out">
        {verdict.kind === 'asking' && <p role="status">Asking the host…</p>}
        {verdict.kind === 'failed' && <p className="form-error" role="alert"><Text>{verdict.error}</Text></p>}
        {verdict.kind === 'resolved' && <div role="status" className="sp-try-out">
          {(() => { const to = named(verdict.resolution.hat_id); return <><span className="sp-hat-dot" style={{ width: 12, height: 12, background: safeColour(to?.colour ?? '') ?? 'var(--hn-boundary)' }} aria-hidden="true" /><strong><Text>{to?.name ?? verdict.resolution.hat_id}</Text></strong></> })()}
          <span>{verdict.resolution.rule_id ? 'because of a folder rule' : `the host's default hat`}</span>
          <code><Text>{verdict.resolution.canonical}</Text></code>
          {!verdict.resolution.exists && <span>This path does not exist on the host.</span>}
          {verdict.resolution.exists && !verdict.resolution.is_dir && <span>This is not a folder: no session can start in it.</span>}
          {verdict.resolution.hat_id !== hat.id && <span>Not {visible(hat.name)}.</span>}
        </div>}
      </div>
    </div>
  </Group>
}

function Sources({ hat, hosts, onChanged }: { hat: HatItem; hosts: HostItem[]; onChanged: (hat: HatItem) => void }) {
  const client = useClient()
  const [patch, setPatch] = useState<SourcePolicyPatch>({}), [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null), [notice, setNotice] = useState<string | null>(null)
  const changes = Object.fromEntries(Object.entries(patch).filter(([agent, value]) => value !== (hat.mcp_source_overrides?.[agent]?.policy ?? null)))
  const clean = Object.keys(changes).length === 0
  const save = async (e: FormEvent) => {
    e.preventDefault()
    if (clean || busy) return
    setBusy(true); setError(null); setNotice(null)
    try { onChanged(await updateHat(client, hat.id, { mcp_source_overrides: changes })); setPatch({}); setNotice('Saved.') } catch (err) { setError(messageOf(err)) } finally { setBusy(false) }
  }
  return <form onSubmit={e => void save(e)} aria-label="MCP sources"><Group title="MCP sources" hint="Where each agent's MCP servers come from: only those configured in Hennery, or its own as well." foot={<><Button variant="ghost" disabled={busy || clean} onClick={() => setPatch({})}>Cancel</Button><Button variant="primary" type="submit" disabled={busy || clean || hat.purging}>Save</Button></>}>
    <div className="sp-row-form sp-sources"><AgentSourcePolicies hat={hat} hosts={hosts} patch={patch} onChange={setPatch} /></div>
    {(error || notice) && <div className="ui-row"><Outcome error={error} notice={notice} /></div>}
  </Group></form>
}

function Delete({ hat, hosts, onDeleted, onFailed }: { hat: HatItem; hosts: HostItem[]; onDeleted: (result: PurgeResult) => void; onFailed: () => void }) {
  const client = useClient()
  const [preview, setPreview] = useState<PurgePreview | null>(null), [error, setError] = useState<string | null>(null)
  const blocked = isDefault(hat, hosts) && !hat.purging
  // The preview shown is the one asked for this hat, from this mount: one
  // that arrives after the page moved to another hat is dropped.
  const live = useRef(true)
  useEffect(() => { live.current = true; return () => { live.current = false } }, [])
  const ask = async () => {
    setError(null)
    const id = hat.id
    try {
      const got = await purgePreview(client, id)
      if (live.current && id === hat.id) setPreview(got)
    } catch (err) { if (live.current) setError(messageOf(err)) }
  }
  return <>
    <Group title="Delete" label="Delete">
      <Row title={hat.purging ? 'Finish deleting this hat' : 'Delete this hat'} hint={blocked ? `${visible(hat.name)} is used for new hosts, or is a host's default hat. Choose another hat for that first.` : hat.purging ? 'A deletion began and did not finish.' : 'Its sessions, folders and settings go on every host. Files and branches stay.'}>
        <Button variant="danger" disabled={blocked} onClick={() => void ask()}>{hat.purging ? 'Resume deletion' : 'Delete hat'}</Button>
      </Row>
      {error && <div className="ui-row"><Outcome error={error} /></div>}
    </Group>
    {preview && <PurgeDialog hat={hat} preview={preview} hosts={hosts} onClose={() => setPreview(null)} onPurged={result => { setPreview(null); onDeleted(result) }} onFailed={() => { onFailed(); void ask() }} />}
  </>
}

function PurgeDialog({ hat, preview, hosts, onClose, onPurged, onFailed }: { hat: HatItem; preview: PurgePreview; hosts: HostItem[]; onClose: () => void; onPurged: (result: PurgeResult) => void; onFailed: () => void }) {
  const client = useClient()
  const state = purgeState(hat, hosts, preview)
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null)
  const go = async () => {
    setBusy(true); setError(null)
    try { onPurged(await purgeHat(client, hat.id)) } catch (err) { setError(messageOf(err)); setBusy(false); onFailed() }
  }
  const title = state === 'resume' ? `Finish deleting ${visible(hat.name)}?` : `Delete ${visible(hat.name)} for good?`
  return <Dialog title={title} busy={busy} onClose={onClose} footer={<><Button variant="ghost" onClick={onClose} disabled={busy}>Cancel</Button><Button variant="danger" disabled={busy || state === 'default' || state === 'running'} onClick={() => void go()}>{state === 'resume' ? 'Finish deleting' : 'Delete hat'}</Button></>}>
    <p className="sp-dialog-lead">This deletes, on every host:</p>
    <ul className="sp-list">
      <li><strong>{count(preview.sessions, 'session')}</strong> with their conversations</li>
      <li><strong>{count(preview.rules, 'folder')}</strong> of this hat</li>
      <li>its MCP servers, defaults and notification settings{preview.recents > 0 && `, and ${count(preview.recents, 'recent project')}`}</li>
    </ul>
    {state === 'default' && <Callout kind="fail">This hat is the default for new hosts, or a host's default hat. Make another hat that default first.</Callout>}
    {state === 'running' && <Callout kind="fail"><strong>{count(preview.running.length, 'session')} {preview.running.length === 1 ? 'is' : 'are'} running.</strong> Close {preview.running.map((id, i) => <span key={id}>{i > 0 && ', '}<Link to={`/sessions/${encodeURIComponent(id)}`}><Text>{id}</Text></Link></span>)} first.</Callout>}
    {state === 'resume' && <p className="sp-dialog-lead">A deletion of this hat began and did not finish; this finishes it.</p>}
    {preview.unassigned_count > 0 && <div><p className="sp-dialog-lead">{count(preview.unassigned_count, 'session')} belong to no hat. No deletion removes them; re-assign or delete them one by one:</p>
      <ul className="sp-list">{preview.unassigned.map(s => <li key={s.session_id}><Link to={`/sessions/${encodeURIComponent(s.session_id)}`}><SessionName session={s} fallback={s.cwd} /></Link></li>)}</ul></div>}
    <p className="sp-dialog-lead">Files and branches on your hosts are not touched.</p>
    {error && <p className="form-error" role="alert"><Text>{error}</Text></p>}
  </Dialog>
}
