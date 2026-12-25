//! The host's read of an agent's limits on demand (usage on demand,
//! 2026-12-25) against the fake adapter, without a collector: what the read
//! answers for an adapter that reports before a session, one that needs a
//! session, one without limits, a slow one, an empty one, a crashing one,
//! a signed-out one, and two reads at once.

use hennery_host::AgentCommand;
use hennery_host::profile::Profile;
use hennery_host::quota_read::QuotaReads;
use hennery_testkit::{FakeScript, SCRIPT_ENV};
use serde_json::json;
use std::time::Duration;

fn pools(percent: f64) -> serde_json::Value {
    json!({"pools":[{"poolId":"plan","label":"Plan usage","meters":[
        {"meterId":"five_hour","label":"5-hour limit","usedPercent":percent,"window":"PT5H","resetsAt":"2026-12-25T17:55:00Z"}
    ]}]})
}

fn signed_in() -> serde_json::Value {
    json!({"state":"authenticated","accounts":[
        {"label":"Claude Max","email":"me@example.com","active":true,"_meta":{"claudeCode":{"kind":"claude_ai","plan":"max"}}}
    ]})
}

fn fake(script: &FakeScript) -> AgentCommand {
    let mut command = AgentCommand::parse(env!("CARGO_BIN_EXE_hennery-fake-acp")).unwrap();
    command
        .env
        .push((SCRIPT_ENV.into(), serde_json::to_string(script).unwrap()));
    command
}

/// The methods the fake logged, in order.
fn logged(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| line["method"].as_str().map(str::to_string))
        .collect()
}

async fn read(reads: &QuotaReads, script: &FakeScript) -> Result<hennery_proto::usage::QuotaReport, &'static str> {
    let dir = tempfile::tempdir().unwrap();
    reads
        .read("fake", fake(script), Profile::Generic, dir.path().to_path_buf())
        .await
}

/// codex-acp 2.18.0's way: `auth/status` answers `unknown`, then the
/// account arrives as an `auth/status_update`; the limits come before any
/// session. The read takes the pushed account and opens no session.
#[tokio::test]
async fn an_account_pushed_after_an_unknown_status_is_taken_without_a_session() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = FakeScript {
        quota_status: Some(pools(4.0)),
        auth_status: Some(json!({"state": "unknown"})),
        auth_push: Some(signed_in()),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let report = read(&QuotaReads::default(), &script).await.unwrap();
    assert_eq!(
        report.account.as_ref().map(|a| a.label.as_str()),
        Some("Claude Max"),
        "{report:?}"
    );
    assert_eq!(report.pools[0].meters[0].used_percent, Some(4.0));
    let methods = logged(&log);
    assert!(!methods.iter().any(|m| m == "session/new"), "{methods:?}");
}

/// Codex's way: the limits come before any session, so none is opened.
#[tokio::test]
async fn an_adapter_that_answers_before_a_session_gets_no_session() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = FakeScript {
        quota_status: Some(pools(62.0)),
        auth_status: Some(signed_in()),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let report = read(&QuotaReads::default(), &script).await.unwrap();
    let account = report.account.expect("the account");
    assert_eq!(account.label, "Claude Max");
    assert_eq!(account.email.as_deref(), Some("me@example.com"));
    assert_eq!(report.pools[0].meters[0].used_percent, Some(62.0));
    assert!(report.observed_at.ends_with('Z'));
    let methods = logged(&log);
    assert!(methods.contains(&"quota/status".to_string()), "{methods:?}");
    assert!(!methods.contains(&"session/new".to_string()), "{methods:?}");
}

/// Claude's way: the pools are empty until a session exists, so one is
/// opened (no prompt) and the limits read again.
#[tokio::test]
async fn an_adapter_that_needs_a_session_gets_one_and_no_prompt() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = FakeScript {
        quota_status: Some(pools(31.5)),
        auth_status: Some(signed_in()),
        quota_needs_session: true,
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let report = read(&QuotaReads::default(), &script).await.unwrap();
    assert_eq!(report.pools[0].meters[0].used_percent, Some(31.5));
    assert_eq!(report.account.unwrap().label, "Claude Max");
    let methods = logged(&log);
    assert_eq!(methods.iter().filter(|m| *m == "session/new").count(), 1, "{methods:?}");
    assert_eq!(
        methods.iter().filter(|m| *m == "quota/status").count(),
        2,
        "{methods:?}"
    );
    assert!(!methods.iter().any(|m| m == "session/prompt"), "{methods:?}");
}

/// An adapter without `quota` or `auth.status` has nothing to read.
#[tokio::test]
async fn an_adapter_without_limits_is_unsupported() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    assert_eq!(
        read(&QuotaReads::default(), &FakeScript::default()).await.unwrap_err(),
        "quota_unsupported"
    );
}

/// A slow adapter is given up at the bound, and the process ends with it.
#[tokio::test]
async fn a_slow_adapter_is_a_timeout() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let script = FakeScript {
        quota_status: Some(pools(1.0)),
        quota_delay_ms: Some(10_000),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let reads = QuotaReads::new(2, Duration::from_secs(2));
    assert_eq!(read(&reads, &script).await.unwrap_err(), "timeout");
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert!(!reads.is_reading("fake"));
}

