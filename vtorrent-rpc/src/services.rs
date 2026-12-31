//! Background services shared by the daemon and the desktop node.

use crate::state::AppState;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use vtorrent_torrent::seed::{run_seeder, SeederConfig, SeederRegistry, SeederState};

/// Wake throttled transfers before waiting on callers that need the sessions lock.
pub async fn cancel_torrents(state: &AppState) {
    state.torrent_tasks.close();
    for (_, cancel) in state.torrent_cancels.write().await.drain() {
        cancel.cancel();
    }
}

/// One run of the inbound listener and its optional gateway lease.
pub struct TorrentSeeder {
    cancel: tokio_util::sync::DropGuard,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl TorrentSeeder {
    #[cfg(feature = "discovery-lab")]
    pub(crate) fn listener_handle(&self) -> tokio::task::AbortHandle {
        self.tasks[0].abort_handle()
    }

    pub fn start(
        state: &AppState,
        listener: tokio::net::TcpListener,
        registry: Arc<SeederRegistry>,
        config: SeederConfig,
        map_port: bool,
    ) -> std::io::Result<Self> {
        let bound = listener.local_addr()?.port();
        let advertised = config.advertised_port;
        state.torrent_announce_port.store(
            advertised.unwrap_or(bound),
            std::sync::atomic::Ordering::Relaxed,
        );
        let cancel = CancellationToken::new();
        let resolver_state = state.clone();
        let wallet_key_resolver: vtorrent_torrent::seed::WalletKeyResolver =
            Arc::new(move |address: String| {
                let state = resolver_state.clone();
                Box::pin(async move {
                    let wif = if address.trim().is_empty() {
                        state.wallet_wif.read().await.clone()?
                    } else {
                        crate::handlers::wallet::wallet_wif_for_address(&state, &address).await?
                    };
                    vtorrent_core::keys::PrivateKey::from_wif(&wif).ok()
                })
            });
        let seeder = SeederState {
            registry,
            sessions: Arc::clone(&state.torrent_sessions),
            limits: Arc::clone(&state.torrent_limits),
            seed_ratio_target: Arc::clone(&state.seed_ratio_target),
            wallet_wif: Arc::clone(&state.wallet_wif),
            wallet_key_resolver: Some(wallet_key_resolver),
            our_peer_id: vtorrent_torrent::peer_wire::random_peer_id(),
            receipt_throttle: Default::default(),
            cancel: cancel.clone(),
        };
        let mut tasks = vec![state.torrent_tasks.spawn(async move {
            if let Err(error) = run_seeder(listener, config, seeder).await {
                tracing::error!(%error, "Torrent seeder stopped");
            }
        })];
        if map_port {
            tasks.push(
                state
                    .torrent_tasks
                    .spawn(vtorrent_torrent::portmap::run_port_mapping(
                        bound,
                        advertised,
                        Arc::clone(&state.torrent_port_mapping),
                        cancel.clone(),
                    )),
            );
        }
        Ok(Self {
            cancel: cancel.drop_guard(),
            tasks,
        })
    }

    /// Wait for lease cleanup before a new listener reuses the same port.
    pub async fn stop(self, state: &AppState) -> bool {
        drop(self.cancel);
        let mut registry = state.torrent_seeder.write().await;
        *registry = None;
        state
            .torrent_announce_port
            .store(0, std::sync::atomic::Ordering::Relaxed);
        drop(registry);
        let mut complete = true;
        for task in self.tasks {
            if let Err(error) = task.await {
                complete = false;
                tracing::error!(%error, "Torrent seeder task failed");
            }
        }
        *state.torrent_port_mapping.write().await = Default::default();
        complete
    }
}

/// Start the VTR and BTC swap reconcilers.
///
/// Both are required: the VTR reconciler tracks the local HTLC, while the BTC
/// reconciler observes the counterparty's claim, records the revealed
/// preimage, and drives the taker's automatic VTR claim. Starting only one
/// leaves a takers' funds dependent on a manual RPC call.
pub fn spawn_swap_services(state: AppState) -> Vec<tokio::task::JoinHandle<()>> {
    vec![
        tokio::spawn(crate::swap_reconciliation::run_reconciler(state.clone())),
        tokio::spawn(crate::btc_reconciliation::run_btc_reconciler(state)),
    ]
}

/// Keep the in-memory SPV header view aligned with the canonical VTR chain.
pub fn spawn_spv_sync(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = crate::spv_sync::sync_spv_from_chain(&state).await {
                tracing::warn!("SPV header sync failed: {}", error);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn seeder_stop_releases_the_listener_and_manual_announce_port() {
        let state = AppState::new();
        let listen_addr = "127.0.0.1:0".parse().unwrap();
        let listener = vtorrent_torrent::seed::bind_seeder(listen_addr)
            .await
            .unwrap();
        let bound = listener.local_addr().unwrap();
        let registry = Arc::new(SeederRegistry::with_port_mapping(
            state.torrent_port_mapping.clone(),
        ));
        let config = SeederConfig {
            listen_addr,
            advertised_port: Some(443),
            max_connections: 1,
        };
        let seeder =
            TorrentSeeder::start(&state, listener, registry.clone(), config, true).unwrap();
        *state.torrent_seeder.write().await = Some(registry);
        tokio::time::timeout(Duration::from_secs(3), async {
            while !state.torrent_port_mapping.read().await.enabled {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let port = || {
            state
                .torrent_announce_port
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        assert_eq!(port(), 443);
        assert!(!state.torrent_port_mapping.read().await.mapped);
        seeder.stop(&state).await;
        let _rebound = vtorrent_torrent::seed::bind_seeder(bound).await.unwrap();
        assert!(state.torrent_seeder.read().await.is_none());
        assert_eq!(port(), 0);
        assert_eq!(*state.torrent_port_mapping.read().await, Default::default());
        assert!(state.torrent_tasks.is_empty());
    }

    #[tokio::test]
    async fn starts_both_swap_reconcilers() {
        let handles = spawn_swap_services(AppState::new());
        assert_eq!(
            handles.len(),
            2,
            "both the VTR and BTC swap reconcilers must run"
        );
        for handle in handles {
            handle.abort();
        }
    }
}
