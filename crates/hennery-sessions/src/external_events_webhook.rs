//! Protected webhook transport. Callback strings never appear in errors or tracing.
use crate::{AppState, external_clients::ExternalIdentity};
use anyhow::{Result, ensure};
use hennery_gateway::{crypto, key::MasterKey};
use hennery_kernel::{
    egress::{Allowance, Egress},
    secret::{sha256_hex, unix_now},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[cfg(test)]
type TestTransport = Arc<dyn Fn(&reqwest::Request) -> Result<Vec<u8>> + Send + Sync>;

pub struct Runtime {
    key: Arc<MasterKey>,
    egress: Egress,
    started: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    transport: std::sync::Mutex<Option<TestTransport>>,
    verification: std::sync::Mutex<std::collections::HashMap<String, (i64, bool)>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    mode: String,
    url: String,
    #[serde(default)]
    secret: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    arguments: super::external_events_http::Arguments,
    delivery: Delivery,
    #[serde(default)]
    cursor: Option<Value>,
    #[serde(default, rename = "ttlMs")]
    ttl_ms: Option<u64>,
    #[serde(default, rename = "maxAgeMs")]
    _max_age_ms: Option<u64>,
    #[serde(default, rename = "_meta")]
    _meta: Option<Value>,
}
fn destination(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    ensure!(
        raw.len() <= 4096
            && url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "invalid_arguments"
    );
    ensure!(
        !url.host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost") || h.ends_with(".localhost")),
        "invalid_arguments"
    );
    if let Some(host) = url
        .host_str()
        .and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
    {
        ensure!(hennery_kernel::egress::is_public(host), "invalid_arguments");
    }
    hennery_kernel::egress::check_url(&url, Allowance::PublicOnly).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    Ok(url)
}
fn identity_hash(input: &Input) -> String {
    sha256_hex(
        json!([input.delivery.url, input.name, input.arguments.session_id])
            .to_string()
            .as_bytes(),
    )
}
#[derive(Debug)]
struct DeliveryFailure {
    category: &'static str,
    retry_after: i64,
}
impl std::fmt::Display for DeliveryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.category)
    }
}
impl std::error::Error for DeliveryFailure {}
impl Runtime {
    async fn post(&self, url: &str, secret: &str, id: &str, message_id: &str, body: &Value) -> Result<Vec<u8>> {
        let url = destination(url)?;
        let verifying = body.get("type").and_then(Value::as_str) == Some("verification");
        let body = serde_json::to_vec(body)?;
        let now = unix_now();
        let signature = standardwebhooks::Webhook::new(secret)?.sign(message_id, now, &body)?;
        let mut request = reqwest::Request::new(reqwest::Method::POST, url);
        *request.timeout_mut() = Some(std::time::Duration::from_secs(10));
        *request.body_mut() = Some(body.into());
        for (name, value) in [
            ("content-type", "application/json".into()),
            ("webhook-id", message_id.into()),
            ("webhook-timestamp", now.to_string()),
            ("webhook-signature", signature),
            ("x-mcp-subscription-id", id.into()),
        ] {
            let mut value: reqwest::header::HeaderValue = value.parse()?;
            if name == "webhook-signature" {
                value.set_sensitive(true);
            }
            request
                .headers_mut()
                .insert(reqwest::header::HeaderName::from_bytes(name.as_bytes())?, value);
        }
        #[cfg(test)]
        if let Some(transport) = self.transport.lock().unwrap().as_ref() {
            return transport(&request);
        }
        let response = self
            .egress
            .client(Allowance::PublicOnly)
            .send(request)
            .await
            .map_err(|error| {
                anyhow::anyhow!(match error {
                    hennery_kernel::egress::EgressError::Timeout => "timeout",
                    _ => "connection_refused",
                })
            })?;
        if !response.status().is_success() {
            let category = match response.status().as_u16() {
                410 | 413 => "event_rejected",
                408 => "timeout",
                429 => "http_429",
                500..=599 => "http_5xx",
                _ => "http_4xx",
            };
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
                .clamp(0, 300);
            return Err(DeliveryFailure { category, retry_after }.into());
        }
        if !verifying {
            return Ok(Vec::new());
        }
        hennery_kernel::egress::read_capped(response, 4096)
            .await
            .map_err(|_| anyhow::anyhow!("challenge_failed"))
    }
}

/// The collector passes the already opened gateway key; no second key is generated.
pub fn configure(state: &AppState, key: Arc<MasterKey>, egress: Egress) -> Result<()> {
    let conn = state.store.conn();
    let mut stmt = conn.prepare(
        "SELECT id,key_version,destination,secret FROM external_event_subscriptions WHERE owner_id=?1 AND destination IS NOT NULL",
    )?;
    for row in stmt.query_map([state.store.owner_id()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, Vec<u8>>(2)?,
            r.get::<_, Vec<u8>>(3)?,
        ))
    })? {
        let (id, version, url, secret) = row?;
        crypto::open(&key, &id, "events.destination", version, &url)?;
        crypto::open(&key, &id, "events.secret", version, &secret)?;
    }
    state
        .external_events
        .set(Runtime {
            key,
            egress,
            verification: Default::default(),
            started: Default::default(),
            #[cfg(test)]
            transport: Default::default(),
        })
        .ok();
    Ok(())
}

