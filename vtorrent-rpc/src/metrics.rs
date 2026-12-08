use crate::state::AppState;
use axum::{extract::State, response::IntoResponse};
/// Prometheus metrics endpoint for vTorrent.
///
/// Exposes node health and performance metrics at `GET /metrics` in the
/// standard Prometheus text exposition format (version 0.0.4).
///
/// ## Usage
///
/// ```text
/// # Scrape with curl
/// curl http://127.0.0.1:22525/metrics
///
/// # Prometheus scrape config
/// scrape_configs:
///   - job_name: vtorrent
///     static_configs:
///       - targets: ['localhost:22525']
/// ```
///
/// ## Available Metrics
///
/// | Metric | Type | Description |
/// |---|---|---|
/// | `vtorrent_block_height` | Gauge | Current best chain height |
/// | `vtorrent_peer_count` | Gauge | Number of connected P2P peers |
/// | `vtorrent_mempool_size` | Gauge | Number of unconfirmed transactions |
/// | `vtorrent_mempool_bytes` | Gauge | Total size of mempool in bytes |
/// | `vtorrent_staking_enabled` | Gauge | 1 if staking is active, 0 otherwise |
/// | `vtorrent_blocks_staked_total` | Counter | Total blocks staked this session |
/// | `vtorrent_uptime_seconds` | Gauge | Seconds since node started |
/// | `vtorrent_syncing` | Gauge | 1 if node is syncing, 0 if fully synced |
/// | `vtorrent_best_peer_height` | Gauge | Highest block height reported by a peer |
/// | `vtorrent_btc_best_height` | Gauge | BTC SPV best header height |
/// | `vtorrent_btc_synced` | Gauge | 1 if the BTC SPV wallet is synced |
/// | `vtorrent_btc_last_scanned_height` | Gauge | Last BIP-158 block height scanned |
/// | `vtorrent_btc_scan_lag_blocks` | Gauge | Header tip minus last scanned height |
/// | `vtorrent_btc_peer_groups` | Gauge | Compact-filter peers in distinct network groups |
/// | `vtorrent_btc_scan_in_progress` | Gauge | 1 while a BIP-158 scan is running |
/// | `vtorrent_btc_scan_duration_milliseconds` | Gauge | Duration of the last scan attempt |
/// | `vtorrent_btc_last_scan_timestamp_seconds` | Gauge | Unix time of the last successful scan |
/// | `vtorrent_btc_auth_failures_total` | Gauge | Scan attempts rejected for weak peer agreement |
/// | `vtorrent_btc_scan_errors_total` | Gauge | Failed BIP-158 scan attempts this process |
/// | `vtorrent_process_rss_bytes` | Gauge | Resident set size of the daemon process |
/// | `vtorrent_torrent_sessions` | Gauge | Number of active torrent sessions |
/// | `vtorrent_dex_orders` | Gauge | Number of open DEX orders |
/// | `vtorrent_ws_subscribers` | Gauge | Number of active WebSocket subscribers |
/// | `vtorrent_testnet_faucet_claims_total` | Gauge | Public-testnet faucet claims by this process |
/// | `vtorrent_testnet_faucet_rejections_*_total` | Gauge | Public-testnet faucet rejection reasons by this process |
/// | `vtorrent_testnet_faucet_global_remaining` | Gauge | Remaining faucet claims in the 24-hour window |
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Prometheus text format content type.
const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Handler for `GET /metrics` — returns Prometheus-format metrics.
pub async fn metrics_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let metrics = collect_metrics(&state).await;
    (
        [(axum::http::header::CONTENT_TYPE, PROMETHEUS_CONTENT_TYPE)],
        metrics,
    )
}

