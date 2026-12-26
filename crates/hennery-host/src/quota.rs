//! The account and its limits, from the adapters' unstable ACP `quota/status`
//! and `auth/status` (redesign 2026-12 §8, §11.8). The wire is camelCase and
//! unbounded; what leaves here is the snake_case, bounded `QuotaReport` the
//! collector stores. Nothing is verified beyond its shape: the account is
//! what the adapter said it is.
use hennery_proto::usage::{AgentAccount, QUOTA_MAX_POOLS, QUOTA_TEXT_MAX_BYTES, QuotaMeter, QuotaPool, QuotaReport};
use serde_json::Value;

/// A text the adapter sent, cut to the report's bound and freed of control
/// characters; `None` when empty.
fn text(value: Option<&Value>) -> Option<String> {
    let text: String = value?.as_str()?.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut cut = String::new();
    for c in text.chars() {
        if cut.len() + c.len_utf8() > QUOTA_TEXT_MAX_BYTES {
            break;
        }
        cut.push(c);
    }
    Some(cut)
}

fn number(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn meter(value: &Value) -> Option<QuotaMeter> {
    Some(QuotaMeter {
        meter_id: text(value.get("meterId"))?,
        label: text(value.get("label")),
        used_percent: number(value.get("usedPercent")),
        used: number(value.get("used")),
        limit: number(value.get("limit")),
        remaining: number(value.get("remaining")),
        unit: text(value.get("unit")),
        window: text(value.get("window")),
        resets_at: text(value.get("resetsAt")),
        status: text(value.get("status")),
    })
}

fn pool(value: &Value) -> Option<QuotaPool> {
    let mut meters: Vec<QuotaMeter> = value
        .get("meters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(meter)
        .take(QUOTA_MAX_POOLS)
        .collect();
    distinct(&mut meters, |m| m.meter_id.clone());
    Some(QuotaPool {
        pool_id: text(value.get("poolId"))?,
        label: text(value.get("label")),
        state: text(value.get("state")),
        meters,
    })
}

fn distinct<T>(rows: &mut Vec<T>, key: impl Fn(&T) -> String) {
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|row| seen.insert(key(row)));
}

/// The pools of a `quota/status` answer or a `quota/status_update`
/// (`{pools: QuotaPool[]}`); `None` when the shape is not that.
pub fn pools(value: &Value) -> Option<Vec<QuotaPool>> {
    let mut pools: Vec<QuotaPool> = value
        .get("pools")?
        .as_array()?
        .iter()
        .filter_map(pool)
        .take(QUOTA_MAX_POOLS)
        .collect();
    distinct(&mut pools, |p| p.pool_id.clone());
    Some(pools)
}

/// The account of an `auth/status` answer or an `auth/status_update`
/// (`{state, accounts: [{label, email?, organization?, active?, _meta?}]}`):
/// the active account, else the first. `Some(None)` is an answer that
/// says nobody is signed in; `None` is not an answer: a shape that is
/// not the method's, or the state `unknown`, which codex-acp gives
/// before it has looked (its `auth/status_update` follows with the
/// answer) and which says nothing of the account.
pub fn account(value: &Value) -> Option<Option<AgentAccount>> {
    let state = value.get("state")?.as_str()?;
    if state == "unknown" {
        return None;
    }
    if state != "authenticated" {
        return Some(None);
    }
    let accounts = value.get("accounts").and_then(Value::as_array)?;
    let chosen = accounts
        .iter()
        .find(|a| a.get("active").and_then(Value::as_bool) == Some(true))
        .or_else(|| accounts.first());
    Some(chosen.and_then(|a| {
        Some(AgentAccount {
            label: text(a.get("label"))?,
            email: text(a.get("email")),
            organization: text(a.get("organization")),
            plan: text(a.pointer("/_meta/claudeCode/plan")).or_else(|| text(a.pointer("/_meta/codex/plan"))),
        })
    }))
}

/// The account of the adapters' older `_auth/status_update`
/// (`{authStatus: {kind, label, detail?, account?: {email?, organization?,
/// plan?}}}`), the same way.
pub fn legacy_account(value: &Value) -> Option<Option<AgentAccount>> {
    let status = value.get("authStatus")?;
    if status.get("kind").and_then(Value::as_str) == Some("none") {
        return Some(None);
    }
    Some(Some(AgentAccount {
        label: text(status.get("label"))?,
        email: text(status.pointer("/account/email")),
        organization: text(status.pointer("/account/organization")),
        plan: text(status.pointer("/account/plan")),
    }))
}

/// Whether the adapter is Grok Build (redesign 2026-12 §9.1, stage 4b):
/// its `initialize` answers `_meta.grokShell: true`. Never inferred from a
/// program's name.
pub fn grok_advertised(initialize: &Value) -> bool {
    initialize.pointer("/_meta/grokShell").and_then(Value::as_bool) == Some(true)
}

/// Grok's `_x.ai/billing` and `_x.ai/auth/info` as a report (stage 4b):
/// the usage percent, the period and its reset, and the plan's name; never
/// the balance or an amount. `None` when the billing answer has not that
/// shape (no tile, never a session error). The account is the signed-in
/// one (`methodId` set), named by its plan, with its e-mail so that the
/// usage page joins one account's sessions across hosts.
pub fn grok_report(billing: &Value, info: Option<&Value>) -> Option<(Option<Option<AgentAccount>>, Vec<QuotaPool>)> {
    let config = billing.get("config")?.as_object()?;
    let used_percent = number(config.get("creditUsagePercent"))?;
    let period = config.get("currentPeriod");
    let kind = period.and_then(|p| text(p.get("type")));
    let resets_at = period.and_then(|p| text(p.get("end")));
    let window = kind.as_deref().and_then(|kind| {
        let kind = kind.to_ascii_lowercase();
        if kind.contains("month") {
            Some("P1M")
        } else if kind.contains("week") {
            Some("P7D")
        } else if kind.contains("day") {
            Some("P1D")
        } else {
            None
        }
    });
    let tier = text(billing.get("subscription_tier"));
    // The period's type is an enum name (`USAGE_PERIOD_TYPE_WEEKLY`): the
    // label comes from the window read out of it, not from the name.
    let label = match window {
        Some("P1M") => "Monthly usage",
        Some("P7D") => "Weekly usage",
        Some("P1D") => "Daily usage",
        _ => "Plan usage",
    }
    .to_string();
    let pools = vec![QuotaPool {
        pool_id: "plan".into(),
        label: Some("Plan usage".into()),
        state: Some(
            if used_percent >= 100.0 {
                "exhausted"
            } else {
                "available"
            }
            .into(),
        ),
        meters: vec![QuotaMeter {
            meter_id: "credits".into(),
            label: Some(label),
            used_percent: Some(used_percent),
            window: window.map(str::to_string),
            resets_at,
            status: Some(if used_percent >= 100.0 { "exceeded" } else { "ok" }.into()),
            ..QuotaMeter::default()
        }],
    }];
    let account = info.map(|info| {
        text(info.get("methodId")).map(|_| AgentAccount {
            label: match &tier {
                Some(tier) if !tier.to_ascii_lowercase().starts_with("grok") => format!("Grok {tier}"),
                Some(tier) => tier.clone(),
                None => "Grok".into(),
            },
            email: text(info.get("email")),
            organization: text(info.get("organizationName")).or_else(|| text(info.get("teamName"))),
            plan: tier.clone(),
        })
    });
    Some((account, pools))
}

/// What the actor knows of the session's account and limits, and what it
/// last told the collector.
#[derive(Default)]
pub struct Snapshot {
    account: Option<Option<AgentAccount>>,
    pools: Option<Vec<QuotaPool>>,
    sent: Option<(Option<AgentAccount>, Vec<QuotaPool>)>,
}

impl Snapshot {
    /// Take in what an answer or a push said; `None` leaves that part as it
    /// was (a read that failed keeps the last one). Limits belong to an
    /// account: when another one is signed in, or none after a sign-out,
    /// the ones known are dropped until read again.
    pub fn observe(&mut self, account: Option<Option<AgentAccount>>, pools: Option<Vec<QuotaPool>>) {
        if let Some(account) = account {
            if self.account.as_ref().is_some_and(|known| *known != account) {
                self.pools = None;
            }
            self.account = Some(account);
        }
        if pools.is_some() {
            self.pools = pools;
        }
    }

    /// The report to send now, if something was read and it differs from
    /// the last one sent (a whole snapshot each time; the collector keeps
    /// the latest).
    pub fn report(&mut self, observed_at: String) -> Option<QuotaReport> {
        if self.account.is_none() && self.pools.is_none() {
            return None;
        }
        let account = self.account.clone().flatten();
        let pools = self.pools.clone().unwrap_or_default();
        if self.sent.as_ref() == Some(&(account.clone(), pools.clone())) {
            return None;
        }
        let report = QuotaReport {
            account: account.clone(),
            pools: pools.clone(),
            observed_at,
        };
        if !report.valid() {
            return None;
        }
        self.sent = Some((account, pools));
        Some(report)
    }
}

/// Now, RFC 3339 in UTC to the second, for `QuotaReport::observed_at`.
pub fn now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    rfc3339(secs)
}

