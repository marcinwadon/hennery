//! Operator-only one-shot proof. This never allocates a worker generation.
//! A successful predicate is distinct from delivery or authority to run.
use super::*;
use hennery_proto::frames::Capability;

const PROFILE: &str = "github.package_version.v1";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verify {
    project: String,
    version: i64,
    epoch: i64,
    revision: String,
    head: String,
    observer: String,
    previous: i64,
    profile: String,
    expected: String,
    request_key: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    binding: String,
    repository: String,
    number: u64,
    base: String,
    head: String,
    tree: String,
    blob: String,
    sha256: String,
    passed: bool,
}
fn hex_id(id: &str, n: usize) -> bool {
    id.len() == n && id.bytes().all(|c| c.is_ascii_hexdigit())
}
fn eligible(tx: &Transaction<'_>, s: &AppState, t: &Ticket, o: &Value) -> Result<&'static str> {
    let f = &o["latest"];
    if f["provider"] != "github" || f["kind"] != "pull" {
        return Ok("profile.unsupported_source");
    }
    if o["problem"] != Value::Null || o["expires"].as_i64().unwrap_or_default() <= unix_now() {
        return Ok("wait.source_refresh");
    }
    if f["state"] != "open" || o["changes"] != json!([]) {
        return Ok("source.changed");
    }
    let Some(host) = o["observer"].as_str() else {
        return Ok("profile.observer_unavailable");
    };
    let owner = s.store.owner_id();
    if observer_access(tx, owner, &t.hat_id, Some(host)).is_err() {
        return Ok("profile.observer_unavailable");
    }
    if t.status != "paused"
        || t.archived
        || t.manual_gate
        || t.criteria.len() != 1
        || t.criteria[0].text != o["contract"]["finish"]
        || t.title != o["contract"]["title"]
        || t.description != o["contract"]["scope"]
        || t.source
            .as_ref()
            .is_none_or(|src| src.url != f["url"] || src.external_id.as_deref() != f["identity"].as_str())
    {
        return Ok("contract.changed");
    }
    let bound: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_work_links l WHERE l.owner_id=?1 AND l.hat_id=?2
         AND l.ticket_id=?3 AND l.url=?4 AND l.owns_object=1)
         AND NOT EXISTS(SELECT 1 FROM native_work_external_stewards WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3)",
        params![owner, t.hat_id, t.id, f["url"].as_str()],
        |r| r.get(0),
    )?;
    if !bound {
        return Ok("source.ownership");
    }
    if !s.hub.is_ready(host) {
        return Ok("wait.host");
    }
    if !s.hub.has_capability(host, Capability::WorkPackageVersionV1)
        || !s.hub.has_capability(host, Capability::WorkGithubRead)
    {
        return Ok("profile.host_unsupported");
    }
    Ok("ready")
}

pub(crate) fn detail(tx: &Transaction<'_>, s: &AppState, t: &Ticket) -> Result<Option<Value>> {
    let Some(mut o) = super::detail(tx, s.store.owner_id(), &t.hat_id, &t.id)? else {
        return Ok(None);
    };
    let availability = eligible(tx, s, t, &o)?;
    let mut profile = json!({"name":PROFILE,"criterion":"root.package_json.version","availability":availability,"sequence":0,"launch":false});
    let mut q = tx.prepare(
        "SELECT sequence,version,epoch,reason,expires,revoked,contract,evidence,issued,finished,binding
         FROM work_profile_checks WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 ORDER BY sequence DESC LIMIT 1",
    )?;
    let mut rows = q.query(params![s.store.owner_id(), t.hat_id, t.id])?;
    if let Some(row) = rows.next()? {
        let expires: i64 = row.get(4)?;
        let reason: String = row.get(3)?;
        let contract: Value = serde_json::from_str(&row.get::<_, String>(6)?)?;
        let state = if row.get::<_, Option<i64>>(5)?.is_some() {
            "proof.revoked"
        } else if row.get::<_, i64>(1)? != t.version
            || o["epoch"] != row.get::<_, i64>(2)?
            || contract["revision"] != o["latest"]["revision"]
            || contract["head"] != o["latest"]["head"]
        {
            "proof.stale"
        } else if expires <= unix_now() {
            "proof.expired"
        } else if availability != "ready" {
            availability
        } else {
            reason.as_str()
        };
        profile["sequence"] = json!(row.get::<_, i64>(0)?);
        profile["state"] = json!(state);
        profile["expected"] = contract["expected"].clone();
        profile["expires"] = json!(expires);
        profile["issued"] = json!(row.get::<_, i64>(8)?);
        profile["finished"] = json!(row.get::<_, Option<i64>>(9)?);
        profile["binding"] = json!(row.get::<_, String>(10)?);
        if matches!(state, "criterion.passed" | "criterion.failed") {
            profile["evidence"] = serde_json::from_str(&row.get::<_, String>(7)?)?;
            o["proof_reason"] = json!("proof.criterion_only");
        }
    }
    o["verification"] = profile;
    Ok(Some(o))
}
type TargetId = (String, String);

