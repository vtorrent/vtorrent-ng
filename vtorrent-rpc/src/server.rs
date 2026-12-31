use crate::handlers::*;
use crate::metrics::metrics_handler;
use crate::ratelimit::ip_rate_limit;
use crate::state::AppState;
use crate::ws::{create_ws_token, ws_handler};
use axum::{
    extract::{DefaultBodyLimit, Request, State},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post},
    Router,
};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

/// Default RPC port — same as legacy vTorrent RPC port + 1.
pub const DEFAULT_RPC_PORT: u16 = 22525;

/// Constant-time string comparison to avoid timing side-channels on the API key.
///
/// Both inputs are hashed to a fixed 32-byte digest first, so the comparison
/// runs in constant time regardless of the candidate's length. Comparing the
/// raw bytes would return early on a length mismatch, leaking the configured
/// key's length to an attacker.
fn constant_time_eq(a: &str, b: &str) -> bool {
    use sha2::{Digest, Sha256};
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    let mut diff: u8 = 0;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Reject requests without a valid `X-API-Key` header when a key is configured.
///
/// When `AppState::rpc_api_key` is `None` (auth disabled), requests pass
/// through unchanged — this keeps the standalone/test mode and the read-only
/// info endpoints working without a key.
async fn require_api_key(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Result<Response, axum::http::StatusCode> {
    if let Some(expected) = &state.rpc_api_key {
        let provided = request
            .headers()
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(provided, expected) {
            return Err(axum::http::StatusCode::UNAUTHORIZED);
        }
    }
    Ok(next.run(request).await)
}

/// Semaphore-backed concurrency limiter state: caps the number of simultaneous
/// requests hitting protected (wallet/staking/DEX) endpoints.  This prevents
/// resource exhaustion and slows brute-force passphrase guessing.
type ConcurrencyLimiter = tokio::sync::Semaphore;

/// Reject requests when too many protected endpoints are in flight.
///
/// Uses a bounded semaphore (5 permits).  When all permits are held, new
/// requests receive HTTP 429 (Too Many Requests).  This is not a per-IP rate
/// limiter — it's a global concurrency cap that prevents the daemon from
/// being overwhelmed and slows brute-force attacks.
async fn rate_limit(
    State(state): State<Arc<ConcurrencyLimiter>>,
    request: Request,
    next: Next,
) -> Result<Response, axum::http::StatusCode> {
    match state.try_acquire_owned() {
        Ok(_permit) => Ok(next.run(request).await),
        Err(_) => Err(axum::http::StatusCode::TOO_MANY_REQUESTS),
    }
}

#[cfg(feature = "discovery-lab")]
async fn torrent_discovery(
    State(state): State<Arc<AppState>>,
    axum::Json(request): axum::Json<crate::discovery::Action>,
) -> Result<axum::Json<crate::discovery::Status>, crate::error::RpcError> {
    if state.rpc_api_key.as_deref().is_none_or(str::is_empty) {
        return Err(crate::error::RpcError::Unauthorized(
            "Discovery requires an API key".into(),
        ));
    }
    crate::discovery::execute(&state, request)
        .await
        .map(axum::Json)
        .map_err(crate::error::RpcError::BadRequest)
}

/// Build the Axum router with all API routes.
pub fn build_router(state: AppState) -> Router {
    let state = Arc::new(state);
    let mut origins = vec![
        "tauri://localhost".parse().unwrap(),
        "http://tauri.localhost".parse().unwrap(),
    ];
    if cfg!(debug_assertions) {
        // Browser-mode development only; release builds must not grant a
        // webpage on localhost read/PREFLIGHT access to the wallet RPC.
        origins.extend([
            "http://localhost".parse().unwrap(),
            "http://127.0.0.1".parse().unwrap(),
            "http://localhost:3000".parse().unwrap(),
            "http://127.0.0.1:3000".parse().unwrap(),
        ]);
    }
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods(Any)
        .allow_headers(Any);

    let auth = middleware::from_fn_with_state(Arc::clone(&state), require_api_key);
    let limiter: Arc<ConcurrencyLimiter> = Arc::new(tokio::sync::Semaphore::new(5));
    let rate = middleware::from_fn_with_state(Arc::clone(&limiter), rate_limit);

    let protected = Router::new()
        .route("/api/v1/wallet/import", post(import_wallet))
        .route("/api/v1/wallet/address/import", post(import_wallet_address))
        .route("/api/v1/wallet/address/remove", post(remove_wallet_address))
        .route("/api/v1/wallet/send", post(send_vtr))
        .route("/api/v1/wallet/cpfp/quote", post(crate::cpfp::quote))
        .route("/api/v1/wallet/cpfp", post(crate::cpfp::confirm))
        .route("/api/v1/wallet/fund-cold-stake", post(fund_cold_stake))
        .route("/api/v1/ws-token", post(create_ws_token))
        .route("/api/v1/wallet/unlock", post(unlock_wallet))
        .route("/api/v1/wallet/lock", post(lock_wallet))
        .route(
            "/api/v1/wallet/change-passphrase",
            post(crate::handlers::wallet::change_passphrase),
        )
        .route("/api/v1/wallet/balance", get(get_balance))
        .route("/api/v1/wallet/addresses", get(get_addresses))
        .route(
            "/api/v1/wallet/watch-only/address",
            post(add_watch_only_address),
        )
        .route(
            "/api/v1/wallet/watch-only/address/remove",
            post(remove_watch_only_address),
        )
        .route("/api/v1/wallet/watch-only/xpub", post(add_watch_only_xpub))
        .route(
            "/api/v1/wallet/watch-only/xpub/remove",
            post(remove_watch_only_xpub),
        )
        .route(
            "/api/v1/wallet/watch-only/xpub/scan",
            post(scan_watch_only_xpub),
        )
        .route(
            "/api/v1/wallet/watch-only/xpub/address",
            post(generate_watch_only_xpub_address),
        )
        .route("/api/v1/wallet/watch-only/xpubs", get(get_watch_only_xpubs))
        .route("/api/v1/wallet/utxos", get(get_wallet_utxos))
        .route("/api/v1/wallet/transactions", get(get_transactions))
        .route("/api/v1/wallet/activity", get(get_activity))
        .route("/api/v1/staking/start", post(start_staking))
        .route("/api/v1/staking/stop", post(stop_staking))
        .route("/api/v1/staking/status", get(get_staking_status))
        .route("/api/v1/staking/health", get(get_stake_health))
        .route("/api/v1/staking/rewards", get(get_staking_rewards))
        .route("/api/v1/earnings/summary", get(get_earnings_summary))
        .route("/api/v1/diagnostics", get(get_diagnostics))
        .route("/api/v1/deployments", get(get_deployments))
        .route("/api/v1/governance/params", get(get_governance_params))
        .route(
            "/api/v1/governance/proposals",
            get(get_governance_proposals),
        )
        .route(
            "/api/v1/governance/locks",
            get(crate::handlers::governance::get_governance_locks),
        )
        .route(
            "/api/v1/governance/propose",
            post(crate::handlers::governance::submit_proposal),
        )
        .route(
            "/api/v1/governance/vote",
            post(crate::handlers::governance::submit_vote),
        )
        .route(
            "/api/v1/wallet/contacts",
            get(list_contacts).post(add_contact),
        )
        .route("/api/v1/wallet/contacts/delete", post(delete_contact))
        .route(
            "/api/v1/admin/rescan",
            post(crate::handlers::admin::rescan_wallet),
        )
        .route("/api/v1/names", get(crate::names::list_names))
        .route(
            "/api/v1/names/resolve/:name",
            get(crate::names::resolve_name_endpoint),
        )
        .route("/api/v1/names/register", post(crate::names::register_name))
        .route("/api/v1/names/update", post(crate::names::update_name))
        .route("/api/v1/wallet/notes", get(list_notes).post(set_note))
        .route(
            "/api/v1/wallet/payment-request",
            post(crate::payment_requests::create_payment_request),
        )
        .route(
            "/api/v1/wallet/payment-uri/parse",
            post(crate::payment_requests::parse_payment_uri),
        )
        .route(
            "/api/v1/wallet/payment-requests",
            get(crate::payment_requests::list_payment_requests),
        )
        .route(
            "/api/v1/wallet/payment-requests/match",
            post(crate::payment_requests::match_payment_requests),
        )
        .route("/api/v1/wallet/preview", post(preview_payment))
        .route(
            "/api/v1/wallet/consolidation/quote",
            post(crate::consolidation::quote_consolidation),
        )
        .route(
            "/api/v1/wallet/consolidation/policy",
            get(crate::consolidation::get_consolidation_policy)
                .post(crate::consolidation::set_consolidation_policy),
        )
        .route(
            "/api/v1/wallet/consolidation",
            post(crate::consolidation::consolidate_dust),
        )
        .route("/api/v1/wallet/export", get(export_transactions))
        .route("/api/v1/wallet/statement", get(get_wallet_statement))
        .route("/api/v1/wallet/sign-message", post(sign_message))
        .route("/api/v1/wallet/verify-message", post(verify_message))
        .route("/api/v1/wallet/cold-stake", post(create_cold_stake))
        .route(
            "/api/v1/chat/identity",
            get(chat::get_chat_identity).post(chat::set_chat_identity),
        )
        .route("/api/v1/chat/status", get(chat::get_chat_status))
        .route("/api/v1/chat/profile", get(chat::get_chat_profile))
        .route("/api/v1/chat/enable", post(chat::enable_chat))
        .route("/api/v1/chat/disable", post(chat::disable_chat))
        .route(
            "/api/v1/chat/invitation/rotate",
            post(chat::rotate_chat_invitation),
        )
        .route(
            "/api/v1/chat/contacts/import",
            post(chat::import_chat_contact),
        )
        .route(
            "/api/v1/chat/contacts/confirm-endpoint",
            post(chat::confirm_chat_contact_endpoint),
        )
        .route(
            "/api/v1/chat/contacts/remove",
            post(chat::remove_chat_contact),
        )
        .route(
            "/api/v1/chat/contacts/block",
            post(chat::block_chat_identity),
        )
        .route(
            "/api/v1/chat/contacts/unblock",
            post(chat::unblock_chat_identity),
        )
        .route(
            "/api/v1/chat/contacts/request",
            post(chat::request_chat_contact),
        )
        .route(
            "/api/v1/chat/contacts/accept",
            post(chat::accept_chat_request),
        )
        .route(
            "/api/v1/chat/contacts/decline",
            post(chat::decline_chat_request),
        )
        .route("/api/v1/chat/contacts/mute", post(chat::mute_chat_contact))
        .route(
            "/api/v1/chat/contacts/presence",
            post(chat::set_chat_presence_enabled),
        )
        .route("/api/v1/chat/messages/send", post(chat::send_chat_message))
        .route("/api/v1/chat/messages/list", post(chat::list_chat_messages))
        .route("/api/v1/chat/threads/list", post(chat::list_chat_threads))
        .route(
            "/api/v1/chat/proofs/prepare",
            post(chat::prepare_chat_address_proof),
        )
        .route(
            "/api/v1/chat/proofs/send",
            post(chat::send_chat_address_proof),
        )
        .route("/api/v1/torrent/add", post(add_torrent))
        .route("/api/v1/torrent/adopt", post(adopt_torrent))
        .route("/api/v1/torrent/:id", delete(remove_torrent))
        .route("/api/v1/torrent/:id/force", delete(force_remove_torrent))
        .route("/api/v1/torrent/:id/pause", post(pause_torrent))
        .route("/api/v1/torrent/:id/resume", post(resume_torrent))
        .route(
            "/api/v1/torrent/:id/retry-payment",
            post(retry_torrent_payment),
        )
        .route("/api/v1/torrent/:id/recheck", post(recheck_torrent))
        .route("/api/v1/torrent/:id/files", post(set_torrent_files))
        .route(
            "/api/v1/torrent/:id/sequential",
            post(set_torrent_sequential_route),
        )
        .route("/api/v1/torrent/:id/move", post(move_torrent_route))
        .route("/api/v1/torrent/:id/limits", post(set_torrent_limits))
        .route("/api/v1/dex/order", post(place_dex_order))
        .route("/api/v1/dex/order/:id", delete(cancel_dex_order))
        .route("/api/v1/dex/orders", get(get_dex_orders))
        .route("/api/v1/dex/match", post(match_dex_order))
        .route(
            "/api/v1/swap/import-match",
            post(crate::handlers::swap::import_match),
        )
        .route(
            "/api/v1/swap/import-btc-funding",
            post(crate::handlers::swap::import_btc_funding),
        )
        .route("/api/v1/swap/btc-fund", post(btc_fund))
        .route("/api/v1/swap/vtr-claim", post(vtr_claim))
        .route(
            "/api/v1/swap/vtr-claim-external",
            post(crate::handlers::vtr_claim_external),
        )
        .route("/api/v1/swap/btc-claim", post(btc_claim))
        .route("/api/v1/swap/refund", post(swap_refund))
        .route(
            "/api/v1/swap/:id/vtr-refund-history",
            get(crate::refund_bump::get_vtr_refund_history),
        )
        .route(
            "/api/v1/swap/vtr-refund-bump",
            post(crate::refund_bump::bump_vtr_refund),
        )
        .route(
            "/api/v1/swap/btc-claim-bump",
            post(crate::btc_claim_bump::bump_btc_claim),
        )
        .route(
            "/api/v1/swap/btc-reconcile",
            post(crate::btc_reconciliation::reconcile_btc_swap),
        )
        .route(
            "/api/v1/swap/:id/status",
            get(crate::swap_reconciliation::get_swap_status),
        )
        .route(
            "/api/v1/swap/reconcile",
            post(crate::swap_reconciliation::reconcile_swap),
        )
        .route(
            "/api/v1/swap/deadlines",
            get(crate::swap_reconciliation::get_swap_deadlines),
        )
        .route(
            "/api/v1/blockchain/broadcast",
            post(broadcast_transaction).layer(DefaultBodyLimit::max(
                2 * vtorrent_node::consensus::MAX_BLOCK_SIZE + 4096,
            )),
        )
        .route("/api/v1/claim/submit", post(submit_claim))
        .route("/api/v1/blockchain/bootstrap", post(bootstrap_chain))
        .route("/api/v1/spv/headers", post(add_spv_headers))
        .route("/api/v1/btc/send", post(send_btc))
        .route("/api/v1/btc/status", get(get_btc_status))
        .route("/api/v1/btc/address", get(get_btc_address))
        .route("/api/v1/btc/pending-sends", get(list_btc_pending_sends))
        .route(
            "/api/v1/cold-stake/funding-attestation",
            post(cold_stake::get_funding_attestation),
        )
        .route(
            "/api/v1/cold-stake/funding-attestation/pubkey",
            get(cold_stake::get_funding_attestation_pubkey),
        )
        .route("/api/v1/btc/rebroadcast", post(rebroadcast_btc))
        .route("/api/v1/torrent/sessions", get(list_torrent_sessions))
        .route(
            "/api/v1/torrent/catalog",
            get(torrent_catalog::list_catalog),
        )
        .route(
            "/api/v1/torrent/catalog/announce",
            post(torrent_catalog::announce_catalog),
        )
        .route(
            "/api/v1/torrent/catalog/availability",
            get(torrent_catalog::catalog_availability),
        )
        .route(
            "/api/v1/torrent/settings",
            get(get_torrent_settings).post(set_torrent_settings),
        )
        .route("/api/v1/peers", get(get_peers))
        .route(
            "/api/v1/debug/order/:id/preimage",
            get(debug_order_preimage),
        )
        .route("/api/v1/debug/mocktime", post(debug_mocktime))
        .route("/api/v1/peers/unban", post(unban_peer));
    #[cfg(feature = "test-util")]
    let protected = protected.route("/api/v1/blockchain/mine", post(mine_block));
    #[cfg(feature = "discovery-lab")]
    let protected = protected.route("/api/v1/torrent/discovery", post(torrent_discovery));
    // Order matters: `auth` must be the outer layer so unauthenticated
    // requests are rejected before they can consume one of the 5 global
    // concurrency permits (otherwise 5 keyless requests starve the
    // legitimate wallet owner). Apply the layers after every protected route,
    // including test-only routes, so none bypass authentication.
    let protected = protected
        // Minting must never be reachable without the configured API key. The
        // regtest flag still gates it, but a single misconfigured flag must not
        // be the only barrier in front of a coin-minting endpoint.
        .route("/api/v1/faucet", post(faucet));
    let protected = protected.layer(rate).layer(auth);

    let faucet_routes = Router::new()
        .route(
            "/api/v1/testnet/faucet",
            get(testnet_faucet_status).post(testnet_faucet),
        )
        .layer(DefaultBodyLimit::max(4096));
    let public_routes = Router::new()
        .route("/api/v1/blockchain/utxo/:txid/:vout", get(get_txout))
        .route("/api/v1/claim/check", post(check_claim))
        .merge(faucet_routes)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state.rate_limiter),
            ip_rate_limit,
        ));

    // Expensive read paths deserialize full blocks/txs and can allocate per
    // request; rate-limit them by source IP as well.
    let query_routes = Router::new()
        .route(
            "/api/v1/blockchain/block/height/:height",
            get(get_block_by_height),
        )
        .route("/api/v1/blockchain/block/:hash", get(get_block_by_hash))
        .route("/api/v1/blockchain/tx/:txid", get(get_transaction_by_id))
        .route("/api/v1/mempool", get(get_mempool))
        .route("/api/v1/spv/proof/:hash", get(spv_get_proof))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state.rate_limiter),
            ip_rate_limit,
        ));

    Router::new()
        .route("/api/v1/info", get(get_node_info))
        .route("/api/v1/blockchain/height", get(get_block_height))
        .route("/api/v1/fee/estimate", get(get_fee_estimate))
        .route("/api/v1/spv/status", get(get_spv_status))
        // `/ws` and `/metrics` stay public for the local UI and Prometheus.
        // Do not bind RPC to a public interface without a reverse proxy that
        // restricts them.
        .route("/ws", get(ws_handler))
        .route("/metrics", get(metrics_handler))
        // Unauthenticated liveness for systemd, Docker, and load balancers.
        // Returns only status and height; see handlers/health.rs.
        .route("/health", get(health::health))
        .merge(public_routes)
        .merge(query_routes)
        .merge(protected)
        .layer(cors)
        .with_state(state)
}

/// Start the RPC server on the given address.
pub async fn start_server(
    bind_addr: &str,
    state: AppState,
) -> Result<(), Box<dyn std::error::Error>> {
    Ok(serve_until(bind_addr, state, std::future::pending()).await?)
}

pub async fn serve_until(
    bind_addr: &str,
    state: AppState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!("vTorrent RPC server listening on {}", bind_addr);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

#[cfg(test)]
mod server_tests;