/// Collect all metrics and format them as Prometheus text.
async fn collect_metrics(state: &AppState) -> String {
    let mut out = String::with_capacity(2048);

    // Block height
    let height = {
        let chain = state.chain.lock().await;
        chain.best_height() as u64
    };
    write_gauge(
        &mut out,
        "vtorrent_block_height",
        "Current best chain block height",
        height,
    );

    // Peer count
    let peer_count = *state.peer_count.read().await as u64;
    write_gauge(
        &mut out,
        "vtorrent_peer_count",
        "Number of connected P2P peers",
        peer_count,
    );

    // Mempool
    let (mempool_size, mempool_bytes) = {
        let mempool = state.mempool.lock().await;
        let size = mempool.size() as u64;
        let bytes = mempool.total_bytes();
        (size, bytes)
    };
    write_gauge(
        &mut out,
        "vtorrent_mempool_size",
        "Number of unconfirmed transactions in mempool",
        mempool_size,
    );
    write_gauge(
        &mut out,
        "vtorrent_mempool_bytes",
        "Total size of mempool transactions in bytes",
        mempool_bytes,
    );

    // Staking
    let staking_enabled = *state.staking_enabled.read().await;
    write_gauge(
        &mut out,
        "vtorrent_staking_enabled",
        "1 if staking is active, 0 otherwise",
        staking_enabled as u64,
    );

    let blocks_staked = *state.blocks_staked.read().await;
    // This is a per-session in-memory count, so it resets to 0 on restart.
    // Exporting it as a `counter` makes Prometheus `rate()` show a spurious
    // spike/dip across restarts; a gauge keyed by process start time keeps
    // per-series semantics honest (each process is its own series).
    write_gauge_with_label(
        &mut out,
        "vtorrent_blocks_staked_total",
        "Blocks staked by this process (resets on restart)",
        "process_start_time",
        state.start_time,
        blocks_staked,
    );

    // Uptime
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let uptime = now.saturating_sub(state.start_time);
    write_gauge(
        &mut out,
        "vtorrent_uptime_seconds",
        "Seconds since the node started",
        uptime,
    );

    // Syncing
    let syncing = *state.syncing.read().await;
    write_gauge(
        &mut out,
        "vtorrent_syncing",
        "1 if node is currently syncing, 0 if fully synced",
        syncing as u64,
    );

    // Best peer height
    let best_peer_height = *state.best_peer_height.read().await;
    write_gauge(
        &mut out,
        "vtorrent_best_peer_height",
        "Highest block height reported by a peer",
        best_peer_height,
    );

    // BTC SPV. Read atomics so a running scan holding the wallet lock cannot
    // stall the metrics endpoint.
    let health = &state.btc_health;
    let btc_height = health.best_height.load(Ordering::Relaxed);
    let btc_synced = health.synced.load(Ordering::Relaxed) as u64;
    let btc_last_scanned = health.last_scanned_height.load(Ordering::Relaxed);
    write_gauge(
        &mut out,
        "vtorrent_btc_best_height",
        "BTC SPV best header height",
        btc_height,
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_synced",
        "1 if the BTC SPV wallet is synced, 0 otherwise",
        btc_synced,
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_last_scanned_height",
        "Last BIP-158 block height scanned",
        btc_last_scanned,
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_retained_floor",
        "Oldest retained BTC header height",
        health.retained_floor.load(Ordering::Relaxed),
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_configured",
        "1 when a BTC wallet is configured on this node",
        health.configured.load(Ordering::Relaxed) as u64,
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_wallet_history_blocked",
        "1 when the retained headers no longer cover the wallet's history",
        health.wallet_history_blocked.load(Ordering::Relaxed) as u64,
    );
    // A zero cursor means "nothing scanned yet" (fresh wallet or a full
    // rescan), so the difference is the whole header chain and looks like a
    // catastrophic lag on a dashboard. Omit it until the cursor means
    // something.
    if btc_last_scanned > 0 {
        write_gauge(
            &mut out,
            "vtorrent_btc_scan_lag_blocks",
            "BTC header tip minus last scanned height",
            btc_height.saturating_sub(btc_last_scanned),
        );
    }

    write_gauge(
        &mut out,
        "vtorrent_btc_peer_groups",
        "Compact-filter peers in distinct network groups",
        health.peer_groups.load(Ordering::Relaxed),
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_scan_in_progress",
        "1 while a BIP-158 scan is running",
        health.scan_in_progress.load(Ordering::Relaxed) as u64,
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_scan_duration_milliseconds",
        "Duration of the last BTC SPV scan attempt in milliseconds",
        health.scan_duration_ms.load(Ordering::Relaxed),
    );
    write_gauge(
        &mut out,
        "vtorrent_btc_last_scan_timestamp_seconds",
        "Unix time of the last successful BTC SPV scan",
        health.last_success_unix.load(Ordering::Relaxed),
    );
    write_gauge_with_label(
        &mut out,
        "vtorrent_btc_auth_failures_total",
        "BTC SPV scans rejected for weak peer agreement this process",
        "process_start_time",
        state.start_time,
        health.auth_failures.load(Ordering::Relaxed),
    );
    write_gauge_with_label(
        &mut out,
        "vtorrent_btc_scan_errors_total",
        "Failed BTC SPV scan attempts this process",
        "process_start_time",
        state.start_time,
        health.scan_errors.load(Ordering::Relaxed),
    );

    // Process resident memory. Linux-only; other platforms report 0.
    let rss_bytes = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("VmRSS:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|value| value.parse::<u64>().ok())
        })
        .map(|kib| kib.saturating_mul(1024))
        .unwrap_or(0);
    write_gauge(
        &mut out,
        "vtorrent_process_rss_bytes",
        "Resident set size of the daemon process",
        rss_bytes,
    );

    // Torrent sessions
    let torrent_count = {
        let sessions = state.torrent_sessions.read().await;
        sessions.list_sessions().len() as u64
    };
    write_gauge(
        &mut out,
        "vtorrent_torrent_sessions",
        "Number of active torrent sessions",
        torrent_count,
    );

    // DEX orders
    let dex_order_count = {
        let book = state.order_book.read().await;
        book.list_open_orders().len() as u64
    };
    write_gauge(
        &mut out,
        "vtorrent_dex_orders",
        "Number of open DEX orders",
        dex_order_count,
    );

    // WebSocket subscribers
    let ws_subscribers = state.events.sender.receiver_count() as u64;
    write_gauge(
        &mut out,
        "vtorrent_ws_subscribers",
        "Number of active WebSocket event subscribers",
        ws_subscribers,
    );

    let (
        claims,
        invalid_rejections,
        address_rejections,
        ip_rejections,
        global_rejections,
        faucet_remaining,
    ) = {
        let faucet = state.testnet_faucet_state.lock().await;
        (
            state.testnet_faucet_claims.load(Ordering::Relaxed),
            state
                .testnet_faucet_rejections_invalid
                .load(Ordering::Relaxed),
            state
                .testnet_faucet_rejections_address
                .load(Ordering::Relaxed),
            state.testnet_faucet_rejections_ip.load(Ordering::Relaxed),
            state
                .testnet_faucet_rejections_global
                .load(Ordering::Relaxed),
            faucet.global_remaining() as u64,
        )
    };
    for (name, help, value) in [
        (
            "vtorrent_testnet_faucet_claims_total",
            "Public-testnet faucet claims by this process",
            claims,
        ),
        (
            "vtorrent_testnet_faucet_rejections_invalid_total",
            "Public-testnet faucet invalid-address rejections by this process",
            invalid_rejections,
        ),
        (
            "vtorrent_testnet_faucet_rejections_address_total",
            "Public-testnet faucet address-cooldown rejections by this process",
            address_rejections,
        ),
        (
            "vtorrent_testnet_faucet_rejections_ip_total",
            "Public-testnet faucet per-IP rejections by this process",
            ip_rejections,
        ),
        (
            "vtorrent_testnet_faucet_rejections_global_total",
            "Public-testnet faucet global-cap rejections by this process",
            global_rejections,
        ),
    ] {
        write_gauge_with_label(
            &mut out,
            name,
            help,
            "process_start_time",
            state.start_time,
            value,
        );
    }
    write_gauge(
        &mut out,
        "vtorrent_testnet_faucet_global_remaining",
        "Remaining public-testnet faucet claims in the current 24-hour window",
        faucet_remaining,
    );

    out
}