pub(crate) async fn revoke(
    State(s): State<AppState>,
    Path((hat, id, sequence)): Path<(String, String, i64)>,
    Extension(actor): Extension<Authenticated>,
) -> Response {
    respond((|| -> Result<Value> {
        let mut c = s.store.conn();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner = s.store.owner_id();
        require_fresh(&tx, owner, &actor)?;
        let t = s.store.get_ticket_in(&tx, &hat, &id)?;
        ensure!(
            tx.execute(
                "UPDATE work_profile_checks SET revoked=coalesce(revoked,unixepoch())
            WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND sequence=?4",
                params![owner, hat, id, sequence]
            )? == 1,
            "not_found"
        );
        let o = detail(&tx, &s, &t)?.context("not_found")?;
        tx.commit()?;
        Ok(o["verification"].clone())
    })())
}
pub(crate) async fn submit(
    State(s): State<AppState>,
    Path(target): Path<TargetId>,
    Extension(actor): Extension<Authenticated>,
    ApiJson(req): ApiJson<Verify>,
) -> Response {
    respond(verify(&s, &target, &actor, req).await)
}

struct Permit {
    sequence: i64,
    binding: String,
    repo: String,
    number: u64,
    origin: Request,
}
impl Permit {
    // All subsequent calls and acceptance check the same durable permit.
    fn check(&self, tx: &Transaction<'_>, s: &AppState, (hat, id): &TargetId, actor: &Authenticated) -> Result<()> {
        let owner = s.store.owner_id();
        guard(tx, owner, hat, actor, &self.origin)?;
        current(tx, owner, hat, &self.origin)?;
        let t = s.store.get_ticket_in(tx, hat, id)?;
        let o = detail(tx, s, &t)?.context("not_found")?;
        let v = &o["verification"];
        ensure!(
            v["sequence"] == self.sequence && v["binding"] == self.binding && v["state"] == "proof.running",
            "conflict"
        );
        Ok(())
    }
    fn evidence(&self, raw: Value, head: &str) -> Result<Evidence> {
        let e: Evidence = serde_json::from_value(raw)?;
        ensure!(
            e.binding == self.binding
                && e.repository == self.repo
                && e.number == self.number
                && e.head == head
                && [&e.base, &e.tree, &e.blob].iter().all(|v| hex_id(v, 40))
                && hex_id(&e.sha256, 64),
            "invalid"
        );
        Ok(e)
    }
}

