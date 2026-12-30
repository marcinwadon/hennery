// One hat's page (redesign 2026-12 §9, `SettingsHat`): what is different in
// it. Working with other sessions (child sessions, access to the hat's
// other sessions), the agents in it with a way to their pages, how much
// of a long turn its sessions' transcripts load (§5.1), and what its
// notifications show. Each row saves as it changes; the collaboration
// rows are confirmed first, the history limit by the server's step-up.
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { sessionDefaults } from '../../api/defaults'
import { sessionTools, setSessionTools } from '../../api/delegation'
import { policies as listPolicies, savePolicy } from '../../api/device'
import { ApiFailure, messageOf, StepUpCancelled } from '../../api/errors'
import { hatHistory, setHatHistory } from '../../api/manage'
import { peerPolicy, setPeerPolicy } from '../../api/peers'
import { useClient } from '../../app-client'
import { Button, Icon } from '../../components/ui'
import type { HatItem, HostItem, PeerAccess, PushPolicyItem } from '../../generated/protocol'
import { useResource } from '../../hooks/useResource'
import { agentLabel } from '../../lib/agent'
import { flatConfig, valueLabel } from '../../lib/defaults'
import { safeColour } from '../../lib/manage'
import { sourcePolicyFor } from '../../lib/mcpSourcePolicy'
import { Text, visible } from '../../lib/text'
import { Link } from '../../router'
import { sourceAgents } from '../../components/AgentSourcePolicies'
import { sourcePolicyLabel } from '../../components/McpSourcePolicy'
import { Group, HatDot, Outcome, Row, Seg, SettingsPage, SwitchRow } from './shared'

/** The agents a hat can hold values for: the known two, those with an
 *  override, and those the live hosts deliver MCP to. */
export function hatAgents(hat: HatItem, hosts: HostItem[] | null): string[] {
  return sourceAgents(hat, hosts)
}

export default function Hat({ hat, hosts, push, banner }: { hat: HatItem; hosts: HostItem[] | null; push: boolean; banner?: ReactNode }) {
  const name = visible(hat.name)
  return <SettingsPage title={<><HatDot colour={safeColour(hat.colour)} size={14} /><Text>{hat.name}</Text></>} lead={`What is different in ${name}. A new session gets its hat from the folder it starts in.`}
    action={<Link to={`/settings/hats/${encodeURIComponent(hat.id)}/edit`} className="btn btn-secondary"><Icon name="pencil" size={16} />Name, colour and folders</Link>}>
    {banner}
    {hat.purging && <p className="form-error" role="alert">This hat is being deleted. Its settings are read-only.</p>}
    <AutoContinue key={`limits-${hat.id}`} hat={hat} />
    <ScheduledTurns key={`scheduled-${hat.id}`} hat={hat} />
    <Collaboration key={hat.id} hat={hat} />
    <Agents key={`a-${hat.id}`} hat={hat} hosts={hosts} />
    <History key={`h-${hat.id}`} hat={hat} />
    {push && <Notifications key={`n-${hat.id}`} hat={hat} />}
  </SettingsPage>
}

/** One switch of the hat with a route of its own, off until it says on. */
function HatSwitch({ hat, setting: name, title, hint }: { hat: HatItem; setting: string; title: string; hint: string }) {
  const client = useClient()
  const path = `/api/hats/${encodeURIComponent(hat.id)}/${name}`
  const setting = useResource(() => client.request<{ enabled: boolean }>('GET', path), [client, path])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  async function save(enabled: boolean) {
    setBusy(true)
    setError(null)
    try {
      setting.set(await client.request<{ enabled: boolean }>('PUT', path, { enabled }))
    } catch (err) {
      setError(messageOf(err))
      setting.reload()
    } finally { setBusy(false) }
  }
  return <>
    {setting.error ? <Row title={`${title} could not be read`} hint={<Text>{setting.error}</Text>}>
      <Button small variant="ghost" onClick={setting.reload}>Retry {title.toLowerCase()}</Button>
    </Row> : <SwitchRow title={title} hint={hint}
      checked={setting.data?.enabled ?? false} disabled={!setting.data || busy || hat.purging} onChange={on => void save(on)} />}
    {error && <div className="ui-row"><Outcome error={error} notice={null} /></div>}
  </>
}

function AutoContinue({ hat }: { hat: HatItem }) {
  return <Group title="Usage limits" hint="Applies to all agents in this hat.">
    <HatSwitch hat={hat} setting="auto-continue" title="Auto continue"
      hint="When an agent hits a usage limit and reports a reset time, automatically queue a message to continue the task then, also for a task an external MCP client started. You can close the browser. Turning this off leaves your queued messages in place and cancels the ones waiting for external clients." />
  </Group>
}

