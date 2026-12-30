//! Usage per account (redesign 2026-12 §8, §11.8): `GET /api/usage/accounts`
//! puts together the latest `quota_status` report of each session into one
//! card per account, the hats that bill it, and which account each hat's
//! sessions of each agent use on each host.
use crate::AppState;
use crate::host_quota::HostQuotaRow;
use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use hennery_kernel::hosts::HostRecord;
use hennery_kernel::json::ApiJson;
use hennery_proto::frames::Capability;
use hennery_proto::usage::{
    AccountHat, AccountUsage, AgentAccount, HatAccount, HostAccounts, HostAgentAccount, QuotaPool, QuotaReport,
    RefreshUsageRequest, UsageAccounts,
};
use std::collections::BTreeMap;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// A session's latest report with where it ran (`Store::quota_rows`).
#[derive(Debug, Clone)]
pub struct QuotaRow {
    pub session_id: String,
    pub hat_id: String,
    pub host_id: String,
    pub agent: String,
    /// `account_key(agent, report.account)`, as stored.
    pub account_key: Option<String>,
    pub report: QuotaReport,
    /// When the collector took it.
    pub reported_at: String,
}

/// The id that joins reports of one account: `<agent>:<email>` lowercased,
/// or `<agent>:<label>` for an account without an email, with
/// `|<organization>` after it when the adapter names one (one e-mail can
/// hold a plan in each organization, each with its own limits). `None`
/// for a report that names no account. Rows keep the key they were stored
/// with, but `Store::quota_rows` computes it again from the report, so a
/// row stored before the organization was part of it joins the right
/// account.
pub fn account_key(agent: &str, account: Option<&AgentAccount>) -> Option<String> {
    let account = account?;
    let key = match &account.email {
        Some(email) => email.trim().to_lowercase(),
        None => account.label.trim().to_string(),
    };
    if key.is_empty() {
        return None;
    }
    let organization = account
        .organization
        .as_deref()
        .map(|o| o.trim().to_lowercase())
        .filter(|o| !o.is_empty());
    Some(match organization {
        Some(org) => format!("{agent}:{key}|{org}"),
        None => format!("{agent}:{key}"),
    })
}

/// Whether a meter's reset has passed: its reading is from before the
/// limit renewed, so it says nothing about the account now. A reset time
/// that does not parse never counts as passed.
pub fn renewed(meter: &hennery_proto::usage::QuotaMeter, now: Option<OffsetDateTime>) -> bool {
    match (meter.resets_at.as_deref(), now) {
        (Some(at), Some(now)) => OffsetDateTime::parse(at, &Rfc3339).is_ok_and(|at| at < now),
        _ => false,
    }
}

/// Whether a meter is a balance: what the account has left to spend, not
/// a limit (codex-acp's `credits` pool: `{meterId: "balance", unit:
/// "credits", remaining}`, `status: "exceeded"` when there are none).
/// Known by its shape, an amount remaining with no window, percentage or
/// limit, never by the agent's name; a spend cap (`used`, `limit`) is a
/// limit.
pub fn is_balance(meter: &hennery_proto::usage::QuotaMeter) -> bool {
    meter.remaining.is_some() && meter.window.is_none() && meter.used_percent.is_none() && meter.limit.is_none()
}

/// Whether a balance is gone: the adapter says so, or nothing remains.
pub fn exhausted(meter: &hennery_proto::usage::QuotaMeter) -> bool {
    meter.status.as_deref() == Some("exceeded") || meter.remaining == Some(0.0)
}