/// Empty pools and no word on the account, even after a session: nothing
/// to store, so nothing is answered.
#[tokio::test]
async fn an_adapter_that_reports_nothing_is_empty() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let script = FakeScript {
        quota_status: Some(json!({"pools": []})),
        ..Default::default()
    };
    assert_eq!(read(&QuotaReads::default(), &script).await.unwrap_err(), "empty");
}

/// A crash while answering is the adapter's failure, in a word.
#[tokio::test]
async fn a_crashing_adapter_is_a_failure() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let script = FakeScript {
        quota_status: Some(pools(1.0)),
        quota_exit: true,
        ..Default::default()
    };
    assert_eq!(
        read(&QuotaReads::default(), &script).await.unwrap_err(),
        "adapter_failed"
    );
}

/// Signed out, said two ways: `auth/status` not authenticated (no session
/// is tried), or `session/new` refused for want of a sign-in. Both are a
/// report with no account and no limit, never an error.
#[tokio::test]
async fn a_signed_out_adapter_is_a_report_without_an_account() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let by_status = FakeScript {
        quota_status: Some(json!({"pools": []})),
        auth_status: Some(json!({"state":"unauthenticated","accounts":[]})),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let report = read(&QuotaReads::default(), &by_status).await.unwrap();
    assert!(report.account.is_none() && report.pools.is_empty());
    assert!(!logged(&log).iter().any(|m| m == "session/new"));
    let by_session = FakeScript {
        quota_status: Some(json!({"pools": []})),
        new_session_error: Some(i32::from(agent_client_protocol::ErrorCode::AUTH_REQUIRED)),
        ..Default::default()
    };
    let report = read(&QuotaReads::default(), &by_session).await.unwrap();
    assert!(report.account.is_none() && report.pools.is_empty());
}

/// One read per agent at a time, and the host's two slots: a second read of
/// the same agent, or a third agent, is `busy` at once, and the slot is
/// free again when the read is over.
#[tokio::test]
async fn reads_are_one_per_agent_and_two_per_host_at_once() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let script = FakeScript {
        quota_status: Some(pools(5.0)),
        auth_status: Some(signed_in()),
        quota_delay_ms: Some(1_500),
        ..Default::default()
    };
    let reads = QuotaReads::default();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let first = {
        let (reads, script, cwd) = (reads.clone(), script.clone(), cwd.clone());
        tokio::spawn(async move { reads.read("fake", fake(&script), Profile::Generic, cwd).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(reads.is_reading("fake"));
    assert_eq!(
        reads
            .read("fake", fake(&script), Profile::Generic, cwd.clone())
            .await
            .unwrap_err(),
        "busy"
    );
    let second = {
        let (reads, script, cwd) = (reads.clone(), script.clone(), cwd.clone());
        tokio::spawn(async move { reads.read("other", fake(&script), Profile::Generic, cwd).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        reads
            .read("third", fake(&script), Profile::Generic, cwd.clone())
            .await
            .unwrap_err(),
        "busy"
    );
    assert_eq!(first.await.unwrap().unwrap().pools[0].meters[0].used_percent, Some(5.0));
    assert!(second.await.unwrap().is_ok());
    assert!(!reads.is_reading("fake") && !reads.is_reading("other"));
    assert!(reads.read("fake", fake(&script), Profile::Generic, cwd).await.is_ok());
}

/// Limits without an account the adapter named are no reading: an
/// `unknown` status that no `auth/status_update` follows, and no
/// session that names it either, is `no_account`, not a report that
/// would show as signed out.
#[tokio::test]
async fn limits_without_a_named_account_are_no_reading() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = FakeScript {
        quota_status: Some(pools(4.0)),
        auth_status: Some(json!({"state": "unknown"})),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let err = read(&QuotaReads::default(), &script).await.unwrap_err();
    assert_eq!(err, "no_account");
    // It did ask the one way left, a session, before giving up.
    assert!(logged(&log).iter().any(|m| m == "session/new"));
}

/// The session a read opens for Claude's adapter is started with no
/// settings sources (`_meta.claudeCode.options.settingSources: []`), so
/// the operator's SessionStart hooks do not run for a read that comes
/// often; the strict MCP flag of every Hennery session stays.
#[tokio::test]
async fn claudes_probe_session_runs_without_the_operators_settings() {
    hennery_testkit::first_exec(env!("CARGO_BIN_EXE_hennery-fake-acp"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = FakeScript {
        quota_status: Some(pools(7.0)),
        quota_needs_session: true,
        auth_status: Some(signed_in()),
        session_log: Some(log.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let report = QuotaReads::default()
        .read("claude", fake(&script), Profile::Claude, dir.path().to_path_buf())
        .await
        .unwrap();
    assert_eq!(report.pools[0].meters[0].used_percent, Some(7.0));
    let new_session = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["method"] == "session/new")
        .expect("a session was opened");
    let options = &new_session["params"]["_meta"]["claudeCode"]["options"];
    assert_eq!(options["settingSources"], json!([]), "{new_session}");
    assert_eq!(options["extraArgs"]["strict-mcp-config"], json!(""), "{new_session}");
}
