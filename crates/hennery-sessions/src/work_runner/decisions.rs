//! Short-lived operator reviews. The signed challenge is consumed by the
//! ticket version change (including Keep paused) or the pending proposal CAS.
//! No separate nonce store or write on GET. Restart invalidates open reviews.
use super::{api, config, projection, runner_in};
use crate::AppState;
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Router,
    extract::{Path, State},
    response::Response,
    routing::get,
};
use hennery_kernel::{
    json::ApiJson,
    operator::Authenticated,
    secret::{random_bytes, unix_now},
};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::LazyLock;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/hats/{hat}/work/decisions/{kind}/{id}", get(review).post(submit))
}
type Target = (String, String, String);
static KEY: LazyLock<[u8; 32]> = LazyLock::new(random_bytes);
fn sign(actor: &Authenticated, snapshot: &Value, expires: i64) -> Result<Hmac<Sha256>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&*KEY)?;
    mac.update(&serde_json::to_vec(&(
        &actor.owner_id,
        &actor.session_id,
        snapshot,
        expires,
    ))?);
    Ok(mac)
}
fn snapshot(s: &AppState, tx: &Transaction<'_>, (hat, kind, id): &Target) -> Result<Value> {
    let owner = s.store.owner_id();
    if kind == "config" {
        let (session,project,subject,target,raw,at)=tx.query_row(
            "SELECT p.session_id,p.project,p.kind,p.target_id,p.config,p.created_at FROM work_config_proposals p
             JOIN sessions s ON p.owner_id=s.owner_id AND p.session_id=s.id AND s.hat_id=p.hat_id AND s.lifecycle<>'deleted'
             WHERE p.owner_id=?1 AND p.hat_id=?2 AND p.id=?3 AND p.status='pending'
             AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2)",
            params![owner,hat,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,String>(4)?,r.get::<_,i64>(5)?))
        ).optional()?.context("not_found")?;
        let current = match subject.as_str() {
            "runner" => json!(runner_in(tx, owner, hat, &project)?),
            "rule" => crate::work_rules::project_rule_configs_in(tx, owner, hat, &project)?
                .into_iter()
                .find(|r| r["id"].as_str() == target.as_deref())
                .unwrap_or_default(),
            "categories" => json!(s.store.ticket_categories_in(tx, hat, &project)?),
            _ => anyhow::bail!("not_found"),
        };
        return Ok(
            json!({"hat_id":hat,"kind":kind,"id":id,"project":project,"subject":subject,"target":target,"session_id":session,"created_at":at,"current":current,"proposed":serde_json::from_str::<Value>(&raw)?}),
        );
    }
    let ticket = s.store.get_ticket_in(tx, hat, id)?;
    let p = projection::page(tx, owner, hat, &[id], |host| s.hub.is_ready(host))?
        .remove(id)
        .context("not_found")?;
    ensure!(
        match kind.as_str() {
            "go" => ticket.status == "paused" && ticket.manual_gate && p.primary_reason == "operator.go",
            "answer" => p.worker_question && p.primary_reason == "operator.answer" && !ticket.manual_gate,
            _ => false,
        },
        "conflict"
    );
    Ok(
        json!({"hat_id":hat,"kind":kind,"id":id,"project":ticket.project,"version":ticket.version,
        "title":ticket.title,"criteria":ticket.criteria,"next_action":ticket.next_action,"authority":ticket.authority,
        "dependencies":ticket.dependencies,"generation":p.generation,"phase":p.phase,"runner_revision":p.runner_revision}),
    )
}

async fn review(
    State(s): State<AppState>,
    Path(target): Path<Target>,
    Extension(actor): Extension<Authenticated>,
) -> Response {
    let mut resp = api::respond((|| {
        let mut c = s.store.conn();
        let tx = c.transaction()?;
        let value = snapshot(&s, &tx, &target)?;
        let expires = unix_now() + 300;
        let nonce = hex::encode(sign(&actor, &value, expires)?.finalize().into_bytes());
        Ok(json!({"decision":value,"nonce":nonce,"expires_at":expires}))
    })());
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    nonce: String,
    expires_at: i64,
    choice: String,
    note: Option<String>,
}
async fn submit(
    State(s): State<AppState>,
    Path(target): Path<Target>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(input): ApiJson<Choice>,
) -> Response {
    api::respond(commit(&s, &actor, &target, input))
}

fn commit(s: &AppState, actor: &Authenticated, target: &Target, input: Choice) -> Result<Value> {
    let mut c = s.store.conn();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    api::require_fresh(&tx, s.store.owner_id(), actor)?;
    let d = snapshot(s, &tx, target)?;
    ensure!(
        input.expires_at > unix_now()
            && input.nonce.len() == 64
            && sign(actor, &d, input.expires_at)?
                .verify_slice(&hex::decode(&input.nonce).ok().context("conflict")?)
                .is_ok(),
        "conflict"
    );
    let (hat, kind, id) = target;
    let key = format!("review:{}", input.nonce);
    let response = match (kind.as_str(), input.choice.as_str()) {
        ("config", "accept" | "dismiss") if input.note.is_none() => config::decide_in(
            &tx,
            &s.store,
            d["session_id"].as_str().context("not_found")?,
            id,
            if input.choice == "accept" {
                "accepted"
            } else {
                "dismissed"
            },
        )?,
        ("go", "approve") => json!(api::gate_in(
            &s.store,
            &tx,
            hat,
            id,
            serde_json::from_value(
                json!({"request_key":key,"expected_version":d["version"],"note":input.note.context("invalid")?})
            )?
        )?),
        ("go", "hold") if input.note.is_none() => json!(s.store.ticket_fact_in(
            &tx,
            hat,
            id,
            "operator:hold",
            "Kept gate paused",
            &json!({"decision":"hold"})
        )?),
        ("answer", "answer") => json!(api::answer_in(
            &s.store,
            &tx,
            hat,
            id,
            serde_json::from_value(
                json!({"request_key":key,"expected_version":d["version"],"answer":input.note.context("invalid")?})
            )?
        )?),
        _ => anyhow::bail!("invalid"),
    };
    tx.commit()?;
    Ok(response)
}
