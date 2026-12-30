// Usage (redesign 2026-12 §8, `Usage`): how much of each plan is used, one
// card per account with its meters and reset times, closest to the limit
// first, the hosts it is signed in on and the hats of each; then which
// account each host uses. The readings come
// from the hosts' agents, asked on demand (plan 2026-12-25): when the page
// opens with data older than `OPEN_MAX_AGE_SECS`, and on Refresh; or from
// the last session of each hat on a host of 0.19.0 or earlier. The numbers are the
// provider's own readings.
import { useEffect, useRef, useState } from 'react'
import { accountUsage, announceAccountUsage, refreshAccountUsage } from '../../api/usage'
import { messageOf } from '../../api/errors'
import { useClient } from '../../app-client'
import { useSessionScope } from '../../components/SessionScope'
import { Button, HatChip } from '../../components/ui'
import type { AccountUsage, HatItem, HostAccounts, HostAgentAccount, HostItem, QuotaRead, UsageAccounts } from '../../generated/protocol'
import { useResource } from '../../hooks/useResource'
import { accountTitle, agentName, meters, planWord, reportedAgo, resetWhen, shownBalance, warning } from '../../lib/accountUsage'
import { safeColour } from '../../lib/manage'
import { Text, visible } from '../../lib/text'
import { Callout, SettingsPage } from './shared'
import '../../styles/account-usage.css'

const LEAD = 'How much of each plan is used. An account is signed in on a host, and the hats of that host share its limit. Closest to the limit first.'
/** Opening the page reads again from the hosts when the data is older than this. */
export const OPEN_MAX_AGE_SECS = 15 * 60
/** While a refresh runs, what the hosts have answered so far is fetched this often. */
export const POLL_MS = 3000

/** The failed reads as one sentence: "Could not read Codex on neura-dev." */
export function failuresLine(reads: QuotaRead[], hostName: (id: string) => string): string | null {
  const failed = reads.filter(r => r.outcome === 'failed').map(r => `${agentName(r.agent)} on ${hostName(r.host_id)}`)
  if (failed.length === 0) return null
  const list = failed.length === 1 ? failed[0] : `${failed.slice(0, -1).join(', ')} and ${failed[failed.length - 1]}`
  return `Could not read ${list}.`
}

export default function Usage({ now = Date.now() }: { now?: number }) {
  const client = useClient(), scope = useSessionScope()
  const usage = useResource(() => accountUsage(client), [client])
  const [refreshing, setRefreshing] = useState(false)
  const [reads, setReads] = useState<QuotaRead[]>([])
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const live = useRef(true)
  useEffect(() => { live.current = true; return () => { live.current = false } }, [])
  // The time of what is on screen: an older answer never lands over a newer one.
  const shown = useRef('')
  useEffect(() => { if (usage.data && usage.data.generated_at > shown.current) shown.current = usage.data.generated_at }, [usage.data])
  const accept = (fresh: UsageAccounts) => {
    if (fresh.generated_at < shown.current) return
    shown.current = fresh.generated_at
    usage.set(fresh)
    announceAccountUsage(fresh)
  }
  const hats = scope?.hats ?? null, hosts = scope?.hosts ?? null
  const hostName = (id: string) => visible(hosts?.find(h => h.host_id === id)?.name ?? id)
  const hatOf = (id: string) => hats?.find(h => h.id === id)
  const refresh = async (maxAgeSecs?: number) => {
    setRefreshing(true)
    setRefreshError(null)
    try {
      const fresh = await refreshAccountUsage(client, maxAgeSecs)
      if (!live.current) return
      accept(fresh)
      setReads(fresh.reads ?? [])
    } catch (err) {
      if (live.current) setRefreshError(messageOf(err))
    } finally {
      if (live.current) setRefreshing(false)
    }
  }
  // Opening the page: once what the collector holds is on screen (or
  // failed to come), whatever is older than a quarter of an hour is read
  // again, so the stored answer never lands over the fresh one.
  const opened = useRef(false)
  useEffect(() => {
    if (opened.current || (!usage.data && !usage.error)) return
    opened.current = true
    void refresh(OPEN_MAX_AGE_SECS)
  }, [usage.data, usage.error]) // eslint-disable-line react-hooks/exhaustive-deps
  // A slow host holds the refresh's answer; meanwhile what the other hosts
  // have answered is shown as it comes.
  useEffect(() => {
    if (!refreshing) return
    const poll = setInterval(() => {
      accountUsage(client).then(got => { if (live.current) accept(got) }, () => {})
    }, POLL_MS)
    return () => clearInterval(poll)
  }, [refreshing]) // eslint-disable-line react-hooks/exhaustive-deps
  const failures = failuresLine(reads, hostName)
  const status = refreshing ? 'Reading the limits from the hosts…' : refreshError ? `The limits could not be read now. ${refreshError}` : failures
  const action = <Button small variant="ghost" className="use-refresh" onClick={() => void refresh()} disabled={refreshing} aria-busy={refreshing || undefined}>{refreshing ? 'Refreshing…' : 'Refresh'}</Button>
  return <SettingsPage title="Usage" lead={LEAD} action={action}>
    <p className={'use-status' + (!refreshing && status ? ' fail' : '')} role="status">{status}</p>
    {usage.error && <Callout kind="fail" role="alert"><Text>{`Usage could not be read. ${usage.error}`}</Text></Callout>}
    {!usage.data && !usage.error && <p>Loading usage…</p>}
    {usage.data && <Accounts usage={usage.data} hosts={hosts} hostName={hostName} hatOf={hatOf} now={now} />}
  </SettingsPage>
}

