//! `usage_limits`: the external MCP's read of the agents' plan limits on
//! the hosts a client is granted, for choosing an agent and a host before
//! `session_create`. Facts only, the collector's: one entry per account
//! with the places (hat, host, agent) that bill it, so a limit shared by
//! several hats and hosts is counted once, and one entry per place, a
//! host's agent with the hats it stands for, with what stands between the
//! client and a session there (the agent off, not launchable, signed out,
//! the host offline). What is not known says
//! so (`unknown`, `never_reported`); nothing reads as a reading.
//!
//! Reading what the collector has takes the metadata consent, as
//! `runtime_catalog` and `session_usage` do: the consent page tells a
//! client without it that it "can only see which hats and hosts it may
//! use", and an account's plan and percentages are more than that.
//! `max_age_secs` asks the hosts for readings older than that, which
//! starts an adapter on each, so it takes the session-control consent,
//! as `runtime_catalog refresh` does. A call waits `WAIT` at most for the
//! reads it started, then answers with what is there; a read still under
//! way is `pending` and ends on its own, so the next call has its result.
//!
//! A narrowed client sees only its hats and hosts, in the places, in the
//! accounts' `used_by` and in which accounts there are at all: an account
//! that only hats or hosts outside its grant use is not listed. Nothing
//! of the account itself goes out but the agent and the plan's name: no
//! e-mail, organization, label or provider id. The account's `id` is a
//! keyed hash of the collector's account key, stable on this collector,
//! made with a salt kept in the owner's settings and shown to no client.

use crate::AppState;
use crate::account_usage::{self, QuotaRow, exhausted, is_balance, percent, renewed};
use crate::external_clients::ExternalIdentity;
use crate::host_quota::HostQuotaRow;
use crate::quota_reads::{Planned, PlannedRead};
use anyhow::{Result, ensure};
use hennery_proto::frames::{AgentAuth, AgentReport, Capability};
use hennery_proto::usage::{HatAccount, QuotaPool, QuotaReadOutcome};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const TOOL: &str = "usage_limits";
/// How long a call waits for the reads it started before it answers with
/// what is there, as `session_wait` waits at most.
pub const WAIT: Duration = Duration::from_secs(10);
/// The youngest reading a refresh may ask for: the collector never reads
/// a pair again within `quota_reads::MIN_INTERVAL`.
pub const MIN_MAX_AGE_SECS: u64 = crate::quota_reads::MIN_INTERVAL.as_secs();
/// A day: older than that, a reading is as good as none to a refresh.
pub const MAX_MAX_AGE_SECS: u64 = 86_400;
/// The settings key of the salt in the account ids.
const SALT_KEY: &str = "usage_limits_salt";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    hat_id: Option<String>,
    host_id: Option<String>,
    agent: Option<String>,
    max_age_secs: Option<u64>,
}

/// The tool, for `tools/list`: offered with the metadata consent.
pub(crate) fn tool(identity: &ExternalIdentity) -> Option<Value> {
    if !identity.client.read_metadata {
        return None;
    }
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let control = identity.client.control_sessions;
    Some(json!({
        "name": TOOL,
        "description": "Read the plan limits of the agents on the granted hosts, to choose an agent and a host before session_create. One account's limits are usually shared by several hats and hosts: each account lists the places that bill it, so count it once. A place is one host's agent, with the hats it stands for: a sign-in belongs to the host and the agent, not to a hat, and a hat is listed apart only where its reading differs. Each place says whether the agent is on, launchable and signed in there and whether the host is connected. Without max_age_secs the answer is what the collector has and no host is asked; with it, every place whose newest reading is older is read now (needs session control, minimum 30 s), the call waits up to 10 s, and a read still running is pending: it ends on its own and the next call has its result. Facts only, no advice: missing data is unknown or never_reported, never zero.",
        "inputSchema": {"type":"object","properties":{
            "hat_id": id,
            "host_id": id,
            "agent": id,
            "max_age_secs": {"type":"integer","minimum":MIN_MAX_AGE_SECS,"maximum":MAX_MAX_AGE_SECS}
        },"additionalProperties":false},
        "outputSchema": {"type":"object","properties":{"data":{}},"required":["data"],"additionalProperties":false},
        "annotations": {"readOnlyHint":!control,"destructiveHint":false,"idempotentHint":true,"openWorldHint":control}
    }))
}