/// The percentage a limit meter stands at: its own, else `used / limit`;
/// an exceeded meter counts as full. The same as the web's `percentOf`.
pub fn percent(meter: &hennery_proto::usage::QuotaMeter) -> Option<f64> {
    let exceeded = meter.status.as_deref() == Some("exceeded");
    let read = meter.used_percent.or_else(|| match (meter.used, meter.limit) {
        (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
        _ => None,
    });
    read.map(|p| if exceeded { p.max(100.0) } else { p.min(999.0) })
        .or(exceeded.then_some(100.0))
}

/// The fullest limit of some pools, in percent, as the web's `fullest`
/// (`web/src/lib/accountUsage.ts`) has it, tested against the same cases
/// (`tests/fixtures/quota_cases.json`): the highest current percentage of
/// a limit meter, an exceeded one as full, one past its reset not at all.
/// A balance is no limit: with none, an account whose balance is gone is
/// full. `None` when nothing says where the account stands.
fn fullest(pools: &[QuotaPool], now: Option<OffsetDateTime>) -> Option<f64> {
    let meters = || pools.iter().flat_map(|p| p.meters.iter());
    let best = meters()
        .filter(|m| !is_balance(m) && !renewed(m, now))
        .filter_map(percent)
        .fold(None, |best: Option<f64>, p| Some(best.map_or(p, |b| b.max(p))));
    if best.is_some() || meters().any(|m| !is_balance(m)) {
        return best;
    }
    meters().any(exhausted).then_some(100.0)
}

/// One reading, from a session (`QuotaRow`) or from a host asked outside
/// any session (`HostQuotaRow`): the latter has no session and, as a
/// host's login is per agent and not per hat, stands for every hat.
struct Reading<'a> {
    hat_id: Option<&'a str>,
    host_id: &'a str,
    agent: &'a str,
    session_id: Option<&'a str>,
    account_key: Option<&'a str>,
    report: &'a QuotaReport,
    reported_at: &'a str,
}

/// The answer, from both kinds of rows: the newest reading of each hat,
/// host and agent names that hat's account, whatever its source; each
/// account's card is its newest reading; cards are closest to a limit
/// first, then by label. `hat_ids` are the hats a host's reading stands
/// for. `reads` is what the last refresh found, for the caller to fill.
pub fn compose(
    rows: &[QuotaRow],
    host_rows: &[HostQuotaRow],
    hat_ids: &[String],
    hosts: &[HostRecord],
    generated_at: String,
) -> UsageAccounts {
    let mut readings: Vec<Reading> = rows
        .iter()
        .map(|row| Reading {
            hat_id: Some(&row.hat_id),
            host_id: &row.host_id,
            agent: &row.agent,
            session_id: Some(&row.session_id),
            account_key: row.account_key.as_deref(),
            report: &row.report,
            reported_at: &row.reported_at,
        })
        .chain(host_rows.iter().map(|row| Reading {
            hat_id: None,
            host_id: &row.host_id,
            agent: &row.agent,
            session_id: None,
            account_key: row.account_key.as_deref(),
            report: &row.report,
            reported_at: &row.reported_at,
        }))
        .collect();
    // Newest first; stamps have one width, so text order is time order.
    readings.sort_by(|a, b| b.reported_at.cmp(a.reported_at));
    let mut hats: Vec<HatAccount> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for reading in &readings {
        let for_hats: Vec<&str> = match reading.hat_id {
            Some(hat) => vec![hat],
            None => hat_ids.iter().map(String::as_str).collect(),
        };
        for hat_id in for_hats {
            if !seen.insert((hat_id, reading.host_id, reading.agent)) {
                continue;
            }
            hats.push(HatAccount {
                hat_id: hat_id.to_string(),
                host_id: reading.host_id.to_string(),
                agent: reading.agent.to_string(),
                account_id: reading.account_key.map(str::to_string),
                session_id: reading.session_id.map(str::to_string),
                observed_at: Some(reading.reported_at.to_string()),
            });
        }
    }
    let mut accounts: BTreeMap<&str, AccountUsage> = BTreeMap::new();
    for reading in &readings {
        let (Some(key), Some(account)) = (reading.account_key, reading.report.account.as_ref()) else {
            continue;
        };
        accounts.entry(key).or_insert_with(|| AccountUsage {
            id: key.to_string(),
            agent: reading.agent.to_string(),
            account: account.clone(),
            pools: reading.report.pools.clone(),
            reported_at: reading.reported_at.to_string(),
            hats: Vec::new(),
        });
    }
    for hat in &hats {
        let Some(account) = hat.account_id.as_deref().and_then(|id| accounts.get_mut(id)) else {
            continue;
        };
        match account.hats.iter_mut().find(|h| h.hat_id == hat.hat_id) {
            Some(known) => {
                if !known.host_ids.contains(&hat.host_id) {
                    known.host_ids.push(hat.host_id.clone());
                }
            }
            None => account.hats.push(AccountHat {
                hat_id: hat.hat_id.clone(),
                host_ids: vec![hat.host_id.clone()],
            }),
        }
    }
    let mut accounts: Vec<AccountUsage> = accounts.into_values().collect();
    let now = OffsetDateTime::parse(&generated_at, &Rfc3339).ok();
    accounts.sort_by(|a, b| {
        let fa = fullest(&a.pools, now);
        let fb = fullest(&b.pools, now);
        fb.partial_cmp(&fa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.account.label.cmp(&b.account.label))
            .then_with(|| a.id.cmp(&b.id))
    });
    hats.sort_by(|a, b| (&a.hat_id, &a.host_id, &a.agent).cmp(&(&b.hat_id, &b.host_id, &b.agent)));
    let hosts_without_quota = hosts
        .iter()
        .filter(|h| h.revoked_at.is_none() && !h.capabilities.has(Capability::UnstableQuota))
        .map(|h| h.id.clone())
        .collect();
    UsageAccounts {
        accounts,
        hats,
        hosts: Vec::new(),
        hosts_without_quota,
        generated_at,
        reads: Vec::new(),
    }
}