function ScheduledTurns({ hat }: { hat: HatItem }) {
  return <Group title="Scheduled turns" hint="A session that runs now gets the tools at its next start or resume.">
    <HatSwitch hat={hat} setting="scheduled-turns" title="Sessions can schedule their own turns"
      hint={`An agent can set a message for later, such as another look at CI in 15 minutes. Off cancels the turns that wait in ${visible(hat.name)}.`} />
  </Group>
}

function Collaboration({ hat }: { hat: HatItem }) {
  const client = useClient()
  const tools = useResource(() => sessionTools(client, hat.id), [client, hat.id])
  const peers = useResource(() => peerPolicy(client, hat.id), [client, hat.id])
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null), [notice, setNotice] = useState<string | null>(null)
  const running = useRef(false), live = useRef(true)
  useEffect(() => { live.current = true; return () => { live.current = false } }, [])
  // One confirmation per change, whatever the hosts say; a refusal keeps
  // the saved value, read again when the write may have landed.
  const change = async (what: string, write: () => Promise<void>, reread: () => Promise<void>) => {
    if (running.current || hat.purging) return
    running.current = true; setBusy(true); setError(null); setNotice(null)
    let writing = false
    try {
      await client.confirm()
      if (!live.current) return
      writing = true
      await write()
      if (live.current) setNotice(`${what} saved. Applies at the next start or resume.`)
    } catch (err) {
      if (live.current) {
        setError(err instanceof StepUpCancelled ? 'Change cancelled. The saved setting is unchanged.' : `${what} could not be saved. ${messageOf(err)}`)
        if (writing) { try { await reread() } catch { /* The last confirmed value stays. */ } }
      }
    } finally { running.current = false; if (live.current) setBusy(false) }
  }
  const delegation = (enabled: boolean) => change('Child sessions', async () => {
    const saved = await setSessionTools(client, hat.id, { delegation_enabled: enabled }, { stepUp: false })
    if (live.current) tools.set(saved)
    if (saved.delegation_enabled !== enabled) throw new Error('The collector did not save the requested setting.')
  }, async () => { const saved = await sessionTools(client, hat.id); if (live.current) tools.set(saved) })
  const access = (value: PeerAccess) => change('Session access', async () => {
    const saved = await setPeerPolicy(client, hat.id, value, { stepUp: false })
    if (live.current) peers.set(saved)
    if (saved.access !== value) throw new Error('The collector did not save the requested access.')
  }, async () => { const saved = await peerPolicy(client, hat.id); if (live.current) peers.set(saved) })
  return <>
    <Group title="Working with other sessions" hint="For every agent in this hat. Applies the next time a session starts or resumes.">
      {tools.error && <Row title="Child sessions could not be read" hint={<Text>{tools.error}</Text>}><Button small variant="ghost" onClick={tools.reload}>Retry session tools</Button></Row>}
      {tools.data && <SwitchRow title="Start child sessions" hint={<>Children can use any model and mode, including modes that do not ask for permission. They cannot start their own. How many: <Link to="/settings/limits">Session limits</Link>.</>} checked={tools.data.delegation_enabled} disabled={busy || hat.purging} onChange={on => void delegation(on)} />}
      {peers.error && <Row title="Session access could not be read" hint={<Text>{peers.error}</Text>}><Button small variant="ghost" onClick={peers.reload}>Retry session collaboration</Button></Row>}
      {peers.data && <Row title={`Access to other sessions in ${visible(hat.name)}`} hint="Covers every host and closed sessions that are still kept. Agents see which session sent a message.">
        <select className="ui-select" aria-label="Access to other sessions" value={peers.data.access} disabled={busy || hat.purging} onChange={e => void access(e.target.value as PeerAccess)}>
          <option value="off">No access</option><option value="read">Read only</option><option value="read_write">Read and message</option>
        </select>
      </Row>}
      {(!tools.data && !tools.error) || (!peers.data && !peers.error) ? <Row title="Loading…" /> : null}
      {(error || notice) && <div className="ui-row"><Outcome error={error} notice={notice} /></div>}
    </Group>
  </>
}