pub(crate) fn handles(name: &str) -> bool {
    name == TOOL
}

/// One limit meter of an account, as the web shows it: `used_percent`
/// is the meter's own, else used of limit, an exceeded one at least full
/// (`account_usage::percent`). A meter whose reset has passed shows no
/// percentage, as the web shows none: the limit renewed, and a client
/// that reads the percentage must not take the old one for the account
/// now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Meter {
    pub pool_id: String,
    pub meter_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// `null` while nothing says where the meter stands, and for a meter
    /// whose reset has passed: the reading from before it is
    /// `last_used_percent`.
    pub used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The adapter's `ok`, `warning` or `exceeded`; `unknown` once the
    /// reset has passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// The reset has passed since the reading: the limit renewed and the
    /// reading says nothing about the account now.
    pub renewed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<f64>,
}

/// What an account has left to spend (codex-acp's credits): a balance by
/// its shape (`account_usage::is_balance`), not a limit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Balance {
    pub pool_id: String,
    pub meter_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub exhausted: bool,
}

/// A place that bills an account: one host's agent, for the hats named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceRef {
    pub host_id: String,
    pub agent: String,
    pub hat_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Account {
    /// Opaque; the same account has the same id on this collector.
    pub id: String,
    pub agent: String,
    pub plan: Option<String>,
    pub meters: Vec<Meter>,
    pub balances: Vec<Balance>,
    /// When the collector took the newest reading, RFC 3339, and its age.
    pub reported_at: String,
    pub age_secs: u64,
    /// `host` (read outside any session) or `session`.
    pub source: &'static str,
    pub used_by: Vec<PlaceRef>,
}

/// How a refresh of one place went, or where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Read {
    /// `read`, `fresh`, `unsupported`, `failed`, `skipped` or `pending`.
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// One host's agent, for the hats in `hat_ids`: a sign-in belongs to the
/// host and the agent, and a host's own reading stands for every hat, so
/// one entry does for them all. A hat whose reading differs (another
/// account from a session of its own, another state or time) gets an
/// entry of its own.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub host_id: String,
    pub agent: String,
    pub hat_ids: Vec<String>,
    /// `reported` with `account_id`, `no_account` (the reading named no
    /// account: not signed in, as far as the adapter said) or
    /// `never_reported`.
    pub reading: &'static str,
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    /// From the host's own report of its agents; `null` while it sent none.
    pub agent_enabled: Option<bool>,
    pub launchable: Option<bool>,
    /// `ok`, `missing` or `unknown`.
    pub signed_in: &'static str,
    pub host_connected: bool,
    /// The host's version can be asked for limits outside a session.
    pub host_quota_read: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<Read>,
}

/// A host in scope, whether or not any place of it is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostStatus {
    pub host_id: String,
    pub connected: bool,
    /// The host's version can be asked for limits outside a session.
    pub quota_read: bool,
    /// When the host last reported its agents, RFC 3339; `null` when it
    /// never did (then it has no places here).
    pub agents_reported_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Limits {
    pub accounts: Vec<Account>,
    pub hosts: Vec<HostStatus>,
    pub places: Vec<Place>,
    pub generated_at: String,
    /// Whether this call asked the hosts (`max_age_secs` given).
    pub refreshed: bool,
    /// Reads still under way when the call answered.
    pub pending: usize,
}

/// Which hats and hosts of the grant this call looks at.
struct Scope {
    hats: Vec<String>,
    hosts: Vec<String>,
    agent: Option<String>,
}

