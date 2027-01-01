use super::*;
use crate::discovery::{execute, Action, Fixture, Settings};

#[tokio::test]
#[ignore = "scripts/test-torrent-discovery.sh --hosts"]
async fn integrated() {
    journey(false).await;
}

#[tokio::test]
#[ignore = "scripts/test-torrent-discovery.sh --fallback"]
async fn fallback() {
    journey(true).await;
}

async fn renewed_consent_cannot_revalidate_an_old_round(seed: &Arc<AppState>) {
    use crate::discovery::{
        agent_publisher_consent_for, agent_publisher_consents_active, agent_publisher_records,
    };

    let records = agent_publisher_records(seed, 65536, 1).await.unwrap();
    assert_eq!(records.len(), 2);
    let old = &records[0];
    let other = &records[1];
    let live = |entry: &crate::discovery::agent::RecordEntry| {
        agent_publisher_consents_active(seed, std::slice::from_ref(&entry.consent)).unwrap()
    };
    let row = execute(seed, Action::Status)
        .await
        .unwrap()
        .seeds
        .into_iter()
        .find(|row| row.session_id == old.consent.session_id)
        .unwrap();
    assert!(live(old) && live(other));
    let initial = agent_publisher_consent_for(seed, old.consent.key.clone())
        .await
        .unwrap();
    assert_eq!(initial, old.consent);
    let registry = seed.torrent_seeder.write().await;
    let lookup = agent_publisher_consent_for(seed, old.consent.key.clone());
    tokio::pin!(lookup);
    tokio::select! {
        biased;
        _ = &mut lookup => panic!("lookup skipped the live seed check"),
        _ = tokio::task::yield_now() => {}
    }
    drop(registry);
    for enabled in [false, true] {
        execute(
            seed,
            Action::Consent {
                session_id: row.session_id.clone(),
                listing: row.listing.clone(),
                enabled,
            },
        )
        .await
        .unwrap();
        assert!(live(other));
        assert!(!live(old), "a withdrawn approval became active again");
    }
    assert!(
        lookup.await.is_err(),
        "pending seed check acquired the replacement approval"
    );
    let renewed = agent_publisher_consent_for(seed, old.consent.key.clone())
        .await
        .unwrap();
    assert_ne!(initial, renewed);
    assert!(agent_publisher_consents_active(seed, &[renewed]).unwrap());
}

async fn withdraw_during_forward<T>(
    seed: &Arc<AppState>,
    down: &Arc<AppState>,
    middle: &Arc<AppState>,
    contention: T,
) {
    let chain = middle.chain.lock().await;
    drop(contention);
    let pending = loop {
        let status = execute(down, Action::Status).await.unwrap();
        if status.sent > 0 {
            break status
                .sessions
                .into_iter()
                .find(|s| s.status == "Finding a seed")
                .unwrap();
        }
        tokio::task::yield_now().await;
    };
    let row = execute(seed, Action::Status)
        .await
        .unwrap()
        .seeds
        .into_iter()
        .find(|s| s.listing.info_hash == pending.info_hash)
        .unwrap();
    for enabled in [false, true] {
        execute(
            seed,
            Action::Consent {
                session_id: row.session_id.clone(),
                listing: row.listing.clone(),
                enabled,
            },
        )
        .await
        .unwrap();
    }
    drop(chain);
    loop {
        let sessions = down.torrent_sessions.read().await;
        let session = sessions.get_session(&pending.session_id).unwrap();
        if session.state != SessionState::Queued {
            assert_eq!(
                session.state,
                SessionState::Paused,
                "pending lookup used the new approval"
            );
            assert_eq!(session.bytes_downloaded, 0);
            break;
        }
        drop(sessions);
        tokio::task::yield_now().await;
    }
    execute(
        down,
        Action::Retry {
            session_id: pending.session_id,
            listing: row.listing,
        },
    )
    .await
    .unwrap();
}