/// Write a Prometheus gauge metric.
fn write_gauge(out: &mut String, name: &str, help: &str, value: u64) {
    out.push_str(&format!("# HELP {} {}\n", name, help));
    out.push_str(&format!("# TYPE {} gauge\n", name));
    out.push_str(&format!("{} {}\n\n", name, value));
}

/// Write a gauge with a distinguishing label, so per-process values that
/// reset on restart form separate series instead of a single counter that
/// appears to drop.
fn write_gauge_with_label(
    out: &mut String,
    name: &str,
    help: &str,
    label_name: &str,
    label_value: u64,
    value: u64,
) {
    out.push_str(&format!("# HELP {} {}\n", name, help));
    out.push_str(&format!("# TYPE {} gauge\n", name));
    out.push_str(&format!(
        "{}{{{}=\"{}\"}} {}\n\n",
        name, label_name, label_value, value
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_gauge_format() {
        let mut out = String::new();
        write_gauge(&mut out, "test_metric", "A test metric", 42);
        assert!(out.contains("# HELP test_metric A test metric"));
        assert!(out.contains("# TYPE test_metric gauge"));
        assert!(out.contains("test_metric 42"));
    }

    #[test]
    fn test_write_counter_format() {
        let mut out = String::new();
        write_gauge_with_label(
            &mut out,
            "test_counter",
            "A test counter",
            "process_start_time",
            12345,
            100,
        );
        assert!(out.contains("# TYPE test_counter gauge"));
        assert!(out.contains("test_counter{process_start_time=\"12345\"} 100"));
    }

    #[test]
    fn test_write_gauge_zero() {
        let mut out = String::new();
        write_gauge(&mut out, "zero_metric", "Zero value", 0);
        assert!(out.contains("zero_metric 0"));
    }

    #[tokio::test]
    async fn test_collect_metrics_returns_all_keys() {
        let state = AppState::new();
        let metrics = collect_metrics(&state).await;
        assert!(metrics.contains("vtorrent_block_height"));
        assert!(metrics.contains("vtorrent_peer_count"));
        assert!(metrics.contains("vtorrent_mempool_size"));
        assert!(metrics.contains("vtorrent_mempool_bytes"));
        assert!(metrics.contains("vtorrent_staking_enabled"));
        assert!(metrics.contains("vtorrent_blocks_staked_total"));
        assert!(metrics.contains("vtorrent_uptime_seconds"));
        assert!(metrics.contains("vtorrent_syncing"));
        assert!(metrics.contains("vtorrent_btc_last_scanned_height"));
        assert!(metrics.contains("vtorrent_btc_retained_floor 0"));
        // Omitted while the scan cursor is 0: the lag would read as the whole
        // header chain.
        assert!(!metrics.contains("vtorrent_btc_scan_lag_blocks"));
        assert!(metrics.contains("vtorrent_btc_peer_groups"));
        assert!(metrics.contains("vtorrent_btc_scan_in_progress"));
        assert!(metrics.contains("vtorrent_btc_scan_duration_milliseconds"));
        assert!(metrics.contains("vtorrent_btc_last_scan_timestamp_seconds"));
        assert!(metrics.contains("vtorrent_btc_auth_failures_total"));
        assert!(metrics.contains("vtorrent_btc_scan_errors_total"));
        assert!(metrics.contains("vtorrent_torrent_sessions"));
        assert!(metrics.contains("vtorrent_dex_orders"));
        assert!(metrics.contains("vtorrent_ws_subscribers"));
    }

    #[tokio::test]
    async fn test_collect_metrics_valid_prometheus_format() {
        let state = AppState::new();
        let metrics = collect_metrics(&state).await;
        // Every metric should have HELP and TYPE lines
        for line in metrics.lines() {
            if line.starts_with("vtorrent_") && !line.starts_with("# ") {
                // Should be "metric_name value"
                let parts: Vec<&str> = line.split_whitespace().collect();
                assert_eq!(
                    parts.len(),
                    2,
                    "Metric line should have exactly 2 parts: {}",
                    line
                );
                assert!(
                    parts[1].parse::<u64>().is_ok(),
                    "Value should be a number: {}",
                    parts[1]
                );
            }
        }
    }

    #[tokio::test]
    async fn test_btc_health_metrics_reflect_counters() {
        let state = AppState::new();
        state.btc_health.best_height.store(100, Ordering::Relaxed);
        state.btc_health.retained_floor.store(80, Ordering::Relaxed);
        state
            .btc_health
            .last_scanned_height
            .store(90, Ordering::Relaxed);
        state.btc_health.synced.store(true, Ordering::Relaxed);
        state.btc_health.peer_groups.store(3, Ordering::Relaxed);
        state
            .btc_health
            .scan_in_progress
            .store(true, Ordering::Relaxed);
        state
            .btc_health
            .scan_duration_ms
            .store(1500, Ordering::Relaxed);
        state
            .btc_health
            .last_success_unix
            .store(1_700_000_000, Ordering::Relaxed);
        state.btc_health.auth_failures.store(2, Ordering::Relaxed);
        state.btc_health.scan_errors.store(4, Ordering::Relaxed);
        let metrics = collect_metrics(&state).await;
        assert!(metrics.contains("vtorrent_btc_best_height 100"));
        assert!(metrics.contains("vtorrent_btc_last_scanned_height 90"));
        assert!(metrics.contains("vtorrent_btc_retained_floor 80"));
        assert!(metrics.contains("vtorrent_btc_scan_lag_blocks 10"));
        assert!(metrics.contains("vtorrent_btc_synced 1"));
        assert!(metrics.contains("vtorrent_btc_peer_groups 3"));
        assert!(metrics.contains("vtorrent_btc_scan_in_progress 1"));
        assert!(metrics.contains("vtorrent_btc_scan_duration_milliseconds 1500"));
        assert!(metrics.contains("vtorrent_btc_last_scan_timestamp_seconds 1700000000"));
        assert!(metrics.contains("vtorrent_btc_auth_failures_total{process_start_time="));
        assert!(metrics.contains("vtorrent_btc_scan_errors_total{process_start_time="));
    }

    #[tokio::test]
    async fn metrics_do_not_wait_for_wallet_lock() {
        let state = AppState::new();
        let _guard = state.btc_wallet.write().await;
        let metrics =
            tokio::time::timeout(std::time::Duration::from_secs(1), collect_metrics(&state))
                .await
                .expect("metrics blocked on the wallet lock");
        assert!(metrics.contains("vtorrent_btc_best_height"));
    }

    #[tokio::test]
    async fn test_uptime_positive() {
        let state = AppState::new();
        let metrics = collect_metrics(&state).await;
        // Find the uptime line
        for line in metrics.lines() {
            if line.starts_with("vtorrent_uptime_seconds ") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                let uptime: u64 = parts[1].parse().unwrap();
                // Uptime should be 0 or very small for a freshly created state
                assert!(
                    uptime < 60,
                    "Uptime should be less than 60 seconds for a new state"
                );
            }
        }
    }
}
