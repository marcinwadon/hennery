//! Step-up (kernel spec §3.4, §11) and the signed-in sessions (§3.2):
//! minting a pairing code, changing or revoking a host, replacing its path
//! rules, changing a hat (plan 5a decisions 7 and 8), re-assigning a
//! session to another hat (plan 5d decision 2), subscribing a browser to
//! push (plan 10a decision 4), deleting a session (plan 9a decision 5),
//! purging a hat (plan 9c decision 10) and revoking a signed-in session
//! need a password check within the last five minutes, and are refused
//! without one, accepted within five minutes, and refused after.

use hennery_kernel::hosts::Hosts;
use hennery_kernel::operator::{CheckPurpose, MAX_QUEUED_CHECKS, Operator};
use hennery_kernel::secret::unix_now;
use hennery_proto::rest::{ApiError, AuthSessionItem, StepUpRequest};
use hennery_sessions::AppState;
use hennery_sessions::store::Store;
use hennery_testkit::{OWNER_PASSWORD, PUBLIC_URL};
use std::net::SocketAddr;
use std::time::Duration;

#[tokio::test]
async fn mcp_source_policy_changes_require_step_up_and_omit_preserves_the_setting() {
    let c = Collector::start().await;
    let hat = c.state.hosts.default_hat_for_new_hosts().unwrap();
    let path = format!("/api/hats/{hat}");
    let stale = c.session(301);
    assert_eq!(
        code_of(
            c.request(&stale, "PATCH", &path)
                .json(&serde_json::json!({"mcp_source_policy":"managed_only"}))
                .send()
                .await
                .unwrap()
        )
        .await,
        (403, "step_up_required".into())
    );
    let fresh = c.session(0);
    let response = c
        .request(&fresh, "PATCH", &path)
        .json(&serde_json::json!({"mcp_source_policy":"managed_only"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let value: serde_json::Value = response.json().await.unwrap();
    assert_eq!(value["mcp_source_policy"], "managed_only");
    assert_eq!(value["mcp_policy_revision"], 1);
    let response = c
        .request(&fresh, "PATCH", &path)
        .json(&serde_json::json!({"name":"Renamed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let value: serde_json::Value = response.json().await.unwrap();
    assert_eq!(value["mcp_source_policy"], "managed_only");
    assert_eq!(value["mcp_policy_revision"], 1);
    assert_eq!(
        c.request(&fresh, "PATCH", &path)
            .json(&serde_json::json!({"mcp_source_policy":"future"}))
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
}
#[tokio::test]
async fn per_agent_source_overrides_require_step_up_and_reset_preserves_revision() {
    let c = Collector::start().await;
    let hat = c.state.hosts.default_hat_for_new_hosts().unwrap();
    let path = format!("/api/hats/{hat}");
    let stale = c.session(301);
    let patch = serde_json::json!({"mcp_source_overrides":{"claude":"managed_only","codex":"legacy"}});
    assert_eq!(
        code_of(c.request(&stale, "PATCH", &path).json(&patch).send().await.unwrap()).await,
        (403, "step_up_required".into())
    );
    let fresh = c.session(0);
    let response = c.request(&fresh, "PATCH", &path).json(&patch).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let saved: serde_json::Value = response.json().await.unwrap();
    assert_eq!(saved["mcp_source_overrides"]["claude"]["policy"], "managed_only");
    assert_eq!(saved["mcp_source_overrides"]["codex"]["policy"], "legacy");
    let response = c
        .request(&fresh, "PATCH", &path)
        .json(&serde_json::json!({"name":"Renamed"}))
        .send()
        .await
        .unwrap();
    let unchanged: serde_json::Value = response.json().await.unwrap();
    assert_eq!(saved["mcp_source_overrides"], unchanged["mcp_source_overrides"]);
    let response = c
        .request(&fresh, "PATCH", &path)
        .json(&serde_json::json!({"mcp_source_overrides":{"claude":null}}))
        .send()
        .await
        .unwrap();
    let reset: serde_json::Value = response.json().await.unwrap();
    assert!(reset["mcp_source_overrides"]["claude"]["policy"].is_null());
    assert_eq!(reset["mcp_source_overrides"]["claude"]["revision"], 2);
    assert_eq!(
        reset["mcp_source_overrides"]["codex"],
        saved["mcp_source_overrides"]["codex"]
    );
    assert_eq!(
        c.request(&fresh, "PATCH", &path)
            .json(&serde_json::json!({"mcp_source_overrides":{"claude":"unknown"}}))
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
}

struct Collector {
    addr: SocketAddr,
    state: AppState,
    _dir: tempfile::TempDir,
}

impl Collector {
    /// On one database file, as the collector runs: a push subscription is
    /// stored only for a session the registry sees signed in (plan 10a).
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hennery.db");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState::new(
            Store::open(&db).unwrap(),
            Hosts::open(&db).unwrap(),
            Operator::open(&db).unwrap(),
        );
        // Sets the collector up.
        hennery_testkit::operator_client(&state.operator);
        // The session `open_stream` follows: a stream is 404 for an unknown one.
        state
            .store
            .create_session("s-1", "h-1", "fake", "/tmp", "hat-1", None)
            .unwrap();
        tokio::spawn(hennery_sessions::serve(listener, state.clone()));
        Self { addr, state, _dir: dir }
    }

    /// A session whose last password check was `age` seconds ago.
    fn session(&self, age: i64) -> String {
        let phc = hennery_testkit::owner_phc(&self.state.operator);
        self.state
            .operator
            .open_session("test", &phc, unix_now() - age)
            .unwrap()
            .unwrap()
    }

    fn request(&self, session: &str, method: &str, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method.parse().unwrap(), format!("http://{}{path}", self.addr))
            .header("origin", PUBLIC_URL)
            .header("cookie", format!("__Host-hennery_session={session}"))
    }

    async fn step_up(&self, session: &str, password: &str) -> reqwest::Response {
        self.request(session, "POST", "/api/auth/step-up/password")
            .json(&StepUpRequest {
                password: password.into(),
            })
            .send()
            .await
            .unwrap()
    }

    fn id_of(&self, session: &str) -> String {
        self.state
            .operator
            .authenticate(session, unix_now())
            .unwrap()
            .unwrap()
            .session_id
    }
}

async fn code_of(resp: reqwest::Response) -> (u16, String) {
    let status = resp.status().as_u16();
    (
        status,
        resp.json::<ApiError>().await.map(|e| e.code).unwrap_or_default(),
    )
}

#[tokio::test]
async fn delegation_limits_auth_step_up_bounds_and_partial_round_trip() {
    let c = Collector::start().await;
    let path = "/api/settings/delegation-limits";
    let defaults =
        serde_json::json!({"children":8,"starts_per_operator_epoch":32,"automatic_wakes_per_operator_epoch":20});
    for method in ["GET", "PATCH"] {
        let response = c
            .request("invalid", method, path)
            .json(&serde_json::json!({"children":2}))
            .send()
            .await
            .unwrap();
        assert_eq!(code_of(response).await, (401, "unauthenticated".into()));
    }
    let stale = c.session(300);
    assert_eq!(
        code_of(
            c.request(&stale, "PATCH", path)
                .header("content-type", "application/json")
                .body("not-json")
                .send()
                .await
                .unwrap()
        )
        .await,
        (403, "step_up_required".into())
    );
    assert_eq!(
        c.request(&stale, "GET", path)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        defaults
    );
    assert_eq!(
        code_of(
            c.request(&stale, "PATCH", path)
                .json(&serde_json::json!({"children":2}))
                .send()
                .await
                .unwrap()
        )
        .await,
        (403, "step_up_required".into())
    );
    assert_eq!(c.state.store.delegation_limits().unwrap().children, 8);
    assert_eq!(c.step_up(&stale, OWNER_PASSWORD).await.status(), 204);
    let expected =
        serde_json::json!({"children":2,"starts_per_operator_epoch":32,"automatic_wakes_per_operator_epoch":20});
    assert_eq!(
        c.request(&stale, "PATCH", path)
            .json(&serde_json::json!({"children":2}))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        expected
    );
    assert_eq!(
        c.request(&stale, "GET", path)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        expected
    );
    for field in [
        "children",
        "starts_per_operator_epoch",
        "automatic_wakes_per_operator_epoch",
    ] {
        for value in [
            serde_json::json!(0),
            serde_json::json!(65),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("2"),
            serde_json::json!(true),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            let response = c
                .request(&stale, "PATCH", path)
                .json(&serde_json::json!({field:value}))
                .send()
                .await
                .unwrap();
            assert_eq!(code_of(response).await, (400, "invalid_limits".into()));
            assert_eq!(c.state.store.delegation_limits().unwrap().children, 2);
        }
    }
    for body in [
        r#"{"children":1,"children":2}"#,
        r#"{"CHILDREN":2}"#,
        r#"{"children":2,"unknown":1}"#,
        "not-json",
    ] {
        assert_eq!(
            code_of(
                c.request(&stale, "PATCH", path)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .unwrap()
            )
            .await,
            (400, "invalid_limits".into())
        );
    }
    assert_eq!(
        c.request(&stale, "PATCH", path)
            .header("content-type", "application/json")
            .body(r#"{"\u0063hildren":3}"#)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(c.state.store.delegation_limits().unwrap().children, 3);
}

/// A browser's subscription (web-push-native's example keys).
const SUBSCRIBE: &str = r#"{"endpoint":"https://fcm.googleapis.com/fcm/send/x","keys":{"p256dh":"BLn9b-VR0ca83knDNZ32dCHGyjJp-1riX9ZTN40MqV8K_LpQmLqxC_DoHvqvFXO_nGdAB4W9dogZb_sM-uV4JbY","auth":"_ordMnz7uTCmrpBTeUV4Bw"}}"#;

/// Kernel spec §3.4 and §11: every listed action refused without a fresh
/// check, accepted within five minutes, and refused after.
#[tokio::test]
async fn minting_changing_revoking_a_host_and_revoking_a_session_need_a_fresh_password_check() {
    let c = Collector::start().await;
    let other = c.session(0);
    let actions = [
        ("POST", "/api/hosts/pairing-codes".to_string(), None, 201),
        ("PATCH", "/api/hosts/host-9".to_string(), Some(r#"{"name":"x"}"#), 404),
        (
            "PUT",
            "/api/hosts/host-9/path-rules".to_string(),
            Some(r#"{"rules":[]}"#),
            404,
        ),
        ("PATCH", "/api/hats/hat-9".to_string(), Some(r#"{"name":"x"}"#), 404),
        // Refused before anything is read: 403, not 404, for an unknown hat.
        ("POST", "/api/hats/hat-9/purge".to_string(), None, 404),
        // A hat's logo (plan 4d-B2): an unknown hat is 404 before the
        // upload is decoded, so this body, which is no image, never is.
        ("PUT", "/api/hats/hat-9/logo".to_string(), Some(r#"{"data":""}"#), 404),
        (
            "PUT",
            "/api/hats/hat-9/hosts".to_string(),
            Some(r#"{"host_ids":null}"#),
            404,
        ),
        ("DELETE", "/api/hats/hat-9/logo".to_string(), None, 404),
        // A hat's history limit (slice 9): an unknown hat is 404.
        (
            "PUT",
            "/api/hats/hat-9/history".to_string(),
            Some(r#"{"entries_per_turn":1000}"#),
            404,
        ),
        (
            "PATCH",
            "/api/sessions/s-9".to_string(),
            Some(r#"{"hat_id":"hat-9"}"#),
            404,
        ),
        ("POST", "/api/push/subscriptions".to_string(), Some(SUBSCRIBE), 201),
        ("DELETE", "/api/hosts/host-9".to_string(), None, 404),
        // Checked before anything is read: an unknown session is 403 when
        // stale, 404 only once stepped up (plan 9a decision 5).
        ("DELETE", "/api/sessions/s-9".to_string(), None, 404),
        // Dismissing a host removal (plan 9d O10); listing them is a read.
        ("DELETE", "/api/settings/host-removals/f-9".to_string(), None, 404),
        ("DELETE", format!("/api/auth/sessions/{}", c.id_of(&other)), None, 204),
    ];
    let send = |session: &str, method: &str, path: &str, body: Option<&str>| {
        let req = c.request(session, method, path);
        match body {
            Some(body) => req.header("content-type", "application/json").body(body.to_string()),
            None => req,
        }
        .send()
    };
    // Five minutes after the last check: refused, and nothing happens.
    let stale = c.session(5 * 60);
    for (method, path, body, _) in &actions {
        let resp = send(&stale, method, path, *body).await.unwrap();
        assert_eq!(code_of(resp).await, (403, "step_up_required".into()), "{method} {path}");
    }
    // A stale DELETE deletes nothing (plan 9a decision 5).
    c.state
        .store
        .create_session("s-kept", "host-9", "fake", "/tmp", "hat-9", None)
        .unwrap();
    c.state.store.close_now("s-kept").unwrap();
    let resp = send(&stale, "DELETE", "/api/sessions/s-kept", None).await.unwrap();
    assert_eq!(code_of(resp).await, (403, "step_up_required".into()));
    assert!(c.state.store.find_session("s-kept").unwrap().is_some());
    // A PATCH that names no hat needs no step-up (plan 5d decision 2), nor
    // does a GET of the path DELETE shares (plan 9a decision 5), nor a
    // purge's preview, which only reads (plan 9c decision 11).
    let resp = send(&stale, "PATCH", "/api/sessions/s-9", Some("{}")).await.unwrap();
    assert_eq!(resp.status(), 404);
    let resp = send(&stale, "GET", "/api/sessions/s-9", None).await.unwrap();
    assert_eq!(resp.status(), 404);
    let resp = send(&stale, "GET", "/api/hats/hat-9/purge", None).await.unwrap();
    assert_eq!(code_of(resp).await, (404, "not_found".into()));
    // Nor does a hat's logo: it is every `<img>` of the hat (the review's A5).
    let resp = send(&stale, "GET", "/api/hats/hat-9/logo", None).await.unwrap();
    assert_eq!(code_of(resp).await, (404, "not_found".into()));
    let resp = send(&stale, "GET", "/api/settings/host-removals", None).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(c.state.operator.authenticate(&other, unix_now()).unwrap().is_some());
    // A wrong password does not step up.
    assert_eq!(
        code_of(c.step_up(&stale, "wrong password").await).await,
        (401, "invalid_password".into())
    );
    assert_eq!(
        code_of(
            c.request(&stale, "POST", "/api/hosts/pairing-codes")
                .send()
                .await
                .unwrap()
        )
        .await,
        (403, "step_up_required".into())
    );
    // The right one does, for this session.
    assert_eq!(c.step_up(&stale, OWNER_PASSWORD).await.status(), 204);
    for (method, path, body, status) in &actions {
        let resp = send(&stale, method, path, *body).await.unwrap();
        assert_eq!(resp.status().as_u16(), *status, "{method} {path}");
    }
    assert!(c.state.operator.authenticate(&other, unix_now()).unwrap().is_none());
    // Just inside the five minutes still counts.
    let recent = c.session(5 * 60 - 5);
    let resp = c
        .request(&recent, "POST", "/api/hosts/pairing-codes")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

impl Collector {
    async fn login(&self, password: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("http://{}/api/auth/login", self.addr))
            .header("origin", PUBLIC_URL)
            .json(&serde_json::json!({ "password": password }))
            .send()
            .await
            .unwrap()
    }
}

/// 3b decision 10: step-up has a budget of its own. Five wrong step-ups
/// lock out step-up from that address, even with the right password, and
/// leave login alone.
#[tokio::test]
async fn wrong_step_ups_lock_out_step_up_only() {
    let c = Collector::start().await;
    let session = c.session(0);
    for _ in 0..5 {
        assert_eq!(c.step_up(&session, "wrong password").await.status(), 401);
    }
    // A locked-out step-up runs no password check.
    let checked = c.state.operator.verifications();
    assert_eq!(
        code_of(c.step_up(&session, OWNER_PASSWORD).await).await,
        (429, "rate_limited".into())
    );
    assert_eq!(c.state.operator.verifications(), checked);
    assert_eq!(c.login(OWNER_PASSWORD).await.status(), 204);
}

/// The other way round: a login flood from the owner's address (a shared
/// proxy, say) does not stop a signed-in owner stepping up.
#[tokio::test]
async fn a_locked_out_login_does_not_block_step_up() {
    let c = Collector::start().await;
    for _ in 0..5 {
        assert_eq!(c.login("wrong password").await.status(), 401);
    }
    assert_eq!(
        code_of(c.login(OWNER_PASSWORD).await).await,
        (429, "rate_limited".into())
    );
    let session = c.session(0);
    assert_eq!(c.step_up(&session, OWNER_PASSWORD).await.status(), 204);
}

/// Logins whose password checks fill their pool (a flood from many
/// addresses) are answered busy, and leave a signed-in owner's step-up its
/// own pool: it is checked at once, not queued behind them.
#[tokio::test]
async fn a_full_login_pool_does_not_block_step_up() {
    let c = Collector::start().await;
    let flood: Vec<_> = std::iter::from_fn(|| c.state.operator.admit_check(CheckPurpose::Login)).collect();
    assert_eq!(flood.len(), 1 + MAX_QUEUED_CHECKS);
    assert_eq!(code_of(c.login(OWNER_PASSWORD).await).await, (503, "auth_busy".into()));
    let session = c.session(0);
    assert_eq!(c.step_up(&session, OWNER_PASSWORD).await.status(), 204);
}

/// Step-ups past their own pool are answered busy too, uncounted against
/// the address's step-up budget.
#[tokio::test]
async fn a_full_step_up_pool_answers_busy_without_counting() {
    let c = Collector::start().await;
    let session = c.session(0);
    let held: Vec<_> = std::iter::from_fn(|| c.state.operator.admit_check(CheckPurpose::StepUp)).collect();
    for _ in 0..8 {
        assert_eq!(
            code_of(c.step_up(&session, "wrong password").await).await,
            (503, "auth_busy".into())
        );
    }
    drop(held);
    for _ in 0..4 {
        assert_eq!(c.step_up(&session, "wrong password").await.status(), 401);
    }
    assert_eq!(c.step_up(&session, OWNER_PASSWORD).await.status(), 204);
}

/// Open `GET /api/stream/sessions/s-1` with `session`; `s-1` is made if
/// it is not there yet (A10: an unknown session's stream is 404).
async fn open_stream(c: &Collector, session: &str) -> reqwest::Response {
    if c.state.store.find_session("s-1").unwrap().is_none() {
        c.state
            .store
            .create_session("s-1", "host-9", "fake", "/tmp", "hat-9", None)
            .unwrap();
    }
    let resp = c
        .request(session, "GET", "/api/stream/sessions/s-1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp
}

/// Whether the SSE body of `stream` ends within `within`.
async fn ends(stream: reqwest::Response, within: Duration) -> bool {
    use futures::StreamExt;
    let mut body = stream.bytes_stream();
    tokio::time::timeout(within, async { while let Some(Ok(_)) = body.next().await {} })
        .await
        .is_ok()
}

/// 3b decision 7: a stream a session opened ends when that session does,
/// by a revoke or a logout; another session's stream stays open.
#[tokio::test]
async fn ending_a_session_ends_its_open_streams() {
    let c = Collector::start().await;
    let owner = c.session(0);
    let kept = open_stream(&c, &owner).await;

    let revoked = c.session(0);
    let stream = open_stream(&c, &revoked).await;
    let resp = c
        .request(&owner, "DELETE", &format!("/api/auth/sessions/{}", c.id_of(&revoked)))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert!(
        ends(stream, Duration::from_secs(1)).await,
        "a revoked session's stream stayed open"
    );

    let signed_out = c.session(0);
    let stream = open_stream(&c, &signed_out).await;
    let resp = c.request(&signed_out, "POST", "/api/auth/logout").send().await.unwrap();
    assert_eq!(resp.status(), 204);
    assert!(
        ends(stream, Duration::from_secs(1)).await,
        "a signed-out session's stream stayed open"
    );

    // Control: the owner's own stream is still open.
    assert!(
        !ends(kept, Duration::from_millis(200)).await,
        "an unrelated stream ended"
    );
}

/// The admin socket's resets (kernel spec §4.2) end every session, and so
/// every stream a session holds open: a password reset, then a
/// `public_url` reset.
#[tokio::test]
async fn a_reset_ends_every_session_and_its_streams() {
    let c = Collector::start().await;
    let streams = [
        open_stream(&c, &c.session(0)).await,
        open_stream(&c, &c.session(0)).await,
    ];
    let reset = c
        .state
        .operator
        .reset_password("a new long password".into(), unix_now())
        .await
        .unwrap();
    assert_eq!(
        reset,
        hennery_kernel::operator::Reset::Done {
            sessions_ended: 3,
            passkeys_removed: 0
        }
    );
    for stream in streams {
        assert!(
            ends(stream, Duration::from_secs(1)).await,
            "a stream outlived the password reset"
        );
    }

    // A session opened on the new password.
    let phc = c
        .state
        .operator
        .verify_password("a new long password")
        .unwrap()
        .unwrap();
    let session = c
        .state
        .operator
        .open_session("test", &phc, unix_now())
        .unwrap()
        .unwrap();
    let stream = open_stream(&c, &session).await;
    let reset = c.state.operator.reset_public_url(PUBLIC_URL).unwrap();
    assert_eq!(
        reset,
        hennery_kernel::operator::Reset::Done {
            sessions_ended: 1,
            passkeys_removed: 0
        }
    );
    assert!(
        ends(stream, Duration::from_secs(1)).await,
        "a stream outlived the public_url reset"
    );
}

/// A logged request must never show the password.
#[test]
fn a_step_up_request_does_not_show_its_password_in_debug() {
    let shown = format!(
        "{:?}",
        StepUpRequest {
            password: OWNER_PASSWORD.into()
        }
    );
    assert!(!shown.contains(OWNER_PASSWORD), "{shown}");
}

#[tokio::test]
async fn the_session_list_marks_the_current_one_and_revoking_it_signs_out() {
    let c = Collector::start().await;
    let mine = c.session(0);
    let listed: Vec<AuthSessionItem> = c
        .request(&mine, "GET", "/api/auth/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // `operator_client`'s session and this one.
    assert_eq!(listed.len(), 2);
    let current: Vec<_> = listed.iter().filter(|s| s.current).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].id, c.id_of(&mine));
    assert_eq!(current[0].user_agent, "test");
    assert!(!listed.iter().any(|s| s.id == mine), "a token was listed");

    let unknown = c
        .request(&mine, "DELETE", "/api/auth/sessions/0000")
        .send()
        .await
        .unwrap();
    assert_eq!(code_of(unknown).await, (404, "not_found".into()));
    let own = c
        .request(&mine, "DELETE", &format!("/api/auth/sessions/{}", current[0].id))
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), 204);
    let cookie = own.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cookie.starts_with("__Host-hennery_session=;") && cookie.contains("Max-Age=0"),
        "{cookie}"
    );
    let after = c.request(&mine, "GET", "/api/auth/sessions").send().await.unwrap();
    assert_eq!(code_of(after).await, (401, "unauthenticated".into()));
}

/// A request that slides its session's expiry and revokes that same
/// session gets one `Set-Cookie`, the clearing one: the session layer must
/// not send the dead token again after it, or the browser keeps that.
#[tokio::test]
async fn revoking_the_own_session_on_a_sliding_request_sends_only_the_clearing_cookie() {
    let c = Collector::start().await;
    // Last seen two minutes ago (so this request slides) and stepped up
    // then (so it is still fresh). The id is computed, not looked up:
    // `id_of` authenticates, which would slide the session already.
    let mine = c.session(120);
    let id = hennery_kernel::secret::sha256_hex(mine.as_bytes());
    let resp = c
        .request(&mine, "DELETE", &format!("/api/auth/sessions/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let cookies: Vec<_> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    assert!(
        cookies[0].starts_with("__Host-hennery_session=;") && cookies[0].contains("Max-Age=0"),
        "{cookies:?}"
    );
}
