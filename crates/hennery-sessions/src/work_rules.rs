//! Operator-defined source discovery. Network reads are outside the writer
//! transaction. Each result is applied only to the same live rule revision.
mod handoff;
pub(crate) mod linked;
mod provider;
mod reconcile;
#[cfg(test)]
use reconcile::apply;
use reconcile::record_observation;
#[cfg(test)]
mod reconcile_tests;

use crate::{
    AppState,
    api::{error, internal},
    tickets::{CreateTicket, Ticket, UpdateTicket},
};
use anyhow::{Context, Result, ensure};
use axum::http::header;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    handler::Handler,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use hennery_gateway::{crypto, runtime::Runtime};
use hennery_kernel::{
    egress::{Allowance, Url, check_url},
    json::ApiJson,
    secret::unix_now,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[derive(Clone, Deserialize, Serialize)]
struct Rule {
    project: String,
    name: String,
    provider: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    repositories: Vec<String>,
    #[serde(default)]
    observer_host_id: Option<String>,
    #[serde(default)]
    author: String,
    finish: String,
    authority: String,
    include_existing: bool,
    enabled: bool,
}
#[derive(Deserialize)]
struct Change {
    expected_version: i64,
    #[serde(flatten)]
    rule: Rule,
    token: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intake {
    pub(crate) url: String,
    pub(crate) project: String,
    pub(crate) request_key: String,
    pub(crate) title: Option<String>,
    pub(crate) ticket_id: Option<String>,
    pub(crate) rule_id: Option<String>,
    pub(crate) original_request: Option<String>,
    #[serde(default)]
    pub(crate) related_urls: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
struct RepositoryCoverage {
    through: Option<i64>,
    issue: Option<String>,
}
type Coverage = std::collections::BTreeMap<String, RepositoryCoverage>;

struct Saved {
    repository_coverage: Coverage,
    id: String,
    hat: String,
    version: i64,
    rule: Rule,
    starts: i64,
    scan_epoch: i64,
    next_check: i64,
    coverage_through: Option<i64>,
    last_attempted: Option<i64>,
    credential: Option<Vec<u8>>,
    key_version: Option<u32>,
    last_checked: Option<i64>,
    issue: Option<String>,
}
impl Saved {
    fn view(&self) -> Value {
        let mut v = json!(self.rule);
        let map = v.as_object_mut().expect("rule is an object");
        for (k, x) in [
            ("id", json!(self.id)),
            ("version", json!(self.version)),
            ("has_token", json!(self.credential.is_some())),
            ("last_checked_at", json!(self.last_checked)),
            ("issue", json!(self.issue)),
            ("next_check_at", json!(self.next_check)),
            ("last_attempted_at", json!(self.last_attempted)),
            ("coverage_through", json!(self.coverage_through)),
            ("repository_coverage", json!(self.repository_coverage)),
            (
                "coverage_gap_since",
                json!(
                    self.issue
                        .as_ref()
                        .map(|_| self.coverage_through.unwrap_or(self.starts))
                ),
            ),
        ] {
            map.insert(k.into(), x);
        }
        v
    }
    fn token(&self, rt: &Runtime) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.credential
            .as_ref()
            .map(|bytes| {
                Ok(crypto::open(
                    &rt.key,
                    &credential_id(&self.hat, &self.id),
                    "native_work_rules.token",
                    self.key_version.unwrap_or(0),
                    bytes,
                )?)
            })
            .transpose()
    }
}
fn credential_id(hat: &str, id: &str) -> String {
    format!("{hat}/{id}")
}
const SELECT: &str = "SELECT id,hat_id,version,config,starts_at,credential,key_version,last_checked_at,issue,scan_epoch,next_check,coverage_through,last_attempted_at,repository_coverage FROM native_work_rules r WHERE owner_id=?1 AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id=r.owner_id AND p.hat_id=r.hat_id)";
fn saved(row: &rusqlite::Row<'_>) -> rusqlite::Result<Saved> {
    let s: String = row.get(3)?;
    let mut rule: Rule = serde_json::from_str(&s)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e)))?;
    rule.normalize()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, e.into()))?;
    let coverage: String = row.get(13)?;
    Ok(Saved {
        repository_coverage: serde_json::from_str(&coverage)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(13, rusqlite::types::Type::Text, e.into()))?,
        id: row.get(0)?,
        hat: row.get(1)?,
        version: row.get(2)?,
        rule,
        starts: row.get(4)?,
        scan_epoch: row.get(9)?,
        next_check: row.get(10)?,
        coverage_through: row.get(11)?,
        last_attempted: row.get(12)?,
        credential: row.get(5)?,
        key_version: row.get(6)?,
        last_checked: row.get(7)?,
        issue: row.get(8)?,
    })
}
fn valid_text(s: &str, n: usize) -> bool {
    !s.trim().is_empty() && s.len() <= n && !s.contains('\0')
}
fn https(raw: &str) -> Result<Url> {
    ensure!(raw.len() <= 2048, "invalid_url");
    let u = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid_url"))?;
    ensure!(
        u.scheme() == "https"
            && !u
                .host_str()
                .is_some_and(|s| s.trim_end_matches('.').eq_ignore_ascii_case("localhost"))
            && u.username().is_empty()
            && u.password().is_none()
            && check_url(&u, Allowance::PublicOnly).is_ok(),
        "invalid_url"
    );
    Ok(u)
}
impl Rule {
    fn normalize(&mut self) -> Result<()> {
        if self.provider != "github" {
            ensure!(
                self.repositories.is_empty() && self.observer_host_id.is_none(),
                "invalid_rule"
            );
            return Ok(());
        }
        if self.repositories.is_empty() {
            self.repositories.push(self.source.clone());
        }
        ensure!(self.repositories.len() <= 32, "invalid_rule");
        let mut seen = std::collections::BTreeSet::new();
        for repository in &mut self.repositories {
            *repository = repository.trim().to_ascii_lowercase();
            ensure!(provider::repo(repository), "invalid_rule");
        }
        self.repositories.retain(|name| seen.insert(name.clone()));
        self.source.clone_from(&self.repositories[0]);
        Ok(())
    }