/// Fill `usage.hosts`, and each account's hats from it. A host runs one
/// login per agent, whichever hat a session is in, so the newest reading of
/// a host and agent names the account signed in there. A session's report
/// that names none says only that its adapter has not answered yet, so it
/// is passed over; the host's own reading that names none means nobody is
/// signed in. `hats_on` are the hats each host can start a session in
/// (`Hosts::hats_by_host`): only they use its accounts.
pub fn place_by_host(
    usage: &mut UsageAccounts,
    rows: &[QuotaRow],
    host_rows: &[HostQuotaRow],
    hosts: &[HostRecord],
    hats_on: &BTreeMap<String, Vec<String>>,
) {
    // (host, agent) -> (when, account)
    let mut newest: BTreeMap<(&str, &str), (&str, Option<&str>)> = BTreeMap::new();
    let sessions = rows
        .iter()
        .filter(|r| r.account_key.is_some())
        .map(|r| (&r.host_id, &r.agent, &r.reported_at, &r.account_key));
    let own = host_rows
        .iter()
        .map(|r| (&r.host_id, &r.agent, &r.reported_at, &r.account_key));
    for (host, agent, at, key) in sessions.chain(own) {
        let reading = (at.as_str(), key.as_deref());
        newest
            .entry((host, agent))
            .and_modify(|known| {
                if reading.0 > known.0 {
                    *known = reading;
                }
            })
            .or_insert(reading);
    }
    usage.hosts = hosts
        .iter()
        .filter(|h| h.revoked_at.is_none())
        .map(|h| HostAccounts {
            host_id: h.id.clone(),
            hat_ids: hats_on.get(&h.id).cloned().unwrap_or_default(),
            agents: newest
                .iter()
                .filter(|((host, _), _)| *host == h.id)
                .map(|((_, agent), (_, key))| HostAgentAccount {
                    agent: agent.to_string(),
                    account_id: key.map(str::to_string),
                })
                .collect(),
        })
        .collect();
    for account in &mut usage.accounts {
        account.hats.clear();
        for host in &usage.hosts {
            if !host.agents.iter().any(|a| a.account_id.as_ref() == Some(&account.id)) {
                continue;
            }
            for hat_id in &host.hat_ids {
                match account.hats.iter_mut().find(|h| h.hat_id == *hat_id) {
                    Some(known) => known.host_ids.push(host.host_id.clone()),
                    None => account.hats.push(AccountHat {
                        hat_id: hat_id.clone(),
                        host_ids: vec![host.host_id.clone()],
                    }),
                }
            }
        }
    }
}

/// The hats a host's reading stands for: every hat that is not frozen for
/// its purge.
pub fn hat_ids(hosts: &hennery_kernel::hosts::Hosts) -> anyhow::Result<Vec<String>> {
    Ok(hosts
        .hats()?
        .into_iter()
        .filter(|hat| !hat.purging)
        .map(|hat| hat.id)
        .collect())
}