fn id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

/// The grant now: its live hosts and its hats that are not being purged.
/// `external_unauthenticated` when the grant is gone.
fn granted(state: &AppState, identity: &ExternalIdentity) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let hosts: BTreeSet<String> = state
        .store
        .external_roots(identity)?
        .into_iter()
        .map(|root| root.host_id)
        .collect();
    let live: BTreeSet<String> = account_usage::hat_ids(&state.hosts)?.into_iter().collect();
    let hats: BTreeSet<String> = state
        .store
        .external_hats(identity)?
        .into_iter()
        .filter_map(|hat| hat["hat_id"].as_str().map(str::to_string))
        .filter(|hat| live.contains(hat))
        .collect();
    Ok((hats, hosts))
}

pub(crate) async fn invoke(state: &AppState, identity: &ExternalIdentity, args: Value) -> Result<Value> {
    let args: Args = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    ensure!(
        args.hat_id.as_deref().is_none_or(id_ok)
            && args.host_id.as_deref().is_none_or(id_ok)
            && args.agent.as_deref().is_none_or(id_ok)
            && args
                .max_age_secs
                .is_none_or(|age| (MIN_MAX_AGE_SECS..=MAX_MAX_AGE_SECS).contains(&age)),
        "invalid_arguments"
    );
    let before = granted(state, identity)?;
    ensure!(identity.client.read_metadata, "external_forbidden");
    ensure!(
        args.max_age_secs.is_none() || identity.client.control_sessions,
        "external_control_forbidden"
    );
    let (hats, hosts) = &before;
    ensure!(
        args.hat_id.as_ref().is_none_or(|hat| hats.contains(hat))
            && args.host_id.as_ref().is_none_or(|host| hosts.contains(host)),
        "not_found"
    );
    let scope = Scope {
        hats: hats
            .iter()
            .filter(|hat| args.hat_id.as_ref().is_none_or(|h| h == *hat))
            .cloned()
            .collect(),
        hosts: hosts
            .iter()
            .filter(|host| args.host_id.as_ref().is_none_or(|h| h == *host))
            .cloned()
            .collect(),
        agent: args.agent,
    };
    let reads = match args.max_age_secs {
        Some(age) => refresh(state, &scope, Duration::from_secs(age)).await,
        None => BTreeMap::new(),
    };
    let limits = compose(state, &scope, &reads, args.max_age_secs.is_some())?;
    // What the answer rests on must still be granted: a hat or host taken
    // away meanwhile makes it stale. One added meanwhile (a client with
    // every hat or host) is simply not in it yet.
    let (hats_now, hosts_now) = granted(state, identity)?;
    ensure!(
        scope.hats.iter().all(|hat| hats_now.contains(hat)) && scope.hosts.iter().all(|host| hosts_now.contains(host)),
        "external_unauthenticated"
    );
    let value = serde_json::to_value(limits)?;
    ensure!(serde_json::to_vec(&value)?.len() <= 256 * 1024, "result_too_large");
    Ok(json!({"data":value}))
}

/// Ask the hosts in scope and wait `WAIT` at most for the reads: the
/// outcome of each place that was planned, a read still under way as
/// `pending`.
async fn refresh(state: &AppState, scope: &Scope, max_age: Duration) -> BTreeMap<(String, String), Read> {
    let planned: Vec<PlannedRead> =
        state
            .quota_reads
            .plan(state, Some(max_age), &scope.hosts, scope.agent.as_deref(), None);
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut reads = BTreeMap::new();
    let mut waiting = Vec::new();
    for item in planned {
        let key = (item.host_id, item.agent);
        match item.state {
            Planned::Settled(read) => {
                reads.insert(key, outcome(&read));
            }
            Planned::Skipped(why) => {
                reads.insert(
                    key,
                    Read {
                        outcome: "skipped",
                        code: Some(why.code().to_string()),
                    },
                );
            }
            Planned::Reading(pending) => waiting.push(async move {
                let read = tokio::time::timeout_at(deadline, pending).await;
                (key, read)
            }),
        }
    }
    for (key, read) in futures::future::join_all(waiting).await {
        reads.insert(
            key,
            match read {
                Ok(read) => outcome(&read),
                Err(_) => Read {
                    outcome: "pending",
                    code: None,
                },
            },
        );
    }
    reads
}

