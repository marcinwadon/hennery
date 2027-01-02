//! Review one operator-authored paused batch. Every preview and receipt
//! belongs to one browser session and one non-reusable project identity.
use super::{
    api,
    project_tools::{self, Intake, ManifestTicket, bounded, digest},
    runner_in,
};
use crate::{
    AppState,
    store::Store,
    tickets::{Criterion, Ticket, UpdateTicket},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, Path, State},
    middleware,
    response::Response,
    routing::post,
};
use hennery_kernel::{auth, json::ApiJson, operator::Authenticated, secret::unix_now};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod graph;
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/hats/{hat}/work/plans/preview", post(preview))
        .route("/api/hats/{hat}/work/plans/apply", post(apply))
        .layer(middleware::from_fn(auth::require_step_up))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema: u8,
    project: String,
    tickets: Vec<Row>,
}

// Flatten is useful for serialising the stored envelope, but a flattened
// deserialiser can silently discard unknown keys. Parse a strict wire row.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputRow {
    external_key: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    criteria: Vec<project_tools::ManifestCriterion>,
    #[serde(default)]
    status: project_tools::InitialStatus,
    #[serde(default)]
    manual_gate: bool,
    #[serde(default)]
    dependencies: Vec<project_tools::Reference>,
    expected_version: Option<i64>,
    milestone: Option<String>,
    #[serde(default)]
    resources: Vec<String>,
}

