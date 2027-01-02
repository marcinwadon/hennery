//! Explicit delegation, independent of discovery rules. A fresh operator
//! authorizes one exact observation. Only operator input enters the ticket.
pub(crate) mod checks;
pub(crate) mod proof;
use super::{digest, https, link_ticket, object_ticket, observer_access, provider, valid_text};
use crate::{
    AppState,
    tickets::Ticket,
    work_runner::{require_fresh, respond},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension,
    extract::{Path, State},
    response::Response,
};
use hennery_kernel::{json::ApiJson, operator::Authenticated, secret::unix_now};
use hennery_proto::github::WorkGithubRead;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    project: String,
    request_key: String,
    url: String,
    observer: Option<String>,
    action: Action,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
enum Action {
    Delegate {
        title: String,
        scope: String,
        finish: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        verify_on_finish: bool,
    },
    RevokeChecks {
        ticket_id: String,
        epoch: i64,
    },
    Refresh {
        ticket_id: String,
        epoch: i64,
    },
}

#[derive(Debug)]
enum Target {
    Github { repo: String, number: u64, pull: bool },
    Jira { site: String, key: String },
}
impl Target {
    fn parse(raw: &str) -> Result<Self> {
        let url = https(raw)?;
        ensure!(
            url.query().is_none()
                && url.port().is_none()
                && !raw.contains(['\\', '@'])
                && !raw.chars().any(char::is_control),
            "invalid_url"
        );
        if let Some((repo, number, kind)) = provider::object_url(&url) {
            ensure!(number <= i32::MAX as u64, "invalid_url");
            return Ok(Self::Github {
                repo,
                number,
                pull: kind == "pull",
            });
        }
        let site = url.host_str().context("invalid_url")?;
        let key = url
            .path()
            .trim_end_matches('/')
            .strip_prefix("/browse/")
            .context("invalid_url")?
            .to_ascii_uppercase();
        let (prefix, n) = key.split_once('-').context("invalid_url")?;
        ensure!(
            site.ends_with(".atlassian.net")
                && site.split('.').count() == 3
                && prefix.starts_with(|c: char| c.is_ascii_uppercase())
                && prefix.len() <= 64
                && prefix.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && n.bytes().all(|c| c.is_ascii_digit())
                && !n.starts_with('0')
                && n.parse::<u64>().is_ok(),
            "invalid_url"
        );
        Ok(Self::Jira { site: site.into(), key })
    }
}

