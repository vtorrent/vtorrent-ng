// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use vtorrent_tauri_lib::{commands, state::AppState};

fn main() {
    let app = tauri::Builder::default()
        .manage(AppState::new())
        .setup(|app| {
            use tauri::Manager;
            let dir = app.path().app_data_dir()?;
            init_logging(&dir);
            app.state::<AppState>().set_app_data_dir(dir);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Wallet lifecycle
            commands::create_wallet,
            commands::open_wallet,
            commands::lock_wallet,
            commands::get_wallet_info,
            // Legacy wallet import
            commands::import_legacy_wallet,
            commands::repair_btc_state,
            // Address management
            commands::generate_address,
            commands::get_addresses,
            // 2FA security
            commands::enable_2fa,
            commands::verify_2fa,
            commands::disable_2fa,
            // Node lifecycle
            commands::start_node,
            commands::get_node_info,
            commands::stop_node,
            commands::probe_seed_peers,
            commands::testnet_faucet_status,
            commands::request_testnet_faucet,
            commands::testnet_reset_notice,
            // Transactions
            commands::get_transactions,
            commands::get_activity,
            commands::get_transaction,
            commands::get_app_info,
            #[cfg(feature = "test-util")]
            commands::test_support::test_wallet_state,
            #[cfg(feature = "test-util")]
            commands::test_support::test_create_wallet,
            #[cfg(feature = "test-util")]
            commands::test_support::test_unlock_and_start,
            commands::set_btc_peer,
            commands::get_diagnostics,
            commands::restart_app,
            commands::send_vtr,
            commands::quote_vtr,
            commands::quote_pq_cold_stake_spend,
            commands::spend_pq_cold_stake,
            commands::create_backup,
            commands::verify_backup,
            commands::restore_backup,
            commands::create_cold_stake,
            commands::import_cold_stake,
            commands::fund_cold_stake,
            commands::fund_pq_cold_stake,
            commands::create_pq_cold_stake,
            commands::import_pq_cold_stake,
            commands::get_pq_cold_stake_contracts,
            commands::reveal_pq_cold_stake_package,
            // Torrent sessions
            commands::get_torrent_sessions,
            commands::get_torrent_settings,
            commands::set_torrent_settings,
            commands::add_torrent,
            commands::remove_torrent,
            commands::force_remove_torrent,
            // DEX order book
            commands::get_dex_orders,
            commands::place_dex_order,
            commands::cancel_dex_order,
            // Swap lifecycle
            commands::match_dex_order,
            commands::import_swap_match,
            commands::btc_fund,
            commands::vtr_claim,
            commands::btc_claim,
            commands::swap_refund,
            commands::get_swap_status,
            commands::reconcile_btc_swap,
            commands::get_vtr_refund_history,
            commands::bump_vtr_refund,
            // Staking
            commands::start_staking,
            commands::stop_staking,
            commands::get_staking_status,
            commands::get_staking_rewards,
            // Bitcoin wallet
            commands::get_btc_status,
            commands::get_btc_address,
            commands::send_btc,
            commands::rebroadcast_btc,
            commands::list_btc_pending_sends,
            // Legacy claims
            commands::check_legacy_claim,
            commands::submit_legacy_claim,
            // Desktop parity: governance, earnings, payment requests, deadlines
            commands::get_governance_params,
            commands::get_governance_proposals,
            commands::get_wallet_utxos,
            commands::submit_governance_proposal,
            commands::submit_governance_vote,
            commands::submit_pqcs_governance_vote,
            commands::get_earnings_summary,
            commands::create_payment_request,
            commands::get_swap_deadlines,
        ])
        .build(tauri::generate_context!())
        .expect("error while building vTorrent application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { .. } = event {
            use tauri::Manager;
            let state = app_handle.state::<AppState>();
            tauri::async_runtime::block_on(async {
                let guard = state.node.lock().await;
                if let Some(handle) = guard.as_ref() {
                    if let Some(path) = &handle.mempool_path {
                        let mempool = handle.rpc_state.mempool.lock().await;
                        if let Err(error) = mempool.save_to(path) {
                            tracing::warn!("mempool save on exit failed: {}", error);
                        }
                    }
                }
            });
        }
    });
}

/// Install a tracing subscriber that writes to `<app-data>/vtorrent.log`.
///
/// The desktop previously had no subscriber, so node/sync failures left only
/// WebKit warnings on stderr. The file is intentionally simple (append-only);
/// `RUST_LOG` still overrides the default `info` filter for support runs.
fn init_logging(dir: &std::path::Path) {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("vtorrent.log");
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(file) => {
            let file = std::sync::Mutex::new(file);
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(move || file.lock().unwrap().try_clone().unwrap())
                .try_init();
            tracing::info!("vTorrent desktop log started at {}", path.display());
        }
        Err(error) => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
            tracing::warn!("could not open {} for logging: {}", path.display(), error);
        }
    }
}