    fn same_origin(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.project == other.project
            && (self.provider == "github" || self.source == other.source)
    }
}

pub(crate) fn observer_access(conn: &rusqlite::Connection, owner: &str, hat: &str, host: Option<&str>) -> Result<()> {
    if let Some(host) = host {
        ensure!(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hosts WHERE owner_id=?1 AND default_hat_id=?2 AND id=?3 AND revoked_at IS NULL AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2))",
            params![owner, hat, host], |row| row.get::<_, bool>(0)
        )?, "observer_host_unavailable");
    }
    Ok(())
}

fn check_rule(c: &Change, id: &str) -> Result<()> {
    let r = &c.rule;
    ensure!(
        uuid::Uuid::parse_str(id).is_ok()
            && c.expected_version >= 0
            && valid_text(&r.name, 160)
            && valid_text(&r.project, 128)
            && valid_text(&r.finish, 2000)
            && valid_text(&r.authority, 2000)
            && r.author.len() <= 128,
        "invalid_rule"
    );
    match r.provider.as_str() {
        "github" => ensure!(provider::repo(&r.source), "invalid_rule"),
        "feed" => {
            https(&r.source)?;
        }
        _ => anyhow::bail!("invalid_rule"),
    }
    ensure!(
        r.observer_host_id.is_none() || c.token.as_deref().is_none_or(str::is_empty),
        "invalid_rule"
    );
    if let Some(t) = &c.token {
        ensure!(
            t.len() <= 4096 && t.bytes().all(|b| b.is_ascii_graphic()),
            "invalid_rule"
        );
    }
    Ok(())
}
pub(crate) fn router(state: AppState) -> Router {
    let routes = Router::new()
        .route("/api/hats/{hat}/work-rules", get(list))
        .route("/api/hats/{hat}/tickets/{id}/sources", get(sources))
        .route(
            "/api/hats/{hat}/tickets/{id}/sources/handoff",
            post(handoff::change.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route(
            "/api/hats/{hat}/work-rules/preview",
            post(preview.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route(
            "/api/hats/{hat}/work-rules/{id}",
            put(change.layer(middleware::from_fn(hennery_kernel::auth::require_step_up))),
        )
        .route("/api/hats/{hat}/work-intake", post(intake))
        .layer(DefaultBodyLimit::max(32 * 1024));
    hennery_kernel::auth::operator_only(routes, state.operator.clone())
        .layer(middleware::map_response(|mut r: Response| async move {
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, no-store"),
            );
            r
        }))
        .with_state(state)
}
fn response(r: Result<Value>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => match e.to_string().as_str() {
            "invalid_ticket" | "invalid_rule" | "invalid_url" | "invalid_intake" => error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Check the source and rule fields",
            ),
            "ticket_not_found" | "not_found" => error(StatusCode::NOT_FOUND, "not_found", "Not found"),
            "handoff_conflict"
            | "ticket_conflict"
            | "ticket_request_conflict"
            | "version_conflict"
            | "source_conflict" => error(StatusCode::CONFLICT, "conflict", "Reload the rule or linked ticket"),
            "observer_host_unavailable" => error(
                StatusCode::CONFLICT,
                "observer_host_unavailable",
                "Choose an active host whose default hat matches this project.",
            ),
            "tracked_repository" => error(
                StatusCode::CONFLICT,
                "tracked_repository",
                "A removed repository still has tracked tickets. Keep it until those tickets finish.",
            ),
            "observer_unavailable" => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "observer_unavailable",
                "Source observation is unavailable",
            ),
            "source_unavailable" => error(
                StatusCode::BAD_GATEWAY,
                "source_unavailable",
                "Source could not be read with the configured access",
            ),
            _ => internal(e),
        },
    }
}
fn rules(state: &AppState, hat: &str) -> Result<Vec<Saved>> {
    let conn = state.store.conn();
    let mut q = conn.prepare(&format!("{SELECT} AND hat_id=?2 ORDER BY id"))?;
    Ok(q.query_map(params![state.store.owner_id(), hat], saved)?
        .collect::<rusqlite::Result<_>>()?)
}
pub(crate) fn project_repositories_in(
    tx: &Transaction<'_>,
    store: &crate::store::Store,
    hat: &str,
    project: &str,
) -> Result<Vec<String>> {
    let mut stmt = tx.prepare(&format!("{SELECT} AND hat_id=?2 AND json_extract(config,'$.project')=?3 AND json_extract(config,'$.provider')='github' ORDER BY id"))?;
    let mut repos = std::collections::BTreeSet::new();
    for row in stmt.query_map(params![store.owner_id(), hat, project], saved)? {
        for repository in row?.rule.repositories {
            repos.insert(repository);
            if repos.len() == 128 {
                return Ok(repos.into_iter().collect());
            }
        }
    }
    Ok(repos.into_iter().collect())
}
async fn list(State(s): State<AppState>, Path(hat): Path<String>) -> Response {
    response(rules(&s, &hat).map(|r| json!({"rules":r.iter().map(Saved::view).collect::<Vec<_>>()})))
}
async fn change(
    State(s): State<AppState>,
    Path((hat, id)): Path<(String, String)>,
    ApiJson(c): ApiJson<Change>,
) -> Response {
    response(save_rule(&s, &hat, &id, c))
}
fn save_rule(s: &AppState, hat: &str, id: &str, mut c: Change) -> Result<Value> {
    c.rule.normalize()?;
    check_rule(&c, id)?;
    let rt = s
        .work_observer
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("observer_unavailable"))?;
    let mut conn = s.store.conn();
    let tx = conn.transaction()?;
    let result = save_rule_in(s.store.owner_id(), &tx, Some(rt), hat, id, c)?;
    tx.commit()?;
    Ok(result)
}
fn save_rule_in(
    owner: &str,
    tx: &Transaction<'_>,
    rt: Option<&Runtime>,
    hat: &str,
    id: &str,
    c: Change,
) -> Result<Value> {
    let now = unix_now();
    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM hats WHERE owner_id=?1 AND id=?2 AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2))",params![owner,hat],|r|r.get::<_,bool>(0))?,"not_found");
    observer_access(tx, owner, hat, c.rule.observer_host_id.as_deref())?;
    let old = tx
        .query_row(
            &format!("{SELECT} AND hat_id=?2 AND id=?3"),
            params![owner, hat, id],
            saved,
        )
        .optional()?;
    ensure!(
        old.as_ref().map_or(0, |x| x.version) == c.expected_version,
        "version_conflict"
    );
    // A changed origin never inherits a bearer previously entrusted to another service.
    let same = old.as_ref().is_some_and(|x| x.rule.same_origin(&c.rule));
    if !same && old.is_some() {
        anyhow::bail!("source_conflict");
    }
    if let Some(old) = &old {
        for removed in old
            .rule
            .repositories
            .iter()
            .filter(|repo| !c.rule.repositories.contains(repo))
        {
            let prefix = format!("https://github.com/{removed}/");
            ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM native_work_observations o JOIN native_work_links l ON l.owner_id=o.owner_id AND l.hat_id=o.hat_id AND l.url=o.url JOIN work_tickets t ON t.owner_id=l.owner_id AND t.hat_id=l.hat_id AND t.id=l.ticket_id WHERE o.owner_id=?1 AND o.hat_id=?2 AND o.rule=?3 AND substr(o.url,1,length(?4))=?4 AND t.status NOT IN ('done','cancelled'))", params![owner,hat,id,prefix], |row| row.get::<_,bool>(0))?, "tracked_repository");
        }
    }
    let key_changed = c.token.is_some() || c.rule.observer_host_id.is_some();
    let credential = match c.token {
        Some(t) if !t.is_empty() => Some(crypto::seal(
            &rt.context("observer_unavailable")?.key,
            &credential_id(hat, id),
            "native_work_rules.token",
            t.as_bytes(),
        )),
        Some(_) => None,
        None if c.rule.observer_host_id.is_some() => None,
        None => old.as_ref().and_then(|row| row.credential.clone()),
    };
    ensure!(
        c.rule.provider != "github" || !c.rule.enabled || c.rule.observer_host_id.is_some() || credential.is_some(),
        "invalid_rule"
    );
    let version = c.expected_version + 1;
    let key = if key_changed {
        rt.filter(|_| credential.is_some()).map(|r| r.key.version())
    } else {
        old.as_ref().and_then(|r| r.key_version)
    };
    tx.execute("INSERT INTO native_work_rules(owner_id,hat_id,id,version,config,starts_at,credential,key_version) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
      ON CONFLICT(owner_id,hat_id,id) DO UPDATE SET version=excluded.version,config=excluded.config,credential=excluded.credential,key_version=excluded.key_version,starts_at=CASE WHEN json_extract(native_work_rules.config,'$.enabled')=0 AND json_extract(excluded.config,'$.enabled')=1 THEN excluded.starts_at ELSE native_work_rules.starts_at END,repository_coverage=json_object(),last_checked_at=NULL,last_attempted_at=NULL,coverage_through=NULL,issue=NULL,next_check=0 WHERE owner_id=?1 AND hat_id=?2",
      params![owner,hat,id,version,serde_json::to_string(&c.rule)?,now,credential,key])?;
    let result = tx
        .query_row(
            &format!("{SELECT} AND hat_id=?2 AND id=?3"),
            params![owner, hat, id],
            saved,
        )?
        .view();
    Ok(result)
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    url: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    external_owner: Option<String>,
    #[serde(default)]
    criteria: Vec<String>,
    revision: String,
    #[serde(default)]
    observation: String,
}
impl Item {
    fn validate(&self) -> Result<()> {
        https(&self.url)?;
        ensure!(
            valid_text(&self.title, 500)
                && self.description.len() <= 32768
                && valid_text(&self.revision, 512)
                && self.criteria.len() <= 64
                && self.criteria.iter().all(|s| valid_text(s, 1024))
                && self.observation.len() <= 4096
                && self.external_owner.as_ref().is_none_or(|s| valid_text(s, 256)),
            "source_unavailable"
        );
        Ok(())
    }
}
fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
fn new_ticket(rule: &Rule, item: &Item, key: &str) -> Result<CreateTicket> {
    let mut criteria = item.criteria.clone();
    if !criteria.contains(&rule.finish) {
        criteria.push(rule.finish.clone());
    }
    Ok(serde_json::from_value(
        json!({"request_key":key,"project":rule.project,"title":item.title,"description":item.description,"authority":rule.authority,"criteria":criteria.iter().map(|text|json!({"text":text})).collect::<Vec<_>>(),"source":{"provider":rule.provider,"url":item.url}}),
    )?)
}
fn patch(
    tx: &Transaction<'_>,
    store: &crate::store::Store,
    t: &Ticket,
    key: String,
    status: &str,
    next: &str,
) -> Result<Ticket> {
    let change: UpdateTicket = serde_json::from_value(
        json!({"request_key":key,"expected_version":t.version,"status":status,"next_action":next}),
    )?;
    store.update_ticket_in(tx, &t.hat_id, &t.id, "source-observer", &change)
}
pub(crate) fn start(state: &AppState) {
    if state.work_observer.is_none() {
        return;
    }
    use futures::{StreamExt, stream::FuturesUnordered};
    let s = state.clone();
    tokio::spawn(async move {
        let mut next = tokio::time::interval(Duration::from_secs(10));
        next.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut active = std::collections::BTreeSet::new();
        let mut scans = FuturesUnordered::new();
        loop {
            tokio::select! {
                ()=s.shutdown.cancelled()=>return,
                Some(key)=scans.next(), if !scans.is_empty()=>{active.remove(&key);},
                _=next.tick()=>match due_rules(&s){
                    Ok(rules)=>for rule in rules {
                        if active.len()>=4 { break; }
                        if active.insert((rule.hat.clone(),rule.id.clone())) {
                            scans.push(observe(&s,rule));
                        }
                    },
                    Err(err)=>tracing::warn!(%err,"could not load Work rules"),
                },
            }
        }
    });
}

