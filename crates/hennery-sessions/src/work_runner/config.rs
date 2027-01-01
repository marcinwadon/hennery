//! Conversation-scoped Work settings. Session tools can only persist a proposal.
//! Operator decisions revalidate the exact settings in the same transaction as the write.
use super::{Runner, api, runner_in};
use crate::{AppState, delegation::SessionToolContext, store::Store};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Extension, Router,
    extract::{Path, State},
    handler::Handler,
    middleware,
    response::Response,
    routing::{get, post},
};
use hennery_gateway::identity::SessionIdentity;
use hennery_kernel::{auth, operator::Authenticated};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn access(
    tx: &Transaction<'_>,
    store: &Store,
    identity: &SessionIdentity,
    write: bool,
) -> Result<SessionToolContext> {
    let c = store.file_tool_context_in(tx, identity, write)?.context("not_found")?;
    ensure!(
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_config_session_grants g WHERE owner_id=?1 AND session_id=?2
        AND EXISTS(SELECT 1 FROM sessions WHERE owner_id=?1 AND id=?2 AND delegated_child=0)
        AND NOT EXISTS(SELECT 1 FROM work_attempts WHERE owner_id=?1 AND session_id=?2))",
            params![store.owner_id(), c.session_id()],
            |r| r.get::<_, bool>(0)
        )?,
        "not_found"
    );
    ensure!(
        crate::delegation_runtime::same_hat_in(tx, store.owner_id(), c.host_id(), c.hat_id(), c.canonical_cwd())?,
        "not_found"
    );
    Ok(c)
}
pub(crate) fn context(store: &Store, identity: &SessionIdentity, write: bool) -> Result<SessionToolContext> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    access(&tx, store, identity, write)
}

pub(crate) fn handles(name: &str) -> bool {
    matches!(name, "work_config_read" | "work_config_propose" | "work_config_status")
}