// Every new incarnation, including an expired tuple, shares transactional admission.
fn admit_incarnation_in(tx: &rusqlite::Transaction<'_>, owner: &str, session: &str, now: i64) -> Result<()> {
    let count:i64=tx.query_row("SELECT count(*) FROM external_event_subscriptions WHERE owner_id=?1 AND expires_at>?2 AND state NOT IN ('revoked','expired')",params![owner,now],|r|r.get(0))?;
    let session_count:i64=tx.query_row("SELECT count(*) FROM external_event_subscriptions WHERE owner_id=?1 AND session_id=?2 AND expires_at>?3 AND state NOT IN ('revoked','expired')",params![owner,session,now],|r|r.get(0))?;
    let pending: i64 = tx.query_row(
        "SELECT count(*) FROM external_event_deliveries WHERE owner_id=?1 AND state IN ('pending','leased')",
        params![owner],
        |r| r.get(0),
    )?;
    ensure!(
        count < 100 && session_count < 20 && pending < 10_000,
        "subscription_limit"
    );
    Ok(())
}

pub(crate) async fn subscribe(state: &AppState, identity: &ExternalIdentity, value: Value) -> Result<Value> {
    ensure!(identity.client.read_events, "external_forbidden");
    let input: Input = serde_json::from_value(value).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    ensure!(
        input.delivery.mode == "webhook"
            && input.cursor.is_none()
            && super::external_events_http::NAMES.contains(&input.name.as_str()),
        "invalid_arguments"
    );
    destination(&input.delivery.url)?;
    state
        .store
        .external_authorized_read(identity, &input.arguments.session_id, false)?;
    let secret = input
        .delivery
        .secret
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("invalid_arguments"))?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(
            secret
                .strip_prefix("whsec_")
                .ok_or_else(|| anyhow::anyhow!("invalid_arguments"))?,
        )
        .map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    ensure!((24..=64).contains(&bytes.len()), "invalid_arguments");
    let runtime = state
        .external_events
        .get()
        .ok_or_else(|| anyhow::anyhow!("runtime_unavailable"))?;
    let hash = identity_hash(&input);
    let now = unix_now();
    let expiry = (now + (input.ttl_ms.unwrap_or(86_400_000).min(86_400_000) / 1000).max(1) as i64)
        .min(identity.client.expires_at);
    let verification_key = sha256_hex(
        json!([identity.client.client_id, input.delivery.url])
            .to_string()
            .as_bytes(),
    );
    let (id, generation, active, cached) = {
        // A rejected registration must leave the in-flight challenge's generation intact.
        let mut cache = runtime.verification.lock().unwrap();
        cache.retain(|_, (expiry, _)| *expiry > now);
        let cached = if let Some((_, verified)) = cache.get(&verification_key) {
            ensure!(*verified, "challenge_rate_limit");
            true
        } else {
            ensure!(cache.len() < 1000, "subscription_limit");
            false
        };
        let mut conn = state.store.conn();
        let tx = conn.transaction()?;
        ensure!(
            crate::external_clients::live(&tx, state.store.owner_id(), identity)?,
            "external_unauthenticated"
        );
        crate::external_control_store::session_scope(
            &tx,
            state.store.owner_id(),
            &identity.client,
            &input.arguments.session_id,
            false,
        )?;
        tx.execute(
            "INSERT INTO external_event_generation_counter(owner_id,value) VALUES (?1,0) ON CONFLICT(owner_id) DO NOTHING",
            [state.store.owner_id()],
        )?;
        tx.execute(
            "UPDATE external_event_generation_counter SET value=value+1 WHERE owner_id=?1",
            [state.store.owner_id()],
        )?;
        let next_generation: i64 = tx.query_row(
            "SELECT value FROM external_event_generation_counter WHERE owner_id=?1",
            [state.store.owner_id()],
            |r| r.get(0),
        )?;
        let deterministic_id = format!(
            "sub_{}",
            sha256_hex(
                json!([state.store.owner_id(), identity.client.client_id, hash])
                    .to_string()
                    .as_bytes()
            )
        );
        let existing:Option<(String,i64,String,i64)>=tx.query_row("SELECT id,generation,state,expires_at FROM external_event_subscriptions WHERE owner_id=?1 AND grant_id=?2 AND identity_hash=?3",params![state.store.owner_id(),identity.client.client_id,hash],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let (id, generation, active) = match existing {
            Some((id, _generation, status, expiry)) if expiry > now => {
                ensure!(status != "gap", "resubscribe_required");
                (id, next_generation, status == "active")
            }
            Some((id, _, _, _)) => {
                tx.execute(
                    "DELETE FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                    params![state.store.owner_id(), id],
                )?;
                admit_incarnation_in(&tx, state.store.owner_id(), &input.arguments.session_id, now)?;
                (deterministic_id.clone(), next_generation, false)
            }
            None => {
                admit_incarnation_in(&tx, state.store.owner_id(), &input.arguments.session_id, now)?;
                (deterministic_id.clone(), next_generation, false)
            }
        };
        let watermark: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM external_event_facts WHERE owner_id=?1",
            [state.store.owner_id()],
            |r| r.get(0),
        )?;
        tx.execute("INSERT INTO external_event_subscriptions(owner_id,id,grant_id,grant_revision,identity_hash,session_id,name,key_version,destination,secret,generation,expires_at,state,activation_watermark,scan_watermark)
   VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'verifying',?13,?13)
   ON CONFLICT(owner_id,grant_id,identity_hash) DO UPDATE SET destination=excluded.destination,secret=excluded.secret,generation=excluded.generation,expires_at=excluded.expires_at,key_version=excluded.key_version",
   params![state.store.owner_id(),id,identity.client.client_id,identity.client.revision,hash,input.arguments.session_id,input.name,runtime.key.version(),crypto::seal(&runtime.key,&id,"events.destination",input.delivery.url.as_bytes()),crypto::seal(&runtime.key,&id,"events.secret",secret.as_bytes()),generation,expiry,watermark])?;
        tx.execute("UPDATE external_event_deliveries SET generation=?3,state=CASE WHEN state='leased' OR (state='failed' AND last_error='http_4xx') THEN 'pending' ELSE state END WHERE owner_id=?1 AND subscription_id=?2",params![state.store.owner_id(),id,generation])?;
        tx.commit()?;
        if !cached {
            cache.insert(verification_key.clone(), (now + 30, false));
        }
        (id, generation, active, cached)
    };
    if !active && !cached {
        tracing::info!(target:"hennery_events",subscription_id=%id,generation,lifecycle="verification_started","Events callback verification started");
        let challenge = hex::encode(hennery_kernel::secret::random_bytes::<32>());
        let reply = runtime
            .post(
                &input.delivery.url,
                secret,
                &id,
                &format!("msg_verification_{}", uuid::Uuid::now_v7()),
                &json!({"type":"verification","challenge":challenge}),
            )
            .await?;
        let echoed: Value = serde_json::from_slice(&reply).map_err(|_| anyhow::anyhow!("challenge_failed"))?;
        // Compare fixed-size challenge digests in constant time.
        use sha2::{Digest, Sha256};
        use subtle::ConstantTimeEq;
        ensure!(
            bool::from(
                Sha256::digest(echoed["challenge"].as_str().unwrap_or("").as_bytes())
                    .ct_eq(&Sha256::digest(challenge.as_bytes()))
            ),
            "challenge_failed"
        );
    }
    runtime
        .verification
        .lock()
        .unwrap()
        .insert(verification_key, (expiry, true));
    state
        .store
        .external_authorized_read(identity, &input.arguments.session_id, false)?;
    let changed = {
        let mut conn = state.store.conn();
        let tx = conn.transaction()?;
        ensure!(
            crate::external_clients::live(&tx, state.store.owner_id(), identity)?,
            "external_unauthenticated"
        );
        crate::external_control_store::session_scope(
            &tx,
            state.store.owner_id(),
            &identity.client,
            &input.arguments.session_id,
            false,
        )?;
        let changed=tx.execute("UPDATE external_event_subscriptions SET state='active',last_error=NULL WHERE owner_id=?1 AND id=?2 AND generation=?3 AND expires_at>?4 AND state NOT IN ('revoked','expired','gap')",params![state.store.owner_id(),id,generation,unix_now()])?;
        tx.commit()?;
        changed
    };
    ensure!(changed == 1, "external_forbidden");
    tracing::info!(target:"hennery_events",subscription_id=%id,generation,lifecycle="active","Events webhook active");
    Ok(
        json!({"id":id,"refreshBefore":hennery_kernel::secret::rfc3339(expiry),"cursor":null,"truncated":false,"deliveryStatus":{"active":true,"lastError":null}}),
    )
}

