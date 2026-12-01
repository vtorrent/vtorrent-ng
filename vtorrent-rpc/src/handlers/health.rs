//! Liveness probe.
//!
//! `GET /health` is deliberately unauthenticated: systemd, Docker health
//! checks, and load balancers have no API key. It is also deliberately narrow —
//! it answers "is this process serving requests, and what is its tip" and
//! nothing else.
//!
//! Every other probe is a poor fit. `/api/v1/info` requires the key on any
//! non-loopback bind, takes the chain, peer-count, syncing, and peer-height
//! locks, and computes sync state; a probe should not do that every few
//! seconds. `/metrics` is public but Prometheus-shaped and open-ended.

use std::sync::Arc;

use axum::{extract::State, response::IntoResponse, Json};
use serde_json::json;

use crate::state::AppState;

/// `GET /health`
///
/// Returns `200` with `{"status":"ok","height":N}` whenever the server can
/// serve a request. Liveness only: it does not claim the node is synced,
/// staking, or connected, which are separate observable facts.
pub async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let height = {
        let chain = state.chain.lock().await;
        chain.best_height() as u64
    };
    Json(json!({ "status": "ok", "height": height }))
}