async fn verify(s: &AppState, target: &TargetId, actor: &Authenticated, r: Verify) -> Result<Value> {
    let (hat, id) = target;
    ensure!(
        r.profile == PROFILE
            && valid_text(&r.request_key, 128)
            && hex_id(&r.head, 40)
            && valid_text(&r.expected, 96)
            && r.expected
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)),
        "invalid"
    );
    let owner = s.store.owner_id();
    let hash = digest(&serde_json::to_string(&(id, &r))?);
    let permit = {
        let mut c = s.store.conn();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_fresh(&tx, owner, actor)?;
        let t = s.store.get_ticket_in(&tx, hat, id)?;
        let o = detail(&tx, s, &t)?.context("not_found")?;
        let v = &o["verification"];
        let prior = tx
            .query_row(
                "SELECT sequence,digest FROM work_profile_checks WHERE owner_id=?1 AND hat_id=?2 AND request_key=?3",
                params![owner, hat, r.request_key],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((seq, old)) = prior {
            ensure!(old == hash && v["sequence"] == seq, "conflict");
            return Ok(v.clone());
        }
        let f = &o["latest"];
        ensure!(
            t.project == r.project
                && t.version == r.version
                && o["epoch"] == r.epoch
                && o["observer"] == r.observer
                && f["revision"] == r.revision
                && f["head"] == r.head
                && v["sequence"] == r.previous
                && v["state"] != "proof.running",
            "conflict"
        );
        ensure!(v["availability"] == "ready", "conflict");
        let origin = Request {
            project: t.project.clone(),
            observer: Some(r.observer.clone()),
            request_key: r.request_key.clone(),
            url: f["url"].as_str().context("invalid")?.into(),
            action: Action::Refresh {
                ticket_id: id.clone(),
                epoch: r.epoch,
            },
        };
        guard(&tx, owner, hat, actor, &origin)?;
        current(&tx, owner, hat, &origin)?;
        let issued = unix_now();
        let expires = (issued + 300).min(o["expires"].as_i64().context("invalid")?);
        ensure!(issued < expires, "conflict");
        let contract = json!({"profile":PROFILE,"criterion":"root.package_json.version","expected":r.expected,"path":"package.json",
            "source":o["contract"],"revision":r.revision,"head":r.head,"provider":"github.com","effects":[],
            "owner":owner,"hat":hat,"project":t.project,"ticket":id,"version":t.version,"observer":r.observer,
            "epoch":r.epoch,"actor":"operator","issued":issued,"expires":expires,"request":hash});
        let binding = digest(&contract.to_string());
        tx.execute("INSERT INTO work_profile_checks(owner_id,hat_id,project,ticket_id,version,epoch,observer,request_key,
            digest,binding,contract,actor,issued,expires,reason) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'operator',?12,?13,'proof.running')",
            params![owner,hat,t.project,id,t.version,r.epoch,r.observer,r.request_key,hash,binding,contract.to_string(),issued,expires])?;
        let sequence = tx.last_insert_rowid();
        tx.commit()?;
        Permit {
            sequence,
            binding,
            repo: f["repository"].as_str().context("invalid")?.into(),
            number: f["number"].as_u64().context("invalid")?,
            origin,
        }
    };
    let (org, name) = permit.repo.split_once('/').context("invalid")?;
    let probe = WorkGithubRead::PackageVersion {
        number: permit.number,
        head: r.head.clone(),
        expected: r.expected.clone(),
        binding: permit.binding.clone(),
    };
    let raw = s.hub.work_github(&r.observer, probe, json!({"o":org,"r":name})).await;
    let check = |tx: &Transaction<'_>| permit.check(tx, s, target, actor);
    let evidence = raw.and_then(|v| permit.evidence(v, &r.head));
    let observation = if evidence.is_ok() {
        {
            let mut c = s.store.conn();
            let tx = c.transaction()?;
            check(&tx)?;
        }
        let exact = Target::parse(&permit.origin.url)?;
        Some(observe(s, hat, actor, &permit.origin, &exact, check).await.ok())
    } else {
        None
    };
    let mut c = s.store.conn();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx)?;
    let (reason, receipt) = match (evidence, observation) {
        (Ok(e), Some(Some(f))) if f["revision"] == r.revision && f["head"] == r.head => (
            if e.passed {
                "criterion.passed"
            } else {
                "criterion.failed"
            },
            Some(serde_json::to_string(&e)?),
        ),
        (_, Some(facts)) => {
            refresh(&tx, owner, hat, id, facts)?;
            ("proof.stale", None)
        }
        (Err(e), _) if e.to_string() == "source_changed" => {
            // PR metadata no longer matches. Keep the last complete snapshot
            // and require a new operator read before another check.
            refresh(&tx, owner, hat, id, None)?;
            ("proof.stale", None)
        }
        (Err(e), _) => (
            match e.to_string().as_str() {
                "source_limit" => "wait.provider_limit",
                "source_temporary" | "host_github_busy" => "wait.provider",
                "source_auth" => "profile.provider_denied",
                _ => "profile.checkout_unavailable",
            },
            None,
        ),
        _ => ("profile.checkout_unavailable", None),
    };
    ensure!(
        tx.execute(
            "UPDATE work_profile_checks SET reason=?5,evidence=?6,finished=unixepoch()
        WHERE owner_id=?1 AND hat_id=?2 AND ticket_id=?3 AND sequence=?4 AND revoked IS NULL
        AND expires>unixepoch() AND reason='proof.running'",
            params![owner, hat, id, permit.sequence, reason, receipt]
        )? == 1,
        "conflict"
    );
    let t = s.store.get_ticket_in(&tx, hat, id)?;
    let result = detail(&tx, s, &t)?.context("not_found")?;
    tx.commit()?;
    Ok(result["verification"].clone())
}