impl From<InputRow> for Row {
    fn from(row: InputRow) -> Self {
        let InputRow {
            external_key,
            title,
            description,
            criteria,
            status,
            manual_gate,
            dependencies,
            expected_version,
            milestone,
            resources,
        } = row;
        Self {
            expected_version,
            milestone,
            resources,
            ticket: ManifestTicket {
                external_key,
                title,
                description,
                criteria,
                status,
                manual_gate,
                dependencies,
            },
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(from = "InputRow")]
struct Row {
    #[serde(default)]
    expected_version: Option<i64>,
    #[serde(default)]
    milestone: Option<String>,
    #[serde(default)]
    resources: Vec<String>,
    #[serde(flatten)]
    ticket: ManifestTicket,
}

pub(super) struct Metadata {
    pub(super) milestone: Option<String>,
    pub(super) resources: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    project: String,
    preview_id: String,
    digest: String,
    confirm_changes: bool,
}

struct ChangeSet {
    rows: Vec<Value>,
    additions: Vec<ManifestTicket>,
    metadata: BTreeMap<String, Metadata>,
    edits: Vec<String>,
    ids: BTreeMap<String, String>,
    versions: BTreeMap<String, i64>,
    conflicts: bool,
    revision: i64,
    digest: String,
}

fn project_id(tx: &Transaction<'_>, o: &str, h: &str, p: &str) -> Result<String> {
    tx.query_row(
        "SELECT id FROM work_project_ids WHERE owner_id=?1 AND hat_id=?2 AND project=?3
          AND NOT EXISTS(SELECT 1 FROM purged_hats WHERE owner_id=?1 AND hat_id=?2)",
        params![o, h, p],
        |r| r.get(0),
    )
    .optional()?
    .context("not_found")
}

async fn preview(
    State(s): State<AppState>,
    Path(hat): Path<String>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(input): ApiJson<Plan>,
) -> Response {
    api::respond((|| {
        ensure!(input.schema == 1 && bounded(&input.project, 1024), "invalid");
        let o = s.store.owner_id();
        let mut c = s.store.conn();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        api::require_fresh(&tx, o, &actor)?;
        let pid = project_id(&tx, o, &hat, &input.project)?;
        let diff = review(&tx, o, &hat, &pid, &input)?;
        let expiry = unix_now() + 600;
        let id = uuid::Uuid::now_v7().to_string();
        let material = diff.additions.len() + diff.edits.len();
        if !diff.conflicts && material > 0 {
            tx.execute(
                "DELETE FROM work_plan_reviews WHERE owner_id=?1 AND receipt IS NULL AND expires<=unixepoch()",
                [o],
            )?;
            ensure!(
                tx.query_row(
                    "SELECT count(*)<64 FROM work_plan_reviews WHERE owner_id=?1 AND receipt IS NULL",
                    [o],
                    |r| r.get::<_, bool>(0)
                )?,
                "conflict"
            );
            tx.execute(
                "INSERT INTO work_plan_reviews(owner_id,hat_id,project_id,principal,id,digest,expires,manifest)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    o,
                    hat,
                    pid,
                    actor.session_id,
                    id,
                    diff.digest,
                    expiry,
                    serde_json::to_string(&input)?
                ],
            )?;
        }
        let name: String = tx.query_row(
            "SELECT name FROM hats WHERE owner_id=?1 AND id=?2",
            params![o, hat],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(
            json!({"hat":name,"hat_id":hat,"project":input.project,"revision":diff.revision,"digest":diff.digest,
            "preview_id":id,"expires_at":expiry,"rows":diff.rows,"edits":diff.edits.len(),"changes":material,"conflicts":diff.conflicts}),
        )
    })())
}

async fn apply(
    State(s): State<AppState>,
    Path(hat): Path<String>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(input): ApiJson<Apply>,
) -> Response {
    api::respond((|| {
        let o = s.store.owner_id();
        let mut c = s.store.conn();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        api::require_fresh(&tx, o, &actor)?;
        let pid = project_id(&tx, o, &hat, &input.project)?;
        let (raw, receipt, expiry) = tx
            .query_row(
                "SELECT manifest,receipt,expires FROM work_plan_reviews WHERE owner_id=?1 AND hat_id=?2
             AND project_id=?3 AND principal=?4 AND id=?5 AND digest=?6",
                params![o, hat, pid, actor.session_id, input.preview_id, input.digest],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?
            .context("conflict")?;
        ensure!(input.confirm_changes, "invalid");
        if let Some(saved) = receipt {
            return Ok(serde_json::from_str::<Value>(&saved)?);
        }
        ensure!(expiry > unix_now(), "conflict");
        let plan: Plan = serde_json::from_str(&raw.context("conflict")?)?;
        ensure!(plan.project == input.project, "conflict");
        let diff = review(&tx, o, &hat, &pid, &plan).map_err(|_| anyhow::anyhow!("conflict"))?;
        ensure!(!diff.conflicts && diff.digest == input.digest, "conflict");
        let receipt = commit(&tx, &s.store, &hat, plan, diff)?;
        api::require_fresh(&tx, o, &actor)?;
        ensure!(
            tx.execute(
                "UPDATE work_plan_reviews SET receipt=?3,manifest=NULL,revision=?4
            WHERE owner_id=?1 AND id=?2 AND receipt IS NULL AND expires>unixepoch()",
                params![o, input.preview_id, receipt.to_string(), receipt["revision"].as_i64()]
            )? == 1,
            "conflict"
        );
        tx.commit()?;
        Ok(receipt)
    })())
}

fn review(tx: &Transaction<'_>, o: &str, hat: &str, pid: &str, plan: &Plan) -> Result<ChangeSet> {
    let project = &plan.project;
    let (binding, revision): (String, i64) = tx.query_row(
        "SELECT binding, (SELECT coalesce(max(revision),0) FROM work_plan_reviews WHERE owner_id=?1 AND project_id=?2)
         FROM work_project_ids WHERE owner_id=?1 AND id=?2",
        params![o, pid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let manifest = project_tools::normalize(plan.tickets.iter().map(|r| r.ticket.clone()).collect())
        .map_err(|_| anyhow::anyhow!("invalid"))?;
    let mut diff = graph::compare(tx, o, hat, plan, manifest)?;
    diff.revision = revision;
    diff.digest = digest(&(
        o,
        hat,
        pid,
        binding,
        revision,
        runner_in(tx, o, hat, project)?,
        crate::work_rules::project_rule_configs_in(tx, o, hat, project)?,
        plan,
        &diff.rows,
        &diff.versions,
        &diff.ids,
    ))?;
    Ok(diff)
}

fn commit(tx: &Transaction<'_>, store: &Store, hat: &str, plan: Plan, mut diff: ChangeSet) -> Result<Value> {
    use project_tools::Reference;
    // Older receipts cannot identify fresh additions separately from edits.
    // They remain valid receipts but never confer plan admission.
    let additions: Vec<_> = diff.additions.iter().map(|t| t.external_key.clone()).collect();
    let count = additions.len();
    if count > 0 {
        let result = project_tools::import_plan(
            tx,
            store,
            Intake {
                hat,
                project: &plan.project,
                actor: "operator",
                original: "Reviewed paused project plan".into(),
                tickets: diff.additions,
                session_key: None,
            },
            &diff.metadata,
        )?;
        ensure!(result["created"] == count, "conflict");
        diff.ids.extend(serde_json::from_value::<BTreeMap<String, String>>(
            result["ticket_ids"].clone(),
        )?);
    }
    let edited = diff.edits.len();
    for key in diff.edits {
        let id = &diff.ids[&key];
        let item = &plan
            .tickets
            .iter()
            .find(|r| r.ticket.external_key == key)
            .context("invalid")?
            .ticket;
        let dependencies = item
            .dependencies
            .iter()
            .map(|r| match r {
                Reference::Key(k) => diff.ids.get(k).cloned().context("conflict"),
                Reference::Id(id) => Ok(id.clone()),
            })
            .collect::<Result<Vec<_>>>()?;
        let meta = &diff.metadata[&key];
        store.update_ticket_in(
            tx,
            hat,
            id,
            "operator",
            &UpdateTicket {
                // All submitted versions were checked under this immediate
                // lock. An earlier prerequisite edit can itself advance a
                // paused dependent through notify_parents in this transaction.
                expected_version: store.get_ticket_in(tx, hat, id)?.version,
                request_key: uuid::Uuid::now_v7().to_string(),
                title: Some(item.title.clone()),
                description: Some(item.description.clone()),
                scope_confirmed: true,
                milestone: Some(meta.milestone.clone()),
                plan_resources: Some(meta.resources.clone()),
                dependencies: Some(dependencies),
                criteria: Some(
                    item.criteria
                        .iter()
                        .map(|c| Criterion {
                            text: c.text.clone(),
                            evidence: None,
                        })
                        .collect(),
                ),
                ..Default::default()
            },
        )?;
    }
    diff.ids.retain(|key, _| diff.metadata.contains_key(key));
    Ok(json!({"ticket_ids":diff.ids,"additions":additions,"created":count,"edited":edited,"revision":diff.revision+1}))
}
