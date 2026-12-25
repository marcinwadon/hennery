//! Bounded, normalized runtime observations. These are not billing receipts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub enum CacheRetention {
    #[default]
    #[serde(rename = "inherit")]
    Inherit,
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

impl CacheRetention {
    pub fn is_inherit(&self) -> bool {
        *self == Self::Inherit
    }
    pub fn env_value(self) -> Option<&'static str> {
        match self {
            Self::Inherit => None,
            Self::FiveMinutes => Some("5m"),
            Self::OneHour => Some("1h"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct TokenUsage {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub total_tokens: u64,
    #[ts(type = "number | null")]
    pub cache_read_tokens: Option<u64>,
    #[ts(type = "number | null")]
    pub cache_write_tokens: Option<u64>,
}

impl TokenUsage {
    pub const MAX: u64 = 9_007_199_254_740_991;
    pub fn valid(&self) -> bool {
        let parts = [
            self.input_tokens,
            self.output_tokens,
            self.cache_read_tokens.unwrap_or(0),
            self.cache_write_tokens.unwrap_or(0),
        ];
        self.total_tokens <= Self::MAX
            && parts
                .into_iter()
                .try_fold(0u64, u64::checked_add)
                .is_some_and(|n| n <= self.total_tokens)
    }
    /// Unknown cache categories stay unknown across aggregation.
    pub fn add(&mut self, other: &Self) -> bool {
        let exact = self
            .total_tokens
            .checked_add(other.total_tokens)
            .is_some_and(|n| n <= Self::MAX);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens).min(Self::MAX);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens).min(Self::MAX);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens).min(Self::MAX);
        self.cache_read_tokens = self
            .cache_read_tokens
            .zip(other.cache_read_tokens)
            .map(|(a, b)| a.saturating_add(b).min(Self::MAX));
        self.cache_write_tokens = self
            .cache_write_tokens
            .zip(other.cache_write_tokens)
            .map(|(a, b)| a.saturating_add(b).min(Self::MAX));
        exact
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ModelUsage {
    pub model: String,
    pub tokens: TokenUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct TurnUsage {
    /// Adapter profile, not an asserted billing identity.
    pub source: String,
    pub tokens: TokenUsage,
    pub models: Vec<ModelUsage>,
}
impl TurnUsage {
    pub fn valid(&self) -> bool {
        matches!(self.source.as_str(), "claude" | "codex" | "acp")
            && self.tokens.valid()
            && self.models.len() <= 32
            && self
                .models
                .iter()
                .all(|m| !m.model.is_empty() && m.model.len() <= 128 && m.tokens.valid())
            && self
                .models
                .iter()
                .map(|m| &m.model)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.models.len()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ContextUsage {
    #[ts(type = "number")]
    pub used: u64,
    #[ts(type = "number")]
    pub size: u64,
    pub observed_at: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ReportedCost {
    pub amount: f64,
    pub currency: String,
    pub observed_at: String,
    /// A runtime's cumulative reading; whole-session coverage is not promised.
    pub partial: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct UsageTurn {
    pub turn_id: String,
    pub outcome: String,
    pub observed_at: String,
    pub usage: Option<TurnUsage>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct UsageTotals {
    pub tokens: Option<TokenUsage>,
    pub models: Vec<ModelUsage>,
    #[ts(type = "number")]
    pub turns: u64,
    #[ts(type = "number")]
    pub reported_turns: u64,
    pub since: Option<String>,
    pub cost: Option<ReportedCost>,
    pub partial: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct FamilyUsage {
    pub totals: UsageTotals,
    pub sessions: usize,
    pub reporting_sessions: usize,
    pub cost_reporting_sessions: usize,
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct RetentionState {
    pub supported: bool,
    pub requested: CacheRetention,
    pub attached_request: Option<CacheRetention>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SessionUsage {
    pub session_id: String,
    pub source: String,
    pub context: Option<ContextUsage>,
    pub last_turn: Option<UsageTurn>,
    pub session: UsageTotals,
    pub family: FamilyUsage,
    pub retention: RetentionState,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct SetCacheRetention {
    pub requested: CacheRetention,
}

/// The longest label, id, unit or time a quota report keeps.
pub const QUOTA_TEXT_MAX_BYTES: usize = 256;
/// The most pools a report keeps, and the most meters a pool keeps.
pub const QUOTA_MAX_POOLS: usize = 16;

/// The account an adapter's traffic bills, from the agent's `auth/status`
/// (ACP unstable; redesign 2026-12 §8). The host sends what the adapter
/// said; nothing here is verified by the collector beyond its shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct AgentAccount {
    /// The adapter's own name for the account, e.g. "Claude Max" or
    /// "ChatGPT Plus".
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub organization: Option<String>,
    /// The raw plan name when the adapter gives one (`max`, `team`, `plus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub plan: Option<String>,
}

/// One window or balance of a quota pool (ACP unstable `QuotaMeter`).
/// Numbers are the adapter's; `used_percent` is a whole or tenth percent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct QuotaMeter {
    pub meter_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | undefined", optional)]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | undefined", optional)]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | undefined", optional)]
    pub limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | undefined", optional)]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub unit: Option<String>,
    /// An ISO 8601 duration, e.g. `PT5H` or `P7D`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub window: Option<String>,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub resets_at: Option<String>,
    /// `ok`, `warning`, `exceeded`, or a word this version does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub status: Option<String>,
}

/// A limit the account shares across its sessions (ACP unstable
/// `QuotaPool`): a plan's windows, a model's weekly window, credits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct QuotaPool {
    pub pool_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub label: Option<String>,
    /// `available`, `exhausted`, `unavailable`, or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub state: Option<String>,
    #[serde(default)]
    pub meters: Vec<QuotaMeter>,
}

/// What a session's adapter last said about its account and its limits
/// (redesign 2026-12 §8, §11.8): the whole snapshot each time, so the
/// collector keeps the latest per session and nothing is merged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct QuotaReport {
    /// Absent while the adapter has not answered `auth/status`, or is not
    /// signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "AgentAccount | undefined", optional)]
    pub account: Option<AgentAccount>,
    /// Empty until the adapter has read a limit; a Claude adapter has none
    /// before its first turn.
    #[serde(default)]
    pub pools: Vec<QuotaPool>,
    /// When the host took this snapshot, RFC 3339.
    pub observed_at: String,
}

fn text_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= QUOTA_TEXT_MAX_BYTES && !text.chars().any(char::is_control)
}
fn opt_text_ok(text: Option<&String>) -> bool {
    text.is_none_or(|t| text_ok(t))
}
fn number_ok(n: Option<f64>) -> bool {
    n.is_none_or(|n| n.is_finite() && n >= 0.0)
}

impl AgentAccount {
    pub fn valid(&self) -> bool {
        text_ok(&self.label)
            && opt_text_ok(self.email.as_ref())
            && opt_text_ok(self.organization.as_ref())
            && opt_text_ok(self.plan.as_ref())
    }
}
impl QuotaMeter {
    pub fn valid(&self) -> bool {
        text_ok(&self.meter_id)
            && opt_text_ok(self.label.as_ref())
            && opt_text_ok(self.unit.as_ref())
            && opt_text_ok(self.window.as_ref())
            && opt_text_ok(self.resets_at.as_ref())
            && opt_text_ok(self.status.as_ref())
            && number_ok(self.used_percent)
            && number_ok(self.used)
            && number_ok(self.limit)
            && number_ok(self.remaining)
    }
}
impl QuotaPool {
    pub fn valid(&self) -> bool {
        text_ok(&self.pool_id)
            && opt_text_ok(self.label.as_ref())
            && opt_text_ok(self.state.as_ref())
            && self.meters.len() <= QUOTA_MAX_POOLS
            && self.meters.iter().all(QuotaMeter::valid)
            && self
                .meters
                .iter()
                .map(|m| &m.meter_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.meters.len()
    }
}
impl QuotaReport {
    /// Bounded and well-formed: the collector stores a report that is, and
    /// drops one that is not.
    pub fn valid(&self) -> bool {
        self.account.as_ref().is_none_or(AgentAccount::valid)
            && text_ok(&self.observed_at)
            && self.pools.len() <= QUOTA_MAX_POOLS
            && self.pools.iter().all(QuotaPool::valid)
            && self
                .pools
                .iter()
                .map(|p| &p.pool_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.pools.len()
    }
}

/// A hat that uses an account, on which hosts (redesign 2026-12 §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct AccountHat {
    pub hat_id: String,
    pub host_ids: Vec<String>,
}

/// One account of one agent, as `GET /api/usage/accounts` lists it: the
/// latest report of the sessions that bill it, and the hats that use it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct AccountUsage {
    /// `<agent>:<key>`; the key is the lowercased email, else the label.
    pub id: String,
    /// The adapter profile: `claude`, `codex`.
    pub agent: String,
    pub account: AgentAccount,
    pub pools: Vec<QuotaPool>,
    /// When the latest report was taken, RFC 3339.
    pub reported_at: String,
    pub hats: Vec<AccountHat>,
}

/// Which account a hat's sessions of one agent use on one host (redesign
/// 2026-12 §8): the newer of the host's own reading (usage on demand) and
/// the latest session of that hat, host and agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct HatAccount {
    pub hat_id: String,
    pub host_id: String,
    pub agent: String,
    /// An `AccountUsage.id`; absent when the reading named no account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub account_id: Option<String>,
    /// The session whose report this is; absent for the host's own reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub session_id: Option<String>,
    /// When it was reported, RFC 3339; absent when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub observed_at: Option<String>,
}

/// How one host's reading of one agent went (`POST
/// /api/usage/accounts/refresh`, usage on demand).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum QuotaReadOutcome {
    /// A new reading was stored.
    Read,
    /// Not read: the last reading is younger than asked, or than the
    /// minimum interval between reads.
    Fresh,
    /// The adapter reports no limits; nothing to read, nothing to show.
    Unsupported,
    /// The read failed (`code`); the last reading, if any, stands.
    Failed,
}

/// One host's reading of one agent, as a refresh answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct QuotaRead {
    pub host_id: String,
    pub agent: String,
    pub outcome: QuotaReadOutcome,
    /// Why it failed: `timeout`, `host_offline`, `busy`, `empty`,
    /// `adapter_failed`, `unknown_agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | undefined", optional)]
    pub code: Option<String>,
}

/// `POST /api/usage/accounts/refresh`: read every host's agents whose
/// newest reading is older than `max_age_secs`; every one when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct RefreshUsageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | undefined", optional)]
    pub max_age_secs: Option<u64>,
}

/// `GET /api/usage/accounts` and `POST /api/usage/accounts/refresh`
/// (redesign 2026-12 §11.8; usage on demand).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct UsageAccounts {
    pub accounts: Vec<AccountUsage>,
    pub hats: Vec<HatAccount>,
    /// Hosts whose version reports no account limits (no `unstable_quota`
    /// capability), by id.
    pub hosts_without_quota: Vec<String>,
    pub generated_at: String,
    /// What a refresh read, host by host and agent by agent; empty for a
    /// plain read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(type = "QuotaRead[] | undefined", optional)]
    pub reads: Vec<QuotaRead>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregation_preserves_unknown_categories_and_marks_wire_limit_overflow() {
        let mut total = TokenUsage {
            input_tokens: TokenUsage::MAX,
            total_tokens: TokenUsage::MAX,
            cache_read_tokens: Some(0),
            cache_write_tokens: Some(0),
            ..Default::default()
        };
        let next = TokenUsage {
            input_tokens: 1,
            total_tokens: 1,
            cache_read_tokens: None,
            cache_write_tokens: Some(0),
            ..Default::default()
        };
        assert!(!total.add(&next));
        assert_eq!(total.total_tokens, TokenUsage::MAX);
        assert_eq!(total.cache_read_tokens, None);
        assert_eq!(total.cache_write_tokens, Some(0));
    }