async fn journey(fallback: bool) {
    vtorrent_torrent::dht::set_dht_enabled(false);
    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut seed = client(dir.path(), 11).await;
    let mut down = client(target.path(), 12).await;
    down.rpc_api_key = Some("test-key".into());
    if fallback {
        down.max_active_downloads = 1;
    }
    let down = Arc::new(down);
    let middle = Arc::new(testnet_state());
    let (tx, mut rx) = mpsc::channel(1);
    seed.tx_submit = Some(tx);
    let seed = Arc::new(seed);
    let data: Vec<_> = (0..SIZE).map(|i| (i % 241) as u8).collect();
    for name in ["sample", "second"] {
        append(&seed, &down, &seed, 150 * COIN, None).await;
        for last in seed.catalog_announce_cooldowns.lock().unwrap().values_mut() {
            *last -= Duration::from_secs(3600);
        }
        publish_named(&seed, "", &data, name).await;
        append(&seed, &down, &seed, COIN, Some(rx.try_recv().unwrap())).await;
    }
    append(&seed, &down, &down, 100 * COIN, None).await;
    let tip = seed.chain.lock().await.best_height();
    for h in 1..=tip {
        let b = seed
            .chain
            .lock()
            .await
            .get_block_at_height_owned(h)
            .unwrap();
        middle.chain.lock().await.add_block(b.clone()).unwrap();
        for s in [&seed, &middle] {
            index_catalog_block(s, h, &b.hash(), b.header.timestamp, &b.transactions).await;
        }
    }
    let listener = TcpListener::bind((IP, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    if fallback {
        down.torrent_announce_port
            .store(if port == 22630 { 22631 } else { 22630 }, Ordering::Relaxed);
    }
    let lab = Fixture::start(
        dir.path(),
        [seed.clone(), middle.clone(), down.clone()],
        listener,
    )
    .await
    .unwrap();
    for (i, s) in [&seed, &middle, &down].into_iter().enumerate() {
        let st = execute(
            s,
            Action::Settings {
                settings: Settings {
                    find: i == 2,
                    help: i == 1,
                    share: i == 0,
                    kib: 8,
                },
            },
        )
        .await
        .unwrap();
        assert!(st.available && st.verified.is_empty());
    }
    let seeds = execute(&seed, Action::Status).await.unwrap().seeds;
    assert_eq!(seeds.len(), 2);
    assert!(execute(
        &down,
        Action::Add {
            listing: seeds[0].listing.clone(),
            wallet_address: String::new(),
            download_dir: None
        }
    )
    .await
    .is_err());
    assert!(down
        .torrent_sessions
        .read()
        .await
        .list_sessions()
        .is_empty());
    for row in seeds {
        assert!(!row.enabled);
        execute(
            &seed,
            Action::Consent {
                listing: row.listing,
                session_id: row.session_id,
                enabled: true,
            },
        )
        .await
        .unwrap();
    }
    renewed_consent_cannot_revalidate_an_old_round(&seed).await;
    lab.round().await.unwrap();
    let st = execute(&down, Action::Status).await.unwrap();
    assert_eq!(st.verified.len(), 2);
    assert_eq!(st.sent, 0);
    if fallback {
        execute(
            &middle,
            Action::Settings {
                settings: Settings::default(),
            },
        )
        .await
        .unwrap();
    }
    let contention = lab.hold_transport().await;
    let retry = st.verified[0].clone();
    for listing in st.verified {
        let (code, result) = super::super::post_json_from(
            build_router((*down).clone()),
            "/api/v1/torrent/discovery",
            json!({"action":"add","listing":listing,"walletAddress":""}),
            &[("x-api-key", "test-key")],
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{result}");
    }
    if !fallback {
        let waiting = timeout(Duration::from_secs(10), async {
            loop {
                let status = execute(&down, Action::Status).await.unwrap();
                if status.sessions.len() == 2
                    && status
                        .sessions
                        .iter()
                        .all(|s| !down.discovery.pending(&s.session_id))
                {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(waiting.sent, 0);
        for session in &waiting.sessions {
            assert_eq!(session.status, "queued");
        }
        let id = &waiting
            .sessions
            .iter()
            .find(|s| s.info_hash == retry.info_hash)
            .unwrap()
            .session_id;
        timeout(
            Duration::from_secs(5),
            crate::handlers::torrent::pause_torrent_session(&down, id),
        )
        .await
        .unwrap()
        .unwrap();
        let paused = execute(&down, Action::Status).await.unwrap();
        assert_eq!(paused.sent, 0);
        assert!(paused
            .sessions
            .iter()
            .any(|s| s.session_id == *id && s.status == "paused"));
        let retried = execute(
            &down,
            Action::Retry {
                listing: retry,
                session_id: id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(retried.sessions.len(), 2);
        assert_eq!(retried.sent, 0);
        timeout(
            Duration::from_secs(4),
            withdraw_during_forward(&seed, &down, &middle, contention),
        )
        .await
        .unwrap();
    } else {
        drop(contention);
    }
    let mut tracker = if fallback {
        Some(tracker(port).await)
    } else {
        None
    };
    if let Some(t) = &tracker {
        timeout(Duration::from_secs(10), async {
            while down
                .torrent_sessions
                .read()
                .await
                .count_by_state(SessionState::Paused)
                != 2
            {
                crate::handlers::torrent::pump_torrent_queue(&down).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let status = execute(&down, Action::Status).await.unwrap();
        assert_eq!(status.sent, 0);
        assert_eq!(status.sessions.len(), 2);
        for s in status.sessions {
            execute(
                &down,
                Action::Tracker {
                    session_id: s.session_id,
                    tracker: t.url.clone(),
                },
            )
            .await
            .unwrap();
        }
    }
    timeout(
        Duration::from_secs(if fallback { 150 } else { 90 }),
        async {
            loop {
                crate::handlers::torrent::pump_torrent_queue(&down).await;
                for s in down.torrent_sessions.read().await.list_sessions() {
                    assert_ne!(s.state, SessionState::Paused, "{:?}", s.error);
                }
                if down
                    .torrent_sessions
                    .read()
                    .await
                    .count_by_state(SessionState::Seeding)
                    == 2
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        },
    )
    .await
    .unwrap();
    for name in ["sample", "second"] {
        assert!(std::fs::read(target.path().join("data").join(name)).unwrap() == data);
    }
    if let Some(t) = &mut tracker {
        assert_eq!(t.requests.try_recv().unwrap(), port);
        t.server.abort();
    }
    let status = execute(&down, Action::Status).await.unwrap();
    assert_eq!(status.sent == 0, fallback);
    assert_eq!(down.torrent_sessions.read().await.list_sessions().len(), 2);
    down.torrent_catalog.write().await.entries.clear();
    crate::handlers::torrent_catalog::reconcile_discovery_catalog(&down).await;
    assert_eq!(down.torrent_catalog.read().await.entries.len(), 2);
    assert!(execute(&down, Action::Status)
        .await
        .unwrap()
        .verified
        .is_empty());
    let mut limited = (*down).clone();
    limited.catalog_catchup_blocks = 0;
    crate::handlers::torrent_catalog::reconcile_discovery_catalog(&limited).await;
    assert!(!execute(&down, Action::Status).await.unwrap().available);
    crate::handlers::torrent_catalog::reconcile_discovery_catalog(&down).await;
    assert!(execute(&down, Action::Status).await.unwrap().available);
    lab.shutdown().await;
    assert!(!execute(&down, Action::Status).await.unwrap().available);
}