pub(crate) fn unsubscribe(state: &AppState, identity: &ExternalIdentity, value: Value) -> Result<Value> {
    ensure!(identity.client.read_events, "external_forbidden");
    let input: Input = serde_json::from_value(value).map_err(|_| anyhow::anyhow!("invalid_arguments"))?;
    state
        .store
        .external_authorized_read(identity, &input.arguments.session_id, false)?;
    let hash = identity_hash(&input);
    state.store.conn().execute(
        "DELETE FROM external_event_subscriptions WHERE owner_id=?1 AND grant_id=?2 AND identity_hash=?3",
        params![state.store.owner_id(), identity.client.client_id, hash],
    )?;
    Ok(json!({}))
}

pub fn start(state: AppState) {
    let Some(runtime) = state.external_events.get() else {
        return;
    };
    if runtime.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        loop {
            if state.shutdown.is_cancelled() {
                break;
            }
            if dispatch_once(&state).await.is_err() {
                tracing::warn!(target:"hennery_events",failure="dispatch_internal","Events dispatch failed");
            }
            tokio::select! {_=state.shutdown.cancelled()=>break,_=tokio::time::sleep(std::time::Duration::from_secs(1))=>{}}
        }
    });
}
struct Work {
    id: String,
    grant: String,
    revision: i64,
    session: String,
    generation: i64,
    version: u32,
    url: Vec<u8>,
    secret: Vec<u8>,
    sequence: i64,
    event_id: String,
    name: String,
    timestamp: String,
    data: String,
    attempts: i64,
}
async fn dispatch_once(state: &AppState) -> Result<()> {
    let Some(runtime) = state.external_events.get() else {
        return Ok(());
    };
    let now = unix_now();
    let work = {
        let mut conn = state.store.conn();
        let tx = conn.transaction()?;
        super::external_events::fanout_in(&tx, state.store.owner_id(), now)?;
        tx.execute("UPDATE external_event_deliveries SET state='pending',lease_until=NULL WHERE owner_id=?1 AND state='leased' AND lease_until<=?2",params![state.store.owner_id(),now])?;
        let work=tx.query_row("SELECT s.id,s.grant_id,s.grant_revision,s.session_id,s.generation,s.key_version,s.destination,s.secret,d.event_sequence,f.event_id,f.name,f.timestamp,f.data,d.attempts
   FROM external_event_subscriptions s JOIN external_event_deliveries d ON d.owner_id=s.owner_id AND d.subscription_id=s.id
   JOIN external_event_facts f ON f.sequence=d.event_sequence AND f.owner_id=d.owner_id
   WHERE s.owner_id=?1 AND s.state IN ('active','overflow') AND s.expires_at>?2 AND d.state='pending' AND d.next_attempt_at<=?2 AND d.generation=s.generation
   AND NOT EXISTS(SELECT 1 FROM external_event_deliveries earlier WHERE earlier.owner_id=d.owner_id AND earlier.subscription_id=d.subscription_id AND earlier.event_sequence<d.event_sequence AND earlier.state IN ('pending','leased'))
   ORDER BY d.event_sequence LIMIT 1",params![state.store.owner_id(),now],|r|Ok(Work{id:r.get(0)?,grant:r.get(1)?,revision:r.get(2)?,session:r.get(3)?,generation:r.get(4)?,version:r.get(5)?,url:r.get(6)?,secret:r.get(7)?,sequence:r.get(8)?,event_id:r.get(9)?,name:r.get(10)?,timestamp:r.get(11)?,data:r.get(12)?,attempts:r.get(13)?})).optional()?;
        if let Some(ref w) = work {
            tx.execute("UPDATE external_event_deliveries SET state='leased',lease_until=?4,attempts=attempts+1 WHERE owner_id=?1 AND subscription_id=?2 AND event_sequence=?3",params![state.store.owner_id(),w.id,w.sequence,now+30])?;
        }
        tx.commit()?;
        work
    };
    let Some(w) = work else {
        return Ok(());
    };
    let identity = state.store.external_events_identity(&w.grant, w.revision)?;
    if !identity.as_ref().is_some_and(|identity| {
        state
            .store
            .external_authorized_read(identity, &w.session, false)
            .is_ok()
    }) {
        state.store.conn().execute("UPDATE external_event_subscriptions SET state='revoked',destination=NULL,secret=NULL,generation=generation+1,last_error='authority_revoked' WHERE owner_id=?1 AND id=?2 AND generation=?3",params![state.store.owner_id(),w.id,w.generation])?;
        return Ok(());
    }
    let url = crypto::open(&runtime.key, &w.id, "events.destination", w.version, &w.url)?;
    let secret = crypto::open(&runtime.key, &w.id, "events.secret", w.version, &w.secret)?;
    let url = std::str::from_utf8(&url)?;
    let secret = std::str::from_utf8(&secret)?;
    // Generation and state are fenced immediately before sending. In-flight requests may complete after revocation.
    let current:bool=state.store.conn().query_row("SELECT EXISTS(SELECT 1 FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2 AND generation=?3 AND state IN ('active','overflow') AND expires_at>?4)",params![state.store.owner_id(),w.id,w.generation,unix_now()],|r|r.get(0))?;
    if !current {
        return Ok(());
    }
    let body = json!({"eventId":w.event_id,"name":w.name,"timestamp":w.timestamp,"data":serde_json::from_str::<Value>(&w.data)?,"cursor":null});
    let started = std::time::Instant::now();
    let result = runtime.post(url, secret, &w.id, &w.event_id, &body).await;
    let (status, error) = match &result {
        Ok(_) => ("accepted", None),
        Err(error) if error.to_string() == "http_4xx" => ("failed", Some("http_4xx")),
        Err(error) if error.to_string() == "event_rejected" => ("failed", Some("event_rejected")),
        Err(error) if error.to_string() == "http_429" => ("pending", Some("http_429")),
        Err(error) if error.to_string() == "timeout" => ("pending", Some("timeout")),
        Err(error) if error.to_string() == "http_5xx" => ("pending", Some("http_5xx")),
        Err(_) => ("pending", Some("connection_refused")),
    };
    let retry_after = result
        .as_ref()
        .err()
        .and_then(|e| e.downcast_ref::<DeliveryFailure>())
        .map(|e| e.retry_after)
        .unwrap_or(0);
    let next = unix_now()
        + ((1i64 << w.attempts.min(8)) + i64::from(hennery_kernel::secret::random_bytes::<1>()[0] % 5))
            .min(300)
            .max(retry_after);
    state.store.conn().execute("UPDATE external_event_deliveries SET state=?5,last_error=?6,next_attempt_at=?7,lease_until=NULL WHERE owner_id=?1 AND subscription_id=?2 AND event_sequence=?3 AND generation=?4 AND state='leased'",params![state.store.owner_id(),w.id,w.sequence,w.generation,status,error,next])?;
    if let Some(category) = error {
        state.store.conn().execute(
            "UPDATE external_event_subscriptions SET last_error=?4 WHERE owner_id=?1 AND id=?2 AND generation=?3",
            params![state.store.owner_id(), w.id, w.generation, category],
        )?;
        tracing::warn!(target:"hennery_events",subscription_id=%w.id,generation=w.generation,event_id=%w.event_id,attempt=w.attempts+1,failure=category,lifecycle="delivery_failed","Events callback failed");
    }
    if status == "accepted" {
        state.store.conn().execute("UPDATE external_event_subscriptions SET last_delivery_at=?4,last_error=NULL WHERE owner_id=?1 AND id=?2 AND generation=?3",params![state.store.owner_id(),w.id,w.generation,unix_now()])?;
    }
    if status == "failed" && error != Some("event_rejected") {
        state.store.conn().execute("UPDATE external_event_subscriptions SET state='suspended',last_error=?4 WHERE owner_id=?1 AND id=?2 AND generation=?3",params![state.store.owner_id(),w.id,w.generation,error])?;
    }
    tracing::info!(target:"hennery_events",trace_id=%w.id,subscription_id=%w.id,generation=w.generation,event_id=%w.event_id,attempt=w.attempts+1,elapsed_ms=started.elapsed().as_millis() as u64,status,failure=error.unwrap_or("none"),"Events callback attempt finished");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_require_https_public_hosts_and_no_userinfo() {
        for url in [
            "http://example.com/hook",
            "https://127.0.0.1/hook",
            "https://[::1]/hook",
            "https://localhost/hook",
            "https://x.localhost/hook",
            "https://10.0.0.1/hook",
            "https://user:pass@example.com/hook",
            "https://example.com/#fragment",
        ] {
            assert!(destination(url).is_err(), "{url}");
        }
        assert!(destination("https://example.com/hooks/private-routing").is_ok());
    }
    #[test]
    fn established_standard_webhooks_signatures_verify() {
        use base64::Engine;
        let secret = format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode([7u8; 32]));
        let webhook = standardwebhooks::Webhook::new(&secret).unwrap();
        let now = unix_now();
        let payload = br#"{"eventId":"stable"}"#;
        let signature = webhook.sign("stable", now, payload).unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("webhook-id", "stable".parse().unwrap());
        headers.insert("webhook-timestamp", now.to_string().parse().unwrap());
        headers.insert("webhook-signature", signature.parse().unwrap());
        webhook.verify(payload, &headers).unwrap();
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use hennery_kernel::{
        hosts::{Enrollment, Hosts},
        operator::Operator,
    };
    #[tokio::test]
    async fn verification_delivery_refresh_rotation_and_expiry_are_durable() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("delivery.db");
        let hosts = Hosts::open(&db).unwrap();
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "test".into(),
                    host_version: "test".into(),
                    platform: "test".into(),
                },
                0,
            )
            .unwrap();
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let store = crate::store::Store::open(&db).unwrap();
        store
            .create_session("s", "host", "fake", "/project", &hat, None)
            .unwrap();
        let (client, token) = store
            .issue_external_client(&crate::external_clients::NewClient {
                label: "test".into(),
                hat_id: hat,
                roots: vec![crate::external_clients::RootGrant {
                    host_id: "host".into(),
                    root: "/project".into(),
                }],
                read_metadata: true,
                read_events: true,
                existing_sessions: true,
                expires_in_days: 1,
                never_expires: false,
                ..Default::default()
            })
            .unwrap();
        let identity = store.authenticate_external(&token).unwrap().unwrap();
        let state = AppState::new(store, hosts, Operator::open(&db).unwrap());
        configure(
            &state,
            Arc::new(MasterKey::from_bytes([9; 32])),
            Egress::new(hennery_kernel::egress::Timeouts::DEFAULT).unwrap(),
        )
        .unwrap();
        let secret = format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode([7u8; 32]));
        let input = json!({"name":"hennery.turn.ended","arguments":{"session_id":"s"},"delivery":{"mode":"webhook","url":"https://example.com/secret-path","secret":secret},"cursor":null});
        let duplicate = input.clone();
        let duplicate_identity = state.store.authenticate_external(&token).unwrap().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let capture = requests.clone();
        let verify_secret = secret.clone();
        let during_challenge = state.clone();
        let uncertain = std::sync::atomic::AtomicBool::new(true);
        *state.external_events.get().unwrap().transport.lock().unwrap() = Some(Arc::new(move |request| {
            let body = request.body().unwrap().as_bytes().unwrap();
            standardwebhooks::Webhook::new(&verify_secret)
                .unwrap()
                .verify(body, request.headers())
                .unwrap();
            assert!(request.headers().contains_key("x-mcp-subscription-id"));
            let value: Value = serde_json::from_slice(body).unwrap();
            capture.lock().unwrap().push(value.clone());
            if value["type"] == "verification" {
                use futures::FutureExt;
                let duplicate_error = subscribe(&during_challenge, &duplicate_identity, duplicate.clone())
                    .now_or_never()
                    .expect("duplicate must be rejected before attempting transport")
                    .unwrap_err();
                assert_eq!(duplicate_error.to_string(), "challenge_rate_limit");

                let mut conn = during_challenge.store.conn();
                let tx = conn.transaction().unwrap();
                super::super::external_events::record_in(
                    &tx,
                    during_challenge.store.owner_id(),
                    &hennery_proto::rest::EventDto {
                        event_id: 1,
                        session_id: "s".into(),
                        host_seq: None,
                        kind: "turn_ended".into(),
                        body: json!({"outcome":"completed"}),
                        ts: hennery_kernel::secret::rfc3339(unix_now()),
                    },
                )
                .unwrap();
                super::super::external_events::fanout_in(&tx, during_challenge.store.owner_id(), unix_now()).unwrap();
                tx.commit().unwrap();
                Ok(serde_json::to_vec(&json!({"challenge":value["challenge"]})).unwrap())
            } else {
                if uncertain.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    anyhow::bail!("timeout");
                }
                Ok(Vec::new())
            }
        }));
        // An independent owner's fence must not advance when this owner subscribes.
        state
            .store
            .conn()
            .execute(
                "INSERT INTO owners(id,created_at,set_up_at) VALUES ('other-events-owner',9223372036854775807,0)",
                [],
            )
            .unwrap();
        state
            .store
            .conn()
            .execute(
                "INSERT INTO external_event_generation_counter(owner_id,value) VALUES ('other-events-owner',700) ON CONFLICT(owner_id) DO UPDATE SET value=excluded.value",
                [],
            )
            .unwrap();
        let first = subscribe(&state, &identity, input.clone()).await.unwrap();
        assert_eq!(
            state
                .store
                .conn()
                .query_row(
                    "SELECT value FROM external_event_generation_counter WHERE owner_id='other-events-owner'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            700
        );
        assert_eq!(
            state
                .store
                .conn()
                .query_row(
                    "SELECT value FROM external_event_generation_counter WHERE owner_id=?1",
                    [state.store.owner_id()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(requests.lock().unwrap().len(), 1);
        let refreshed = subscribe(&state, &identity, input.clone()).await.unwrap();
        assert_eq!(first["id"], refreshed["id"]);
        {
            let mut conn = state.store.conn();
            let tx = conn.transaction().unwrap();
            super::super::external_events::record_in(
                &tx,
                state.store.owner_id(),
                &hennery_proto::rest::EventDto {
                    event_id: 1,
                    session_id: "s".into(),
                    host_seq: None,
                    kind: "turn_ended".into(),
                    body: json!({"outcome":"completed"}),
                    ts: hennery_kernel::secret::rfc3339(unix_now()),
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
        dispatch_once(&state).await.unwrap();
        dispatch_once(&state).await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 2);
        state
            .store
            .conn()
            .execute("UPDATE external_event_deliveries SET next_attempt_at=0", [])
            .unwrap();
        dispatch_once(&state).await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 3);
        {
            let captured = requests.lock().unwrap();
            assert_eq!(captured[1]["eventId"], captured[2]["eventId"]);
        }
        let mut rotated = input.clone();
        rotated["delivery"]["secret"] = json!(format!(
            "whsec_{}",
            base64::engine::general_purpose::STANDARD.encode([8u8; 32])
        ));
        subscribe(&state, &identity, rotated).await.unwrap();
        dispatch_once(&state).await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 3);
        state
            .store
            .conn()
            .execute(
                "UPDATE external_event_subscriptions SET expires_at=0 WHERE owner_id=?1 AND grant_id=?2",
                params![state.store.owner_id(), client.client_id],
            )
            .unwrap();
        let fresh = subscribe(&state, &identity, input.clone()).await.unwrap();
        assert_eq!(fresh["id"], first["id"]);
        assert!(
            state
                .store
                .conn()
                .query_row("SELECT generation FROM external_event_subscriptions", [], |r| r
                    .get::<_, i64>(0))
                .unwrap()
                > 1
        );
        dispatch_once(&state).await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 3);
        unsubscribe(&state, &identity, input.clone()).unwrap();
        unsubscribe(&state, &identity, input).unwrap();
    }
    fn regression_fixture() -> (tempfile::TempDir, AppState, ExternalIdentity, Value) {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("delivery.db");
        let hosts = Hosts::open(&db).unwrap();
        hosts
            .register(
                "host",
                &Enrollment {
                    public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                    name: "test".into(),
                    host_version: "test".into(),
                    platform: "test".into(),
                },
                0,
            )
            .unwrap();
        let hat = hosts.host("host").unwrap().unwrap().default_hat_id;
        let store = crate::store::Store::open(&db).unwrap();
        store
            .create_session("s", "host", "fake", "/project", &hat, None)
            .unwrap();
        let (_client, token) = store
            .issue_external_client(&crate::external_clients::NewClient {
                label: "test".into(),
                hat_id: hat,
                roots: vec![crate::external_clients::RootGrant {
                    host_id: "host".into(),
                    root: "/project".into(),
                }],
                read_metadata: true,
                read_events: true,
                existing_sessions: true,
                expires_in_days: 1,
                never_expires: false,
                ..Default::default()
            })
            .unwrap();
        let identity = store.authenticate_external(&token).unwrap().unwrap();
        let state = AppState::new(store, hosts, Operator::open(&db).unwrap());
        configure(
            &state,
            Arc::new(MasterKey::from_bytes([9; 32])),
            Egress::new(hennery_kernel::egress::Timeouts::DEFAULT).unwrap(),
        )
        .unwrap();
        let secret = format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode([7u8; 32]));

        *state.external_events.get().unwrap().transport.lock().unwrap() = Some(Arc::new(|request| {
            let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            Ok(serde_json::to_vec(&json!({"challenge":body["challenge"]})).unwrap())
        }));
        let input = json!({"name":"hennery.turn.ended","arguments":{"session_id":"s"},"delivery":{"mode":"webhook","url":"https://example.com/regression","secret":secret},"cursor":null});
        (dir, state, identity, input)
    }

    #[tokio::test]
    async fn expired_incarnation_obeys_session_owner_and_pending_admission() {
        let (_dir, state, identity, input) = regression_fixture();
        subscribe(&state, &identity, input.clone()).await.unwrap();
        state
            .store
            .create_session(
                "other",
                "host",
                "fake",
                "/project",
                &identity.client.hat_id.clone().unwrap(),
                None,
            )
            .unwrap();
        for (case, count) in [("session", 20), ("owner", 100), ("pending", 1)] {
            state
                .store
                .conn()
                .execute("UPDATE external_event_subscriptions SET expires_at=0", [])
                .unwrap();
            let session = if case == "session" { "s" } else { "other" };
            state.store.conn().execute("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<?1)
              INSERT INTO external_event_subscriptions(owner_id,id,grant_id,grant_revision,identity_hash,session_id,name,generation,expires_at,state,activation_watermark,scan_watermark)
              SELECT owner_id,'filler-'||x,grant_id,grant_revision,'filler-'||x,?2,name,generation,?3,'active',0,0 FROM external_event_subscriptions,n WHERE expires_at=0",params![count,session,unix_now()+3600]).unwrap();
            if case == "pending" {
                state.store.conn().execute("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO external_event_facts(owner_id,session_id,source_event_id,name,event_id,timestamp,data) SELECT ?1,'other',100000+x,'hennery.turn.ended','quota-'||x,?2,'{}' FROM n",params![state.store.owner_id(),hennery_kernel::secret::rfc3339(unix_now())]).unwrap();
                state.store.conn().execute("INSERT INTO external_event_deliveries(owner_id,subscription_id,event_sequence,generation,next_attempt_at) SELECT owner_id,'filler-1',sequence,1,0 FROM external_event_facts WHERE event_id LIKE 'quota-%'",[]).unwrap();
            }
            let error = subscribe(&state, &identity, input.clone()).await.unwrap_err();
            assert_eq!(error.to_string(), "subscription_limit", "{case}");
            assert_eq!(
                state
                    .store
                    .conn()
                    .query_row(
                        "SELECT count(*) FROM external_event_subscriptions WHERE expires_at=0",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                1,
                "rejection rolls back expired-row deletion"
            );
            state
                .store
                .conn()
                .execute("DELETE FROM external_event_subscriptions WHERE id LIKE 'filler-%'", [])
                .unwrap();
            state
                .store
                .conn()
                .execute("DELETE FROM external_event_facts WHERE event_id LIKE 'quota-%'", [])
                .unwrap();
        }
    }

    #[tokio::test]
    async fn retention_preserves_gaps_for_suspended_and_verifying_retryable_work() {
        let (_dir, state, identity, input) = regression_fixture();
        for (index, (subscription_state, delivery_state, last_error, gap)) in [
            ("suspended", "pending", None, true),
            ("suspended", "leased", None, true),
            ("suspended", "failed", Some("http_4xx"), true),
            ("verifying", "pending", None, true),
            ("verifying", "failed", Some("http_4xx"), true),
            ("suspended", "failed", Some("event_rejected"), false),
            ("suspended", "accepted", None, false),
        ]
        .into_iter()
        .enumerate()
        {
            let subscription = subscribe(&state, &identity, input.clone()).await.unwrap();
            let id = subscription["id"].as_str().unwrap();
            {
                let mut conn = state.store.conn();
                let tx = conn.transaction().unwrap();
                super::super::external_events::record_in(
                    &tx,
                    state.store.owner_id(),
                    &hennery_proto::rest::EventDto {
                        event_id: 90000 + index as i64,
                        session_id: "s".into(),
                        host_seq: None,
                        kind: "turn_ended".into(),
                        body: json!({"outcome":"completed"}),
                        ts: hennery_kernel::secret::rfc3339(unix_now() - 8 * 86400),
                    },
                )
                .unwrap();
                tx.execute("INSERT INTO external_event_deliveries(owner_id,subscription_id,event_sequence,generation,state,next_attempt_at,last_error) SELECT ?1,?2,MAX(sequence),1,?3,0,?4 FROM external_event_facts",params![state.store.owner_id(),id,delivery_state,last_error]).unwrap();
                tx.execute("UPDATE external_event_subscriptions SET state=?2,scan_watermark=(SELECT MAX(sequence) FROM external_event_facts) WHERE id=?1",params![id,subscription_state]).unwrap();
                super::super::external_events::fanout_in(&tx, state.store.owner_id(), unix_now()).unwrap();
                tx.commit().unwrap();
            }
            let status: String = state
                .store
                .conn()
                .query_row(
                    "SELECT state FROM external_event_subscriptions WHERE id=?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            if gap {
                assert_eq!(status, "gap", "{subscription_state}/{delivery_state}/{last_error:?}");
                assert_eq!(
                    state
                        .store
                        .conn()
                        .query_row(
                            "SELECT last_error FROM external_event_subscriptions WHERE id=?1",
                            [id],
                            |r| r.get::<_, String>(0)
                        )
                        .unwrap(),
                    "retention_gap"
                );
                assert_eq!(
                    subscribe(&state, &identity, input.clone())
                        .await
                        .unwrap_err()
                        .to_string(),
                    "resubscribe_required"
                );
            } else {
                assert_ne!(status, "gap");
            }
            unsubscribe(&state, &identity, input.clone()).unwrap();
        }
    }
    #[tokio::test]
    async fn owners_have_independent_watermarks_retention_and_stale_lease_fences() {
        let (_dir, state, identity, input) = regression_fixture();
        let owner = state.store.owner_id();
        let now = unix_now();
        {
            let conn = state.store.conn();
            conn.execute(
                "INSERT INTO owners(id,created_at,set_up_at) VALUES ('foreign-owner',9223372036854775807,0)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO hats(id,owner_id,name,colour,created_at) VALUES ('foreign-hat','foreign-owner','Foreign','#64748b',0)",[]).unwrap();
            conn.execute("INSERT INTO sessions(owner_id,id,host_id,agent,cwd,lifecycle,created_at,last_event_at,hat_id) VALUES ('foreign-owner','foreign-session','host','fake','/project','active','now','now','foreign-hat')",[]).unwrap();
            conn.execute("INSERT INTO external_clients(owner_id,id,label,token_hash,read_metadata,existing_sessions,revision,expires_at) VALUES ('foreign-owner',?1,'Foreign','foreign-token',1,1,1,9223372036854775807)",[&identity.client.client_id]).unwrap();
            conn.execute(
                "INSERT INTO external_event_generation_counter(owner_id,value) VALUES ('foreign-owner',700)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO external_event_facts(owner_id,session_id,source_event_id,name,event_id,timestamp,data) VALUES (?1,'s',1,'hennery.turn.ended','own-before',?2,'{}')",params![owner,hennery_kernel::secret::rfc3339(now)]).unwrap();
            conn.execute("INSERT INTO external_event_facts(owner_id,session_id,source_event_id,name,event_id,timestamp,data) VALUES ('foreign-owner','foreign-session',1,'hennery.turn.ended','foreign-old',?1,'{}')",[hennery_kernel::secret::rfc3339(now-8*86400)]).unwrap();
        }
        let first = subscribe(&state, &identity, input.clone()).await.unwrap();
        let id = first["id"].as_str().unwrap();
        let old_generation: i64 = state
            .store
            .conn()
            .query_row(
                "SELECT generation FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                params![owner, id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            state
                .store
                .conn()
                .query_row(
                    "SELECT activation_watermark FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                    params![owner, id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        {
            let conn = state.store.conn();
            conn.execute("INSERT INTO external_event_subscriptions(owner_id,id,grant_id,grant_revision,identity_hash,session_id,name,generation,expires_at,state,activation_watermark,scan_watermark) VALUES ('foreign-owner',?1,?2,1,'foreign-tuple','foreign-session','hennery.turn.ended',701,9223372036854775807,'active',0,2)",params![id,identity.client.client_id]).unwrap();
            conn.execute("INSERT INTO external_event_deliveries(owner_id,subscription_id,event_sequence,generation,state,next_attempt_at,lease_until) VALUES ('foreign-owner',?1,2,701,'leased',0,9223372036854775807)",[id]).unwrap();
        }
        unsubscribe(&state, &identity, input.clone()).unwrap();
        let recreated = subscribe(&state, &identity, input.clone()).await.unwrap();
        assert_eq!(recreated["id"], first["id"]);
        let new_generation: i64 = state
            .store
            .conn()
            .query_row(
                "SELECT generation FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                params![owner, id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(new_generation > old_generation);
        {
            let mut conn = state.store.conn();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO external_event_facts(owner_id,session_id,source_event_id,name,event_id,timestamp,data) VALUES (?1,'s',2,'hennery.turn.ended','own-after',?2,'{}')",params![owner,hennery_kernel::secret::rfc3339(now)]).unwrap();
            super::super::external_events::fanout_in(&tx, owner, now).unwrap();
            tx.commit().unwrap();
            assert_eq!(conn.query_row("SELECT count(*) FROM external_event_deliveries WHERE owner_id=?1 AND subscription_id=?2 AND generation=?3",params![owner,id,new_generation],|r|r.get::<_,i64>(0)).unwrap(),1);
            assert_eq!(conn.execute("UPDATE external_event_subscriptions SET state='active' WHERE owner_id=?1 AND id=?2 AND generation=?3",params![owner,id,old_generation]).unwrap(),0);
            assert_eq!(conn.execute("UPDATE external_event_deliveries SET state='accepted' WHERE owner_id=?1 AND subscription_id=?2 AND event_sequence=3 AND generation=?3",params![owner,id,old_generation]).unwrap(),0);
            assert_eq!(
                conn.query_row(
                    "SELECT count(*) FROM external_event_facts WHERE owner_id='foreign-owner'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            assert_eq!(
                conn.query_row(
                    "SELECT state FROM external_event_deliveries WHERE owner_id='foreign-owner' AND subscription_id=?1",
                    [id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "leased"
            );
            assert_eq!(
                conn.query_row(
                    "SELECT value FROM external_event_generation_counter WHERE owner_id='foreign-owner'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                700
            );
            assert_eq!(
                conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        state.store.revoke_external_client(&identity.client.client_id).unwrap();
        let conn = state.store.conn();
        assert_eq!(
            conn.query_row(
                "SELECT state FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                params![owner, id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "revoked"
        );
        assert_eq!(
            conn.execute(
                "UPDATE external_event_subscriptions SET state='active' WHERE owner_id=?1 AND id=?2 AND generation=?3",
                params![owner, id, new_generation]
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT state FROM external_event_subscriptions WHERE owner_id='foreign-owner' AND id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "active"
        );
    }
    #[tokio::test]
    async fn original_pr_upgrade_recreates_deleted_public_id_above_old_global_fence() {
        let (dir, state, identity, input) = regression_fixture();
        let grant = identity.client.client_id.clone();
        let revision = identity.client.revision;
        let first = subscribe(&state, &identity, input.clone()).await.unwrap();
        let id = first["id"].as_str().unwrap().to_owned();
        unsubscribe(&state, &identity, input.clone()).unwrap();
        {
            let mut conn = state.store.conn();
            // Reconstruct the original PR counter schema and migration version after eager cleanup.
            conn.execute_batch("DROP TABLE external_event_generation_counter; CREATE TABLE external_event_generation_counter(id INTEGER PRIMARY KEY CHECK(id=1),value INTEGER NOT NULL); INSERT INTO external_event_generation_counter VALUES(1,700);").unwrap();
            // Only the fence schema was reverted. Replay that migration
            // through the normal migrator without replaying newer migrations
            // whose objects are still present in the fixture.
            let migrations = crate::store::MIGRATIONS;
            let fence = migrations
                .iter()
                .position(|sql| *sql == include_str!("external_events_owner_fence.sql"))
                .unwrap();
            conn.pragma_update(None, "user_version", fence as i64).unwrap();
            hennery_kernel::db::migrate(&mut conn, &migrations[..=fence]).unwrap();
            conn.pragma_update(None, "user_version", migrations.len() as i64)
                .unwrap();
        }
        drop(identity);
        drop(state);
        let db = dir.path().join("delivery.db");
        let state = AppState::new(
            crate::store::Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        let identity = state.store.external_events_identity(&grant, revision).unwrap().unwrap();
        configure(
            &state,
            Arc::new(MasterKey::from_bytes([9; 32])),
            Egress::new(hennery_kernel::egress::Timeouts::DEFAULT).unwrap(),
        )
        .unwrap();
        *state.external_events.get().unwrap().transport.lock().unwrap() = Some(Arc::new(|request| {
            let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            Ok(serde_json::to_vec(&json!({"challenge":body["challenge"]})).unwrap())
        }));
        let recreated = subscribe(&state, &identity, input).await.unwrap();
        assert_eq!(recreated["id"], id);
        let conn = state.store.conn();
        let owner = state.store.owner_id();
        let generation: i64 = conn
            .query_row(
                "SELECT generation FROM external_event_subscriptions WHERE owner_id=?1 AND id=?2",
                params![owner, id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(generation > 700);
        assert_eq!(
            conn.execute(
                "UPDATE external_event_subscriptions SET state='active' WHERE owner_id=?1 AND id=?2 AND generation=700",
                params![owner, id]
            )
            .unwrap(),
            0
        );
        conn.execute("INSERT INTO external_event_facts(owner_id,session_id,source_event_id,name,event_id,timestamp,data) VALUES (?1,'s',1,'hennery.turn.ended','upgraded-event','now','{}')",[owner]).unwrap();
        let sequence = conn.last_insert_rowid();
        conn.execute("INSERT INTO external_event_deliveries(owner_id,subscription_id,event_sequence,generation,state,next_attempt_at) VALUES (?1,?2,?3,?4,'leased',0)",params![owner,id,sequence,generation]).unwrap();
        assert_eq!(conn.execute("UPDATE external_event_deliveries SET state='accepted' WHERE owner_id=?1 AND subscription_id=?2 AND event_sequence=?3 AND generation=700",params![owner,id,sequence]).unwrap(),0);
        assert_eq!(
            conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