pub(crate) fn discovery() -> Vec<Value> {
    let string = json!({"type":"string"});
    vec![
        json!({"name":"work_config_read","description":"Read Work settings for a project in this conversation’s hat. Omit project to inspect the default and discover project names. The session host, directory and agent are suggested runner values. Saved feed addresses and credentials are withheld.","inputSchema":{"type":"object","properties":{"project":string},"additionalProperties":false}}),
        json!({"name":"work_config_propose","description":"Propose a Work configuration change requested by the operator in this turn. Read current settings first. The operator reviews each change in this conversation. Use kind runner with config {host_id,agent,cwd,enabled,concurrency,revision,quick_request_authority?,session_config?}; revision=0 to create. session_config accepts {model?,mode?,effort?:{axis:effort|reasoning_effort,value}}. Use exact runtime catalog IDs. Omit session_config to keep current settings or use {} to clear. Only operator approval applies changes. Use kind rule with config {project,expected_version,name,provider,source?,repositories?,observer_host_id?,author,finish,authority,include_existing,enabled}; target_id is the existing rule ID, omit on create. Use host gh for GitHub; never submit credentials or private feed access URLs. Omit source to keep an existing feed. Use kind categories with config {expected:{labels,milestones},change:{kind:label|milestone,action:create|rename|delete,name,new_name?}}. Separate changes from this turn can be confirmed together.","inputSchema":{"type":"object","properties":{"project":string,"request_key":string,"kind":{"enum":["runner","rule","categories"]},"target_id":string,"config":{"type":"object","properties":{"session_config":{"type":"object","description":"Optional runner-only launch overrides","additionalProperties":false,"properties":{"model":string,"mode":string,"effort":{"type":"object","additionalProperties":false,"required":["axis","value"],"properties":{"axis":{"enum":["effort","reasoning_effort"]},"value":string}}}}}}},"required":["request_key","project","kind","config"],"additionalProperties":false}}),
        json!({"name":"work_config_status","description":"Read the decision on a Work configuration proposal created by this session. Use the id returned by work_config_propose. Returns pending, accepted or dismissed without exposing configuration content. This tool cannot decide a proposal.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{"proposal_id":{"type":"string","format":"uuid"}},"required":["proposal_id"],"additionalProperties":false}}),
    ]
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    project: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    proposal_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    project: String,
    kind: String,
    target_id: Option<String>,
    config: Value,
    request_key: String,
}

pub(crate) fn execute(store: &Store, identity: &SessionIdentity, name: &str, args: Value) -> Result<Value> {
    ensure!(args.to_string().len() <= 32768, "invalid");
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    let c = access(&tx, store, identity, name == "work_config_propose")?;
    let out = match name {
        "work_config_read" => {
            let read: Read = serde_json::from_value(args)?;
            let project = read.project.as_deref().unwrap_or("default");
            let projects = super::projects_in(&tx, store.owner_id(), c.hat_id())?;
            let mut q=tx.prepare("SELECT id,name FROM hosts WHERE owner_id=?1 AND default_hat_id=?2 AND revoked_at IS NULL ORDER BY name,id")?;
            let hosts = q
                .query_map(params![store.owner_id(), c.hat_id()], |r| {
                    Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            json!({"project":project,"hat_id":c.hat_id(),"projects":projects,"observer_hosts":hosts,"session":{"host_id":c.host_id(),"cwd":c.canonical_cwd(),"agent":c.agent()},"runner":runner_in(&tx,store.owner_id(),c.hat_id(),project)?,"rules":crate::work_rules::project_rule_configs_in(&tx,store.owner_id(),c.hat_id(),project)?,"categories":store.ticket_categories_in(&tx,c.hat_id(),project)?})
        }
        "work_config_propose" => {
            let (turn, _) = super::tools::operator_turn(&tx, store, &c)?.context("operator_required")?;
            let hash = hex::encode(Sha256::digest(args.to_string().as_bytes()));
            propose_in(
                &tx,
                store,
                c.hat_id(),
                c.session_id(),
                &turn,
                &hash,
                serde_json::from_value(args)?,
            )?
        }
        "work_config_status" => {
            let status: Status = serde_json::from_value(args).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
            ensure!(uuid::Uuid::parse_str(&status.proposal_id).is_ok(), "invalid_arguments");
            proposal_status_in(&tx, store, c.hat_id(), c.session_id(), &status.proposal_id)?
        }
        _ => bail!("invalid"),
    };
    tx.commit()?;
    Ok(out)
}

fn proposal_status_in(tx: &Transaction<'_>, store: &Store, hat: &str, session: &str, id: &str) -> Result<Value> {
    tx.query_row(
        "SELECT project,kind,status,created_at FROM work_config_proposals
         WHERE owner_id=?1 AND hat_id=?2 AND session_id=?3 AND id=?4",
        params![store.owner_id(), hat, session, id],
        |r| {
            Ok(json!({
                "id": id, "project": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?, "created_at": r.get::<_, i64>(3)?,
            }))
        },
    )
    .optional()?
    .context("not_found")
}

fn propose_in(
    tx: &Transaction<'_>,
    store: &Store,
    hat: &str,
    session: &str,
    turn: &str,
    hash: &str,
    change: Change,
) -> Result<Value> {
    let owner = store.owner_id();
    ensure!(
        !change.request_key.trim().is_empty()
            && change.request_key.len() <= 160
            && !change.project.trim().is_empty()
            && change.project.len() <= 1024,
        "invalid"
    );
    if let Some((id,status,prior))=tx.query_row("SELECT id,status,request_hash FROM work_config_proposals WHERE owner_id=?1 AND hat_id=?2 AND session_id=?3 AND request_key=?4",params![owner,hat,session,change.request_key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?{
        ensure!(prior==hash,"conflict");
        return Ok(json!({"id":id,"status":status,"project":change.project}));
    }
    let pending: i64 = tx.query_row(
        "SELECT count(*) FROM work_config_proposals WHERE owner_id=?1 AND session_id=?2 AND status='pending'",
        params![owner, session],
        |r| r.get(0),
    )?;
    ensure!(pending < 32, "work_proposal_limit");
    let id = uuid::Uuid::now_v7().to_string();
    let target = match change.kind.as_str() {
        "rule" => Some(change.target_id.as_deref().unwrap_or(&id)),
        _ => {
            ensure!(change.target_id.is_none(), "invalid");
            None
        }
    };
    // Exercise the same validators, including scoped uniqueness and revisions,
    // without committing grants, ticket changes, or any of the settings.
    tx.execute_batch("SAVEPOINT validate_work_config")?;
    let validation = apply(
        tx,
        store,
        hat,
        &id,
        &change.project,
        &change.kind,
        target,
        &change.config,
    );
    tx.execute_batch("ROLLBACK TO validate_work_config; RELEASE validate_work_config")?;
    validation?;
    tx.execute("INSERT INTO work_config_proposals(owner_id,hat_id,session_id,id,project,kind,target_id,config,request_key,request_hash,turn_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",params![owner,hat,session,id,change.project,change.kind,target,change.config.to_string(),change.request_key,hash,turn])?;
    Ok(json!({"id":id,"status":"pending","project":change.project}))
}

#[allow(clippy::too_many_arguments)]
fn apply(
    tx: &Transaction<'_>,
    store: &Store,
    hat: &str,
    id: &str,
    project: &str,
    kind: &str,
    target: Option<&str>,
    config: &Value,
) -> Result<()> {
    match kind {
        "runner" => {
            let runner: Runner = serde_json::from_value(config.clone())?;
            ensure!(
                crate::delegation_runtime::same_hat_in(tx, store.owner_id(), &runner.host_id, hat, &runner.cwd)?,
                "source_hat"
            );
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hosts WHERE owner_id=?1 AND id=?2 AND revoked_at IS NULL)",
                    params![store.owner_id(), runner.host_id],
                    |r| r.get::<_, bool>(0)
                )?,
                "source_hat"
            );
            api::save_runner_in(tx, store.owner_id(), hat, project, runner)?;
        }
        "rule" => crate::work_rules::apply_config_rule_in(
            tx,
            store.owner_id(),
            hat,
            target.context("invalid")?,
            project,
            config,
        )?,
        "categories" => {
            ensure!(
                config
                    .as_object()
                    .is_some_and(|o| o.len() == 2 && o.contains_key("expected") && o.contains_key("change")),
                "invalid"
            );
            let mut change = config["change"].clone();
            ensure!(
                change.as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| matches!(k.as_str(), "kind" | "action" | "name" | "new_name"))),
                "invalid"
            );
            change["project"] = json!(project);
            change["request_key"] = json!(id);
            store.categories_config_in(tx, hat, project, &config["expected"], &change)?;
        }
        _ => bail!("invalid"),
    }
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{session}/work-config-proposals", get(list))
        .route(
            "/api/sessions/{session}/work-config-proposals/{id}/accept",
            post(accept.layer(middleware::from_fn(auth::require_step_up))),
        )
        .route(
            "/api/sessions/{session}/work-config-proposals/{id}/dismiss",
            post(dismiss),
        )
        .merge(super::config_batch::routes())
}
async fn list(State(s): State<AppState>, Path(session): Path<String>) -> Response {
    api::respond((|| {
        let mut conn = s.store.conn();
        let tx = conn.transaction()?;
        let mut q=tx.prepare("SELECT p.id,p.hat_id,p.project,p.kind,p.target_id,p.config,p.created_at,p.turn_id FROM work_config_proposals p JOIN sessions s ON s.owner_id=p.owner_id AND s.id=p.session_id AND s.hat_id=p.hat_id WHERE p.owner_id=?1 AND p.session_id=?2 AND p.status='pending' AND s.lifecycle<>'deleted' ORDER BY p.created_at,p.id")?;
        let proposals=q.query_map(params![s.store.owner_id(),session],|r|{
            let config:String=r.get(5)?;
            Ok(json!({"id":r.get::<_,String>(0)?,"session_id":session,"hat_id":r.get::<_,String>(1)?,"project":r.get::<_,String>(2)?,"kind":r.get::<_,String>(3)?,"target_id":r.get::<_,Option<String>>(4)?,"config":serde_json::from_str::<Value>(&config).map_err(|e|rusqlite::Error::FromSqlConversionFailure(5,rusqlite::types::Type::Text,e.into()))?,"created_at":r.get::<_,i64>(6)?,"turn_id":r.get::<_,String>(7)?,"status":"pending"}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"proposals":proposals}))
    })())
}
async fn accept(
    State(s): State<AppState>,
    Path((session, id)): Path<(String, String)>,
    Extension(auth): Extension<Authenticated>,
) -> Response {
    api::respond(decide(&s, &session, &id, Some(&auth)))
}
async fn dismiss(State(s): State<AppState>, Path((session, id)): Path<(String, String)>) -> Response {
    api::respond(decide(&s, &session, &id, None))
}
fn decide(s: &AppState, session: &str, id: &str, auth: Option<&Authenticated>) -> Result<Value> {
    let mut conn = s.store.conn();
    let tx = conn.transaction()?;
    let status = if let Some(auth) = auth {
        api::require_fresh(&tx, s.store.owner_id(), auth)?;
        "accepted"
    } else {
        "dismissed"
    };
    let result = decide_in(&tx, &s.store, session, id, status)?;
    tx.commit()?;
    Ok(result)
}
pub(super) fn decide_in(tx: &Transaction<'_>, store: &Store, session: &str, id: &str, status: &str) -> Result<Value> {
    decide_in_batch(tx, store, session, id, status, None)
}
pub(super) fn decide_in_batch(
    tx: &Transaction<'_>,
    store: &Store,
    session: &str,
    id: &str,
    status: &str,
    initial_categories: Option<&Value>,
) -> Result<Value> {
    ensure!(matches!(status, "accepted" | "dismissed"), "invalid");
    let owner = store.owner_id();
    let (hat,project,kind,target,config,was,host,cwd)=tx.query_row(
        "SELECT p.hat_id,p.project,p.kind,p.target_id,p.config,p.status,s.host_id,s.cwd FROM work_config_proposals p JOIN sessions s ON s.owner_id=p.owner_id AND s.id=p.session_id AND s.hat_id=p.hat_id WHERE p.owner_id=?1 AND p.session_id=?2 AND p.id=?3 AND s.lifecycle<>'deleted' AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=p.hat_id)",
        params![owner,session,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?,r.get::<_,String>(7)?))).optional()?.context("not_found")?;
    if was != status {
        ensure!(was == "pending", "conflict");
        if status == "accepted" {
            ensure!(
                crate::delegation_runtime::same_hat_in(tx, owner, &host, &hat, &cwd)?,
                "source_hat"
            );
            let mut config: Value = serde_json::from_str(&config)?;
            if kind == "categories"
                && let Some(initial) = initial_categories
            {
                ensure!(config["expected"] == *initial, "conflict");
                config["expected"] = serde_json::to_value(store.ticket_categories_in(tx, &hat, &project)?)?;
            }
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hosts WHERE owner_id=?1 AND id=?2 AND revoked_at IS NULL)",
                    params![owner, host],
                    |r| r.get::<_, bool>(0)
                )?,
                "source_hat"
            );
            apply(tx, store, &hat, id, &project, &kind, target.as_deref(), &config)?;
            if kind == "runner" && config["enabled"] == true {
                super::tools::grant_proposer_capture_in(tx, owner, &hat, session, &project)?;
            }
        }
        ensure!(tx.execute("UPDATE work_config_proposals SET status=?4 WHERE owner_id=?1 AND session_id=?2 AND id=?3 AND status='pending'",params![owner,session,id,status])?==1,"conflict");
    }
    Ok(json!({"id":id,"status":status,"project":project}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proposals_are_immutable_scoped_idempotent_and_stale_checked() {
        let store = Store::open_in_memory().unwrap();
        let owner = store.owner_id();
        let hat: String = store
            .conn()
            .query_row("SELECT id FROM hats WHERE owner_id=?1", [owner], |r| r.get(0))
            .unwrap();
        store.conn().execute("INSERT INTO hosts(id,owner_id,name,public_key,platform,host_version,default_hat_id,created_at) VALUES('host',?1,'host','key','linux','test',?2,0)",params![owner,hat]).unwrap();
        for session in ["origin", "other"] {
            assert!(
                store
                    .create_session(session, "host", "codex", "/scope", &hat, None)
                    .unwrap()
            );
        }
        let mut conn = store.conn();
        let tx = conn.transaction().unwrap();
        let config = json!({"host_id":"host","agent":"codex","cwd":"/scope","concurrency":2,"enabled":true,"revision":0,"quick_request_authority":"Address reviews"});
        let make = |key, conf: &Value| {
            propose_in(
                &tx,
                &store,
                &hat,
                "origin",
                "turn",
                &conf.to_string(),
                Change {
                    request_key: String::from(key),
                    target_id: None,
                    project: "fresh".into(),
                    kind: "runner".into(),
                    config: conf.clone(),
                },
            )
        };
        let first = make("one", &config).unwrap();
        let stale = make("two", &config).unwrap();
        assert_eq!(first, make("one", &config).unwrap());
        assert!(runner_in(&tx, owner, &hat, "fresh").unwrap().is_none());
        let id = first["id"].as_str().unwrap();
        assert_eq!(
            proposal_status_in(&tx, &store, &hat, "origin", id).unwrap()["status"],
            "pending"
        );
        assert!(proposal_status_in(&tx, &store, &hat, "other", id).is_err());
        assert!(proposal_status_in(&tx, &store, "other-hat", "origin", id).is_err());
        assert!(decide_in(&tx, &store, "other", id, "accepted").is_err());
        let mut changed = config.clone();
        changed["concurrency"] = json!(4);
        assert!(make("one", &changed).is_err());
        assert_eq!(
            decide_in(&tx, &store, "origin", id, "accepted").unwrap()["status"],
            "accepted"
        );
        assert_eq!(
            decide_in(&tx, &store, "origin", id, "accepted").unwrap()["status"],
            "accepted"
        );
        let applied = runner_in(&tx, owner, &hat, "fresh").unwrap().unwrap();
        assert_eq!(applied.revision, 1);
        assert_eq!(applied.quick_request_authority.as_deref(), Some("Address reviews"));
        let id = stale["id"].as_str().unwrap();
        assert!(decide_in(&tx, &store, "origin", id, "accepted").is_err());
        assert_eq!(
            decide_in(&tx, &store, "origin", id, "dismissed").unwrap()["status"],
            "dismissed"
        );
        assert_eq!(
            proposal_status_in(&tx, &store, &hat, "origin", id).unwrap()["status"],
            "dismissed"
        );
        assert!(decide_in(&tx, &store, "origin", id, "accepted").is_err());
    }
    #[test]
    fn saved_feed_address_is_redacted_and_preserved_by_metadata_only_proposals() {
        let store = Store::open_in_memory().unwrap();
        let owner = store.owner_id();
        let mut conn = store.conn();
        let tx = conn.transaction().unwrap();
        let hat: String = tx
            .query_row("SELECT id FROM hats WHERE owner_id=?1", [owner], |r| r.get(0))
            .unwrap();
        let mut saved = json!({"project":"default","provider":"feed","name":"Feed","source":"https://example.com/feed/private?key=hidden","finish":"finish","authority":"scope","include_existing":false,"enabled":false});
        let id = uuid::Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO native_work_rules(owner_id,hat_id,id,version,config,starts_at) VALUES(?1,?2,?3,1,?4,0)",
            params![owner, hat, id, saved.to_string()],
        )
        .unwrap();
        let projection = crate::work_rules::project_rule_configs_in(&tx, owner, &hat, "default").unwrap();
        assert!(!serde_json::to_string(&projection).unwrap().contains("private"));
        saved["expected_version"] = json!(1);
        assert!(crate::work_rules::apply_config_rule_in(&tx, owner, &hat, &id, "default", &saved).is_err());
        saved.as_object_mut().unwrap().remove("source");
        saved["name"] = json!("Renamed");
        crate::work_rules::apply_config_rule_in(&tx, owner, &hat, &id, "default", &saved).unwrap();
        let source:String=tx.query_row("SELECT json_extract(config,'$.source') FROM native_work_rules WHERE owner_id=?1 AND hat_id=?2 AND id=?3",params![owner,hat,id],|r|r.get(0)).unwrap();
        assert!(source.contains("?key=hidden"));
        saved["token"] = json!("forbidden");
        assert!(crate::work_rules::apply_config_rule_in(&tx, owner, &hat, &id, "default", &saved).is_err());
    }
}
