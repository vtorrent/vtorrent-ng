mod controls;
#[cfg(feature = "discovery-lab")]
use crate::discovery::protocol;
#[cfg(not(feature = "discovery-lab"))]
#[path = "../../../discovery/protocol.rs"]
mod protocol;
mod transport;

use super::*;
use transport::Lab;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Ticket {
    txid: [u8; 32],
    hash: [u8; 20],
}

impl Ticket {
    fn verify(original: &[u8], listing: &Value) -> Option<Self> {
        let meta = Metainfo::from_bytes(original).ok()?;
        if meta.is_private
            || !meta.all_trackers().is_empty()
            || listing["info_hash"] != meta.info_hash_hex()
            || !listing["tracker"].is_null()
        {
            return None;
        }
        Some(Self {
            txid: hex::decode(listing["txid"].as_str()?)
                .ok()?
                .try_into()
                .ok()?,
            hash: meta.info_hash,
        })
    }

    async fn select(self, b: &AppState, selected: Option<&str>) -> Option<Self> {
        if !b.public_testnet
            || !b.is_wallet_unlocked().await
            || crate::handlers::wallet::require_vtr_holding(b, "Downloading a torrent")
                .await
                .is_err()
        {
            return None;
        }
        let id = selected?;
        (id == hex::encode(self.txid)
            && b.torrent_catalog.read().await.entries.iter().any(|entry| {
                entry.txid == id
                    && entry.info_hash == hex::encode(self.hash)
                    && entry.tracker.is_none()
            }))
        .then_some(self)
    }
}

struct Lease<'a> {
    publication: &'a CancellationToken,
    ticket: Ticket,
    seed: &'a AppState,
    port: u16,
    stop: &'a CancellationToken,
    listener: &'a tokio::task::JoinHandle<()>,
}

impl Lease<'_> {
    async fn live(&self, txid: [u8; 32]) -> bool {
        if self.ticket.txid != txid || !self.seed.public_testnet || self.port == 0 {
            return false;
        }
        let hash = self.ticket.hash;
        let Some(registry) = self.seed.torrent_seeder.read().await.clone() else {
            return false;
        };
        let Some(id) = registry.public_metadata_session(&hash).await else {
            return false;
        };
        let sessions = self.seed.torrent_sessions.read().await;
        sessions.get_session(&id).is_ok_and(|s| {
            s.can_seed()
                && s.metainfo.info_hash == hash
                && !s.metainfo.is_private
                && s.selected_bytes_total == s.metainfo.total_size
        }) && !self.publication.is_cancelled()
            && !self.stop.is_cancelled()
            && !self.listener.is_finished()
    }
}

#[tokio::test]
#[ignore = "scripts/test-torrent-discovery.sh --introduction"]
async fn three_nodes() {
    isolated(false).await;
}

#[tokio::test]
#[ignore = "scripts/test-torrent-discovery.sh --batches"]
async fn public_batches() {
    isolated(true).await;
}

async fn isolated(batches: bool) {
    assert!(std::fs::read_to_string("/proc/net/dev")
        .unwrap()
        .lines()
        .skip(2)
        .all(|line| line.trim_start().starts_with("lo:")));
    vtorrent_torrent::dht::set_dht_enabled(false);
    assert!(!vtorrent_torrent::tracker::private_targets_allowed());
    timeout(Duration::from_secs(270), async {
        for forward in [false, true, true] {
            journey_via_neighbor(forward, batches).await;
        }
    })
    .await
    .unwrap();
}