// GitHub issues and pulls share a number space. Read the issue envelope
// first for *both* URL forms. A PR also requires matching head evidence.
fn github(repo: &str, n: u64, pull: bool, issue: &Value, detail: Option<&Value>) -> Result<Value> {
    let pr = issue["pull_request"].is_object();
    ensure!(!pull || pr, "invalid");
    let kind = if pr { "pull" } else { "issues" };
    let url = format!("https://github.com/{repo}/{kind}/{n}");
    let id = issue["node_id"]
        .as_str()
        .filter(|v| valid_text(v, 256))
        .context("invalid")?;
    let title = issue["title"]
        .as_str()
        .filter(|v| valid_text(v, 1024))
        .context("invalid")?;
    let body = issue
        .get("body")
        .filter(|v| v.is_null() || v.is_string())
        .context("invalid")?
        .as_str()
        .unwrap_or("");
    let mut state = issue["state"].as_str().context("invalid")?;
    let updated = issue["updated_at"].as_str().context("invalid")?;
    let stamp = time::OffsetDateTime::parse(updated, &time::format_description::well_known::Rfc3339)?.unix_timestamp();
    ensure!(
        issue["number"] == n
            && issue["html_url"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&url))
            && matches!(state, "open" | "closed")
            && body.len() <= 65536
            && stamp > 0,
        "invalid"
    );
    let labels = issue["labels"].as_array().context("invalid")?;
    ensure!(
        labels.iter().all(|l| l["name"]
            .as_str()
            .is_some_and(|s| !s.eq_ignore_ascii_case("claude-pr-steward-watching"))),
        "invalid"
    );
    let mut assigned = issue["assignees"]
        .as_array()
        .context("invalid")?
        .iter()
        .map(|a| a["login"].as_str().context("invalid"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        assigned.len() <= 100 && assigned.iter().all(|s| valid_text(s, 128)),
        "invalid"
    );
    assigned.sort_unstable();
    let mut head = None;
    let mut checks = None;
    let mut review = None;
    if pr {
        let v = detail.context("invalid")?;
        let p = &v["data"]["repository"]["pullRequest"];
        ensure!(
            v.get("errors").is_none()
                && p["number"] == n
                && p["url"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&url))
                && p["updatedAt"] == updated
                && p["title"] == title
                && p["body"].as_str() == Some(body)
                && matches!(
                    (state, p["state"].as_str()),
                    ("open", Some("OPEN")) | ("closed", Some("CLOSED" | "MERGED"))
                ),
            "invalid"
        );
        head = Some(
            p["headRefOid"]
                .as_str()
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .context("invalid")?,
        );
        if p["state"] == "MERGED" {
            state = "merged";
        }
        // A missing rollup can mean no checks. Missing fields or invalid
        // values instead invalidate this read, preserving prior evidence.
        let rollup = p
            .pointer("/commits/nodes/0/commit/statusCheckRollup")
            .context("invalid")?;
        if !rollup.is_null() {
            checks = Some(
                rollup["state"]
                    .as_str()
                    .filter(|s| valid_text(s, 40))
                    .context("invalid")?,
            );
        }
        let decision = p.get("reviewDecision").context("invalid")?;
        if !decision.is_null() {
            review = Some(decision.as_str().filter(|s| valid_text(s, 40)).context("invalid")?);
        }
    }
    let mut facts = json!({"provider":"github","kind":if pr {"pull"}else{"issue"},"repository":repo,
        "number":n,"identity":format!("github.com/{id}"),"url":url,"title":title,"body":body,
        "state":state,"assigned":assigned,"updated":stamp,"head":head,"checks":checks,"review":review});
    if let Some(detail) = detail {
        let p = &detail["data"]["repository"]["pullRequest"];
        if let Some(id) = p["id"].as_str().filter(|v| valid_text(v, 256)) {
            facts["pull_id"] = json!(id);
            facts["head_evidence"] = checks::evaluate(p, head.context("invalid")?);
        }
    }
    facts["revision"] = digest(&facts.to_string()).into();
    Ok(facts)
}