function Accounts({ usage, hosts, hostName, hatOf, now }: { usage: UsageAccounts; hosts: HostItem[] | null; hostName: (id: string) => string; hatOf: (id: string) => HatItem | undefined; now: number }) {
  const older = usage.hosts_without_quota.filter(id => hosts?.some(h => h.host_id === id && h.connected) ?? true).map(hostName)
  return <>
    {usage.accounts.length === 0 && <Callout>No account has reported its limits yet. They are read from the agents of each connected host that reports them; on a host of Hennery 0.19.0 or earlier, after a session's first turn.</Callout>}
    {usage.accounts.map(account => <Card key={account.id} account={account} hosts={byName(usage.hosts, hostName).filter(h => h.agents.some(a => a.account_id === account.id))} hatOf={hatOf} hostName={hostName} now={now} />)}
    {older.length > 0 && <Callout>{older.length === 1 ? `${older[0]} runs an older host and reports no limits.` : `${older.slice(0, -1).join(', ')} and ${older[older.length - 1]} run older hosts and report no limits.`}</Callout>}
    <HostTable usage={usage} hatOf={hatOf} hostName={hostName} />
  </>
}

/** The hosts by name. */
function byName(hosts: HostAccounts[], hostName: (id: string) => string): HostAccounts[] {
  return [...hosts].sort((a, b) => hostName(a.host_id).localeCompare(hostName(b.host_id)))
}

/** The hats a host can start a session in, as chips. */
function HatChips({ ids, hatOf }: { ids: string[]; hatOf: (id: string) => HatItem | undefined }) {
  return <span className="use-host-hats">{ids.map(id => { const hat = hatOf(id); return <HatChip key={id} colour={safeColour(hat?.colour ?? '')}>{visible(hat?.name ?? 'Unknown hat')}</HatChip> })}</span>
}

function Card({ account, hosts, hatOf, hostName, now }: { account: AccountUsage; hosts: HostAccounts[]; hatOf: (id: string) => HatItem | undefined; hostName: (id: string) => string; now: number }) {
  const title = accountTitle(account)
  const rows = meters(account, now)
  const names = account.hats.map(h => visible(hatOf(h.hat_id)?.name ?? 'Unknown hat'))
  const warn = warning(account, names, now)
  const credits = shownBalance(account)
  return <section className="ui-group use-card" aria-label={title}>
    <div className="use-card-h"><h2>{title}{account.account.email && <small>{account.account.email}</small>}</h2><span>Reported {reportedAgo(account.reported_at, now)}</span></div>
    {warn && <Callout kind="fail">{warn}</Callout>}
    {rows.length === 0 && !credits && <p className="use-none">No limit read yet. Refresh asks the host again.</p>}
    {rows.length > 0 && <div className="use-grid">{rows.map(m => {
      const pct = Math.round(m.percent ?? 0), when = resetWhen(m.resetsAt, now)
      if (m.renewed) return <span key={`${m.pool.pool_id}/${m.meter.meter_id}`} className="use-m">
        <span className="use-l"><span>{m.name}</span><span className="use-v use-none">Renewed</span></span>
        <span className="meter none" aria-hidden="true"><span /></span>
        <span className="use-r">The limit renewed. No new report yet.</span>
      </span>
      return <span key={`${m.pool.pool_id}/${m.meter.meter_id}`} className="use-m">
        <span className="use-l"><span>{m.name}</span><span className={`use-v l${m.level}`}>{m.exceeded ? 'Limit reached' : `${pct}%`}</span></span>
        <span className={`meter l${m.level}`} role="meter" aria-label={m.name} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, pct)}><span style={{ width: `${Math.min(100, pct)}%` }} /></span>
        {when && <span className="use-r">{m.exceeded ? 'Works again' : 'Resets'} {when}</span>}
      </span>
    })}</div>}
    {credits && <p className={'use-bal' + (credits.exhausted ? ' use-v l4' : '')}>{credits.exhausted ? 'No credits left' : credits.line}</p>}
    <div className="use-hosts">
      <h3>{hosts.length === 0 ? 'Not signed in on any host now' : 'Signed in on'}</h3>
      {hosts.length > 0 && <ul aria-label={`Hosts signed in to ${title}`}>{hosts.map(h => <li key={h.host_id}><span className="use-host">{hostName(h.host_id)}</span><HatChips ids={h.hat_ids} hatOf={hatOf} /></li>)}</ul>}
    </div>
  </section>
}