async fn journey_via_neighbor(forward: bool, batches: bool) {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut seed = client(source.path(), 11).await;
    let downloader = client(target.path(), 12).await;
    let (tx, mut submitted) = mpsc::channel(1);
    seed.tx_submit = Some(tx);
    append(&seed, &downloader, &seed, 150 * COIN, None).await;
    let data: Vec<_> = (0..SIZE).map(|i| (i % 241) as u8).collect();
    let listing = publish(&seed, "", &data).await;
    assert!(listing["tracker"].is_null());
    append(
        &seed,
        &downloader,
        &seed,
        COIN,
        Some(submitted.try_recv().unwrap()),
    )
    .await;
    let hash = listing["info_hash"].as_str().unwrap();
    let txid = listing["txid"].as_str().unwrap();
    let original = std::fs::read(source.path().join("original.torrent")).unwrap();
    if batches {
        append(&seed, &downloader, &seed, 150 * COIN, None).await;
        for last in seed.catalog_announce_cooldowns.lock().unwrap().values_mut() {
            *last -= Duration::from_secs(3600);
        }
        publish_named(&seed, "", &data, "second").await;
        append(
            &seed,
            &downloader,
            &seed,
            COIN,
            Some(submitted.try_recv().unwrap()),
        )
        .await;
        assert_eq!(downloader.torrent_catalog.read().await.entries.len(), 2);
    }
    let ticket = Ticket::verify(&original, &listing).unwrap();
    let mut mismatch = listing.clone();
    mismatch["info_hash"] = json!("00".repeat(20));
    assert!(Ticket::verify(&original, &mismatch).is_none());
    let magnet = format!("magnet:?xt=urn:btih:{hash}&dn=sample");
    access(&downloader, 0, &magnet).await;
    let listener = TcpListener::bind((IP, 0)).await.unwrap();
    let tcp = listener.local_addr().unwrap();
    let mut lab = Lab::new(source.path(), tcp).await;
    let (stop, task) = start_seed(&seed, listener).await;
    let publication = CancellationToken::new();
    let lease = Lease {
        publication: &publication,
        ticket,
        seed: &seed,
        port: tcp.port(),
        stop: &stop,
        listener: &task,
    };
    let cancel = CancellationToken::new();
    assert!(lease.live(ticket.txid).await);
    if batches && !forward {
        let revoked = CancellationToken::new();
        revoked.cancel();
        let withdrawn = Lease {
            publication: &revoked,
            ..lease
        };
        assert!(!withdrawn.live(ticket.txid).await);
        assert!(lease.live(ticket.txid).await);
    }
    assert!(lab
        .introduce(
            ticket.select(&downloader, Some(txid)).await,
            &lease,
            true,
            &cancel
        )
        .await
        .is_none());
    append(&seed, &downloader, &downloader, 100 * COIN, None).await;
    assert!(ticket.select(&downloader, None).await.is_none());
    assert!(ticket.select(&downloader, Some("unknown")).await.is_none());
    let admitted = if batches {
        lab.scheduled(&lease, &downloader, txid, forward).await
    } else {
        ticket.select(&downloader, Some(txid)).await
    };
    assert_eq!(admitted.is_some(), !batches || forward);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(lab
        .introduce(admitted, &lease, true, &cancelled)
        .await
        .is_none());
    assert_eq!(
        lab.counts(),
        if batches && forward {
            [2, 1, 0]
        } else {
            [0, 0, 0]
        }
    );
    let payload = target.path().join("data/sample");
    let sidecar = target.path().join(format!("torrents/{hash}.torrent"));
    assert!(!payload.exists() && !sidecar.exists());
    let attempt = lab.introduce(admitted, &lease, forward, &cancel).await;
    assert_eq!(
        lab.counts(),
        if forward {
            if batches {
                [4, 3, 2]
            } else {
                [2, 2, 2]
            }
        } else if batches {
            [0, 0, 0]
        } else {
            [1, 0, 0]
        }
    );
    assert_eq!(attempt.is_some(), forward);
    let registry = seed.torrent_seeder.read().await.clone().unwrap();
    assert_eq!(registry.accepts.load(Ordering::Relaxed), 0);
    let current = attempt.as_ref().map(|a| a.current.clone());
    let id = crate::handlers::torrent::INTRODUCTION
        .scope(std::cell::RefCell::new(attempt), async {
            let result = access(&downloader, 100 * COIN, &magnet).await;
            assert!(crate::handlers::torrent::INTRODUCTION.with(|slot| slot.borrow().is_none()));
            result
        })
        .await
        .unwrap();
    if !forward {
        tokio::time::sleep(Duration::from_secs(2)).await;
        crate::handlers::torrent::pause_torrent_session(&downloader, &id)
            .await
            .unwrap();
    }
    timeout(Duration::from_secs(70), async {
        while !downloader.torrent_tasks.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("engine did not exit");
    let sessions = downloader.torrent_sessions.read().await;
    let session = sessions.get_session(&id).unwrap();
    assert!(session.metainfo.all_trackers().is_empty());
    assert!(session.peers.is_empty());
    if let Some(current) = current {
        assert_eq!(session.state, SessionState::Seeding);
        assert!(registry.accepts.load(Ordering::Relaxed) >= 2);
        assert_eq!(
            Metainfo::from_bytes(&std::fs::read(sidecar).unwrap())
                .unwrap()
                .info_hash,
            ticket.hash
        );
        assert!(std::fs::read(payload).unwrap() == data);
        assert_eq!(
            downloader
                .torrent_seeder
                .read()
                .await
                .as_ref()
                .unwrap()
                .public_metadata_session(&ticket.hash)
                .await
                .as_deref(),
            Some(id.as_str())
        );
        assert!(current());
        let before = registry.accepts.load(Ordering::Relaxed);
        lab.check_rejections(&lease).await;
        assert_eq!(registry.accepts.load(Ordering::Relaxed), before);
        lab.disconnect().await;
        assert!(!current());
    } else {
        assert!(session.metainfo.pieces.is_empty());
        assert_eq!(session.bytes_downloaded, 0);
        assert!(session.incentive_accounts.is_empty());
        assert_eq!(registry.accepts.load(Ordering::Relaxed), 0);
        assert!(!payload.exists() && !sidecar.exists());
        if batches {
            drop(sessions);
            stop.cancel();
            task.await.unwrap();
            return;
        }
        lab.interrupted(ticket).await;
        let mut stopped = Lab::new(target.path(), tcp).await;
        let attempt = stopped
            .introduce(admitted, &lease, true, &cancel)
            .await
            .unwrap();
        stopped.downloader().shutdown();
        assert!(!(attempt.current)());
        assert!(lease.live(ticket.txid).await);
        let seed_id = registry
            .public_metadata_session(&ticket.hash)
            .await
            .unwrap();
        let meta = Metainfo::from_bytes(&original).unwrap();
        let dir = seed.download_dir.read().await.clone();
        registry
            .register(seed_id.clone(), meta.clone(), dir.clone(), None)
            .await;
        assert!(!lease.live(ticket.txid).await);
        assert!(lab
            .introduce(admitted, &lease, true, &cancel)
            .await
            .is_none());
        assert_eq!(lab.counts(), [3, 1, 0]);
        assert_eq!(registry.accepts.load(Ordering::Relaxed), 0);
        registry
            .register(
                seed_id,
                meta,
                dir,
                Some(
                    vtorrent_torrent::metainfo::info_dict_bytes(&original)
                        .unwrap()
                        .to_vec(),
                ),
            )
            .await;
    }
    drop(sessions);
    if !forward {
        Box::pin(controls::hostile_metadata(
            &seed,
            &downloader,
            tcp,
            &original,
            &target,
        ))
        .await;
        let attempt = lab
            .introduce(admitted, &lease, true, &cancel)
            .await
            .unwrap();
        controls::stale_payload(&downloader, &lab, attempt, &id, &registry, target.path()).await;
    }
    stop.cancel();
    assert!(!lease.live(ticket.txid).await);
    task.await.unwrap();
}