fn due_rules(s: &AppState) -> Result<Vec<Saved>> {
    let conn = s.store.conn();
    let mut q = conn.prepare(&format!(
        "{SELECT} AND (json_extract(config,'$.enabled')=1 OR EXISTS(
             SELECT 1 FROM native_work_observations o JOIN native_work_links l ON l.owner_id=o.owner_id AND l.hat_id=o.hat_id AND l.url=o.url
             JOIN work_tickets t ON t.id=l.ticket_id AND t.owner_id=l.owner_id AND t.hat_id=l.hat_id
             WHERE o.owner_id=r.owner_id AND o.hat_id=r.hat_id AND o.rule=r.id AND t.status NOT IN ('done','cancelled')
             )) AND next_check<=?2 ORDER BY next_check,id LIMIT 16"
    ))?;
    Ok(q.query_map(params![s.store.owner_id(), unix_now()], saved)?
        .collect::<rusqlite::Result<_>>()?)
}

async fn observe(s: &AppState, r: Saved) -> (String, String) {
    let result = async {
        let rt = s.work_observer.as_ref().context("missing_observer")?;
        let token = r.token(rt)?;
        let snapshot = tokio::time::timeout(
            Duration::from_secs(240),
            provider::scan(rt, &r, token.as_deref().map(Vec::as_slice), s),
        )
        .await??;
        reconcile::apply_coverage(
            &s.store,
            &r,
            &snapshot.items,
            snapshot.gap.as_deref(),
            snapshot.repositories,
        )
    }
    .await;
    if let Err(e) = result {
        let reason = provider::failure(&e);
        if let Err(err)=s.store.conn().execute("UPDATE native_work_rules SET repository_coverage=json_object(),last_attempted_at=?5,next_check=?5+120,issue=?6 WHERE owner_id=?1 AND hat_id=?2 AND id=?3 AND version=?4 AND scan_epoch=?7",params![s.store.owner_id(),r.hat,r.id,r.version,unix_now(),reason,r.scan_epoch]){tracing::warn!(%err,"could not record Work observation gap");}
    }
    (r.hat, r.id)
}
async fn intake(State(s): State<AppState>, Path(hat): Path<String>, ApiJson(req): ApiJson<Intake>) -> Response {
    response(import(&s, &hat, req, "operator", |_, _| Ok(())).await.map(|t| json!(t)))
}
pub(crate) async fn import(
    s: &AppState,
    hat: &str,
    req: Intake,
    actor: &str,
    guard: impl Fn(&Transaction<'_>, Option<&Ticket>) -> Result<()>,
) -> Result<Ticket> {
    let mut req = req;
    req.url = normalized(&req.url)?;
    ensure!(req.related_urls.len() <= 16, "invalid_intake");
    let mut related = std::collections::BTreeSet::new();
    for raw in &req.related_urls {
        let url = normalized(raw)?;
        if url != req.url {
            related.insert(url);
        }
    }
    let url = https(&req.url)?;
    let signature = digest(
        &json!([
            req.url,
            req.project,
            req.title,
            req.ticket_id,
            req.rule_id,
            req.original_request,
            related
        ])
        .to_string(),
    );
    let replay = |tx: &Transaction<'_>| -> Result<Option<Ticket>> {
        let rec = tx
            .query_row(
                "SELECT digest,ticket_id FROM native_work_imports WHERE owner_id=?1 AND hat_id=?2 AND request_key=?3",
                params![s.store.owner_id(), hat, req.request_key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        rec.map(|(hash, id)| {
            ensure!(hash == signature, "version_conflict");
            s.store.get_ticket_in(tx, hat, &id)
        })
        .transpose()
    };
    {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        guard(&tx, None)?;
        if let Some(t) = replay(&tx)? {
            return Ok(t);
        }
    }

    ensure!(
        valid_text(&req.project, 128) && valid_text(&req.request_key, 128),
        "invalid_intake"
    );
    let rt = s
        .work_observer
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("observer_unavailable"))?;
    let all = rules(s, hat)?;
    let gh = provider::object_url(&url);
    let mut chosen: Option<&Saved> = None;
    let mut source_rule = None;
    let mut item = None;
    for r in all.iter().filter(|r| {
        r.rule.enabled && r.rule.project == req.project && req.rule_id.as_ref().is_none_or(|id| id == &r.id)
    }) {
        let found = if let Some((repo, number, kind)) = &gh
            && r.rule.provider == "github"
            && r.rule.repositories.contains(repo)
        {
            let tok = r.token(rt)?;
            Some(
                provider::github_object(rt, s, Some(r), repo, *number, kind, tok.as_deref().map(Vec::as_slice))
                    .await
                    .map_err(|_| anyhow::anyhow!("source_unavailable"))?,
            )
        } else if r.rule.provider == "feed" {
            let tok = r.token(rt)?;
            let snapshot = provider::feed(rt, &r.rule.source, tok.as_deref().map(Vec::as_slice))
                .await
                .map_err(|_| anyhow::anyhow!("source_unavailable"))?;
            snapshot
                .items
                .into_iter()
                .find(|i| normalized(&i.url).is_ok_and(|url| url == req.url))
        } else {
            None
        };
        if let Some(found) = found {
            if (r.rule.author.is_empty() || r.rule.author.eq_ignore_ascii_case(&found.author))
                && (r.rule.include_existing || found.created_at >= r.starts)
            {
                if let Some(other) = chosen {
                    ensure!(
                        other.rule.finish == r.rule.finish
                            && other.rule.authority == r.rule.authority
                            && item
                                .as_ref()
                                .is_some_and(|known: &Item| known.external_owner == found.external_owner
                                    && known.criteria == found.criteria),
                        "source_conflict"
                    );
                } else {
                    chosen = Some(r);
                    item = Some(found);
                    source_rule = Some(r);
                }
            } else if item.is_none() {
                item = Some(found);
                source_rule = Some(r);
            }
        }
    }
    ensure!(req.rule_id.is_none() || chosen.is_some(), "invalid_intake");
    let fallback = Rule {
        project: req.project.clone(),
        name: String::new(),
        provider: if gh.is_some() { "github" } else { "link" }.into(),
        source: String::new(),
        repositories: vec![],
        observer_host_id: None,
        author: String::new(),
        finish: "Confirm the requested result with the operator or current source evidence".into(),
        authority: "Observe and prepare work; external writes require explicit authority".into(),
        include_existing: true,
        enabled: false,
    };
    let mut item = match (item, gh) {
        (Some(item), _) => item,
        (None, Some((repo, number, kind))) => {
            provider::github_object(rt, s, None, &repo, number, &kind, None)
                .await.map_err(|_| anyhow::anyhow!("source_unavailable"))?
        }
        (None, None) => Item {
            url: req.url.clone(),
            title: req.title.clone().unwrap_or_else(|| format!("Review {}", url.host_str().unwrap_or("linked source"))),
            description: "Linked source. A worker with authorized access must obtain and verify its current description and criteria.".into(),
            author: String::new(),
            created_at: 0,
            external_owner: None,
            criteria: Vec::new(),
            revision: "manual".into(),
            observation: "Linked without verified source access".into(),
        },
    };
    if let Some(title) = &req.title {
        item.title.clone_from(title);
    }
    item.validate()?;
    let mut conn = s.store.conn();
    let tx = conn.transaction()?;
    guard(&tx, None)?;
    if let Some(t) = replay(&tx)? {
        return Ok(t);
    }
    if let Some(r) = source_rule {
        observer_access(&tx, s.store.owner_id(), hat, r.rule.observer_host_id.as_deref())?;
        ensure!(
            tx.query_row(
                &format!("{SELECT} AND hat_id=?2 AND id=?3"),
                params![s.store.owner_id(), hat, r.id],
                saved
            )
            .optional()?
            .is_some_and(|x| x.version == r.version && x.rule.enabled && x.scan_epoch == r.scan_epoch),
            "version_conflict"
        );
    }
    let mut create = new_ticket(chosen.map_or(&fallback, |r| &r.rule), &item, &req.request_key)?;
    create.original_request = req.original_request;
    let canonical = normalized(&item.url)?;
    let existing = object_ticket(&tx, &s.store, hat, &canonical)?;
    let mut t = if let Some(id) = req.ticket_id.as_ref().or(existing.as_ref()) {
        s.store.get_ticket_in(&tx, hat, id)?
    } else {
        s.store.create_ticket_in(&tx, hat, actor, &create)?
    };
    ensure!(t.project == req.project, "source_conflict");
    link_ticket(&tx, &s.store, hat, &t.id, &item.url)?;
    for url in &related {
        link_ticket(&tx, &s.store, hat, &t.id, url)?;
    }
    tx.execute(
        "INSERT INTO native_work_imports(owner_id,hat_id,request_key,digest,ticket_id) VALUES(?1,?2,?3,?4,?5)",
        params![s.store.owner_id(), hat, req.request_key, signature, t.id],
    )?;
    if let Some(r) = source_rule {
        observer_access(&tx, s.store.owner_id(), hat, r.rule.observer_host_id.as_deref())?;
        // A manual association must not move this rule's existing observation
        // to a secondary ticket. All attached cards read the same object facts.
        let prior: Option<String> = tx
            .query_row(
                "SELECT ticket_id FROM native_work_observations WHERE owner_id=?1 AND hat_id=?2 AND rule=?3 AND url=?4",
                params![s.store.owner_id(), hat, r.id, canonical],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if prior.as_ref().is_none_or(|id| id == &t.id) {
            tx.execute(
                "UPDATE native_work_rules SET scan_epoch=scan_epoch+1 WHERE owner_id=?1 AND hat_id=?2 AND id=?3",
                params![s.store.owner_id(), hat, r.id],
            )?;
            record_observation(&tx, &s.store, r, &item, &canonical, &t, item.external_owner.is_some())?;
        }
    } else if item.revision != "manual" {
        if let Some(steward) = &item.external_owner {
            handoff::hold(&tx, &s.store, hat, &canonical, steward)?;
        }
        tx.execute(
            "INSERT INTO native_work_intake_observations(owner_id,hat_id,url,steward,detail) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(owner_id,hat_id,url) DO UPDATE SET steward=excluded.steward,detail=excluded.detail WHERE owner_id=?1 AND hat_id=?2",
            params![
                s.store.owner_id(),
                hat,
                canonical,
                item.external_owner,
                item.observation
            ],
        )?;
    }
    let steward=tx.query_row("SELECT steward FROM native_work_external_stewards WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 ORDER BY steward LIMIT 1",
        params![s.store.owner_id(),hat,t.id],|row|row.get::<_,String>(0)).optional()?;
    t = s.store.get_ticket_in(&tx, hat, &t.id)?;
    if let Some(steward) = steward
        && t.status == "queued"
    {
        let reason = observe_only(&steward);
        match patch(
            &tx,
            &s.store,
            &t,
            format!("steward-{}", digest(&json!([t.id, t.version, canonical]).to_string())),
            "waiting",
            &reason,
        ) {
            Ok(updated) => t = updated,
            Err(e)
                if matches!(
                    e.to_string().as_str(),
                    "ticket_active_attempt" | "ticket_effect_uncertain"
                ) => {}
            Err(e) => return Err(e),
        }
    }
    guard(&tx, Some(&t))?;
    tx.commit()?;
    Ok(t)
}

/// Matches every [`observe_only`] reason in SQL `LIKE`, so reconciliation can
/// resume such a ticket once no steward remains.
pub(crate) const OBSERVE_ONLY_PATTERN: &str = "Observe only. % owns changes to a linked object.";
pub(crate) fn observe_only(steward: &str) -> String {
    format!("Observe only. {steward} owns changes to a linked object.")
}

pub(crate) fn is_github_pull(raw: &str) -> bool {
    https(raw)
        .ok()
        .and_then(|u| provider::object_url(&u))
        .is_some_and(|(_, _, kind)| kind == "pull")
}
pub(crate) fn normalized(raw: &str) -> Result<String> {
    let mut url = https(raw)?;
    url.set_fragment(None);
    if let Some((repo, number, kind)) = provider::object_url(&url) {
        return Ok(format!("https://github.com/{repo}/{kind}/{number}"));
    }
    Ok(url.into())
}
fn object_ticket(tx: &Transaction<'_>, store: &crate::store::Store, hat: &str, url: &str) -> Result<Option<String>> {
    Ok(tx.query_row("SELECT coalesce((SELECT ticket_id FROM native_work_links WHERE owner_id=?1 AND hat_id=?2 AND url=?3 AND owns_object=1),
        (SELECT id FROM work_tickets WHERE owner_id=?1 AND hat_id=?2 AND json_extract(body,'$.source.url')=?3))",params![store.owner_id(),hat,url],|r|r.get(0))?)
}
pub(crate) fn link_ticket(
    tx: &Transaction<'_>,
    store: &crate::store::Store,
    hat: &str,
    ticket_id: &str,
    url: &str,
) -> Result<()> {
    let url = normalized(url)?;
    let target = store.get_ticket_in(tx, hat, ticket_id)?;
    // An explicit link tracks the object again after its ticket was deleted.
    tx.execute(
        "DELETE FROM work_deleted_sources WHERE owner_id=?1 AND hat_id=?2 AND url=?3",
        params![store.owner_id(), hat, url],
    )?;
    let primary = object_ticket(tx, store, hat, &url)?;
    let mut own = primary.as_deref().is_none_or(|id| id == ticket_id);
    if let Some(primary) = primary.as_ref().filter(|_| !own) {
        let previous = store.get_ticket_in(tx, hat, primary)?;
        ensure!(previous.project == target.project, "source_conflict");
        // A finished ticket can never hand the object off, so the linking
        // ticket takes ownership instead of waiting for it.
        own = matches!(previous.status.as_str(), "done" | "cancelled");
        tx.execute("INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
            params![store.owner_id(),hat,url,primary,!own])?;
        if own {
            tx.execute(
                "UPDATE native_work_links SET owns_object=0 WHERE owner_id=?1 AND hat_id=?2 AND url=?3 AND owns_object=1",
                params![store.owner_id(), hat, url],
            )?;
            let facts = json!({"source":url,"previous":primary,"steward":ticket_id});
            // Only the finished ticket records the transfer: the linking
            // ticket's version stays as its session last read it.
            store.ticket_fact_in(tx, hat, primary, "controller", "Source ownership transferred", &facts)?;
        }
    }
    tx.execute(
        "INSERT INTO native_work_links(owner_id,hat_id,url,ticket_id,owns_object) VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(owner_id,hat_id,url,ticket_id) DO UPDATE SET owns_object=max(owns_object,excluded.owns_object)",
        params![store.owner_id(), hat, url, ticket_id, own],
    )?;
    Ok(())
}
pub(crate) fn ticket_links_in(tx: &Transaction<'_>, store: &crate::store::Store, hat: &str, id: &str) -> Result<Value> {
    let t = store.get_ticket_in(tx, hat, id)?;
    let mut q=tx.prepare("SELECT l.url,
        (SELECT group_concat(DISTINCT steward) FROM native_work_external_stewards s WHERE s.owner_id=l.owner_id AND s.hat_id=l.hat_id AND s.ticket_id=l.ticket_id AND s.url=l.url),
        (SELECT group_concat(DISTINCT detail) FROM (
            SELECT detail FROM native_work_observations o WHERE o.owner_id=l.owner_id AND o.hat_id=l.hat_id AND o.url=l.url
            UNION SELECT detail FROM native_work_intake_observations i WHERE i.owner_id=l.owner_id AND i.hat_id=l.hat_id AND i.url=l.url))
        ,(SELECT group_concat(DISTINCT c.issue) FROM native_work_object_coverage c WHERE c.owner_id=l.owner_id AND c.hat_id=l.hat_id AND c.url=l.url)
        ,(SELECT min(c.last_checked_at) FROM native_work_object_coverage c WHERE c.owner_id=l.owner_id AND c.hat_id=l.hat_id AND c.url=l.url)
        ,(SELECT min(c.through) FROM native_work_object_coverage c WHERE c.owner_id=l.owner_id AND c.hat_id=l.hat_id AND c.url=l.url AND c.issue IS NOT NULL)
        FROM native_work_links l WHERE l.owner_id=?1 AND l.hat_id=?2 AND l.ticket_id=?3 ORDER BY l.url")?;
    let mut items=q.query_map(params![store.owner_id(),hat,id],|r|Ok(json!({"url":r.get::<_,String>(0)?,"external_owner":r.get::<_,Option<String>>(1)?,"observation":r.get::<_,Option<String>>(2)?.unwrap_or_default(),"issue":r.get::<_,Option<String>>(3)?,"last_checked_at":r.get::<_,Option<i64>>(4)?,"coverage_gap_since":r.get::<_,Option<i64>>(5)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for source in &mut items {
        handoff::project(tx, store, hat, id, source)?;
    }
    if let Some(source) = t.source
        && !items.iter().any(|i| i["url"] == source.url)
    {
        items.push(json!({"url":source.url,"external_owner":null,"observation":""}));
    }
    Ok(json!({"sources":items}))
}
async fn sources(State(s): State<AppState>, Path((hat, id)): Path<(String, String)>) -> Response {
    response((|| {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        ticket_links_in(&tx, &s.store, &hat, &id)
    })())
}
#[derive(Deserialize)]
struct Preview {
    #[serde(default)]
    id: Option<String>,
    #[serde(flatten)]
    change: Change,
}
async fn preview(State(s): State<AppState>, Path(hat): Path<String>, ApiJson(p): ApiJson<Preview>) -> Response {
    response(preview_rule(&s, &hat, p).await)
}
async fn preview_rule(s: &AppState, hat: &str, mut p: Preview) -> Result<Value> {
    p.change.rule.normalize()?;
    observer_access(
        &s.store.conn(),
        s.store.owner_id(),
        hat,
        p.change.rule.observer_host_id.as_deref(),
    )?;
    let id = p.id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    check_rule(&p.change, &id)?;
    let rt = s.work_observer.as_ref().context("observer_unavailable")?;
    let previous = rules(s, hat)?.into_iter().find(|r| r.id == id);
    ensure!(
        previous.as_ref().is_none_or(|r| r.rule.same_origin(&p.change.rule)),
        "source_conflict"
    );
    ensure!(
        previous.as_ref().map_or(0, |r| r.version) == p.change.expected_version,
        "version_conflict"
    );
    let r = Saved {
        repository_coverage: Coverage::new(),
        id,
        hat: hat.into(),
        version: 0,
        rule: p.change.rule.clone(),
        starts: previous
            .as_ref()
            .filter(|x| x.rule.enabled || !p.change.rule.enabled)
            .map_or_else(unix_now, |x| x.starts),
        credential: None,
        key_version: None,
        last_checked: None,
        scan_epoch: 0,
        next_check: 0,
        coverage_through: None,
        last_attempted: None,
        issue: None,
    };
    let previous_token = previous
        .as_ref()
        .filter(|_| r.rule.observer_host_id.is_none())
        .map(|x| x.token(rt))
        .transpose()?
        .flatten();
    let token = p
        .change
        .token
        .as_deref()
        .map(str::as_bytes)
        .or_else(|| previous_token.as_deref().map(Vec::as_slice))
        .filter(|t| !t.is_empty());
    let snapshot = provider::scan(rt, &r, token, s)
        .await
        .map_err(|_| anyhow::anyhow!("source_unavailable"))?;
    let candidates: Vec<_> = snapshot
        .items
        .into_iter()
        .filter(|i| {
            (r.rule.author.is_empty() || r.rule.author.eq_ignore_ascii_case(&i.author))
                && (r.rule.include_existing || i.created_at >= r.starts)
        })
        .collect();
    let mut conn = s.store.conn();
    let tx = conn.transaction()?;
    let mut existing = 0;
    for item in &candidates {
        if object_ticket(&tx, &s.store, hat, &normalized(&item.url)?)?.is_some() {
            existing += 1;
        }
    }
    observer_access(&tx, s.store.owner_id(), hat, r.rule.observer_host_id.as_deref())?;
    Ok(
        json!({"accessible_repositories":snapshot.repositories.values().filter(|c|c.issue.is_none()).count(),"matches":candidates.len(),"existing":existing,"examples":candidates.iter().take(5).map(|i|&i.title).collect::<Vec<_>>(),"issue":snapshot.gap}),
    )
}

pub struct KeyProbe {
    row: String,
    version: u32,
    blob: Vec<u8>,
}
impl KeyProbe {
    pub fn check(&self, key: &hennery_gateway::key::MasterKey) -> Result<()> {
        crypto::open(key, &self.row, "native_work_rules.token", self.version, &self.blob)
            .map(drop)
            .context("restore the collector key used for the stored Work rule credential")
    }
}
pub fn key_probe(store: &crate::store::Store) -> Result<Option<KeyProbe>> {
    Ok(store.conn().query_row("SELECT hat_id,id,key_version,credential FROM native_work_rules WHERE owner_id=?1 AND credential IS NOT NULL ORDER BY version DESC LIMIT 1",[store.owner_id()],|r|Ok(KeyProbe{row:credential_id(&r.get::<_,String>(0)?,&r.get::<_,String>(1)?),version:r.get(2)?,blob:r.get(3)?})).optional()?)
}

pub(crate) fn project_rule_configs_in(
    tx: &Transaction<'_>,
    owner: &str,
    hat: &str,
    project: &str,
) -> Result<Vec<Value>> {
    let mut q = tx.prepare(&format!(
        "{SELECT} AND hat_id=?2 AND json_extract(config,'$.project')=?3 ORDER BY id"
    ))?;
    q.query_map(params![owner, hat, project], saved)?
        .map(|row| {
            let row = row?;
            let mut v = json!(row.rule);
            if row.rule.provider == "feed" {
                v.as_object_mut().unwrap().remove("source");
            }
            v["id"] = json!(row.id);
            v["expected_version"] = json!(row.version);
            v["has_token"] = json!(row.credential.is_some());
            Ok(v)
        })
        .collect()
}

pub(crate) fn apply_config_rule_in(
    tx: &Transaction<'_>,
    owner: &str,
    hat: &str,
    id: &str,
    project: &str,
    config: &Value,
) -> Result<()> {
    ensure!(
        config.as_object().is_some_and(|o| o.keys().all(|k| matches!(
            k.as_str(),
            "project"
                | "expected_version"
                | "name"
                | "provider"
                | "source"
                | "repositories"
                | "observer_host_id"
                | "author"
                | "finish"
                | "authority"
                | "include_existing"
                | "enabled"
        ))),
        "invalid"
    );
    let mut c: Change = serde_json::from_value(config.clone())?;
    ensure!(c.rule.project == project, "invalid");
    if c.rule.provider == "feed" {
        if c.rule.source.is_empty() && c.expected_version > 0 {
            c.rule.source=tx.query_row("SELECT json_extract(config,'$.source') FROM native_work_rules WHERE owner_id=?1 AND hat_id=?2 AND id=?3 AND version=?4 AND json_extract(config,'$.project')=?5 AND json_extract(config,'$.provider')='feed'",params![owner,hat,id,c.expected_version,project],|row|row.get(0)).optional()?.context("conflict")?;
        } else {
            let url = https(&c.rule.source)?;
            ensure!(url.query().is_none() && url.fragment().is_none(), "invalid");
        }
    }
    c.rule.normalize()?;
    check_rule(&c, id)?;
    save_rule_in(owner, tx, None, hat, id, c)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_gateway::key::MasterKey;
    #[test]
    fn legacy_sources_and_repository_lists_share_canonical_identity() {
        let mut rule: Rule = serde_json::from_value(json!({"name":"PRs","project":"p","provider":"github","source":"TEAM/One","finish":"Merge","authority":"Read","enabled":true,"include_existing":false})).unwrap();
        rule.normalize().unwrap();
        assert_eq!(rule.repositories, ["team/one"]);
        rule.repositories.extend(["TEam/ONE".into(), "TEAM/Two".into()]);
        rule.normalize().unwrap();
        assert_eq!(rule.repositories, ["team/one", "team/two"]);
        rule.repositories.push("../secrets".into());
        assert!(rule.normalize().is_err());
    }

    #[test]
    fn startup_verifies_a_work_credential_even_if_the_gateway_has_no_connections() {
        let s = crate::store::Store::open_in_memory().unwrap();
        assert!(key_probe(&s).unwrap().is_none());
        let hat: String = s
            .conn()
            .query_row("SELECT id FROM hats WHERE owner_id=?1", [s.owner_id()], |r| r.get(0))
            .unwrap();
        let key = MasterKey::from_bytes([1; 32]);
        let id = "rule";
        let bytes = crypto::seal(&key, &credential_id(&hat, id), "native_work_rules.token", b"fixture");
        s.conn().execute("INSERT INTO native_work_rules(id,owner_id,hat_id,version,config,credential,key_version,starts_at) VALUES(?1,?2,?3,1,'{}',?4,?5,1)",params![id,s.owner_id(),hat,bytes,key.version()]).unwrap();
        key_probe(&s).unwrap().unwrap().check(&key).unwrap();
        assert!(
            key_probe(&s)
                .unwrap()
                .unwrap()
                .check(&MasterKey::from_bytes([2; 32]))
                .is_err()
        );
    }
}