fn outcome(read: &hennery_proto::usage::QuotaRead) -> Read {
    Read {
        outcome: match read.outcome {
            QuotaReadOutcome::Read => "read",
            QuotaReadOutcome::Fresh => "fresh",
            QuotaReadOutcome::Unsupported => "unsupported",
            QuotaReadOutcome::Failed => "failed",
        },
        code: read.code.clone(),
    }
}

/// The salt of the account ids, made on first use and kept in the
/// owner's settings.
fn salt(state: &AppState) -> Result<String> {
    let conn = state.store.conn();
    let fresh = hex::encode(hennery_kernel::secret::random_bytes::<32>());
    conn.execute(
        "INSERT INTO settings(owner_id, key, value) VALUES (?1, ?2, ?3) ON CONFLICT(owner_id, key) DO NOTHING",
        params![state.store.owner_id(), SALT_KEY, fresh],
    )?;
    Ok(conn.query_row(
        "SELECT value FROM settings WHERE owner_id = ?1 AND key = ?2",
        params![state.store.owner_id(), SALT_KEY],
        |r| r.get(0),
    )?)
}

/// The id a client sees for an account key: a keyed hash, so the key
/// (an e-mail, or a label) cannot be read back or tried.
fn account_id(salt: &str, key: &str) -> String {
    let digest = hennery_kernel::secret::sha256_hex(format!("usage_limits\n{salt}\n{key}").as_bytes());
    format!("acct_{}", &digest[..24])
}

fn age_secs(at: &str, now: OffsetDateTime) -> Option<u64> {
    let at = OffsetDateTime::parse(at, &Rfc3339).ok()?;
    Some((now - at).whole_seconds().max(0) as u64)
}

fn meters(pools: &[QuotaPool], now: Option<OffsetDateTime>) -> (Vec<Meter>, Vec<Balance>) {
    let mut meters = Vec::new();
    let mut balances = Vec::new();
    for pool in pools {
        for meter in &pool.meters {
            if is_balance(meter) {
                balances.push(Balance {
                    pool_id: pool.pool_id.clone(),
                    meter_id: meter.meter_id.clone(),
                    label: meter.label.clone(),
                    remaining: meter.remaining,
                    unit: meter.unit.clone(),
                    exhausted: exhausted(meter),
                });
            } else if renewed(meter, now) {
                meters.push(Meter {
                    pool_id: pool.pool_id.clone(),
                    meter_id: meter.meter_id.clone(),
                    label: meter.label.clone(),
                    window: meter.window.clone(),
                    used_percent: None,
                    used: None,
                    limit: meter.limit,
                    unit: meter.unit.clone(),
                    status: Some("unknown".into()),
                    resets_at: meter.resets_at.clone(),
                    renewed: true,
                    last_used_percent: percent(meter),
                    last_used: meter.used,
                });
            } else {
                meters.push(Meter {
                    pool_id: pool.pool_id.clone(),
                    meter_id: meter.meter_id.clone(),
                    label: meter.label.clone(),
                    window: meter.window.clone(),
                    used_percent: percent(meter),
                    used: meter.used,
                    limit: meter.limit,
                    unit: meter.unit.clone(),
                    status: meter.status.clone(),
                    resets_at: meter.resets_at.clone(),
                    renewed: false,
                    last_used_percent: None,
                    last_used: None,
                });
            }
        }
    }
    (meters, balances)
}