    #[test]
    fn inconsistent_counts_and_duplicate_model_rows_are_rejected() {
        let tokens = TokenUsage {
            input_tokens: 10,
            total_tokens: 9,
            ..Default::default()
        };
        assert!(!tokens.valid());
        let row = ModelUsage {
            model: "model".into(),
            tokens: TokenUsage::default(),
        };
        let report = TurnUsage {
            source: "claude".into(),
            tokens: TokenUsage::default(),
            models: vec![row.clone(), row],
        };
        assert!(!report.valid());
    }

    #[test]
    fn a_quota_report_is_bounded_and_its_ids_are_distinct() {
        let meter = QuotaMeter {
            meter_id: "five_hour".into(),
            used_percent: Some(62.5),
            ..Default::default()
        };
        let pool = QuotaPool {
            pool_id: "plan".into(),
            meters: vec![meter.clone()],
            ..Default::default()
        };
        let report = QuotaReport {
            account: Some(AgentAccount {
                label: "Claude Max".into(),
                ..Default::default()
            }),
            pools: vec![pool.clone()],
            observed_at: "2026-12-22T10:00:00Z".into(),
        };
        assert!(report.valid());
        let twice = QuotaReport {
            pools: vec![pool.clone(), pool.clone()],
            ..report.clone()
        };
        assert!(!twice.valid());
        let nan = QuotaReport {
            pools: vec![QuotaPool {
                meters: vec![QuotaMeter {
                    used_percent: Some(f64::NAN),
                    ..meter.clone()
                }],
                ..pool.clone()
            }],
            ..report.clone()
        };
        assert!(!nan.valid());
        let long = QuotaReport {
            account: Some(AgentAccount {
                label: "x".repeat(QUOTA_TEXT_MAX_BYTES + 1),
                ..Default::default()
            }),
            ..report.clone()
        };
        assert!(!long.valid());
        let many = QuotaReport {
            pools: (0..=QUOTA_MAX_POOLS)
                .map(|i| QuotaPool {
                    pool_id: format!("p{i}"),
                    ..Default::default()
                })
                .collect(),
            ..report
        };
        assert!(!many.valid());
    }
}
