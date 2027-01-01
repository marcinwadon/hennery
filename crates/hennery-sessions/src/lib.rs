//! Collector-side session module (ACP core spec §4, §8, §9).

pub mod account_usage;
mod acp_view;
pub mod api;
pub mod attachments;
mod background;
pub mod builtin;
pub mod content;
pub mod delegation;
pub mod delegation_api;
pub mod delegation_attention;
pub mod delegation_control;
pub mod delegation_delivery;
pub mod delegation_delivery_dispatch;
pub mod delegation_dispatch;
mod delegation_failures;
mod delegation_form;
pub mod delegation_queue;
pub mod delegation_runtime;
pub mod delegation_settings;
pub mod delegation_worker;
mod external_attachments;
pub mod external_clients;
mod external_continuation;
pub mod external_control;
mod external_control_store;
mod external_events;
mod external_events_diagnostics;
mod external_events_http;
pub mod external_events_webhook;
#[cfg(test)]
mod external_fixture;
pub mod external_mcp;
mod external_mcp_profile;
pub mod external_oauth;
mod external_oauth_store;
mod external_steering;
mod external_tools;
pub mod external_usage;
mod external_work;
pub mod family;
pub mod files;
pub mod forget;
pub mod hats;
pub mod history;
pub mod host_agents;
pub mod host_quota;
pub mod hosts;
pub mod hub;
pub mod idle_hold;
pub mod idle_parking;
pub mod mcp_source;
pub mod notify;
pub mod offline;
pub mod plugin;
pub mod plugin_api;
pub mod projects;
pub mod prompt_queue;
pub mod prompt_receipts;
pub mod scheduled_turns;
mod steering;
pub mod usage;
pub mod usage_recount;
mod work_decision_peers;
mod work_decisions;

#[cfg(test)]
mod prompt_queue_head_tests {
    #[test]
    fn a_queue_head_removed_before_preparation_is_optional() {
        let store = crate::store::Store::open_in_memory().unwrap();
        assert!(store.operator_dispatch_id("removed-session-head").unwrap().is_none());
    }
}
pub mod agent_notifications;
mod hook_sets_api;
mod peer_messages;
mod peers;
pub mod push;
pub mod quota_reads;
mod redact;
mod resolve;
pub mod review;
mod session_defaults_api;
pub mod session_tools;
mod shared_files;
mod skills_api;
mod skills_sync;
mod standalone;
pub mod startup;
pub mod store;
pub mod sweep;
pub mod tickets;
pub mod tool_args;
pub mod unseen;
pub mod view;
pub mod work;
mod work_notices;
pub mod work_rules;
pub mod work_runner;
pub mod workspaces;
pub mod ws;
mod ws_transport;

use axum::Router;
use hennery_kernel::hosts::Hosts;
use hennery_kernel::operator::Operator;
use hennery_kernel::push::{Push, VapidKey};
use hennery_kernel::ratelimit::{Limiter, Policy};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct AppState {
    pub external_events: Arc<std::sync::OnceLock<external_events_webhook::Runtime>>,
    pub(crate) delegation_started: Arc<std::sync::atomic::AtomicBool>,
    pub work_observer: Option<Arc<hennery_gateway::runtime::Runtime>>,
    pub(crate) external_admission: Arc<hennery_kernel::server::Admission>,
    pub(crate) external_oauth: Arc<external_oauth::Runtime>,
    pub(crate) external_commands: Arc<external_control::Runtime>,
    pub handshakes: Arc<hennery_kernel::server::Admission>,
    #[cfg(feature = "test-hooks")]
    pub startup_dispatch: Arc<startup::DispatchHold>,
    pub store: Arc<store::Store>,
    /// The kernel's host registry (kernel spec §4).
    pub hosts: Arc<Hosts>,
    /// The owner, their sessions and setup (kernel spec §3).
    pub operator: Arc<Operator>,
    /// Wrong pairing codes per client address (kernel spec §4.1).
    pub enroll_limiter: Arc<Limiter>,
    pub hub: Arc<hub::Hub>,
    /// Cancelled on shutdown; long-lived handlers (host sockets, SSE) end
    /// when it fires so graceful shutdown completes.
    pub shutdown: CancellationToken,
    /// A host gone this long has its sessions presumed parked (ACP core §5.3).
    pub offline_threshold: Duration,
    /// Enumerations of each host's projects (ACP core §7).
    pub projects: Arc<projects::ProjectsCache>,
    /// How long a probe waits for its reply (ACP core §3.4).
    pub probe_timeout: Duration,
    /// The VAPID key pair (kernel spec §6). `new` makes one in memory; the
    /// collector replaces it with `<data>/vapid.key` before it serves.
    pub vapid: Arc<VapidKey>,
    /// Where push triggers send their notices (ACP core §10). `new` gives
    /// a queue nobody reads; the collector replaces it with one delivery
    /// drains.
    pub push: Push,
    /// How often the attachments are swept after the sweep at startup
    /// (plan 9b decision 9).
    pub sweep_interval: Duration,
    /// The host removals with an attempt in flight (plan 9d B7).
    pub forgets: Arc<forget::InFlight>,
    pub catalogs: Arc<delegation_runtime::Catalogs>,
    /// The limit reads in flight on hosts (usage on demand).
    pub quota_reads: Arc<quota_reads::QuotaReads>,
    /// One notification reconciliation identity per collector, shared by workers.
    pub(crate) delegation_run: Arc<str>,
}