/// The answer from the store, within `scope`: the accounts and places
/// `account_usage::compose` makes of the readings of the scope's hats
/// and hosts alone, and a place for every hat, host and agent the hosts
/// report, read or not.
fn compose(
    state: &AppState,
    scope: &Scope,
    reads: &BTreeMap<(String, String), Read>,
    refreshed: bool,
) -> Result<Limits> {
    let in_scope = |host: &str, agent: &str| {
        scope.hosts.iter().any(|h| h == host) && scope.agent.as_deref().is_none_or(|a| a == agent)
    };
    let rows: Vec<QuotaRow> = state
        .store
        .quota_rows()?
        .into_iter()
        .filter(|row| scope.hats.contains(&row.hat_id) && in_scope(&row.host_id, &row.agent))
        .collect();
    let host_rows: Vec<HostQuotaRow> = state
        .store
        .host_quota_rows()?
        .into_iter()
        .filter(|row| in_scope(&row.host_id, &row.agent))
        .collect();
    let records: Vec<hennery_kernel::hosts::HostRecord> = state
        .hosts
        .list()?
        .into_iter()
        .filter(|h| scope.hosts.contains(&h.id))
        .collect();
    let generated_at = crate::store::now();
    let usage = account_usage::compose(&rows, &host_rows, &scope.hats, &records, generated_at.clone());
    let now = OffsetDateTime::parse(&generated_at, &Rfc3339).ok();
    let salt = salt(state)?;
    let source_of = |hat: &HatAccount| if hat.session_id.is_some() { "session" } else { "host" };
    let accounts = usage
        .accounts
        .iter()
        .map(|account| {
            let (meters, balances) = meters(&account.pools, now);
            // The card is the newest reading of the account; a host's row
            // with the same stamp is that reading.
            let from_host = host_rows
                .iter()
                .any(|row| row.account_key.as_deref() == Some(&account.id) && row.reported_at == account.reported_at);
            Account {
                id: account_id(&salt, &account.id),
                agent: account.agent.clone(),
                plan: account.account.plan.clone(),
                meters,
                balances,
                reported_at: account.reported_at.clone(),
                age_secs: now.and_then(|now| age_secs(&account.reported_at, now)).unwrap_or(0),
                source: if from_host { "host" } else { "session" },
                used_by: {
                    let mut by_place: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
                    for hat in usage
                        .hats
                        .iter()
                        .filter(|hat| hat.account_id.as_deref() == Some(&account.id))
                    {
                        by_place
                            .entry((&hat.host_id, &hat.agent))
                            .or_default()
                            .push(hat.hat_id.clone());
                    }
                    by_place
                        .into_iter()
                        .map(|((host_id, agent), hat_ids)| PlaceRef {
                            host_id: host_id.to_string(),
                            agent: agent.to_string(),
                            hat_ids,
                        })
                        .collect()
                },
            }
        })
        .collect();
    let mut places = Vec::new();
    let mut host_statuses = Vec::new();
    for host in &scope.hosts {
        let reported = state.store.host_agents(host)?;
        let connected = state.hub.is_ready(host);
        let quota_read = if connected {
            state.hub.has_capability(host, Capability::QuotaRead)
        } else {
            records
                .iter()
                .any(|h| h.id == *host && h.capabilities.has(Capability::QuotaRead))
        };
        host_statuses.push(HostStatus {
            host_id: host.clone(),
            connected,
            quota_read,
            agents_reported_at: reported
                .as_ref()
                .map(|r| hennery_kernel::secret::rfc3339(r.reported_at)),
        });
        let mut agents: BTreeSet<&str> = reported
            .iter()
            .flat_map(|r| r.agents.iter().map(|a| a.agent.as_str()))
            .collect();
        agents.extend(
            usage
                .hats
                .iter()
                .filter(|h| h.host_id == *host)
                .map(|h| h.agent.as_str()),
        );
        for agent in agents {
            if !in_scope(host, agent) {
                continue;
            }
            let report: Option<&AgentReport> = reported
                .as_ref()
                .and_then(|r| r.agents.iter().find(|a| a.agent == agent));
            let key = (host.clone(), agent.to_string());
            let read = reads.get(&key).cloned().or_else(|| {
                state.quota_reads.is_reading(host, agent).then_some(Read {
                    outcome: "pending",
                    code: None,
                })
            });
            // The hats grouped by what was seen for them here: the same
            // reading, one entry.
            let mut groups: Vec<(Option<&HatAccount>, Vec<String>)> = Vec::new();
            for hat in &scope.hats {
                let seen = usage
                    .hats
                    .iter()
                    .find(|h| h.hat_id == *hat && h.host_id == *host && h.agent == agent);
                let same = |a: Option<&HatAccount>, b: Option<&HatAccount>| match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.account_id == b.account_id
                            && a.observed_at == b.observed_at
                            && a.session_id.is_some() == b.session_id.is_some()
                    }
                    _ => false,
                };
                match groups.iter_mut().find(|(s, _)| same(*s, seen)) {
                    Some((_, hats)) => hats.push(hat.clone()),
                    None => groups.push((seen, vec![hat.clone()])),
                }
            }
            for (seen, mut hat_ids) in groups {
                hat_ids.sort();
                places.push(Place {
                    host_id: host.clone(),
                    agent: agent.to_string(),
                    hat_ids,
                    reading: match seen {
                        Some(h) if h.account_id.is_some() => "reported",
                        Some(_) => "no_account",
                        None => "never_reported",
                    },
                    account_id: seen
                        .and_then(|h| h.account_id.as_deref())
                        .map(|key| account_id(&salt, key)),
                    observed_at: seen.and_then(|h| h.observed_at.clone()),
                    observed_age_secs: seen
                        .and_then(|h| h.observed_at.as_deref())
                        .and_then(|at| now.and_then(|now| age_secs(at, now))),
                    source: seen.map(source_of),
                    agent_enabled: report.map(|a| a.enabled),
                    launchable: report.map(|a| a.launchable),
                    signed_in: match report.map(|a| a.auth) {
                        Some(AgentAuth::Ok) => "ok",
                        Some(AgentAuth::Missing) => "missing",
                        _ => "unknown",
                    },
                    host_connected: connected,
                    host_quota_read: quota_read,
                    read: read.clone(),
                });
            }
        }
    }
    places.sort_by(|a, b| (&a.host_id, &a.agent, &a.hat_ids).cmp(&(&b.host_id, &b.agent, &b.hat_ids)));
    let pending = places
        .iter()
        .filter(|p| p.read.as_ref().is_some_and(|r| r.outcome == "pending"))
        .map(|p| (&p.host_id, &p.agent))
        .collect::<BTreeSet<_>>()
        .len();
    Ok(Limits {
        accounts,
        hosts: host_statuses,
        places,
        generated_at,
        refreshed,
        pending,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_proto::usage::{AgentAccount, QuotaMeter, QuotaReport};

    #[test]
    fn the_account_id_hides_the_key_and_is_stable_per_salt() {
        let a = account_id("salt", "claude:me@example.com");
        assert_eq!(a, account_id("salt", "claude:me@example.com"));
        assert_ne!(a, account_id("other", "claude:me@example.com"));
        assert_ne!(a, account_id("salt", "claude:you@example.com"));
        assert!(a.starts_with("acct_") && a.len() == 29, "{a}");
        assert!(!a.contains("example") && !a.contains('@'));
    }

    #[test]
    fn meters_follow_the_webs_rules_and_a_balance_is_set_apart() {
        let now = OffsetDateTime::parse("2026-12-26T12:00:00Z", &Rfc3339).ok();
        let pools = vec![
            QuotaPool {
                pool_id: "codex".into(),
                meters: vec![
                    QuotaMeter {
                        meter_id: "primary".into(),
                        used_percent: Some(4.0),
                        window: Some("P7D".into()),
                        resets_at: Some("2026-12-29T12:00:00Z".into()),
                        ..Default::default()
                    },
                    QuotaMeter {
                        meter_id: "stale".into(),
                        used_percent: Some(100.0),
                        status: Some("exceeded".into()),
                        resets_at: Some("2026-12-26T11:00:00Z".into()),
                        ..Default::default()
                    },
                    QuotaMeter {
                        meter_id: "blank".into(),
                        window: Some("PT5H".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            QuotaPool {
                pool_id: "credits".into(),
                meters: vec![
                    QuotaMeter {
                        meter_id: "balance".into(),
                        unit: Some("credits".into()),
                        remaining: Some(0.0),
                        status: Some("exceeded".into()),
                        ..Default::default()
                    },
                    QuotaMeter {
                        meter_id: "spend_cap".into(),
                        window: Some("P1M".into()),
                        used: Some(30.0),
                        limit: Some(100.0),
                        unit: Some("USD".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        ];
        let (meters, balances) = meters(&pools, now);
        type Shown<'a> = (&'a str, Option<f64>, bool, Option<f64>, Option<&'a str>);
        let shown: Vec<Shown> = meters
            .iter()
            .map(|m| {
                (
                    m.meter_id.as_str(),
                    m.used_percent,
                    m.renewed,
                    m.last_used_percent,
                    m.status.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("primary", Some(4.0), false, None, None),
                ("stale", None, true, Some(100.0), Some("unknown")),
                ("blank", None, false, None, None),
                ("spend_cap", Some(30.0), false, None, None),
            ],
            "a renewed meter shows no percentage, only what it last read"
        );
        assert_eq!(meters[3].used, Some(30.0));
        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].meter_id, "balance");
        assert!(balances[0].exhausted);
        assert_eq!(balances[0].remaining, Some(0.0));
    }

    /// The answer, serialized, never carries the account's e-mail, label,
    /// organization or key, and lists only the scope's hats and hosts.
    #[test]
    fn the_answer_names_no_account_detail_and_only_the_scopes_places() {
        use hennery_proto::frames::SessionBody;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let hosts = hennery_kernel::hosts::Hosts::open(&db).unwrap();
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            hosts,
            hennery_kernel::operator::Operator::open(&db).unwrap(),
        );
        // RFC 8032's test vectors 1 and 2: valid Ed25519 public keys.
        for (host, key) in [
            (
                "dev-box",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            ),
            (
                "studio",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            ),
        ] {
            state
                .hosts
                .register(
                    host,
                    &hennery_kernel::hosts::Enrollment {
                        public_key: key.into(),
                        name: host.into(),
                        platform: "test".into(),
                        host_version: "test".into(),
                    },
                    0,
                )
                .unwrap();
        }
        let hat_a = state.hosts.host("dev-box").unwrap().unwrap().default_hat_id;
        let hennery_kernel::hats::HatChange::Done(hat_b) = state.hosts.create_hat("Work", None, 0).unwrap() else {
            panic!("no second hat");
        };
        let hat_b = hat_b.id;
        let report = |label: &str, percent: f64| QuotaReport {
            account: Some(AgentAccount {
                label: label.into(),
                email: Some("Me@Example.com".into()),
                organization: Some("Acme Corp".into()),
                plan: Some("max".into()),
            }),
            pools: vec![QuotaPool {
                pool_id: "plan".into(),
                meters: vec![QuotaMeter {
                    meter_id: "five_hour".into(),
                    used_percent: Some(percent),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            observed_at: "2026-12-26T10:00:00Z".into(),
        };
        // The same account from a session of hat-a on dev-box and the
        // host studio's own reading (every hat).
        state
            .store
            .create_session("s1", "dev-box", "claude", "/tmp", &hat_a, None)
            .unwrap();
        state
            .store
            .ingest("s1", 1, &SessionBody::session_started("r0", "a1"))
            .unwrap();
        state
            .store
            .ingest(
                "s1",
                2,
                &SessionBody::QuotaStatus {
                    report: report("Claude Max", 62.0),
                },
            )
            .unwrap();
        state
            .store
            .record_host_quota("studio", "claude", &report("Claude Max", 40.0), &crate::store::now())
            .unwrap();
        let both = Scope {
            hats: vec![hat_a.clone(), hat_b.clone()],
            hosts: vec!["dev-box".into(), "studio".into()],
            agent: None,
        };
        let limits = compose(&state, &both, &BTreeMap::new(), false).unwrap();
        let text = serde_json::to_string(&limits).unwrap();
        for secret in ["example.com", "Me@", "Acme", "Claude Max", "claude:me"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert_eq!(limits.accounts.len(), 1, "one account, counted once");
        let account = &limits.accounts[0];
        assert_eq!(account.plan.as_deref(), Some("max"));
        let mut both_hats = vec![hat_a.clone(), hat_b.clone()];
        both_hats.sort();
        let used_by: Vec<(&str, Vec<String>)> = account
            .used_by
            .iter()
            .map(|p| (p.host_id.as_str(), p.hat_ids.clone()))
            .collect();
        assert_eq!(
            used_by,
            [("dev-box", vec![hat_a.clone()]), ("studio", both_hats.clone())],
            "one place per host and agent, with its hats"
        );
        assert_eq!(account.source, "host", "the host's reading was taken last");
        assert_eq!(account.meters[0].used_percent, Some(40.0));
        let places: Vec<(&str, Vec<String>, &str, bool)> = limits
            .places
            .iter()
            .map(|p| (p.host_id.as_str(), p.hat_ids.clone(), p.reading, p.account_id.is_some()))
            .collect();
        let mut expected = vec![
            ("dev-box", vec![hat_a.clone()], "reported", true),
            ("dev-box", vec![hat_b.clone()], "never_reported", false),
            ("studio", both_hats.clone(), "reported", true),
        ];
        expected.sort();
        assert_eq!(
            places, expected,
            "on dev-box the hats differ (hat-b never used Claude there); on studio the host's reading is both hats' and makes one entry"
        );
        assert!(limits.places.iter().all(|p| p.signed_in == "unknown"));
        assert!(limits.places.iter().all(|p| p.agent_enabled.is_none()));
        // Narrowed to hat-b on studio: the account is still there, used
        // from one place; nothing says hat-a or dev-box exist.
        let narrow = Scope {
            hats: vec![hat_b.clone()],
            hosts: vec!["studio".into()],
            agent: None,
        };
        let limits = compose(&state, &narrow, &BTreeMap::new(), false).unwrap();
        let text = serde_json::to_string(&limits).unwrap();
        assert!(!text.contains(&hat_a) && !text.contains("dev-box"), "{text}");
        assert_eq!(limits.accounts.len(), 1);
        assert_eq!(limits.accounts[0].id, account.id, "the same id for the same account");
        assert_eq!(limits.accounts[0].used_by.len(), 1);
        assert_eq!(limits.accounts[0].used_by[0].hat_ids, std::slice::from_ref(&hat_b));
        assert_eq!(limits.places.len(), 1);
        assert_eq!(limits.places[0].hat_ids, std::slice::from_ref(&hat_b));
        assert_eq!(
            limits.accounts[0].meters[0].used_percent,
            Some(40.0),
            "the host's reading"
        );
        assert_eq!(limits.accounts[0].source, "host");
        // Narrowed to hat-a on dev-box with another agent: no account, no place.
        let other_agent = Scope {
            hats: vec![hat_a.clone()],
            hosts: vec!["dev-box".into()],
            agent: Some("codex".into()),
        };
        let limits = compose(&state, &other_agent, &BTreeMap::new(), false).unwrap();
        assert!(limits.accounts.is_empty());
        assert!(limits.places.is_empty());
    }
}
