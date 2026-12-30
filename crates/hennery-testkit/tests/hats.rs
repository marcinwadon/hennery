//! Hats over HTTP (kernel spec §5, §8): setup names the default hat, the
//! owner adds and changes hats, gives a host another default hat, and
//! replaces a host's path rules, which needs the host connected (plan 5b).
//! Changing a host or its rules needs a fresh step-up (plan 5a decisions 7
//! and 8; `step_up.rs` covers the refusals).

use hennery_kernel::hosts::{Enrollment, Hosts};
use hennery_kernel::operator::Operator;
use hennery_kernel::secret::unix_now;
use hennery_proto::rest::{
    ApiError, CreateHatRequest, HatHistory, HatItem, HostItem, PathRuleInput, PathRuleItem, PathRules,
    PathRulesRequest, SetupRequest, UpdateHatRequest, UpdateHostRequest,
};
use hennery_sessions::AppState;
use hennery_sessions::store::Store;
use hennery_testkit::{OWNER_PASSWORD, PUBLIC_URL};
use serde_json::json;
use std::net::SocketAddr;

/// Valid Ed25519 public keys (RFC 8032 §7.1, tests 1 to 3).
const KEYS: [&str; 3] = [
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
];

struct Collector {
    addr: SocketAddr,
    state: AppState,
    db: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Collector {
    /// A collector on one database file, so the operator, the registry and
    /// the store see the same hats. Not set up.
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
        tokio::spawn(hennery_sessions::serve(listener, state.clone()));
        Self {
            addr,
            state,
            db,
            _dir: dir,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// The owner's client: set up if need be, stepped up for five minutes.
    fn client(&self) -> reqwest::Client {
        hennery_testkit::operator_client(&self.state.operator)
    }

    /// Pair a host under `host_id` with the `n`th of `KEYS`.
    fn pair(&self, host_id: &str, n: usize) {
        let enrollment = Enrollment {
            public_key: KEYS[n].into(),
            name: "laptop".into(),
            host_version: "0.0.0".into(),
            platform: "linux-x86_64".into(),
        };
        self.state.hosts.register(host_id, &enrollment, unix_now()).unwrap();
    }

    async fn hats(&self) -> Vec<HatItem> {
        let resp = self.client().get(self.url("/api/hats")).send().await.unwrap();
        assert_eq!(resp.status(), 200);
        resp.json().await.unwrap()
    }

    async fn create(&self, name: &str, colour: Option<&str>) -> reqwest::Response {
        self.client()
            .post(self.url("/api/hats"))
            .json(&CreateHatRequest {
                mcp_source_overrides: None,
                mcp_source_policy: None,
                name: name.into(),
                colour: colour.map(Into::into),
            })
            .send()
            .await
            .unwrap()
    }

    async fn put_rules(&self, host_id: &str, rules: &[(&str, &str)]) -> reqwest::Response {
        self.put_rules_read(host_id, rules, None).await
    }

    /// `put_rules` naming the revision of the set it read.
    async fn put_rules_read(&self, host_id: &str, rules: &[(&str, &str)], revision: Option<&str>) -> reqwest::Response {
        let rules = rules
            .iter()
            .map(|(prefix, hat_id)| PathRuleInput {
                prefix: (*prefix).into(),
                hat_id: (*hat_id).into(),
            })
            .collect();
        self.client()
            .put(self.url(&format!("/api/hosts/{host_id}/path-rules")))
            .json(&PathRulesRequest {
                rules,
                revision: revision.map(Into::into),
            })
            .send()
            .await
            .unwrap()
    }

    async fn get_rules(&self, host_id: &str) -> PathRules {
        self.client()
            .get(self.url(&format!("/api/hosts/{host_id}/path-rules")))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

async fn code_of(resp: reqwest::Response) -> (u16, String) {
    let status = resp.status().as_u16();
    (status, resp.json::<ApiError>().await.unwrap().code)
}

/// Kernel spec §3.1: the setup form names the default hat, which the host
/// `up` paired before setup already has.
#[tokio::test]
async fn setup_names_the_default_hat() {
    let c = Collector::start().await;
    c.pair("host-up", 0);
    let token = c.state.operator.issue_setup_token(unix_now()).unwrap().unwrap();
    let resp = reqwest::Client::new()
        .post(c.url("/api/setup"))
        .header("origin", PUBLIC_URL)
        .json(&SetupRequest {
            token,
            password: OWNER_PASSWORD.into(),
            public_url: PUBLIC_URL.into(),
            default_hat_name: Some("Acme".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let hats = c.hats().await;
    assert_eq!(hats.len(), 1, "{hats:?}");
    assert_eq!((hats[0].name.as_str(), hats[0].default_for_new_hosts), ("Acme", true));
    let resp = c.client().get(c.url("/api/hosts")).send().await.unwrap();
    let hosts: Vec<HostItem> = resp.json().await.unwrap();
    assert_eq!(hosts[0].default_hat_id, hats[0].id);
}

#[tokio::test]
async fn hats_are_listed_created_and_changed() {
    let c = Collector::start().await;
    let hats = c.hats().await;
    assert_eq!(hats.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["Personal"]);
    let resp = c.create("Acme", Some("#FF0000")).await;
    assert_eq!(resp.status(), 201);
    let acme: HatItem = resp.json().await.unwrap();
    assert_eq!(
        (acme.name.as_str(), acme.colour.as_str(), acme.default_for_new_hosts),
        ("Acme", "#ff0000", false)
    );
    assert_eq!(code_of(c.create("acme", None).await).await, (409, "name_taken".into()));
    assert_eq!(
        code_of(c.create("Other", Some("red; x")).await).await,
        (400, "invalid".into())
    );

    let patch = |id: &str, req: UpdateHatRequest| c.client().patch(c.url(&format!("/api/hats/{id}"))).json(&req).send();
    let resp = patch(
        &acme.id,
        UpdateHatRequest {
            mcp_source_overrides: None,
            mcp_source_policy: None,
            name: Some("Acme Corp".into()),
            colour: None,
            default_for_new_hosts: Some(true),
        },
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let changed: HatItem = resp.json().await.unwrap();
    assert_eq!(
        (
            changed.name.as_str(),
            changed.colour.as_str(),
            changed.default_for_new_hosts
        ),
        ("Acme Corp", "#ff0000", true)
    );
    // One default: the other hat is not it any more. (Both were made in the
    // same second, so their order is the ids'.)
    let mut flags: Vec<(String, bool)> = c
        .hats()
        .await
        .into_iter()
        .map(|h| (h.name, h.default_for_new_hosts))
        .collect();
    flags.sort();
    assert_eq!(flags, [("Acme Corp".into(), true), ("Personal".into(), false)]);
    let resp = patch(
        "hat-nope",
        UpdateHatRequest {
            mcp_source_overrides: None,
            mcp_source_policy: None,
            name: Some("x".into()),
            colour: None,
            default_for_new_hosts: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(code_of(resp).await, (404, "not_found".into()));
    // A hat newly paired hosts get.
    c.pair("host-new", 1);
    assert_eq!(c.state.hosts.host("host-new").unwrap().unwrap().default_hat_id, acme.id);
}

#[tokio::test]
async fn a_host_is_renamed_and_given_another_default_hat() {
    let c = Collector::start().await;
    c.pair("host-1", 0);
    let acme: HatItem = c.create("Acme", None).await.json().await.unwrap();
    let patch = |req: UpdateHostRequest| c.client().patch(c.url("/api/hosts/host-1")).json(&req).send();
    let resp = patch(UpdateHostRequest {
        name: Some("work".into()),
        default_hat_id: Some(acme.id.clone()),
    })
    .await
    .unwrap();
    assert_eq!(resp.status(), 200);
    let host: HostItem = resp.json().await.unwrap();
    assert_eq!(
        (host.name.as_str(), host.default_hat_id.as_str()),
        ("work", acme.id.as_str())
    );
    let resp = patch(UpdateHostRequest {
        name: None,
        default_hat_id: Some("hat-nope".into()),
    })
    .await
    .unwrap();
    assert_eq!(code_of(resp).await, (400, "invalid".into()));
    let resp = c
        .client()
        .patch(c.url("/api/hosts/host-nope"))
        .json(&UpdateHostRequest {
            name: Some("x".into()),
            default_hat_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(code_of(resp).await, (404, "not_found".into()));
}

/// Kernel spec §5.2: rules are resolved through their host when they are
/// saved, so with the host away a set with any rule is refused and stores
/// nothing (the review's B1); the empty set clears them. A connected host
/// resolving them is `resolve.rs`'s.
#[tokio::test]
async fn path_rules_are_saved_only_with_their_host_connected() {
    let c = Collector::start().await;
    c.pair("host-1", 0);
    let acme: HatItem = c.create("Acme", None).await.json().await.unwrap();
    let stored = c
        .state
        .hosts
        .replace_path_rules(
            "host-1",
            &[hennery_kernel::hats::NewRule {
                prefix: "/p/acme".into(),
                hat_id: acme.id.clone(),
                verified: true,
            }],
        )
        .unwrap();
    assert!(matches!(stored, hennery_kernel::hats::RulesChange::Done(_)));
    assert_eq!(
        code_of(c.put_rules("host-1", &[("/p/acme", &acme.id)]).await).await,
        (409, "host_offline".into())
    );
    let resp = c
        .client()
        .get(c.url("/api/hosts/host-1/path-rules"))
        .send()
        .await
        .unwrap();
    let listed: PathRules = resp.json().await.unwrap();
    assert_eq!(
        listed
            .rules
            .iter()
            .map(|r| (r.prefix.as_str(), r.verified))
            .collect::<Vec<_>>(),
        [("/p/acme", true)]
    );
    assert_eq!(
        code_of(c.put_rules("host-nope", &[("/p", &acme.id)]).await).await,
        (404, "not_found".into())
    );
    let resp = c
        .client()
        .get(c.url("/api/hosts/host-nope/path-rules"))
        .send()
        .await
        .unwrap();
    assert_eq!(code_of(resp).await, (404, "not_found".into()));
    // The empty set needs no host: it removes them all.
    let resp = c.put_rules("host-1", &[]).await;
    assert_eq!(
        resp.json::<PathRules>().await.unwrap().rules,
        Vec::<PathRuleItem>::new()
    );
}

/// Plan 9 B: a set is replaced only from the set that was read. Two pages
/// hold the same host's folders; the second to save sees 409
/// `rules_changed` and nothing of its change lands, instead of the first
/// page's change going silently. A `PUT` without the revision still
/// replaces whatever is there (one release).
#[tokio::test]
async fn path_rules_are_replaced_only_from_the_set_that_was_read() {
    let c = Collector::start().await;
    c.pair("host-1", 0);
    let acme: HatItem = c.create("Acme", None).await.json().await.unwrap();
    c.state
        .hosts
        .replace_path_rules(
            "host-1",
            &[hennery_kernel::hats::NewRule {
                prefix: "/p/acme".into(),
                hat_id: acme.id.clone(),
                verified: true,
            }],
        )
        .unwrap();
    let read = c.get_rules("host-1").await;
    assert_eq!(read.rules.len(), 1);
    assert_eq!(read.revision.len(), 32);
    // Reading again gives the same revision: it is the set's, not the read's.
    assert_eq!(c.get_rules("host-1").await.revision, read.revision);

    // Another page replaced the set meanwhile.
    assert_eq!(
        code_of(c.put_rules_read("host-1", &[], Some("not-what-is-stored")).await).await,
        (409, "rules_changed".into())
    );
    assert_eq!(c.get_rules("host-1").await.rules.len(), 1, "nothing was written");

    // From the set as read: replaced, and the revision moves on.
    let resp = c.put_rules_read("host-1", &[], Some(&read.revision)).await;
    assert_eq!(resp.status(), 200);
    let stored: PathRules = resp.json().await.unwrap();
    assert_eq!(stored.rules, Vec::<PathRuleItem>::new());
    assert_ne!(stored.revision, read.revision);
    assert_eq!(c.get_rules("host-1").await.revision, stored.revision);

    // The old revision is no longer the set's.
    assert_eq!(
        code_of(c.put_rules_read("host-1", &[], Some(&read.revision)).await).await,
        (409, "rules_changed".into())
    );
    // Without a revision: replaced regardless.
    assert_eq!(c.put_rules("host-1", &[]).await.status(), 200);
}

/// Every hat route needs the operator's session.
#[tokio::test]
async fn hat_routes_need_the_operator() {
    let c = Collector::start().await;
    c.client();
    for (method, path) in [
        ("GET", "/api/hats"),
        ("POST", "/api/hats"),
        ("PATCH", "/api/hats/hat-1"),
        ("GET", "/api/hats/hat-1/logo"),
        ("PUT", "/api/hats/hat-1/logo"),
        ("DELETE", "/api/hats/hat-1/logo"),
        ("GET", "/api/hosts/host-1/path-rules"),
        ("PUT", "/api/hosts/host-1/path-rules"),
        ("PATCH", "/api/hosts/host-1"),
    ] {
        let resp = reqwest::Client::new()
            .request(method.parse().unwrap(), c.url(path))
            .header("origin", PUBLIC_URL)
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(code_of(resp).await, (401, "unauthenticated".into()), "{method} {path}");
    }
}

/// A hat's history limit (`GET/PUT /api/hats/{id}/history`; slice 9):
/// off by default, a whole number from 100 to 100,000 or `null`, both
/// ends taken, shown on the hat wherever it is served, and gone with the
/// hat's row as a purge removes it. The table refuses what the API does.
#[tokio::test]
async fn a_hats_history_limit_is_off_by_default_bounded_shown_and_gone_with_the_hat() {
    let c = Collector::start().await;
    let acme: HatItem = c.create("Acme", None).await.json().await.unwrap();
    assert_eq!(acme.history_limit, None);
    let path = format!("/api/hats/{}/history", acme.id);
    let get = || async {
        let resp = c.client().get(c.url(&path)).send().await.unwrap();
        assert_eq!(resp.status(), 200);
        resp.json::<HatHistory>().await.unwrap().entries_per_turn
    };
    let put = |body: serde_json::Value| c.client().put(c.url(&path)).json(&body).send();
    assert_eq!(get().await, None);
    for bad in [
        json!({"entries_per_turn": 99}),
        json!({"entries_per_turn": 100_001}),
        json!({"entries_per_turn": 1000.5}),
        json!({"entries_per_turn": "1000"}),
        json!({"entries_per_turn": true}),
        json!({"entries_per_turn": -1000}),
    ] {
        assert_eq!(
            code_of(put(bad.clone()).await.unwrap()).await,
            (400, "invalid_limit".into()),
            "{bad}"
        );
    }
    assert_eq!(get().await, None, "a refused limit changes nothing");
    for limit in [100, 100_000, 2000] {
        let resp = put(json!({"entries_per_turn": limit})).await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.json::<HatHistory>().await.unwrap().entries_per_turn, Some(limit));
        assert_eq!(get().await, Some(limit));
    }
    // On the hat: listed, and as a change answers.
    let hats: Vec<HatItem> = c
        .client()
        .get(c.url("/api/hats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed = hats.iter().find(|hat| hat.id == acme.id).unwrap();
    assert_eq!(listed.history_limit, Some(2000));
    assert!(hats.iter().all(|hat| hat.id == acme.id || hat.history_limit.is_none()));
    let changed: HatItem = c
        .client()
        .patch(c.url(&format!("/api/hats/{}", acme.id)))
        .json(&UpdateHatRequest {
            mcp_source_overrides: None,
            mcp_source_policy: None,
            name: Some("Acme Corp".into()),
            colour: None,
            default_for_new_hosts: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(changed.history_limit, Some(2000));
    // An unknown hat.
    for resp in [
        c.client()
            .get(c.url("/api/hats/hat-nope/history"))
            .send()
            .await
            .unwrap(),
        c.client()
            .put(c.url("/api/hats/hat-nope/history"))
            .json(&json!({"entries_per_turn": 1000}))
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(code_of(resp).await, (404, "not_found".into()));
    }
    // `null`, or no field, clears it.
    let resp = put(json!({"entries_per_turn": null})).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.json::<HatHistory>().await.unwrap().entries_per_turn, None);
    assert_eq!(get().await, None);
    assert_eq!(put(json!({"entries_per_turn": 5000})).await.unwrap().status(), 200);
    assert_eq!(put(json!({})).await.unwrap().status(), 200);
    assert_eq!(get().await, None);
    assert_eq!(
        code_of(put(json!({"entries_per_turn": 5000, "x": 1})).await.unwrap()).await,
        (422, "invalid_body".into()),
        "an unknown field"
    );
    // Gone with the hat's row, as the purge removes it last.
    assert_eq!(put(json!({"entries_per_turn": 5000})).await.unwrap().status(), 200);
    let conn = rusqlite::Connection::open(&c.db).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    let rows = || {
        conn.query_row("SELECT COUNT(*) FROM hat_history", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(rows(), 1);
    conn.execute("DELETE FROM hats WHERE id = ?1", [&acme.id]).unwrap();
    assert_eq!(rows(), 0);
    // The table refuses what the API refuses.
    let owner = c.state.store.owner_id().to_string();
    let hats: Vec<String> = conn
        .prepare("SELECT id FROM hats WHERE owner_id = ?1")
        .unwrap()
        .query_map([&owner], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let other = hats.first().expect("the default hat");
    for bad in [99, 100_001] {
        assert!(
            conn.execute(
                "INSERT INTO hat_history(owner_id, hat_id, entries_per_turn) VALUES (?1, ?2, ?3)",
                rusqlite::params![owner, other, bad],
            )
            .is_err(),
            "{bad}"
        );
    }
    assert!(
        conn.execute(
            "INSERT INTO hat_history(owner_id, hat_id, entries_per_turn) VALUES (?1, 'hat-nope', 1000)",
            [&owner],
        )
        .is_err(),
        "a hat that does not exist"
    );
}

/// `PUT /api/hats/{id}/hosts`: the list on the hat, a refusal that says
/// where the hat is still used, and the codes of what the list then stops.
#[tokio::test]
async fn a_hat_is_limited_to_hosts_over_http() {
    let c = Collector::start().await;
    c.pair("h1", 0);
    c.pair("h2", 1);
    let acme: HatItem = c.create("Acme", None).await.json().await.unwrap();
    assert_eq!(acme.allowed_host_ids, None);
    let put = |body: serde_json::Value| {
        c.client()
            .put(c.url(&format!("/api/hats/{}/hosts", acme.id)))
            .json(&body)
            .send()
    };
    let default_on = |host: &str| {
        c.client()
            .patch(c.url(&format!("/api/hosts/{host}")))
            .json(&json!({"default_hat_id": acme.id}))
            .send()
    };
    assert_eq!(default_on("h2").await.unwrap().status(), 200);
    assert_eq!(
        code_of(put(json!({"host_ids": ["h1"]})).await.unwrap()).await,
        (409, "hat_in_use".into())
    );
    let resp = put(json!({"host_ids": ["h2"]})).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.json::<HatItem>().await.unwrap().allowed_host_ids,
        Some(vec!["h2".to_string()])
    );
    let listed = c.hats().await.into_iter().find(|hat| hat.id == acme.id).unwrap();
    assert_eq!(listed.allowed_host_ids, Some(vec!["h2".to_string()]));
    assert_eq!(
        code_of(default_on("h1").await.unwrap()).await,
        (409, "hat_not_allowed".into())
    );
    // Before the host is asked anything: it is not connected here.
    let rules = c
        .client()
        .put(c.url("/api/hosts/h1/path-rules"))
        .json(&json!({"rules": [{"prefix": "/p/acme", "hat_id": acme.id}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(code_of(rules).await, (409, "hat_not_allowed".into()));
    // A body that names no list does not lift the limit.
    assert_eq!(
        code_of(put(json!({})).await.unwrap()).await,
        (422, "invalid_body".into())
    );
    let lifted: HatItem = put(json!({"host_ids": null})).await.unwrap().json().await.unwrap();
    assert_eq!(lifted.allowed_host_ids, None);
    assert_eq!(default_on("h1").await.unwrap().status(), 200);
}