fn guard(tx: &Transaction<'_>, owner: &str, hat: &str, actor: &Authenticated, r: &Request) -> Result<()> {
    require_fresh(tx, owner, actor)?;
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hats WHERE owner_id=?1 AND id=?2
        AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2))",
        params![owner, hat],
        |row| row.get(0),
    )?;
    ensure!(active, "not_found");
    if matches!(r.action, Action::RevokeChecks { .. }) {
        return Ok(());
    }
    observer_access(tx, owner, hat, r.observer.as_deref())
}
fn current(tx: &Transaction<'_>, owner: &str, hat: &str, r: &Request) -> Result<()> {
    if let Action::Refresh { ticket_id, epoch } = &r.action {
        let matches:bool=tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_origins o JOIN native_work_links l
             ON l.owner_id=o.owner_id AND l.hat_id=o.hat_id AND l.ticket_id=o.ticket_id AND l.url=o.url AND l.owns_object=1
             WHERE o.owner_id=?1 AND o.hat_id=?2 AND o.project=?3 AND o.ticket_id=?4 AND o.epoch=?5 AND o.observer=?6 AND o.url=?7)",
            params![owner,hat,r.project,ticket_id,epoch,r.observer,r.url],|row|row.get(0))?;
        ensure!(matches, "conflict");
    }
    Ok(())
}
async fn observe(
    s: &AppState,
    hat: &str,
    actor: &Authenticated,
    r: &Request,
    target: &Target,
    check: impl Fn(&Transaction<'_>) -> Result<()>,
) -> Result<Value> {
    let (repo, number, pull) = match target {
        Target::Github { repo, number, pull } => (repo, *number, *pull),
        Target::Jira { site, key } => {
            return Ok(json!({"provider":"jira","kind":"link","site":site,"key":key,
            "url":format!("https://{site}/browse/{key}"),"identity":format!("{site}/{key}")}));
        }
    };
    let host = r.observer.as_deref().context("invalid")?;
    let (o, name) = repo.split_once('/').context("invalid")?;
    let issue = s
        .hub
        .work_github(host, WorkGithubRead::Issue { number }, json!({"o":o,"r":name}))
        .await?;
    let detail = if issue["pull_request"].is_object() {
        {
            let mut conn = s.store.conn();
            let tx = conn.transaction()?;
            guard(&tx, s.store.owner_id(), hat, actor, r)?;
            current(&tx, s.store.owner_id(), hat, r)?;
            check(&tx)?;
        }
        Some(
            s.hub
                .work_github(
                    host,
                    WorkGithubRead::Pull { number },
                    json!({"o":o,"r":name,"n":number}),
                )
                .await?,
        )
    } else {
        None
    };
    github(repo, number, pull, &issue, detail.as_ref())
}

pub(crate) async fn submit(
    State(s): State<AppState>,
    Path(hat): Path<String>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(r): ApiJson<Request>,
) -> Response {
    respond(handle(&s, &hat, &actor, r).await)
}
async fn handle(s: &AppState, hat: &str, actor: &Authenticated, r: Request) -> Result<Ticket> {
    let target = Target::parse(&r.url)?;
    ensure!(
        valid_text(&r.project, 128)
            && valid_text(&r.request_key, 128)
            && match target {
                Target::Github { .. } => r.observer.as_deref().is_some_and(|v| valid_text(v, 256)),
                Target::Jira { .. } => r.observer.is_none() && matches!(r.action, Action::Delegate { .. }),
            },
        "invalid"
    );
    if let Action::Delegate {
        title,
        scope,
        finish,
        verify_on_finish,
    } = &r.action
    {
        ensure!(
            !*verify_on_finish || matches!(target, Target::Github { pull: true, .. }),
            "invalid"
        );
        ensure!(
            valid_text(title, 500) && valid_text(scope, 4096) && valid_text(finish, 1024),
            "invalid"
        );
    }
    let owner = s.store.owner_id();
    let hash = digest(&serde_json::to_string(&r)?);
    let replay = |tx: &Transaction<'_>| -> Result<Option<Ticket>> {
        guard(tx, owner, hat, actor, &r)?;
        let rec = tx
            .query_row(
                "SELECT digest,ticket_id FROM work_origin_receipts WHERE owner_id=?1 AND hat_id=?2 AND request_key=?3",
                params![owner, hat, r.request_key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((prior, id)) = rec {
            ensure!(hash == prior, "conflict");
            let t = s.store.get_ticket_in(tx, hat, &id)?;
            ensure!(t.project == r.project, "conflict");
            return Ok(Some(t));
        }
        current(tx, owner, hat, &r)?;
        Ok(None)
    };
    {
        let mut c = s.store.conn();
        let tx = c.transaction()?;
        if let Some(t) = replay(&tx)? {
            return Ok(t);
        }
    }
    let facts = if matches!(r.action, Action::RevokeChecks { .. }) {
        None
    } else {
        observe(s, hat, actor, &r, &target, |_| Ok(())).await.ok()
    };
    let mut c = s.store.conn();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(t) = replay(&tx)? {
        return Ok(t);
    }
    let (ticket, epoch) = match &r.action {
        Action::RevokeChecks { ticket_id, epoch } => {
            ensure!(
                tx.execute(
                    "UPDATE work_origins SET checks_revoked=1,epoch=epoch+1
                WHERE owner_id=?1 AND hat_id=?2 AND project=?3 AND ticket_id=?4 AND epoch=?5 AND observer=?6 AND url=?7
                  AND json_type(contract,'$.verify_until')='integer' AND checks_revoked=0",
                    params![owner, hat, r.project, ticket_id, epoch, r.observer, r.url]
                )? == 1,
                "conflict"
            );
            (s.store.get_ticket_in(&tx, hat, ticket_id)?, epoch + 1)
        }
        Action::Delegate {
            title,
            scope,
            finish,
            verify_on_finish,
        } => {
            let f = facts.context("origin_unavailable")?;
            let url = f["url"].as_str().context("invalid")?;
            let identity = f["identity"].as_str().context("invalid")?;
            let existing = tx
                .query_row(
                    "SELECT ticket_id,epoch FROM work_origins WHERE owner_id=?1 AND hat_id=?2
                 AND identity=?3 AND url=?4 AND project=?5 AND observer IS ?6",
                    params![owner, hat, identity, url, r.project, r.observer],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()?;
            let steward = object_ticket(&tx, &s.store, hat, url)?;
            if let Some((id, epoch)) = existing {
                // A duplicate must never silently turn a requested gate into
                // a legacy delivery or renew a withdrawn permission.
                if *verify_on_finish {
                    ensure!(tx.query_row("SELECT checks_revoked=0 AND coalesce(json_extract(contract,'$.verify_until'),0)>unixepoch()
                        FROM work_origins WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3",
                        params![owner,hat,id], |row|row.get::<_,bool>(0))?,"conflict");
                }
                ensure!(steward.as_ref() == Some(&id), "conflict");
                (s.store.get_ticket_in(&tx, hat, &id)?, epoch)
            } else {
                let taken:bool=tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_origins WHERE owner_id=?1 AND hat_id=?2 AND (identity=?3 OR url=?4))",
                    params![owner,hat,identity,url],|row|row.get(0))?;
                ensure!(steward.is_none() && !taken, "conflict");
                if f["kind"] == "pull" {
                    let (repo, n) = url.rsplit_once("/pull/").context("invalid")?;
                    let alias = format!("{repo}/issues/{n}");
                    ensure!(object_ticket(&tx, &s.store, hat, &alias)?.is_none(), "conflict");
                }
                let input = serde_json::from_value(
                    json!({"request_key":r.request_key,"project":r.project,"title":title,"description":scope,
                    "authority":"On authorized start, work only within the stated scope. External writes require separate permission.","criteria":[{"text":finish}],
                    "source":{"provider":f["provider"],"url":url,"external_id":identity}}),
                )?;
                let t = s
                    .store
                    .create_paused_ticket_in(&tx, hat, "operator:delegate", &input, false)?;
                link_ticket(&tx, &s.store, hat, &t.id, url)?;
                let mut contract = json!({
                    "schema":1,"title":title,"scope":scope,"finish":finish,
                    "identity":identity,"revision":f["revision"],"head":f["head"],
                    "profile":null,"effects":[],"pause_on":["scope_change","external_action"]
                });
                if *verify_on_finish {
                    ensure!(
                        f["pull_id"].is_string()
                            && f["state"] == "open"
                            && f["head"].as_str().is_some_and(checks::valid_head),
                        "origin_unavailable"
                    );
                    contract["verify_until"] = json!(unix_now() + 86400);
                    contract["pull_id"] = f["pull_id"].clone();
                }
                tx.execute("INSERT INTO work_origins(owner_id,hat_id,project,ticket_id,identity,url,observer,contract,baseline,latest,attempted,checked,summary)
                    VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10,?10,?11)",
                    params![owner,hat,r.project,t.id,identity,url,r.observer,contract.to_string(),f.to_string(),r.observer.as_ref().map(|_|unix_now()),summary(&f,&f).to_string()]
                )?;
                (t, 1)
            }
        }
        Action::Refresh { ticket_id, epoch } => {
            refresh(&tx, owner, hat, ticket_id, facts)?;
            (s.store.get_ticket_in(&tx, hat, ticket_id)?, epoch + 1)
        }
    };
    tx.execute("INSERT INTO work_origin_receipts(owner_id,hat_id,request_key,digest,ticket_id,epoch,at) VALUES(?1,?2,?3,?4,?5,?6,unixepoch())",
        params![owner,hat,r.request_key,hash,ticket.id,epoch])?;
    tx.commit()?;
    Ok(ticket)
}

