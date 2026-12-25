//! What a host last said of an agent's limits when asked outside a session
//! (usage on demand, plan 2026-12-25): the `quota_read` reply, kept apart
//! from `quota_reports`, which is keyed by session. One row per host and
//! agent; the newer reading wins whatever its source (`account_usage`).
//! A schema component of its own (`COMPONENT`,
//! `hennery_kernel::db::migrate_component`), like `host_agents`: a binary
//! from before it opens the database as ever and leaves the table be.

use crate::store::Store;
use anyhow::Result;
use hennery_proto::usage::QuotaReport;
use rusqlite::{Connection, params};

/// The schema component (`schema_versions.component`).
pub const COMPONENT: &str = "host_quota";

/// Its migrations: one row per host and agent, the report as JSON, the
/// account key as `account_usage::account_key` made it, and the time the
/// collector took the reading as `store::now` stamps it.
pub const MIGRATIONS: &[&str] = &["
    CREATE TABLE host_quota_reports (
        owner_id TEXT NOT NULL,
        host_id TEXT NOT NULL,
        agent TEXT NOT NULL,
        account_key TEXT,
        report TEXT NOT NULL,
        reported_at TEXT NOT NULL,
        PRIMARY KEY (owner_id, host_id, agent));
    "];

/// A host's latest reading of one agent, outside any session.
#[derive(Debug, Clone, PartialEq)]
pub struct HostQuotaRow {
    pub host_id: String,
    pub agent: String,
    /// `account_key(agent, report.account)`, as made now.
    pub account_key: Option<String>,
    pub report: QuotaReport,
    /// When the collector took it (`store::now`).
    pub reported_at: String,
}

impl Store {
    /// The component's migrations, at `open`.
    pub(crate) fn migrate_host_quota(conn: &mut Connection) -> Result<()> {
        hennery_kernel::db::migrate_component(conn, COMPONENT, MIGRATIONS)
    }

    /// Keep `host_id`'s latest reading of `agent`, replacing the one before.
    pub fn record_host_quota(&self, host_id: &str, agent: &str, report: &QuotaReport, reported_at: &str) -> Result<()> {
        let key = crate::account_usage::account_key(agent, report.account.as_ref());
        self.conn().execute(
            "INSERT INTO host_quota_reports(owner_id, host_id, agent, account_key, report, reported_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(owner_id, host_id, agent) DO UPDATE SET account_key = excluded.account_key,
                 report = excluded.report, reported_at = excluded.reported_at",
            params![
                self.owner_id(),
                host_id,
                agent,
                key,
                serde_json::to_string(report)?,
                reported_at
            ],
        )?;
        Ok(())
    }

    /// Every host's latest reading of each agent, newest first.
    pub fn host_quota_rows(&self) -> Result<Vec<HostQuotaRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT host_id, agent, report, reported_at FROM host_quota_reports
             WHERE owner_id = ?1 ORDER BY reported_at DESC, host_id, agent",
        )?;
        let rows = stmt.query_map([self.owner_id()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (host_id, agent, report, reported_at) = row?;
            let Ok(report) = serde_json::from_str::<QuotaReport>(&report) else {
                continue;
            };
            // The key as it is made now, as `quota_rows` does.
            let account_key = crate::account_usage::account_key(&agent, report.account.as_ref());
            out.push(HostQuotaRow {
                host_id,
                agent,
                account_key,
                report,
                reported_at,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_proto::usage::{AgentAccount, QuotaMeter, QuotaPool};

    fn report(email: &str, percent: f64) -> QuotaReport {
        QuotaReport {
            account: Some(AgentAccount {
                label: "Claude Max".into(),
                email: Some(email.into()),
                ..Default::default()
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
            observed_at: "2026-12-25T10:00:00Z".into(),
        }
    }

    #[test]
    fn a_hosts_reading_is_kept_per_agent_and_replaced_beside_the_stores_own_version() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.host_quota_rows().unwrap().is_empty());
        store
            .record_host_quota(
                "h1",
                "claude",
                &report("Me@example.com", 20.0),
                "2026-12-25T10:00:00.000Z",
            )
            .unwrap();
        store
            .record_host_quota(
                "h1",
                "codex",
                &report("me@example.com", 50.0),
                "2026-12-25T10:00:01.000Z",
            )
            .unwrap();
        let rows = store.host_quota_rows().unwrap();
        assert_eq!(rows.len(), 2, "one row per host and agent");
        assert_eq!(rows[0].agent, "codex", "newest first");
        assert_eq!(rows[1].account_key.as_deref(), Some("claude:me@example.com"));
        // The next reading of the same agent replaces the one before.
        store
            .record_host_quota(
                "h1",
                "claude",
                &report("me@example.com", 70.0),
                "2026-12-25T10:00:02.000Z",
            )
            .unwrap();
        let rows = store.host_quota_rows().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].agent, "claude");
        assert_eq!(rows[0].report.pools[0].meters[0].used_percent, Some(70.0));
        // A reading that names no account (nobody signed in) is kept as such.
        let signed_out = QuotaReport {
            observed_at: "2026-12-25T10:00:03Z".into(),
            ..Default::default()
        };
        store
            .record_host_quota("h2", "grok", &signed_out, "2026-12-25T10:00:03.000Z")
            .unwrap();
        let rows = store.host_quota_rows().unwrap();
        assert_eq!(rows[0].host_id, "h2");
        assert_eq!(rows[0].account_key, None);
        assert!(rows[0].report.account.is_none());
        // The component keeps its own version row; the store's is untouched.
        let conn = store.conn();
        let version: i64 = conn
            .query_row(
                "SELECT version FROM schema_versions WHERE component = ?1",
                [COMPONENT],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version as usize, MIGRATIONS.len());
        let user_version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(user_version as usize, crate::store::MIGRATIONS.len());
    }
}