function Agents({ hat, hosts }: { hat: HatItem; hosts: HostItem[] | null }) {
  const client = useClient()
  const agents = hatAgents(hat, hosts)
  const summaries = useResource(async () => Object.fromEntries(await Promise.all(agents.map(async agent => {
    try { return [agent, Object.entries(flatConfig((await sessionDefaults(client, hat.id, agent)).config))] as const }
    catch (err) { return [agent, err instanceof ApiFailure && err.status === 404 ? [] : null] as const }
  }))), [client, hat.id, agents.join(',')])
  const words = (agent: string) => {
    const entries = summaries.data?.[agent]
    const source = hat.mcp_source_overrides?.[agent]?.policy ? [sourcePolicyLabel(sourcePolicyFor(hat, agent).policy)] : []
    if (entries === undefined) return 'Reading…'
    if (entries === null) return 'Its saved values could not be read.'
    const rank = (key: string) => ['model', 'mode', 'protocol'].indexOf(key) + 1 || 9
    const set = [...entries.sort(([a], [b]) => rank(a) - rank(b)).map(([key, value]) => `${key === 'protocol' ? 'ACP' : key === 'mode' ? 'Permission mode' : key === 'model' ? 'Model' : key}: ${valueLabel(null, key, value)}`), ...source]
    return set.length ? `Set here: ${set.join(', ')}` : 'Same as all hats'
  }
  return <Group title="Agents in this hat" hint="Model, permission mode and MCP servers.">
    {agents.map(agent => <Row key={agent} title={<Text>{agentLabel(agent)}</Text>} hint={<Text>{words(agent)}</Text>}>
      <Link to={`/settings/agents/${encodeURIComponent(agent)}?hat=${encodeURIComponent(hat.id)}`} className="btn btn-secondary btn-sm" aria-label={`Open ${visible(agentLabel(agent))}`}>Open</Link>
    </Row>)}
  </Group>
}

/** The limit's presets, and what the switch turns on with. */
export const HISTORY_PRESETS = [1000, 2000, 5000] as const
export const HISTORY_DEFAULT = 2000
export const HISTORY_MIN = 100
export const HISTORY_MAX = 100_000
type Preset = `${(typeof HISTORY_PRESETS)[number]}` | 'custom'

/** How much of a long turn the hat's sessions load by themselves
 *  (redesign 2026-12 §5.1, board `SettingsHatHistory`): off, or a limit of
 *  entries per turn, a preset or a number of one's own, 100 to 100,000.
 *  The switch saves the default; a preset saves at once; the number
 *  saves when left or entered. Nothing is deleted by any of it. */
function History({ hat }: { hat: HatItem }) {
  const client = useClient()
  const history = useResource(() => hatHistory(client, hat.id), [client, hat.id])
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null)
  const [custom, setCustom] = useState<string | null>(null)
  const [fieldError, setFieldError] = useState<string | null>(null)
  const live = useRef(true)
  useEffect(() => { live.current = true; return () => { live.current = false } }, [])
  const limit = history.data?.entries_per_turn ?? null
  const save = async (next: number | null) => {
    if (busy || hat.purging) return
    setBusy(true); setError(null)
    try {
      const saved = await setHatHistory(client, hat.id, next)
      if (!live.current) return
      history.set(saved)
      if (saved.entries_per_turn !== next) setError('The collector did not save the requested limit.')
    } catch (err) {
      if (!live.current) return
      if (err instanceof StepUpCancelled) setError('Change cancelled. The saved setting is unchanged.')
      else if (err instanceof ApiFailure && err.code === 'hat_purging') setError('This hat is being deleted. Its settings are read-only.')
      else if (err instanceof ApiFailure && err.code === 'invalid_limit') setError(`The limit must be a whole number from ${HISTORY_MIN.toLocaleString('en-US')} to ${HISTORY_MAX.toLocaleString('en-US')}.`)
      else setError(`The limit could not be saved. ${messageOf(err)}`)
    } finally { if (live.current) setBusy(false) }
  }
  const preset: Preset = custom !== null || (limit !== null && !(HISTORY_PRESETS as readonly number[]).includes(limit)) ? 'custom' : `${(limit ?? HISTORY_DEFAULT) as (typeof HISTORY_PRESETS)[number]}`
  const choose = (value: Preset) => {
    setFieldError(null)
    if (value === 'custom') { setCustom(limit === null ? '' : String(limit)); return }
    setCustom(null)
    void save(Number(value))
  }
  const commitCustom = () => {
    if (custom === null) return
    const value = Number(custom.trim())
    if (custom.trim() === '' || !Number.isInteger(value) || value < HISTORY_MIN || value > HISTORY_MAX) {
      setFieldError(`A whole number from ${HISTORY_MIN.toLocaleString('en-US')} to ${HISTORY_MAX.toLocaleString('en-US')}.`)
      return
    }
    setFieldError(null)
    if (value !== limit) void save(value)
  }
  const off = busy || hat.purging
  return <Group title="Conversation history" hint="How much of a long turn Hennery loads. Nothing is deleted." label={`Conversation history in ${visible(hat.name)}`}>
    {history.error && <Row title="The history limit could not be read" hint={<Text>{history.error}</Text>}><Button small variant="ghost" onClick={history.reload}>Retry history</Button></Row>}
    {!history.data && !history.error && <Row title="Loading the history limit…" />}
    {history.data && <>
      <SwitchRow title="Limit entries per turn" hint="Older entries stop loading at the limit. You can still load the rest." checked={limit !== null} disabled={off} onChange={on => { setCustom(null); setFieldError(null); void save(on ? HISTORY_DEFAULT : null) }} />
      {limit !== null && <Row title="Entries per turn" hint="An entry is a message, a tool call or a question. The newest ones always show." className="sp-history-row">
        <div className="sp-history-choice">
          <Seg label="Entries per turn" value={preset} disabled={off} onChange={choose} options={[...HISTORY_PRESETS.map(n => ({ value: `${n}` as Preset, label: n.toLocaleString('en-US') })), { value: 'custom' as Preset, label: 'Custom' }]} />
          {preset === 'custom' && <div className="sp-history-custom">
            <input type="number" className="text-input" aria-label="Custom entries per turn" inputMode="numeric" min={HISTORY_MIN} max={HISTORY_MAX} step={100} disabled={off} value={custom ?? String(limit)} aria-invalid={fieldError ? true : undefined} aria-describedby={fieldError ? 'sp-history-error' : undefined}
              onChange={e => { setCustom(e.target.value); setFieldError(null) }} onBlur={commitCustom} onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); commitCustom() } }} />
            {fieldError && <span className="ui-error" id="sp-history-error">{fieldError}</span>}
          </div>}
        </div>
      </Row>}
    </>}
    {error && <div className="ui-row"><Outcome error={error} /></div>}
  </Group>
}