fn refresh(tx: &Transaction<'_>, owner: &str, hat: &str, id: &str, facts: Option<Value>) -> Result<()> {
    let (previous, baseline): (String, String) = tx.query_row(
        "SELECT latest,baseline FROM work_origins WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3",
        params![owner, hat, id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let old: Value = serde_json::from_str(&previous)?;
    let (fresh, problem) = match facts {
        None => (None, Some("incomplete")),
        Some(f)
            if f["identity"] != old["identity"]
                || f["url"] != old["url"]
                || (old["pull_id"].is_string() && f["pull_id"] != old["pull_id"]) =>
        {
            (None, Some("identity_changed"))
        }
        Some(f) if f["updated"].as_i64() < old["updated"].as_i64() => (None, Some("older_revision")),
        Some(f) => (Some(f), None),
    };
    let base = serde_json::from_str(&baseline)?;
    let compact = fresh.as_ref().map(|f| summary(&base, f).to_string());
    tx.execute(
        "UPDATE work_origins SET epoch=epoch+1,attempted=unixepoch(),problem=?4,
        latest=coalesce(?5,latest),summary=coalesce(?6,summary),checked=CASE WHEN ?5 IS NULL THEN checked ELSE unixepoch() END
        WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3",
        params![owner, hat, id, problem, fresh.map(|f|f.to_string()),compact],
    )?;
    Ok(())
}

// Compute the diff once per successful observation. A dashboard page
// never needs to retrieve or decode a hundred pairs of issue bodies.
fn summary(base: &Value, latest: &Value) -> Value {
    let changes = ["title", "body", "assigned", "state", "head"]
        .into_iter()
        .filter(|key| base[key] != latest[key])
        .collect::<Vec<_>>();
    let mut compact = json!({});
    for key in [
        "provider",
        "kind",
        "head",
        "state",
        "revision",
        "checks",
        "review",
        "head_evidence",
    ] {
        if let Some(v) = latest.get(key) {
            compact[key] = v.clone();
        }
    }
    json!({"changes":changes,"latest":compact})
}

pub(crate) fn page(
    tx: &Transaction<'_>,
    owner: &str,
    hat: &str,
    ids: &[&str],
    full: bool,
) -> Result<BTreeMap<String, Value>> {
    let mut q = tx.prepare(
        "SELECT ticket_id,epoch,observer,summary,attempted,checked,problem,
            CASE WHEN ?4 THEN baseline END,CASE WHEN ?4 THEN latest END,CASE WHEN ?4 THEN contract END,
            json_extract(contract,'$.verify_until'),checks_revoked
        FROM work_origins WHERE owner_id=?1 AND hat_id=?2 AND ticket_id IN (SELECT value FROM json_each(?3))",
    )?;
    let mut rows = q.query(params![owner, hat, serde_json::to_string(ids)?, full])?;
    let mut result = BTreeMap::new();
    let now = unix_now();
    while let Some(row) = rows.next()? {
        let mut value: Value = serde_json::from_str(&row.get::<_, String>(3)?)?;
        let checked: Option<i64> = row.get(5)?;
        let problem: Option<String> = row.get(6)?;
        let expires = checked.map(|t| t + 900);
        let reason = match expires {
            None => "source.unverified",
            Some(t) if t <= now || problem.is_some() => "source.stale",
            _ if value["changes"].as_array().is_some_and(|c| !c.is_empty()) => "source.changed",
            _ => "proof.no_attestation",
        };
        value["epoch"] = json!(row.get::<_, i64>(1)?);
        value["attempted"] = json!(row.get::<_, Option<i64>>(4)?);
        value["checked"] = json!(checked);
        value["expires"] = json!(expires);
        value["problem"] = json!(problem);
        value["proof"] = json!("unverified");
        value["proof_reason"] = json!(reason);
        if full {
            value["observer"] = json!(row.get::<_, Option<String>>(2)?);
            for (index, key) in ["baseline", "latest", "contract"].iter().enumerate() {
                value[*key] = serde_json::from_str(&row.get::<_, String>(index + 7)?)?;
            }
        }
        if let Some(until) = row.get::<_, Option<i64>>(10)? {
            value["finish_check"] = json!({"expires":until,"revoked":row.get::<_,bool>(11)?});
        }
        if value["latest"]["provider"] == "jira" {
            value["provider_state"] = json!("jira.link_only");
        } else if value["latest"]["kind"] == "pull" {
            value["provider_state"] = json!(if reason == "source.stale" || reason == "source.unverified" {
                "github.stale"
            } else if value["latest"]["head_evidence"]["state"] == "passed" {
                "github.head_passed"
            } else {
                "github.unverified"
            });
        }
        result.insert(row.get(0)?, value);
    }
    Ok(result)
}
pub(crate) fn detail(tx: &Transaction<'_>, owner: &str, hat: &str, id: &str) -> Result<Option<Value>> {
    Ok(page(tx, owner, hat, &[id], true)?.remove(id))
}