/** Which account each host uses: a group per host, headed by its name and hats, with a row per agent, so any number of agents fits a phone. */
function HostTable({ usage, hatOf, hostName }: { usage: UsageAccounts; hatOf: (id: string) => HatItem | undefined; hostName: (id: string) => string }) {
  const agents = [...new Set(['claude', 'codex', ...usage.hosts.flatMap(h => h.agents.map(a => a.agent))])]
  const cell = (row: HostAgentAccount | undefined) => {
    if (!row) return <span className="use-none">No reading yet</span>
    const a = usage.accounts.find(x => x.id === row.account_id)
    if (!a) return <span className="use-none">Not signed in</span>
    return a.account.email ? `${planWord(a)}, ${a.account.email}` : planWord(a)
  }
  return <section className="use-table-sec" aria-labelledby="use-table-h">
    <div className="ui-group-head"><h2 id="use-table-h">Which account each host uses</h2><p>Every hat of a host uses the accounts signed in there. To change one, sign in to another account on that host. A host's hats are its default hat and those with a folder on it.</p></div>
    <div className="use-table-wrap"><table className="tbl" aria-label="Accounts by host">
      <thead><tr><th scope="col">Agent</th><th scope="col">Account</th></tr></thead>
      {byName(usage.hosts, hostName).map(h => <tbody key={h.host_id}>
        <tr className="use-host-row"><th scope="rowgroup" colSpan={2}><span><span className="use-host">{hostName(h.host_id)}</span><HatChips ids={h.hat_ids} hatOf={hatOf} /></span></th></tr>
        {agents.map(a => <tr key={a}><th scope="row">{agentName(a)}</th><td>{cell(h.agents.find(r => r.agent === a))}</td></tr>)}
      </tbody>)}
    </table></div>
  </section>
}