function Notifications({ hat }: { hat: HatItem }) {
  const client = useClient()
  const policy = useResource(async () => (await listPolicies(client)).find(p => p.hat_id === hat.id) ?? null, [client, hat.id])
  const [busy, setBusy] = useState(false), [error, setError] = useState<string | null>(null)
  const save = async (next: PushPolicyItem) => {
    setBusy(true); setError(null)
    const { muted, details, generic_title, agent_notifications } = next
    try { policy.set(await savePolicy(client, hat.id, { muted, details, generic_title, agent_notifications })) }
    catch (err) { if (err instanceof ApiFailure && err.status === 404) policy.reload(); else setError(messageOf(err)) }
    finally { setBusy(false) }
  }
  const p = policy.data
  const off = busy || hat.purging
  return <Group title="Notifications" hint="For every device you turned notifications on for. What they show can be set before they are on." label={`Notifications for ${visible(hat.name)}`}>
    {policy.error && <Row title="Notification settings could not be read" hint={<Text>{policy.error}</Text>}><Button small variant="ghost" onClick={policy.reload}>Retry privacy</Button></Row>}
    {!p && !policy.error && <Row title="Loading notification settings…" />}
    {p && <>
      <SwitchRow title="Send notifications" hint={`When a session in ${visible(hat.name)} needs your answer.`} checked={!p.muted} disabled={off} onChange={on => void save({ ...p, muted: !on })} />
      <SwitchRow title="Show the project name" hint="Off: the title only says that Hennery needs you." checked={!p.generic_title} disabled={off} onChange={on => void save({ ...p, generic_title: !on })} />
      <SwitchRow title="Show the question" hint="Agent text can contain secrets and appears on the lock screen." checked={p.details} disabled={off} onChange={on => void save({ ...p, details: on })} />
      <SwitchRow title="Let agents send their own notifications" hint="For example when a long task is done." checked={p.agent_notifications} disabled={off} onChange={on => void save({ ...p, agent_notifications: on })} />
      <div className="sp-preview" aria-label="Preview"><span className="sp-preview-mark" aria-hidden="true">H</span><p><span className="sp-preview-kicker">Preview</span><strong>{p.muted ? 'No notification' : p.generic_title ? 'Hennery needs your answer' : 'Example project needs your answer'}</strong>{!p.muted && p.details && <span>Example question text</span>}</p></div>
    </>}
    {error && <div className="ui-row"><Outcome error={error} /></div>}
  </Group>
}