/// Unix seconds as RFC 3339 (civil-from-days, Howard Hinnant).
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

/// Whether an `initialize` answer (v1 `agentCapabilities`, or v2
/// `capabilities`) advertises `quota` and `auth.status`.
pub fn advertised(response: &Value) -> (bool, bool) {
    let caps = response
        .get("agentCapabilities")
        .or_else(|| response.get("capabilities"))
        .unwrap_or(&Value::Null);
    (
        caps.get("quota").is_some_and(Value::is_object),
        caps.pointer("/auth/status").is_some_and(Value::is_object),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Stage 4b: Grok's billing becomes one plan meter, never an amount.
    #[test]
    fn groks_billing_is_a_plan_meter_with_its_period_and_the_signed_in_account() {
        let billing = json!({"config":{"creditUsagePercent":37.5,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_MONTHLY","start":"2026-12-01T00:00:00Z","end":"2027-01-01T00:00:00Z"},"prepaidBalance":{"val":1234},"isUnifiedBillingUser":true,"billingPeriodStart":"2026-12-01T00:00:00Z","billingPeriodEnd":"2027-01-01T00:00:00Z"},"subscription_tier":"SuperGrok Heavy"});
        let info = json!({"methodId":"grok.com","email":"a@example.com","firstName":"A","teamName":null,"organizationName":null});
        let (account, pools) = grok_report(&billing, Some(&info)).unwrap();
        let account = account.unwrap().unwrap();
        assert_eq!(account.label, "Grok SuperGrok Heavy");
        assert_eq!(account.plan.as_deref(), Some("SuperGrok Heavy"));
        assert_eq!(account.email.as_deref(), Some("a@example.com"));
        assert_eq!(pools.len(), 1);
        let meter = &pools[0].meters[0];
        assert_eq!(meter.used_percent, Some(37.5));
        assert_eq!(meter.window.as_deref(), Some("P1M"));
        assert_eq!(meter.label.as_deref(), Some("Monthly usage"));
        assert_eq!(meter.resets_at.as_deref(), Some("2027-01-01T00:00:00Z"));
        assert_eq!(meter.status.as_deref(), Some("ok"));
        assert!(
            meter.used.is_none() && meter.limit.is_none() && meter.remaining.is_none(),
            "no amount"
        );
        assert!(!serde_json::to_string(&pools).unwrap().contains("1234"));
        // Signed out: an answer that names no account.
        let out = json!({"methodId":null,"email":null});
        assert_eq!(grok_report(&billing, Some(&out)).unwrap().0, Some(None));
        // Over the limit, with a weekly period, and a tier that names Grok already.
        let over = json!({"config":{"creditUsagePercent":100,"currentPeriod":{"type":"weekly","end":"2026-12-28T00:00:00Z"}},"subscription_tier":"Grok Pro"});
        let (account, pools) = grok_report(&over, Some(&info)).unwrap();
        assert_eq!(account.unwrap().unwrap().label, "Grok Pro");
        assert_eq!(pools[0].state.as_deref(), Some("exhausted"));
        assert_eq!(pools[0].meters[0].status.as_deref(), Some("exceeded"));
        assert_eq!(pools[0].meters[0].window.as_deref(), Some("P7D"));
        // Another shape: no report.
        assert!(grok_report(&json!({"config":{}}), None).is_none());
        assert!(grok_report(&json!({"error":"x"}), None).is_none());
        assert!(grok_advertised(&json!({"_meta":{"grokShell":true}})));
        assert!(!grok_advertised(&json!({"_meta":{"grokShell":false}})));
        assert!(!grok_advertised(&json!({})));
    }

    #[test]
    fn pools_are_read_from_the_wire_shape_and_bounded() {
        let wire = json!({"pools":[
            {"poolId":"plan","label":"Plan usage","url":"https://claude.ai/settings/usage","meters":[
                {"meterId":"five_hour","label":"5-hour limit","usedPercent":62.5,"window":"PT5H","resetsAt":"2026-12-22T17:55:00Z"},
                {"meterId":"seven_day","label":"Weekly limit","usedPercent":100,"window":"P7D","status":"exceeded"},
                {"meterId":"seven_day","label":"twice"},
                {"label":"no id"}
            ]},
            {"poolId":"credits","state":"exhausted","meters":[{"meterId":"balance","unit":"credits","remaining":0}]},
            {"poolId":"plan","label":"again"}
        ]});
        let read = pools(&wire).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].meters.len(), 2);
        assert_eq!(read[0].meters[0].used_percent, Some(62.5));
        assert_eq!(read[0].meters[0].resets_at.as_deref(), Some("2026-12-22T17:55:00Z"));
        assert_eq!(read[0].meters[1].status.as_deref(), Some("exceeded"));
        assert_eq!(read[1].state.as_deref(), Some("exhausted"));
        assert_eq!(read[1].meters[0].remaining, Some(0.0));
        assert!(pools(&json!({"pools":"no"})).is_none());
        assert!(pools(&json!({})).is_none());
        let many =
            json!({"pools": (0..40).map(|i| json!({"poolId": format!("p{i}"), "meters": []})).collect::<Vec<_>>()});
        assert_eq!(pools(&many).unwrap().len(), QUOTA_MAX_POOLS);
    }

    #[test]
    fn the_active_account_is_chosen_and_the_plan_comes_from_the_adapters_meta() {
        let wire = json!({"state":"authenticated","accounts":[
            {"label":"Other","email":"other@example.com"},
            {"label":"Claude Max","email":"Me@Example.com","organization":"Acme","active":true,
             "_meta":{"claudeCode":{"kind":"claude_ai","plan":"max"}}}
        ]});
        let account = account(&wire).unwrap().unwrap();
        assert_eq!(account.label, "Claude Max");
        assert_eq!(account.email.as_deref(), Some("Me@Example.com"));
        assert_eq!(account.organization.as_deref(), Some("Acme"));
        assert_eq!(account.plan.as_deref(), Some("max"));
        assert_eq!(self::account(&json!({"state":"unauthenticated"})), Some(None));
        // Unknown says nothing: not signed out.
        assert_eq!(self::account(&json!({"state":"unknown"})), None);
        assert_eq!(self::account(&json!({"nope":1})), None);
        let legacy = legacy_account(&json!({"authStatus":{"kind":"claude_ai","label":"Claude Team","account":{"email":"t@example.com","plan":"team"}}}))
            .unwrap()
            .unwrap();
        assert_eq!(
            (legacy.label.as_str(), legacy.plan.as_deref()),
            ("Claude Team", Some("team"))
        );
        assert_eq!(
            legacy_account(&json!({"authStatus":{"kind":"none","label":"Not logged in"}})),
            Some(None)
        );
    }

    #[test]
    fn texts_are_cut_and_control_characters_dropped() {
        let long = "x".repeat(1000);
        let wire = json!({"state":"authenticated","accounts":[{"label":format!("a\u{7}b\n{long}")}]});
        let label = account(&wire).unwrap().unwrap().label;
        assert!(label.starts_with("ab"));
        assert!(label.len() <= QUOTA_TEXT_MAX_BYTES);
        assert_eq!(
            account(&json!({"state":"authenticated","accounts":[{"label":"  "}]})),
            Some(None)
        );
    }

    #[test]
    fn a_snapshot_reports_changes_only_and_keeps_what_a_failed_read_had() {
        let mut snapshot = Snapshot::default();
        assert!(snapshot.report("t0".into()).is_none(), "nothing read yet");
        snapshot.observe(Some(None), None);
        let first = snapshot.report("t1".into()).unwrap();
        assert_eq!((first.account, first.pools.len()), (None, 0));
        assert!(snapshot.report("t2".into()).is_none(), "unchanged");
        let plan = pools(&json!({"pools":[{"poolId":"plan","meters":[]}]})).unwrap();
        snapshot.observe(None, Some(plan.clone()));
        assert_eq!(snapshot.report("t3".into()).unwrap().pools, plan);
        snapshot.observe(None, None);
        assert!(snapshot.report("t4".into()).is_none());
        // The same (signed-out) state read again changes nothing.
        snapshot.observe(Some(None), None);
        assert!(snapshot.report("t5".into()).is_none());
    }

    #[test]
    fn limits_do_not_carry_over_to_another_account_or_past_a_sign_out() {
        let me = |label: &str| {
            Some(Some(AgentAccount {
                label: label.into(),
                ..Default::default()
            }))
        };
        let plan = pools(&json!({"pools":[{"poolId":"plan","meters":[]}]})).unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.observe(me("Claude Max"), Some(plan.clone()));
        assert_eq!(snapshot.report("t1".into()).unwrap().pools, plan);
        // Another account signed in: its limits are not known until read.
        snapshot.observe(me("Claude Team"), None);
        let report = snapshot.report("t2".into()).unwrap();
        assert_eq!(
            (report.account.unwrap().label.as_str(), report.pools.len()),
            ("Claude Team", 0)
        );
        snapshot.observe(None, Some(plan.clone()));
        assert_eq!(snapshot.report("t3".into()).unwrap().pools, plan);
        // Signed out: no account, no limits.
        snapshot.observe(Some(None), None);
        let report = snapshot.report("t4".into()).unwrap();
        assert_eq!((report.account, report.pools.len()), (None, 0));
        // Read together with the new account, the limits are that account's.
        snapshot.observe(me("Claude Max"), Some(plan.clone()));
        assert_eq!(snapshot.report("t5".into()).unwrap().pools, plan);
    }

    #[test]
    fn the_clock_writes_rfc3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_797_962_100), "2026-12-22T17:55:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert!(now().ends_with('Z'));
    }

    #[test]
    fn capabilities_are_read_from_either_handshake_shape() {
        assert_eq!(
            advertised(&json!({"agentCapabilities":{"quota":{},"auth":{"status":{},"logout":{}}}})),
            (true, true)
        );
        assert_eq!(advertised(&json!({"capabilities":{"quota":{}}})), (true, false));
        assert_eq!(
            advertised(&json!({"agentCapabilities":{"loadSession":true}})),
            (false, false)
        );
    }
}