impl AppState {
    pub fn new(store: store::Store, hosts: Hosts, operator: Operator) -> Self {
        let hub = Arc::new(hub::Hub::new());
        store.set_idle_hub(&hub);
        Self {
            external_events: Arc::default(),
            delegation_started: Arc::default(),
            work_observer: None,
            external_admission: Arc::new(hennery_kernel::server::Admission::new(16, 4)),
            external_oauth: Arc::new(external_oauth::Runtime::new()),
            external_commands: Arc::default(),
            handshakes: Arc::new(hennery_kernel::server::Admission::new(64, 4)),
            #[cfg(feature = "test-hooks")]
            startup_dispatch: Arc::default(),
            store: Arc::new(store),
            hosts: Arc::new(hosts),
            operator: Arc::new(operator),
            enroll_limiter: Arc::new(Limiter::new(Policy::ENROLL)),
            hub,
            shutdown: CancellationToken::new(),
            offline_threshold: offline::OFFLINE_THRESHOLD,
            projects: Arc::new(projects::ProjectsCache::new(projects::CACHE_TTL)),
            probe_timeout: projects::PROBE_TIMEOUT,
            vapid: Arc::new(VapidKey::generate()),
            push: Push::detached(),
            sweep_interval: sweep::INTERVAL,
            forgets: Arc::new(forget::InFlight::default()),
            catalogs: Arc::default(),
            quota_reads: Arc::default(),
            delegation_run: uuid::Uuid::now_v7().to_string().into(),
        }
    }
}

/// The session module's part of a host revoke (kernel spec §4.3, §5.5).
/// The revoke endpoint calls it once the host's connection is gone.
impl hennery_kernel::lifecycle::LifecycleHooks for AppState {
    fn on_host_revoked(&self, host_id: &str) -> anyhow::Result<()> {
        for event in self.store.revoke_host(host_id)? {
            self.hub.publish(event);
        }
        Ok(())
    }

    /// A hat's purge past its freeze, as the purge route runs it: the
    /// gateway's part first (lane L6, A15; plan 8e: its tokens, stdio
    /// servers and connections, with their open streams cut), then the
    /// session module's (plan 9c decision 10d, `hats::purge_sessions`),
    /// and the one checkpoint the deletes owe. Each is idempotent: a purge
    /// that stopped runs both again.
    fn on_hat_purged<'a>(&'a self, hat_id: &'a str) -> hennery_kernel::lifecycle::Purge<'a> {
        Box::pin(async move {
            self.store.owe_checkpoint();
            let purged = self
                .store
                .purge_gateway_hat(hat_id)
                .await
                .and_then(|()| hats::purge_sessions(self, hat_id).map(drop));
            self.store.checkpoint();
            purged
        })
    }
}

/// Serve until `state.shutdown` is cancelled.
pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    serve_on(vec![listener], state).await
}

/// Serve `router(state)` on every listener until `state.shutdown` is
/// cancelled (kernel spec §7).
pub async fn serve_on(listeners: Vec<tokio::net::TcpListener>, state: AppState) -> std::io::Result<()> {
    files::start_cleanup(&state);
    external_control::after_startup(&state);
    offline::after_startup(&state);
    sweep::after_startup(&state);
    history::after_startup(&state);
    work_runner::start(&state);
    serve_all(listeners, router(state.clone()), state.shutdown.clone()).await
}

/// Serve `app` on every listener, the same router and the same state on
/// each (kernel spec §7), each with its peer's address: enrollment and
/// login rate-limit on it. Until `shutdown` is cancelled; a listener that
/// fails cancels it for the others too.
pub async fn serve_all(
    listeners: Vec<tokio::net::TcpListener>,
    app: Router,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    hennery_kernel::server::serve_all(listeners, app, shutdown, Default::default()).await
}

/// Every session, host and operator route, the health checks, the host
/// WebSocket and, for every other path, the web UI. Serve it with
/// `into_make_service_with_connect_info::<SocketAddr>()`: enrollment reads
/// the client's address.
pub fn router(state: AppState) -> Router {
    api::router(state.clone())
        .merge(external_mcp::router(state.clone()))
        .merge(external_events_diagnostics::router(state.clone()))
        .merge(external_oauth::router(state.clone()))
        .merge(delegation_api::router(state.clone()))
        .merge(builtin::policy_router(state.clone()))
        .merge(hosts::router(state.clone()))
        .merge(hats::router(state.clone()))
        .merge(tickets::router(state.clone()))
        .merge(work_rules::router(state.clone()))
        .merge(session_defaults_api::router(state.clone()))
        .merge(skills_api::router(state.clone()))
        .merge(hook_sets_api::router(state.clone()))
        .merge(idle_parking::router(state.clone()))
        .merge(projects::router(state.clone()))
        .merge(files::router(state.clone()))
        .merge(push::router(state.clone()))
        .merge(work_runner::router(state.clone()))
        .merge(view::router(state.clone()))
        .merge(plugin_api::router(state.clone()))
        .merge(hennery_kernel::auth_api::router(state.operator.clone()))
        .merge(hennery_kernel::capabilities::router(state.operator.clone()))
        .merge(hennery_kernel::health::router(state.operator.clone()))
        .merge(ws::router(state))
        // Outside every route's layers: the app holds no data (`web.rs`).
        .fallback(hennery_kernel::web::serve)
        // Last, so it covers every route above and the fallback (kernel
        // spec §7.2).
        .layer(axum::middleware::map_response(hennery_kernel::csp::on_html))
}
