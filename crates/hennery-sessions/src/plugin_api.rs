//! Completed activity and reset inventory for scoped machine grants.
use crate::AppState;
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use hennery_gateway::plugin_api::{
    empty_machine_body, error, inventory_query, machine_failure, machine_query, machine_token, no_store, watched_json,
};
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Clone)]
struct FeedState {
    app: AppState,
    permits: Arc<Semaphore>,
}

impl crate::store::Store {
    pub fn plugin_purge_receipts(
        &self,
        hat: &str,
    ) -> anyhow::Result<Vec<hennery_proto::plugin_management::PluginDeletionReceipt>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let receipts = self.plugins().deletion_receipts_in(&tx, Some(hat))?;
        tx.commit()?;
        Ok(receipts)
    }
    pub fn plugin_purge_preview(
        &self,
        hat: &str,
    ) -> anyhow::Result<Vec<hennery_proto::plugin_management::PluginRegistration>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let result = self.plugins().registrations_for_hat_in(&tx, Some(hat))?;
        tx.commit()?;
        Ok(result)
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/plugins/activity", get(activity))
        .route("/api/plugins/inventory", get(inventory))
        .layer(middleware::map_response(no_store))
        .with_state(FeedState {
            app: state,
            permits: Arc::new(Semaphore::new(2)),
        })
}
async fn activity(State(state): State<FeedState>, request: Request) -> Response {
    serve(state, request, false).await
}
async fn inventory(State(state): State<FeedState>, request: Request) -> Response {
    serve(state, request, true).await
}
async fn serve(state: FeedState, request: Request, inventory: bool) -> Response {
    let Some(token) = machine_token(request.headers()) else {
        return error(StatusCode::NOT_FOUND, "not_found");
    };
    let query = match if inventory {
        inventory_query(request.uri().query())
    } else {
        machine_query(request.uri().query())
    } {
        Ok(q) => q,
        Err(e) => return e.into_response(),
    };
    let token = token.to_string();
    if !empty_machine_body(&request) {
        return error(StatusCode::BAD_REQUEST, "invalid_body");
    }
    // Projection and its owner gate are synchronous. Bound admission and keep
    // them off runtime workers, including while a request's caller disconnects.
    let Ok(permit) = state.permits.try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "busy");
    };
    let store = state.app.store;
    blocking_projection(move || {
        let _permit = permit;
        let watch = match store.plugin_watch(&token) {
            Ok(w) => w,
            Err(e) => return machine_failure(e),
        };
        if inventory {
            let result = store.source_inventory(&token, query.0.as_deref(), query.1);
            if watch.token().is_cancelled() {
                return error(StatusCode::NOT_FOUND, "not_found");
            }
            match result {
                Ok(page) => watched_json(&page, watch),
                Err(e) => machine_failure(e),
            }
        } else {
            let result = store.activity_page(&token, query.0.as_deref(), query.1);
            if watch.token().is_cancelled() {
                return error(StatusCode::NOT_FOUND, "not_found");
            }
            match result {
                Ok(page) => watched_json(&page, watch),
                Err(e) => machine_failure(e),
            }
        }
    })
    .await
}

async fn blocking_projection(work: impl FnOnce() -> Response + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(work).await {
        Ok(response) => response,
        Err(_) => error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn a_projection_does_not_block_the_only_async_worker() {
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let work = tokio::spawn(blocking_projection(move || {
            started.send(()).unwrap();
            assert!(
                wait.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
                "the async worker could not release projection"
            );
            StatusCode::OK.into_response()
        }));
        ready.await.unwrap();
        release.send(()).unwrap();
        assert_eq!(work.await.unwrap().status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_disconnected_request_keeps_admission_until_its_work_finishes() {
        let permits = Arc::new(Semaphore::new(1));
        let permit = permits.clone().try_acquire_owned().unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (finished, done) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let request = tokio::spawn(blocking_projection(move || {
            started.send(()).unwrap();
            wait.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            drop(permit);
            let _ = finished.send(());
            StatusCode::OK.into_response()
        }));
        ready.await.unwrap();
        request.abort();
        let _ = request.await;
        assert!(permits.clone().try_acquire_owned().is_err());
        release.send(()).unwrap();
        done.await.unwrap();
        assert!(permits.try_acquire_owned().is_ok());
    }
}
