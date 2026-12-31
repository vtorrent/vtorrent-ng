// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use vtorrent_tauri_lib::{commands, guard_wallet_commands, state::AppState};

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::new())
        .setup(|app| {
            use tauri::Manager;
            let dir = app.path().app_data_dir()?;
            init_logging(&dir);
            // Only the primary app instance may reap a tracker orphan. A
            // second UI instance must not kill the first instance's live tracker.
            if commands::claim_app_instance(&dir) {
                commands::cleanup_stale_tracker(&dir);
            }
            app.state::<AppState>().set_app_data_dir(dir);
            Ok(())
        })
        .invoke_handler(guard_wallet_commands(tauri::generate_handler![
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
            commands::get_hd_status,
            commands::export_hd_xpub,
            commands::enable_hd_wallet,
            commands::restore_hd_wallet,
            commands::generate_hd_address,
            commands::scan_hd_wallet,
            commands::add_watch_only_address,
            commands::remove_watch_only_address,
            commands::get_watch_only_xpubs,
            commands::add_watch_only_xpub,
            commands::remove_watch_only_xpub,
            commands::scan_watch_only_xpub,
            commands::generate_watch_only_xpub_address,
            commands::get_addresses,
            // 2FA security
            commands::enable_2fa,
            commands::verify_2fa,
            commands::disable_2fa,
            commands::change_passphrase,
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
            commands::get_wallet_statement,
            commands::export_wallet_statement,
            commands::save_wallet_statement_file,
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
            commands::quote_consolidation,
            commands::cpfp_outputs,
            commands::quote_cpfp,
            commands::confirm_cpfp,
            commands::consolidate_dust,
            commands::get_consolidation_policy,
            commands::set_consolidation_policy,
            commands::list_names,
            commands::resolve_name,
            commands::register_name,
            commands::update_name,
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
            commands::set_torrent_seeding,
            commands::add_torrent,
            #[cfg(feature = "discovery-lab")]
            commands::torrent_discovery,
            commands::pause_torrent,
            commands::resume_torrent,
            commands::recheck_torrent,
            commands::set_torrent_file_priorities,
            commands::set_torrent_sequential,
            commands::move_torrent,
            commands::set_torrent_limits,
            commands::retry_torrent_incentive_payment,
            commands::remove_torrent,
            commands::force_remove_torrent,
            commands::list_torrent_catalog,
            commands::get_torrent_catalog_availability,
            commands::validate_discover_tracker,
            commands::announce_torrent_catalog,
            // Standalone torrent tools
            commands::create_torrent,
            commands::adopt_torrent,
            commands::migrate_partial_torrent,
            commands::start_tracker,
            commands::stop_tracker,
            commands::get_tracker_status,
            // DEX order book
            commands::get_dex_orders,
            commands::place_dex_order,
            commands::cancel_dex_order,
            // Swap lifecycle
            commands::match_dex_order,
            commands::import_swap_match,
            commands::import_swap_btc_funding,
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
            commands::get_stake_health,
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
            // Chat
            commands::get_chat_status,
            commands::enable_chat,
            commands::disable_chat,
            commands::get_chat_profile,
            commands::rotate_chat_invitation,
            commands::import_chat_contact,
            commands::confirm_chat_contact_endpoint,
            commands::remove_chat_contact,
            commands::block_chat_identity,
            commands::unblock_chat_identity,
            commands::request_chat_contact,
            commands::accept_chat_request,
            commands::decline_chat_request,
            commands::send_chat_message,
            commands::list_chat_messages,
            commands::list_chat_threads,
            commands::mute_chat_contact,
            commands::set_chat_presence_enabled,
            commands::prepare_chat_address_proof,
            commands::send_chat_address_proof,
            // Desktop parity: governance, earnings, payment requests, deadlines
            commands::get_governance_params,
            commands::get_governance_proposals,
            commands::get_wallet_utxos,
            commands::submit_governance_proposal,
            commands::submit_governance_vote,
            commands::submit_pqcs_governance_vote,
            commands::get_earnings_summary,
            commands::create_payment_request,
            commands::parse_payment_uri,
            commands::list_payment_requests,
            commands::get_swap_deadlines,
        ]))
        .build(tauri::generate_context!())
        .expect("error while building vTorrent application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { .. } = event {
            use tauri::Manager;
            let state = app_handle.state::<AppState>();
            tauri::async_runtime::block_on(async {
                // Quiesce torrent engines, flush the incentive worker, and
                // release the node on a normal window close.
                if let Err(error) = commands::stop_node(state.clone()).await {
                    tracing::debug!("node stop on exit: {}", error);
                }
                if let Err(error) = commands::stop_tracker(state).await {
                    tracing::debug!("tracker stop on exit: {}", error);
                }
            });
        }
    });
}

/// Keeps the non-blocking log writer alive for the process lifetime.
static LOG_GUARD: std::sync::OnceLock<tracing_appender::non_blocking::WorkerGuard> =
    std::sync::OnceLock::new();

/// Install a tracing subscriber that writes to `<app-data>/vtorrent.log.YYYY-MM-DD`.
///
/// The desktop previously had no subscriber, so node/sync failures left only
/// WebKit warnings on stderr. Daily rotation bounds long-running disk use;
/// `RUST_LOG` still overrides the default `info` filter for support runs.
fn init_logging(dir: &std::path::Path) {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = std::fs::create_dir_all(dir);
    let appender = tracing_appender::rolling::daily(dir, "vtorrent.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let _ = LOG_GUARD.set(guard);
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init();
    tracing::info!("vTorrent desktop log started in {}", dir.display());
}