/// The answer as it stands: both kinds of rows from the store, composed.
/// A host's own readings go with the host: a revoked one's are left out.
pub fn current(state: &AppState) -> anyhow::Result<UsageAccounts> {
    let hosts = state.hosts.list()?;
    let hat_ids = hat_ids(&state.hosts)?;
    let rows = state.store.quota_rows()?;
    let host_rows: Vec<HostQuotaRow> = state
        .store
        .host_quota_rows()?
        .into_iter()
        .filter(|row| hosts.iter().any(|h| h.id == row.host_id && h.revoked_at.is_none()))
        .collect();
    let mut usage = compose(&rows, &host_rows, &hat_ids, &hosts, crate::store::now());
    place_by_host(&mut usage, &rows, &host_rows, &hosts, &state.hosts.hats_by_host()?);
    Ok(usage)
}

/// `GET /api/usage/accounts`.
pub async fn accounts(State(state): State<AppState>) -> Response {
    match current(&state) {
        Ok(usage) => Json(usage).into_response(),
        Err(err) => crate::api::internal(err),
    }
}

/// `POST /api/usage/accounts/refresh`: read the limits from the hosts
/// (`QuotaReads::refresh`), except readings younger than `max_age_secs`,
/// then answer as `accounts` does with what each read came to in `reads`.
pub async fn refresh(State(state): State<AppState>, ApiJson(req): ApiJson<RefreshUsageRequest>) -> Response {
    let max_age = req.max_age_secs.map(std::time::Duration::from_secs);
    let reads = state.quota_reads.refresh(&state, max_age, None).await;
    match current(&state) {
        Ok(mut usage) => {
            usage.reads = reads;
            Json(usage).into_response()
        }
        Err(err) => crate::api::internal(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_proto::usage::QuotaMeter;

    fn report(label: &str, email: Option<&str>, percent: Option<f64>) -> QuotaReport {
        QuotaReport {
            account: Some(AgentAccount {
                label: label.into(),
                email: email.map(str::to_string),
                ..Default::default()
            }),
            pools: vec![QuotaPool {
                pool_id: "plan".into(),
                meters: vec![QuotaMeter {
                    meter_id: "five_hour".into(),
                    used_percent: percent,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            observed_at: "t".into(),
        }
    }
    fn row(session: &str, hat: &str, host: &str, agent: &str, report: QuotaReport, at: &str) -> QuotaRow {
        QuotaRow {
            session_id: session.into(),
            hat_id: hat.into(),
            host_id: host.into(),
            agent: agent.into(),
            account_key: account_key(agent, report.account.as_ref()),
            report,
            reported_at: at.into(),
        }
    }

    #[test]
    fn the_key_is_the_lowercased_email_else_the_label() {
        let me = AgentAccount {
            label: "Claude Max".into(),
            email: Some(" Me@Example.com ".into()),
            ..Default::default()
        };
        assert_eq!(
            account_key("claude", Some(&me)).as_deref(),
            Some("claude:me@example.com")
        );
        let anonymous = AgentAccount {
            label: "ChatGPT Plus".into(),
            ..Default::default()
        };
        assert_eq!(
            account_key("codex", Some(&anonymous)).as_deref(),
            Some("codex:ChatGPT Plus")
        );
        assert_eq!(account_key("codex", None), None);
    }

    #[test]
    fn the_key_tells_one_emails_organizations_apart() {
        let personal = AgentAccount {
            label: "Claude Max".into(),
            email: Some("me@example.com".into()),
            ..Default::default()
        };
        let work = AgentAccount {
            organization: Some(" Acme ".into()),
            ..personal.clone()
        };
        assert_eq!(
            account_key("claude", Some(&work)).as_deref(),
            Some("claude:me@example.com|acme")
        );
        assert_ne!(
            account_key("claude", Some(&work)),
            account_key("claude", Some(&personal))
        );
        let mut at_work = report("Claude Team", Some("me@example.com"), Some(70.0));
        at_work.account.as_mut().unwrap().organization = Some("Acme".into());
        let rows = [
            row("s2", "hat-b", "dev-box", "claude", at_work, "2"),
            row(
                "s1",
                "hat-a",
                "dev-box",
                "claude",
                report("Claude Max", Some("me@example.com"), Some(20.0)),
                "1",
            ),
        ];
        let usage = compose(&rows, &[], &[], &[], "now".into());
        let ids: Vec<&str> = usage.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["claude:me@example.com|acme", "claude:me@example.com"]);
        assert_eq!(usage.accounts[0].hats[0].hat_id, "hat-b");
        assert_eq!(usage.accounts[1].hats[0].hat_id, "hat-a");
    }

    /// A row stored before the organization was part of the key (or under
    /// any older key) is served under the key as made now.
    #[test]
    fn a_stored_row_is_served_under_the_key_as_made_now() {
        use hennery_proto::frames::SessionBody;
        let store = crate::store::Store::open_in_memory().unwrap();
        store.create_session("s1", "h1", "fake", "/tmp", "hat-1", None).unwrap();
        store
            .ingest("s1", 1, &SessionBody::session_started("r0", "a1"))
            .unwrap();
        let mut at_work = report("Claude Team", Some("me@example.com"), Some(70.0));
        at_work.account.as_mut().unwrap().organization = Some("Acme".into());
        at_work.observed_at = "2026-12-22T10:00:00Z".into();
        store
            .ingest("s1", 2, &SessionBody::QuotaStatus { report: at_work })
            .unwrap();
        store
            .conn()
            .execute(
                "UPDATE quota_reports SET account_key = 'fake:me@example.com' WHERE session_id = 's1'",
                [],
            )
            .unwrap();
        let rows = store.quota_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].account_key.as_deref(), Some("fake:me@example.com|acme"));
    }

    #[test]
    fn a_meter_past_its_reset_neither_ranks_the_card_nor_counts_as_full() {
        let now = OffsetDateTime::parse("2026-12-22T15:00:00Z", &Rfc3339).ok();
        let mut stale = report("Stale", Some("s@x"), Some(100.0));
        stale.pools[0].meters[0].status = Some("exceeded".into());
        stale.pools[0].meters[0].resets_at = Some("2026-12-22T14:00:00+01:00".into());
        assert!(renewed(&stale.pools[0].meters[0], now));
        assert!(!renewed(&stale.pools[0].meters[0], None));
        assert_eq!(fullest(&stale.pools, now), None);
        let mut soon = report("Soon", Some("n@x"), Some(100.0));
        soon.pools[0].meters[0].resets_at = Some("2026-12-22T15:00:01Z".into());
        assert!(!renewed(&soon.pools[0].meters[0], now));
        let mut odd = report("Odd", None, Some(5.0));
        odd.pools[0].meters[0].resets_at = Some("yesterday".into());
        assert!(!renewed(&odd.pools[0].meters[0], now));
        let rows = [
            row("s1", "h", "x", "claude", stale, "2026-12-22T14:30:00Z"),
            row(
                "s2",
                "h",
                "y",
                "claude",
                report("Half", Some("h@x"), Some(50.0)),
                "2026-12-22T14:20:00Z",
            ),
        ];
        let usage = compose(&rows, &[], &[], &[], "2026-12-22T15:00:00Z".into());
        let labels: Vec<&str> = usage.accounts.iter().map(|a| a.account.label.as_str()).collect();
        assert_eq!(labels, ["Half", "Stale"]);
    }

    #[test]
    fn cards_join_sessions_of_one_account_and_sort_the_fullest_first() {
        // Newest first, as the store lists them.
        let rows = [
            row(
                "s4",
                "hat-b",
                "studio",
                "codex",
                report("ChatGPT Plus", None, Some(12.0)),
                "2026-12-22T10:04:00Z",
            ),
            row(
                "s3",
                "hat-a",
                "dev-box",
                "claude",
                report("Claude Max", Some("me@example.com"), Some(62.0)),
                "2026-12-22T10:03:00Z",
            ),
            row(
                "s2",
                "hat-b",
                "dev-box",
                "claude",
                report("Claude Max", Some("ME@example.com"), Some(40.0)),
                "2026-12-22T10:02:00Z",
            ),
            // An older session of hat-a on dev-box with Claude: superseded.
            row(
                "s1",
                "hat-a",
                "dev-box",
                "claude",
                report("Claude Team", Some("work@example.com"), Some(99.0)),
                "2026-12-22T10:01:00Z",
            ),
            // A report with no account: the hat's row says so.
            row(
                "s0",
                "hat-c",
                "studio",
                "claude",
                QuotaReport {
                    observed_at: "t".into(),
                    ..Default::default()
                },
                "2026-12-22T10:00:00Z",
            ),
        ];
        let usage = compose(&rows, &[], &[], &[], "now".into());
        let ids: Vec<&str> = usage.accounts.iter().map(|a| a.id.as_str()).collect();
        // Claude Team's 99% is the fullest, even though no hat uses it now.
        assert_eq!(
            ids,
            ["claude:work@example.com", "claude:me@example.com", "codex:ChatGPT Plus"]
        );
        let max = &usage.accounts[1];
        assert_eq!(
            max.pools[0].meters[0].used_percent,
            Some(62.0),
            "the newest row's pools"
        );
        assert_eq!(max.reported_at, "2026-12-22T10:03:00Z");
        let hats: Vec<(&str, Vec<&str>)> = max
            .hats
            .iter()
            .map(|h| (h.hat_id.as_str(), h.host_ids.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(hats, [("hat-a", vec!["dev-box"]), ("hat-b", vec!["dev-box"])]);
        assert!(usage.accounts[0].hats.is_empty());
        let table: Vec<(&str, &str, &str, Option<&str>)> = usage
            .hats
            .iter()
            .map(|h| {
                (
                    h.hat_id.as_str(),
                    h.host_id.as_str(),
                    h.agent.as_str(),
                    h.account_id.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            table,
            [
                ("hat-a", "dev-box", "claude", Some("claude:me@example.com")),
                ("hat-b", "dev-box", "claude", Some("claude:me@example.com")),
                ("hat-b", "studio", "codex", Some("codex:ChatGPT Plus")),
                ("hat-c", "studio", "claude", None),
            ]
        );
        assert_eq!(usage.generated_at, "now");
    }

    fn host_row(host: &str, agent: &str, report: QuotaReport, at: &str) -> HostQuotaRow {
        HostQuotaRow {
            host_id: host.into(),
            agent: agent.into(),
            account_key: account_key(agent, report.account.as_ref()),
            report,
            reported_at: at.into(),
        }
    }

    /// A host's reading outside a session stands for every hat and has no
    /// session; against a session's row of the same hat, host and agent
    /// the newer wins, whatever its source.
    #[test]
    fn a_hosts_reading_stands_for_every_hat_and_the_newer_source_wins() {
        let hats = ["hat-a".to_string(), "hat-b".to_string()];
        let rows = [
            // Newer than the host's reading of Claude on dev-box: it wins for hat-a.
            row(
                "s2",
                "hat-a",
                "dev-box",
                "claude",
                report("Claude Max", Some("me@example.com"), Some(62.0)),
                "2026-12-25T10:05:00.000Z",
            ),
            // Older than the host's reading of Codex on dev-box: superseded.
            row(
                "s1",
                "hat-b",
                "dev-box",
                "codex",
                report("ChatGPT Plus", None, Some(90.0)),
                "2026-12-25T10:01:00.000Z",
            ),
        ];
        let host_rows = [
            host_row(
                "dev-box",
                "claude",
                report("Claude Max", Some("me@example.com"), Some(40.0)),
                "2026-12-25T10:03:00.000Z",
            ),
            host_row(
                "dev-box",
                "codex",
                report("ChatGPT Plus", None, Some(12.0)),
                "2026-12-25T10:04:00.000Z",
            ),
            // Nobody is signed in to Grok on studio: a reading with no account.
            host_row(
                "studio",
                "grok",
                QuotaReport {
                    observed_at: "t".into(),
                    ..Default::default()
                },
                "2026-12-25T10:02:00.000Z",
            ),
        ];
        let usage = compose(&rows, &host_rows, &hats, &[], "now".into());
        type Row<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, Option<&'a str>, &'a str);
        let table: Vec<Row> = usage
            .hats
            .iter()
            .map(|h| {
                (
                    h.hat_id.as_str(),
                    h.host_id.as_str(),
                    h.agent.as_str(),
                    h.account_id.as_deref(),
                    h.session_id.as_deref(),
                    h.observed_at.as_deref().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            table,
            [
                (
                    "hat-a",
                    "dev-box",
                    "claude",
                    Some("claude:me@example.com"),
                    Some("s2"),
                    "2026-12-25T10:05:00.000Z"
                ),
                (
                    "hat-a",
                    "dev-box",
                    "codex",
                    Some("codex:ChatGPT Plus"),
                    None,
                    "2026-12-25T10:04:00.000Z"
                ),
                ("hat-a", "studio", "grok", None, None, "2026-12-25T10:02:00.000Z"),
                (
                    "hat-b",
                    "dev-box",
                    "claude",
                    Some("claude:me@example.com"),
                    None,
                    "2026-12-25T10:03:00.000Z"
                ),
                (
                    "hat-b",
                    "dev-box",
                    "codex",
                    Some("codex:ChatGPT Plus"),
                    None,
                    "2026-12-25T10:04:00.000Z"
                ),
                ("hat-b", "studio", "grok", None, None, "2026-12-25T10:02:00.000Z"),
            ]
        );
        // Each card is the newest reading of its account, from either source.
        let cards: Vec<(&str, Option<f64>, &str)> = usage
            .accounts
            .iter()
            .map(|a| (a.id.as_str(), a.pools[0].meters[0].used_percent, a.reported_at.as_str()))
            .collect();
        assert_eq!(
            cards,
            [
                ("claude:me@example.com", Some(62.0), "2026-12-25T10:05:00.000Z"),
                ("codex:ChatGPT Plus", Some(12.0), "2026-12-25T10:04:00.000Z"),
            ]
        );
        let hats_of: Vec<Vec<&str>> = usage
            .accounts
            .iter()
            .map(|a| a.hats.iter().map(|h| h.hat_id.as_str()).collect())
            .collect();
        assert_eq!(hats_of, [vec!["hat-a", "hat-b"], vec!["hat-a", "hat-b"]]);
        // Without hats a host's reading still makes its card.
        let alone = compose(&[], &host_rows[..1], &[], &[], "now".into());
        assert_eq!(alone.accounts.len(), 1);
        assert!(alone.hats.is_empty());
    }

    fn host(id: &str, revoked: bool) -> HostRecord {
        HostRecord {
            id: id.into(),
            name: id.into(),
            platform: "test".into(),
            host_version: "test".into(),
            capabilities: Default::default(),
            default_hat_id: "hat-a".into(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: revoked.then_some(1),
            workspace_roots: Vec::new(),
            mcp_isolation: None,
        }
    }

    /// A login is the host's: every hat that can run there uses it, and no
    /// other, whichever hat's session read it.
    #[test]
    fn an_account_is_on_its_hosts_with_the_hats_each_can_run() {
        let me = || report("Claude Max", Some("me@example.com"), Some(62.0));
        let nobody = || QuotaReport {
            observed_at: "t".into(),
            ..Default::default()
        };
        let rows = [
            // hat-c has no way to a new session on dev-box any more.
            row("s3", "hat-c", "dev-box", "claude", me(), "5"),
            // The adapter had not answered who is signed in yet.
            row("s2", "hat-a", "studio", "claude", nobody(), "4"),
            // The login before the current one.
            row(
                "s1",
                "hat-b",
                "dev-box",
                "claude",
                report("Claude Team", Some("w@x"), Some(9.0)),
                "1",
            ),
            row("s0", "hat-a", "gone", "claude", me(), "1"),
        ];
        let host_rows = [
            host_row("studio", "claude", me(), "3"),
            host_row("studio", "codex", nobody(), "3"),
        ];
        let hosts = [
            host("dev-box", false),
            host("studio", false),
            host("new", false),
            host("gone", true),
        ];
        let hats_on = BTreeMap::from([
            ("dev-box".to_string(), vec!["hat-a".to_string(), "hat-b".to_string()]),
            ("studio".to_string(), vec!["hat-a".to_string()]),
            ("new".to_string(), vec!["hat-a".to_string()]),
        ]);
        let mut usage = compose(&rows, &host_rows, &[], &hosts, "now".into());
        place_by_host(&mut usage, &rows, &host_rows, &hosts, &hats_on);
        let max = Some("claude:me@example.com");
        type Seen<'a> = (&'a str, Vec<&'a str>, Vec<(&'a str, Option<&'a str>)>);
        let seen: Vec<Seen> = usage
            .hosts
            .iter()
            .map(|h| {
                (
                    h.host_id.as_str(),
                    h.hat_ids.iter().map(String::as_str).collect(),
                    h.agents
                        .iter()
                        .map(|a| (a.agent.as_str(), a.account_id.as_deref()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("dev-box", vec!["hat-a", "hat-b"], vec![("claude", max)]),
                ("studio", vec!["hat-a"], vec![("claude", max), ("codex", None)]),
                ("new", vec!["hat-a"], vec![]),
            ]
        );
        let card = |id: &str| usage.accounts.iter().find(|a| a.id == id).unwrap();
        let hats: Vec<(&str, Vec<&str>)> = card("claude:me@example.com")
            .hats
            .iter()
            .map(|h| (h.hat_id.as_str(), h.host_ids.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(hats, [("hat-a", vec!["dev-box", "studio"]), ("hat-b", vec!["dev-box"])]);
        assert!(card("claude:w@x").hats.is_empty(), "signed out everywhere");
    }

    #[test]
    fn an_exceeded_meter_without_a_percentage_counts_as_full() {
        let mut exceeded = report("A", None, None);
        exceeded.pools[0].meters[0].status = Some("exceeded".into());
        assert_eq!(fullest(&exceeded.pools, None), Some(100.0));
        assert_eq!(fullest(&report("A", None, None).pools, None), None);
        let rows = [
            row("s1", "h", "x", "claude", report("Low", Some("a@x"), Some(10.0)), "2"),
            row("s2", "h", "y", "claude", exceeded, "1"),
        ];
        let usage = compose(&rows, &[], &[], &[], "now".into());
        assert_eq!(usage.accounts[0].account.label, "A");
    }

    /// The cases the web's `fullest` is tested against too
    /// (`web/src/lib/accountUsage.test.ts`), in codex-acp 2.18.0's shape:
    /// a balance (what is left to spend, by its shape) is not a limit.
    #[test]
    fn the_fullest_reading_agrees_with_the_web_on_codex_shaped_pools() {
        #[derive(serde::Deserialize)]
        struct Case {
            name: String,
            pools: Vec<QuotaPool>,
            fullest: Option<f64>,
        }
        #[derive(serde::Deserialize)]
        struct Cases {
            cases: Vec<Case>,
        }
        let cases: Cases = serde_json::from_str(include_str!("../tests/fixtures/quota_cases.json")).unwrap();
        assert!(cases.cases.len() >= 10);
        for case in cases.cases {
            assert_eq!(fullest(&case.pools, None), case.fullest, "{}", case.name);
        }
    }

    /// A report of 2026-12-25: Codex at 4% of the week with no bought
    /// credits was ordered first, as if full.
    #[test]
    fn a_balance_is_not_a_limit_and_does_not_order_the_cards() {
        let codex = QuotaReport {
            account: Some(AgentAccount {
                label: "ChatGPT Plus".into(),
                ..Default::default()
            }),
            pools: vec![
                QuotaPool {
                    pool_id: "codex".into(),
                    meters: vec![QuotaMeter {
                        meter_id: "primary".into(),
                        label: Some("Weekly limit".into()),
                        used_percent: Some(4.0),
                        window: Some("P7D".into()),
                        resets_at: Some("2026-12-29T12:00:00Z".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                QuotaPool {
                    pool_id: "credits".into(),
                    label: Some("Credits".into()),
                    state: Some("exhausted".into()),
                    meters: vec![QuotaMeter {
                        meter_id: "balance".into(),
                        unit: Some("credits".into()),
                        remaining: Some(0.0),
                        status: Some("exceeded".into()),
                        ..Default::default()
                    }],
                },
            ],
            observed_at: "t".into(),
        };
        assert_eq!(fullest(&codex.pools, None), Some(4.0));
        let rows = [
            row(
                "s1",
                "h",
                "x",
                "claude",
                report("Claude Max", Some("a@x"), Some(10.0)),
                "2",
            ),
            row("s2", "h", "y", "codex", codex, "1"),
        ];
        let usage = compose(&rows, &[], &[], &[], "now".into());
        let labels: Vec<&str> = usage.accounts.iter().map(|a| a.account.label.as_str()).collect();
        assert_eq!(labels, ["Claude Max", "ChatGPT Plus"]);
    }
}
