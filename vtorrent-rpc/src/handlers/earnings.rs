//! Unified earnings summary: staking rewards + torrent incentives + swap P&L.
//!
//! Read-only aggregation over the existing subsystem data (no new chain logic,
//! no second source of truth). See `docs/earnings-view-design.md`.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

use crate::error::RpcResult;
use crate::state::AppState;

/// Torrent incentives are accounted in satoshis; staking rewards are satoshis.
/// Everything is reported in satoshis and formatted to VTR at the edge.
const COIN: u64 = 100_000_000;

#[derive(Debug, Deserialize)]
pub struct EarningsQuery {
    /// Window: `24h`, `7d`, `30d`, or `all` (default `30d`).
    #[serde(default)]
    pub window: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EarningsSummary {
    pub window: String,
    pub staking: StakingEarnings,
    pub torrents: TorrentEarnings,
    pub swaps: SwapEarnings,
    /// Total across all categories, in satoshis.
    pub total_earned_sats: u64,
    pub as_of_height: u64,
}

#[derive(Debug, Serialize)]
pub struct StakingEarnings {
    pub rewards_sats: u64,
    pub blocks: u64,
}

#[derive(Debug, Serialize)]
pub struct TorrentEarnings {
    pub earned_sats: u64,
    pub paid_sats: u64,
    pub sessions: u64,
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
    pub failed_sessions: u64,
}

#[derive(Debug, Serialize)]
pub struct SwapEarnings {
    pub completed: u64,
    pub open: u64,
}

/// Parse a window string into a max age in seconds (`None` = all time).
fn window_secs(window: &str) -> Option<u64> {
    match window {
        "24h" => Some(24 * 3600),
        "7d" => Some(7 * 24 * 3600),
        "30d" => Some(30 * 24 * 3600),
        _ => None, // "all" or unknown → no time bound
    }
}

/// GET /api/v1/earnings/summary
pub async fn get_earnings_summary(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<EarningsQuery>,
) -> RpcResult<Json<EarningsSummary>> {
    let window = query.window.unwrap_or_else(|| "30d".to_string());
    let now = vtorrent_core::time::now_secs();
    let from_ts = window_secs(&window).map(|age| now.saturating_sub(age));
    let addresses = super::wallet::wallet_history_addresses(&state).await;
    let scripts = super::wallet::wallet_history_scripts(&state).await;
    let summary = compute_earnings(
        &state,
        window,
        from_ts,
        None,
        Some(&addresses),
        Some(&scripts),
    )
    .await;
    Ok(Json(summary))
}

/// Aggregate earnings for an explicit timestamp window. Used by the earnings
/// endpoint and by period statements so both surfaces share one aggregation
/// path. Staking rewards are scoped to the wallet's addresses/scripts.
pub(crate) async fn compute_earnings(
    state: &AppState,
    window: String,
    from_ts: Option<u64>,
    to_ts: Option<u64>,
    wallet_addresses: Option<&[String]>,
    wallet_scripts: Option<&[Vec<u8>]>,
) -> EarningsSummary {
    // ── Staking: reuse the same coinstake scan as /staking/rewards ────────────
    let (staking, as_of_height) = {
        let chain = state.chain.lock().await;
        let tip = chain.best_height();
        let staking_scope: Option<HashSet<Vec<u8>>> =
            if wallet_addresses.is_some() || wallet_scripts.is_some() {
                let mut scripts = HashSet::new();
                for address in wallet_addresses.unwrap_or(&[]) {
                    let script = chain.address_to_script(address);
                    if !script.is_empty() {
                        scripts.insert(script);
                    }
                }
                for script in wallet_scripts.unwrap_or(&[]) {
                    if !script.is_empty() {
                        scripts.insert(script.clone());
                    }
                }
                Some(scripts)
            } else {
                None
            };
        let mut rewards_sats: u64 = 0;
        let mut blocks: u64 = 0;
        let mut height = tip;
        let mut scanned: u32 = 0;
        // Bound the scan; a full address index is the proper long-term fix.
        const MAX_SCAN_BLOCKS: u32 = 200_000;
        while scanned < MAX_SCAN_BLOCKS {
            let Some(header) = chain.get_header_at_height(height) else {
                break;
            };
            scanned += 1;
            let ts = u64::from(header.timestamp);
            if to_ts.is_some_and(|to| ts > to) {
                if height == 0 {
                    break;
                }
                height -= 1;
                continue;
            }
            if from_ts.is_some_and(|from| ts < from) {
                break;
            }
            let Some(block) = chain.block_at_height_with_source(height) else {
                if height == 0 {
                    break;
                }
                height -= 1;
                continue;
            };
            if let Some(coinstake) = block
                .transactions
                .iter()
                .find(|tx| tx.tx_type == vtorrent_node::block::TxType::Coinstake)
            {
                let owned = staking_scope.as_ref().is_none_or(|scripts| {
                    coinstake
                        .outputs
                        .iter()
                        .any(|output| scripts.contains(&output.script_pubkey))
                });
                if owned {
                    if let Some(reward_sats) = super::staking::coinstake_reward(&chain, coinstake) {
                        rewards_sats = rewards_sats.saturating_add(reward_sats);
                        blocks += 1;
                    }
                }
            }
            if height == 0 {
                break;
            }
            height -= 1;
        }
        (
            StakingEarnings {
                rewards_sats,
                blocks,
            },
            tip as u64,
        )
    };

    // ── Torrents: sum the per-session incentive summaries ─────────────────────
    let torrents = {
        let ledger_failures =
            crate::incentive_failures::load_ledger_failures(state.incentive_ledger_path.as_deref());
        let sessions = state.torrent_sessions.read().await;
        let mut earned = 0u64;
        let mut paid = 0u64;
        let mut uploaded = 0u64;
        let mut downloaded = 0u64;
        let mut count = 0u64;
        let mut failed_sessions = 0u64;
        for s in sessions.list_sessions() {
            if from_ts.is_some_and(|from| s.last_active < from) {
                continue;
            }
            if to_ts.is_some_and(|to| s.created_at > to) {
                continue;
            }
            let summary = s.incentive_summary();
            let failure = crate::incentive_failures::merge_session_payment_failure(
                &summary,
                ledger_failures.get(&s.metainfo.info_hash),
            );
            if failure.failed_peers > 0 || failure.last_error.is_some() {
                failed_sessions += 1;
            }
            earned = earned.saturating_add(summary.total_earned_satoshis);
            paid = paid.saturating_add(summary.total_paid_satoshis);
            uploaded = uploaded.saturating_add(summary.total_bytes_uploaded);
            downloaded = downloaded.saturating_add(summary.total_bytes_downloaded);
            count += 1;
        }
        TorrentEarnings {
            earned_sats: earned,
            paid_sats: paid,
            sessions: count,
            uploaded_bytes: uploaded,
            downloaded_bytes: downloaded,
            failed_sessions,
        }
    };

    // ── Swaps: count completed vs open orders ─────────────────────────────────
    let swaps = {
        use vtorrent_node::atomic_swap::OrderStatus;
        let book = state.order_book.read().await;
        let mut completed = 0u64;
        let mut open = 0u64;
        for order in book.list_orders() {
            if from_ts.is_some_and(|from| order.created_at < from) {
                continue;
            }
            if to_ts.is_some_and(|to| order.created_at > to) {
                continue;
            }
            match order.status {
                OrderStatus::Completed => completed += 1,
                OrderStatus::Open
                | OrderStatus::Funding
                | OrderStatus::Matched
                | OrderStatus::InProgress => open += 1,
                OrderStatus::Cancelled => {}
            }
        }
        SwapEarnings { completed, open }
    };

    // Total earned = staking rewards + net torrent earnings (earned - paid).
    let torrent_net = torrents.earned_sats.saturating_sub(torrents.paid_sats);
    let total_earned_sats = staking.rewards_sats.saturating_add(torrent_net);

    EarningsSummary {
        window,
        staking,
        torrents,
        swaps,
        total_earned_sats,
        as_of_height,
    }
}

/// Format satoshis as a VTR string (8 dp) — shared by tests and the UI.
pub fn sats_to_vtr(sats: u64) -> String {
    format!("{}.{:08}", sats / COIN, sats % COIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_parsing() {
        assert_eq!(window_secs("24h"), Some(86_400));
        assert_eq!(window_secs("7d"), Some(604_800));
        assert_eq!(window_secs("30d"), Some(2_592_000));
        assert_eq!(window_secs("all"), None);
        assert_eq!(window_secs("garbage"), None);
    }

    #[test]
    fn sats_formatting_is_exact() {
        assert_eq!(sats_to_vtr(0), "0.00000000");
        assert_eq!(sats_to_vtr(1), "0.00000001");
        assert_eq!(sats_to_vtr(100_000_000), "1.00000000");
        assert_eq!(sats_to_vtr(150_000_000), "1.50000000");
        assert_eq!(sats_to_vtr(123_456_789), "1.23456789");
    }

    fn test_metainfo(info_hash: [u8; 20]) -> vtorrent_torrent::metainfo::Metainfo {
        vtorrent_torrent::metainfo::Metainfo {
            info_hash,
            name: "earnings-test.iso".into(),
            total_size: 1024 * 1024,
            piece_length: 262144,
            piece_count: 4,
            pieces: Vec::new(),
            announce: None,
            announce_list: Vec::new(),
            files: vec![vtorrent_torrent::metainfo::TorrentFile {
                path: vec!["earnings-test.iso".into()],
                length: 1024 * 1024,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    fn test_session(
        info_hash: [u8; 20],
        failed: bool,
    ) -> vtorrent_torrent::session::TorrentSession {
        let mut session = vtorrent_torrent::session::TorrentSession::new(
            test_metainfo(info_hash),
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
        );
        if failed {
            session.record_download("VPeer", 1);
            let account = session.incentive_accounts.get_mut("VPeer").unwrap();
            account.failures = 1;
            account.last_payment_error = Some("insufficient funds".into());
            account.next_attempt = 100;
        }
        session
    }

    async fn failed_sessions_for(state: AppState) -> u64 {
        let response = get_earnings_summary(
            axum::extract::State(Arc::new(state)),
            axum::extract::Query(EarningsQuery {
                window: Some("all".into()),
            }),
        )
        .await
        .unwrap();
        response.0.torrents.failed_sessions
    }

    #[tokio::test]
    async fn earnings_summary_counts_sessions_with_failed_payments() {
        let failed_hash = [0x22; 20];
        let healthy_hash = [0x11; 20];

        let state = AppState::new();
        {
            let mut sessions = state.torrent_sessions.write().await;
            sessions.add_session(test_session(failed_hash, true));
            sessions.add_session(test_session(healthy_hash, false));
        }
        assert_eq!(failed_sessions_for(state).await, 1);

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));
        {
            let mut sessions = state.torrent_sessions.write().await;
            sessions.add_session(test_session(failed_hash, false));
            sessions.add_session(test_session(healthy_hash, false));
        }
        std::fs::write(
            state.incentive_ledger_path.as_ref().unwrap(),
            serde_json::json!({
                "debts": [{
                    "key": format!("{}:VPeerLedger:1", hex::encode(failed_hash)),
                    "last_error": "mempool rejected",
                    "failures": 1,
                    "next_attempt_at": 150
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(failed_sessions_for(state).await, 1);

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new();
        state.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));
        {
            let mut sessions = state.torrent_sessions.write().await;
            sessions.add_session(test_session(healthy_hash, false));
            sessions.add_session(test_session([0x33; 20], false));
        }
        std::fs::write(
            state.incentive_ledger_path.as_ref().unwrap(),
            serde_json::json!({ "debts": [] }).to_string(),
        )
        .unwrap();
        assert_eq!(failed_sessions_for(state).await, 0);
    }

    #[tokio::test]
    async fn earnings_range_filters_sessions_and_orders() {
        let state = AppState::new();
        let mut session = test_session([0x44; 20], false);
        session.created_at = 100;
        session.last_active = 120;
        {
            let accounts = &mut session.incentive_accounts;
            let account = accounts.entry("VPeer".to_string()).or_insert_with(|| {
                vtorrent_torrent::incentive::PeerBandwidthAccount::new("VPeer".into())
            });
            account.total_earned_satoshis = 500;
            account.total_paid_satoshis = 100;
        }
        state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let order = |id: u8, created_at: u64| vtorrent_node::atomic_swap::SwapOrder {
            order_id: [id; 32],
            maker_address: "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
            maker_pq_address: None,
            maker_btc_address: None,
            vtr_amount: 100,
            target_asset: "BTC".into(),
            target_amount: 1,
            hash_lock: None,
            funding_txid: None,
            taker_address: None,
            taker_pq_address: None,
            preimage: None,
            expiry: 10_000,
            created_at,
            status: vtorrent_node::atomic_swap::OrderStatus::Open,
        };
        {
            let mut book = state.order_book.write().await;
            book.add_order(order(1, 100));
            book.add_order(order(2, 500));
        }
        let in_range =
            compute_earnings(&state, "custom".into(), Some(50), Some(200), None, None).await;
        assert_eq!(in_range.torrents.sessions, 1);
        assert_eq!(in_range.torrents.earned_sats, 500);
        assert_eq!(in_range.torrents.paid_sats, 100);
        assert_eq!(in_range.swaps.open, 1);
        let later =
            compute_earnings(&state, "custom".into(), Some(300), Some(600), None, None).await;
        assert_eq!(later.torrents.sessions, 0);
        assert_eq!(later.swaps.open, 1);
        let all = compute_earnings(&state, "all".into(), None, None, None, None).await;
        assert_eq!(all.torrents.sessions, 1);
        assert_eq!(all.swaps.open, 2);
    }
}
