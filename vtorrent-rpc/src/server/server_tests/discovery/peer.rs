use super::{append, client, publish_named, SIZE};
use crate::discovery::peer::{
    Enrollment, PeerAttachment, PeerBootstrap, PeerEntry, PeerIdentity, PeerRuntime, PeerTiming,
    Topology,
};
use crate::discovery::{execute, Action, Listing, Settings};
use crate::handlers::torrent_catalog::index_catalog_block;
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use vtorrent_node::{
    consensus::COIN,
    node::{
        discovery::{Inbox, Transport},
        Node, NodeConfig,
    },
};
use vtorrent_torrent::{
    metainfo::{MagnetLink, Metainfo},
    session::{SessionState, TorrentSession},
};

fn timing() -> PeerTiming {
    PeerTiming {
        round: Duration::from_millis(80),
        window: Duration::from_secs(2),
        recheck: Duration::from_millis(500),
        confirmed: Duration::from_secs(10),
    }
}

async fn states(root: &Path) -> [Arc<crate::state::AppState>; 3] {
    let seed = client(&root.join("seed"), 11).await;
    let neighbor = client(&root.join("neighbor"), 12).await;
    let mut receiver = client(&root.join("receiver"), 13).await;
    receiver.vtr_min_holding_age_secs = 0;
    let (tx, mut submitted) = mpsc::channel(1);
    let mut seed = seed;
    seed.tx_submit = Some(tx);
    let seed = Arc::new(seed);
    let neighbor = Arc::new(neighbor);
    let receiver = Arc::new(receiver);
    append(&seed, &receiver, &seed, 150 * COIN, None).await;
    let data: Vec<_> = (0..SIZE).map(|i| (i % 241) as u8).collect();
    publish_named(&seed, "", &data, "sample").await;
    append(
        &seed,
        &receiver,
        &seed,
        COIN,
        Some(submitted.try_recv().unwrap()),
    )
    .await;
    append(&seed, &receiver, &receiver, 100 * COIN, None).await;
    let tip = seed.chain.lock().await.best_height();
    for h in 1..=tip {
        let block = seed
            .chain
            .lock()
            .await
            .get_block_at_height_owned(h)
            .unwrap();
        neighbor
            .chain
            .lock()
            .await
            .add_block(block.clone())
            .unwrap();
        for state in [&seed, &neighbor] {
            index_catalog_block(
                state,
                h,
                &block.hash(),
                block.header.timestamp,
                &block.transactions,
            )
            .await;
        }
    }
    [seed, neighbor, receiver]
}

fn private_dir(path: &Path) {
    let _ = fs::remove_dir_all(path);
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

struct Mesh {
    nodes: Vec<Node>,
    transports: Vec<Transport>,
    states: [Arc<crate::state::AppState>; 3],
    attachments: Vec<PeerAttachment>,
    barriers: [PathBuf; 3],
    _dir: tempfile::TempDir,
}

impl Mesh {
    async fn start(states: [Arc<crate::state::AppState>; 3], timing: PeerTiming) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut nodes = Vec::new();
        let mut transports = Vec::new();
        let mut inboxes: Vec<Option<Inbox>> = Vec::new();
        let mut barriers: Vec<PathBuf> = Vec::new();
        for i in 0..3 {
            let mut node = Node::new(NodeConfig {
                testnet: true,
                isolated: true,
                bootstrap_enabled: false,
                use_dht: false,
                ..Default::default()
            })
            .unwrap();
            let (inbox, status) = node.enable_discovery();
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            node.start_discovery_loopback_for_test(
                socket,
                dir.path().join(format!("node-{i}.key")),
            )
            .await
            .unwrap();
            let transport: Transport = status.borrow().clone().unwrap();
            let barrier = dir.path().join(format!("barrier-{i}"));
            private_dir(&barrier);
            barriers.push(barrier);
            nodes.push(node);
            transports.push(transport);
            inboxes.push(Some(inbox));
        }
        let stop = CancellationToken::new();
        let mut starts = Vec::new();
        for i in 0..3 {
            let role_dir = dir.path().join(format!("role-{i}"));
            private_dir(&role_dir);
            let bootstrap = PeerBootstrap {
                identity_file: role_dir.join("identity.json"),
                enrollment_file: role_dir.join("enrollment.json"),
                barrier_dir: Some(barriers[i].clone()),
            };
            let state = states[i].clone();
            let transport = transports[i].clone();
            let inbox = inboxes[i].take().unwrap();
            let stop = stop.clone();
            let tcp = (i == 0).then_some(SocketAddr::from(([127, 0, 0, 1], 41001)));
            starts.push(tokio::spawn(async move {
                PeerRuntime::start_with_timing(
                    state, transport, inbox, bootstrap, tcp, stop, timing,
                )
                .await
            }));
        }
        let mut identities = Vec::new();
        for i in 0..3 {
            let path = dir.path().join(format!("role-{i}")).join("identity.json");
            let identity = timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(bytes) = fs::read(&path) {
                        if let Ok(identity) = serde_json::from_slice::<PeerIdentity>(&bytes) {
                            return identity;
                        }
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("identity file did not appear");
            identities.push(identity);
        }
        let ids: Vec<String> = identities.iter().map(|i| i.node_id.clone()).collect();
        let entry = |i: usize| PeerEntry {
            node_id: identities[i].node_id.clone(),
            udp_addr: identities[i].udp_addr,
            tcp_addr: identities[i].tcp_addr,
        };
        let enrollments = [
            Enrollment {
                peers: vec![entry(1), entry(2)],
                topology: Topology {
                    initial_links: vec![ids[1].clone()],
                    metadata_target: Some(ids[1].clone()),
                    metadata_source: None,
                    forward_from: None,
                    forward_to: None,
                    introduce_via: None,
                    introduce_from: Some(ids[1].clone()),
                    introduce_to: None,
                },
            },
            Enrollment {
                peers: vec![entry(0), entry(2)],
                topology: Topology {
                    initial_links: vec![],
                    metadata_target: None,
                    metadata_source: None,
                    forward_from: Some(ids[0].clone()),
                    forward_to: Some(ids[2].clone()),
                    introduce_via: None,
                    introduce_from: Some(ids[2].clone()),
                    introduce_to: Some(ids[0].clone()),
                },
            },
            Enrollment {
                peers: vec![entry(0), entry(1)],
                topology: Topology {
                    initial_links: vec![ids[1].clone()],
                    metadata_target: None,
                    metadata_source: Some(ids[1].clone()),
                    forward_from: None,
                    forward_to: None,
                    introduce_via: Some(ids[1].clone()),
                    introduce_from: None,
                    introduce_to: None,
                },
            },
        ];
        for (i, enrollment) in enrollments.into_iter().enumerate() {
            let path = dir.path().join(format!("role-{i}")).join("enrollment.json");
            write_private(&path, &serde_json::to_vec(&enrollment).unwrap());
        }
        let mut attachments = Vec::new();
        for handle in starts {
            attachments.push(
                timeout(Duration::from_secs(10), handle)
                    .await
                    .expect("runtime start timed out")
                    .unwrap()
                    .unwrap(),
            );
        }
        let mesh = Self {
            nodes,
            transports,
            states,
            attachments,
            barriers: [
                barriers[0].clone(),
                barriers[1].clone(),
                barriers[2].clone(),
            ],
            _dir: dir,
        };
        timeout(Duration::from_secs(5), async {
            loop {
                let pub_links = mesh.states[0]
                    .discovery
                    .peer_metrics()
                    .map(|m| m.links.len())
                    .unwrap_or(0);
                let mid_links = mesh.states[1]
                    .discovery
                    .peer_metrics()
                    .map(|m| m.links.len())
                    .unwrap_or(0);
                let rec_links = mesh.states[2]
                    .discovery
                    .peer_metrics()
                    .map(|m| m.links.len())
                    .unwrap_or(0);
                if pub_links == 1 && mid_links == 2 && rec_links == 1 {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("initial links did not connect");
        mesh
    }

    async fn barrier(&self, role: usize, point: &str) {
        timeout(Duration::from_secs(5), async {
            while !self.barriers[role]
                .join(format!("{point}.waiting"))
                .exists()
            {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("missing fixture barrier");
    }

    async fn close(mut self) {
        while let Some(attachment) = self.attachments.pop() {
            attachment.close().await;
        }
        for node in &mut self.nodes {
            node.stop_discovery_fixture().await;
        }
    }
}

async fn enable_roles(states: &[Arc<crate::state::AppState>; 3]) -> Listing {
    execute(
        &states[0],
        Action::Settings {
            settings: Settings {
                share: true,
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    let seeds = execute(&states[0], Action::Status).await.unwrap().seeds;
    let listing = seeds[0].listing.clone();
    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id: seeds[0].session_id.clone(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    execute(
        &states[1],
        Action::Settings {
            settings: Settings {
                help: true,
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    execute(
        &states[2],
        Action::Settings {
            settings: Settings {
                find: true,
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    listing
}

async fn wait_verified(states: &[Arc<crate::state::AppState>; 3], listing: &Listing) {
    timeout(Duration::from_secs(5), async {
        loop {
            if execute(&states[2], Action::Status)
                .await
                .unwrap()
                .verified
                .contains(listing)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("metadata did not verify");
}

async fn queued_receiver(state: &Arc<crate::state::AppState>, listing: &Listing) -> String {
    let magnet = format!("magnet:?xt=urn:btih:{}", listing.info_hash);
    let meta = Metainfo::from_magnet_link(&MagnetLink::parse(&magnet).unwrap());
    let address = state.wallet_change_address.read().await.clone().unwrap();
    let mut session = TorrentSession::new(meta, address);
    session.state = SessionState::Queued;
    let id = state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    state.discovery_sessions.running_for_test(&id);
    id
}

async fn reserve_lookup(
    state: &Arc<crate::state::AppState>,
    listing: &Listing,
) -> (
    String,
    Result<vtorrent_torrent::engine::DiscoveryPeer, String>,
) {
    let id = queued_receiver(state, listing).await;
    state.discovery.reserve(state, listing, &id).await.unwrap();
    let result = state.discovery.lookup(state, &id).await;
    (id, result)
}

#[tokio::test]
async fn introduction_uses_neighbor_one_hop_direct_udp_confirmation_and_recheck() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let (_id, peer) = reserve_lookup(&states[2], &listing).await;
    let peer = peer.unwrap();
    assert_eq!(peer.endpoint(), SocketAddr::from(([127, 0, 0, 1], 41001)));
    assert!(peer.allow_dial(peer.endpoint()));
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 1);
    assert!(
        states[0]
            .discovery
            .peer_metrics()
            .unwrap()
            .direct_link_observed
    );
    assert!(peer.check_eligible().await);
    assert_eq!(states[2].discovery.peer_metrics().unwrap().dial_checks, 1);
    assert_eq!(
        states[0].discovery.peer_metrics().unwrap().consent_denials,
        0
    );
    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id: execute(&states[0], Action::Status).await.unwrap().seeds[0]
                .session_id
                .clone(),
            enabled: false,
        },
    )
    .await
    .unwrap();
    assert!(!peer.check_eligible().await);
    assert_eq!(states[2].discovery.peer_metrics().unwrap().dial_checks, 2);
    assert!(states[0].discovery.peer_metrics().unwrap().consent_denials >= 1);
    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id: execute(&states[0], Action::Status).await.unwrap().seeds[0]
                .session_id
                .clone(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    assert!(!peer.check_eligible().await);
    assert_eq!(states[2].discovery.peer_metrics().unwrap().dial_checks, 3);
    mesh.close().await;
}

#[tokio::test]
async fn withdrawal_and_new_activation_deny_pending_confirm_and_recheck() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(1200);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let session_id = execute(&states[0], Action::Status).await.unwrap().seeds[0]
        .session_id
        .clone();
    write_private(&mesh.barriers[2].join("candidate.arm"), b"arm");
    let state = states[2].clone();
    let listing_task = listing.clone();
    let lookup = tokio::spawn(async move {
        let id = queued_receiver(&state, &listing_task).await;
        state
            .discovery
            .reserve(&state, &listing_task, &id)
            .await
            .unwrap();
        state.discovery.lookup(&state, &id).await.map(|_| id)
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[2].join("candidate.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("candidate barrier did not appear");
    for enabled in [false, true] {
        execute(
            &states[0],
            Action::Consent {
                listing: listing.clone(),
                session_id: session_id.clone(),
                enabled,
            },
        )
        .await
        .unwrap();
    }
    write_private(&mesh.barriers[2].join("candidate.release"), b"release");
    let result = timeout(Duration::from_secs(5), lookup)
        .await
        .expect("lookup hung")
        .unwrap();
    assert!(result.is_err());
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
    assert!(states[0].discovery.peer_metrics().unwrap().consent_denials >= 1);
    mesh.close().await;
}

#[tokio::test]
async fn neighbor_revalidates_catalog_before_forwarding_a_paused_request() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(900);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[1].join("forward.arm"), b"arm");
    let state = states[2].clone();
    let listing_task = listing.clone();
    let lookup = tokio::spawn(async move {
        let id = queued_receiver(&state, &listing_task).await;
        state
            .discovery
            .reserve(&state, &listing_task, &id)
            .await
            .unwrap();
        state.discovery.lookup(&state, &id).await.map(|_| id)
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[1].join("forward.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("forward barrier did not appear");
    states[1].torrent_catalog.write().await.entries.clear();
    write_private(&mesh.barriers[1].join("forward.release"), b"release");
    assert!(timeout(Duration::from_secs(5), lookup)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
    assert_eq!(
        states[0].discovery.peer_metrics().unwrap().consent_denials,
        0
    );
    mesh.close().await;
}

#[tokio::test]
async fn neighbor_revalidates_generation_and_catalog_before_candidate_reply() {
    for clear_catalog in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let states = states(root.path()).await;
        let mut timing = timing();
        timing.round = Duration::from_secs(60);
        let mesh = Mesh::start(states.clone(), timing).await;
        let listing = enable_roles(&states).await;
        wait_verified(&states, &listing).await;
        write_private(&mesh.barriers[0].join("dispatch.arm"), b"arm");
        let state = states[2].clone();
        let listing_task = listing.clone();
        let lookup = tokio::spawn(async move {
            let id = queued_receiver(&state, &listing_task).await;
            state
                .discovery
                .reserve(&state, &listing_task, &id)
                .await
                .unwrap();
            state.discovery.lookup(&state, &id).await.map(|_| id)
        });
        timeout(Duration::from_secs(5), async {
            loop {
                if mesh.barriers[0].join("dispatch.waiting").is_file() {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("publisher dispatch barrier did not appear");
        if clear_catalog {
            states[1].torrent_catalog.write().await.entries.clear();
        } else {
            states[1].discovery.invalidate();
        }
        write_private(&mesh.barriers[0].join("dispatch.release"), b"release");
        assert!(timeout(Duration::from_secs(5), lookup)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
        let receiver = states[2].discovery.peer_metrics().unwrap();
        assert_eq!(receiver.introduction_attempts, 1);
        assert_eq!(receiver.introductions, 0);
        assert_eq!(receiver.dial_checks, 0);
        mesh.close().await;
    }
}

#[tokio::test]
async fn remote_withdrawal_limit_lets_neighbor_forward_before_publisher_denial() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(400);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let session_id = execute(&states[0], Action::Status).await.unwrap().seeds[0]
        .session_id
        .clone();
    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id,
            enabled: false,
        },
    )
    .await
    .unwrap();
    let neighbor_sent = execute(&states[1], Action::Status).await.unwrap().sent;
    let (_id, peer) = reserve_lookup(&states[2], &listing).await;
    assert!(peer.is_err());
    let neighbor_after = execute(&states[1], Action::Status).await.unwrap().sent;
    assert!(neighbor_after > neighbor_sent);
    assert!(states[0].discovery.peer_metrics().unwrap().consent_denials >= 1);
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
    mesh.close().await;
}

#[tokio::test]
async fn cancel_and_deadline_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(250);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[2].join("candidate.arm"), b"arm");
    let id = queued_receiver(&states[2], &listing).await;
    states[2]
        .discovery
        .reserve(&states[2], &listing, &id)
        .await
        .unwrap();
    let cancel_state = states[2].clone();
    let cancel_id = id.clone();
    let lookup = tokio::spawn(async move {
        cancel_state
            .discovery
            .lookup(&cancel_state, &cancel_id)
            .await
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[2].join("candidate.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("candidate barrier did not appear");
    states[2].discovery.cancel(&id);
    assert!(timeout(Duration::from_secs(2), lookup)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    let id = queued_receiver(&states[2], &listing).await;
    states[2]
        .discovery
        .lookup(&states[2], &id)
        .await
        .err()
        .unwrap();
    execute(
        &states[1],
        Action::Settings {
            settings: Settings::default(),
        },
    )
    .await
    .unwrap();
    let started = tokio::time::Instant::now();
    let (_id, peer) = reserve_lookup(&states[2], &listing).await;
    assert!(peer.is_err());
    assert!(started.elapsed() >= Duration::from_millis(200));
    mesh.close().await;
}

#[tokio::test]
async fn prior_allow_cannot_authorize_a_later_dial_after_withdrawal() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let peer = reserve_lookup(&states[2], &listing).await.1.unwrap();
    assert!(peer.check_eligible().await);
    let [challenge, allow] = mesh.attachments[0].confirmed_frames();
    let (publisher, receiver) = (&mesh.transports[0], &mesh.transports[2]);
    let direct = publisher.link(receiver.id()).unwrap();
    let before = execute(&states[0], Action::Status).await.unwrap();
    receiver
        .send(receiver.link(publisher.id()).unwrap(), &challenge)
        .await
        .unwrap();
    execute(
        &states[0],
        Action::Consent {
            listing,
            session_id: before.seeds[0].session_id.clone(),
            enabled: false,
        },
    )
    .await
    .unwrap();
    let check = tokio::spawn(async move { peer.check_eligible().await });
    timeout(Duration::from_secs(2), async {
        while states[0].discovery.peer_metrics().unwrap().consent_denials == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    publisher.send(direct, &allow).await.unwrap();
    assert!(
        !check.await.unwrap(),
        "duplicate Allow authorized a different dial"
    );
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 1);
    assert!(execute(&states[0], Action::Status).await.unwrap().drops > before.drops);
    mesh.close().await;
}

#[tokio::test]
async fn requester_link_loss_during_forward_blocks_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.round = Duration::from_secs(60);
    timing.window = Duration::from_secs(1);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let relay_sent = execute(&states[1], Action::Status).await.unwrap().sent;
    write_private(&mesh.barriers[1].join("forward.arm"), b"arm");
    let receiver = states[2].clone();
    let task = tokio::spawn(async move { reserve_lookup(&receiver, &listing).await.1 });
    mesh.barrier(1, "forward").await;
    let relay = &mesh.transports[1];
    assert!(
        relay
            .disconnect(relay.link(mesh.transports[2].id()).unwrap())
            .await
    );
    write_private(&mesh.barriers[1].join("forward.release"), b"release");
    assert!(task.await.unwrap().is_err());
    assert_eq!(
        execute(&states[1], Action::Status).await.unwrap().sent,
        relay_sent
    );
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
    let receiver = states[2].discovery.peer_metrics().unwrap();
    assert_eq!(
        (
            receiver.dial_checks,
            receiver.introductions,
            receiver.introduction_attempts
        ),
        (0, 0, 1)
    );
    mesh.close().await;
}

#[tokio::test]
async fn losing_neighbor_after_candidate_cancels_pending_introduction() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[2].join("candidate.arm"), b"arm");
    let receiver = states[2].clone();
    let task = tokio::spawn(async move { reserve_lookup(&receiver, &listing).await.1 });
    mesh.barrier(2, "candidate").await;
    let rec = &mesh.transports[2];
    assert!(
        rec.disconnect(rec.link(mesh.transports[1].id()).unwrap())
            .await
    );
    write_private(&mesh.barriers[2].join("candidate.release"), b"release");
    assert!(task.await.unwrap().is_err());
    assert!(rec.link(mesh.transports[0].id()).is_none());
    assert_eq!(states[0].discovery.peer_metrics().unwrap().introductions, 0);
    mesh.close().await;
}

#[tokio::test]
async fn cancelling_a_waiting_lookup_removes_its_reply_slot() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[1].join("forward.arm"), b"arm");
    let id = queued_receiver(&states[2], &listing).await;
    let receiver = states[2].clone();
    receiver
        .discovery
        .reserve(&receiver, &listing, &id)
        .await
        .unwrap();
    let task = tokio::spawn({
        let id = id.clone();
        async move { receiver.discovery.lookup(&receiver, &id).await }
    });
    mesh.barrier(1, "forward").await;
    assert_eq!(mesh.attachments[2].reply_count(), 1);
    states[2].discovery.cancel(&id);
    assert!(task.await.unwrap().is_err());
    assert_eq!(mesh.attachments[2].reply_count(), 0);
    mesh.close().await;
}

#[tokio::test]
async fn cancellation_before_confirmation_closes_only_the_new_direct_link() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[2].join("candidate.arm"), b"arm");
    let receiver = states[2].clone();
    let id = queued_receiver(&receiver, &listing).await;
    receiver
        .discovery
        .reserve(&receiver, &listing, &id)
        .await
        .unwrap();
    let task = tokio::spawn({
        let id = id.clone();
        async move { receiver.discovery.lookup(&receiver, &id).await }
    });
    mesh.barrier(2, "candidate").await;
    let sessions = states[0].torrent_sessions.write().await;
    write_private(&mesh.barriers[2].join("candidate.release"), b"release");
    let rec = &mesh.transports[2];
    let publisher = mesh.transports[0].id();
    timeout(Duration::from_secs(2), async {
        while rec.link(publisher).is_none() || mesh.attachments[2].reply_count() == 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    states[2].discovery.cancel(&id);
    assert!(task.await.unwrap().is_err());
    drop(sessions);
    timeout(Duration::from_secs(1), async {
        while rec.link(publisher).is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("abandoned confirmation left the new link open");
    assert_eq!(mesh.attachments[2].reply_count(), 0);
    assert!(rec.link(mesh.transports[1].id()).is_some());
    mesh.close().await;
}

#[tokio::test]
async fn local_lock_contention_cannot_extend_lookup_or_dial_windows() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(400);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let receiver = &states[2];
    let peer = reserve_lookup(receiver, &listing).await.1.unwrap();
    let id = queued_receiver(receiver, &listing).await;
    receiver
        .discovery
        .reserve(receiver, &listing, &id)
        .await
        .unwrap();
    let lock = receiver.torrent_sessions.write().await;
    let (lookup, dial) = tokio::join!(
        timeout(
            Duration::from_secs(2),
            receiver.discovery.lookup(receiver, &id)
        ),
        timeout(Duration::from_secs(2), peer.check_eligible())
    );
    drop(lock);
    assert!(lookup.expect("lookup stuck on the session lock").is_err());
    assert!(!dial.expect("dial stuck on the session lock"));
    mesh.close().await;
}

#[tokio::test]
async fn expired_metadata_cannot_be_reassembled_from_replayed_frames() {
    use crate::discovery::{agent_publisher_records, batches::wire::frames};
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.round = Duration::from_secs(60);
    timing.window = Duration::from_millis(300);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let record = agent_publisher_records(&states[0], 65536, 1).await.unwrap()[0]
        .record
        .to_record()
        .unwrap();
    let partial = frames(12, &[record.clone(), record.clone()]);
    let first = &mesh.transports[0];
    let link = first.link(mesh.transports[1].id()).unwrap();
    let baseline = states[1].discovery.peer_metrics().unwrap();
    sleep(Duration::from_millis(500)).await;
    first.send(link, &partial[0]).await.unwrap();
    timeout(Duration::from_secs(3), async {
        while execute(&states[1], Action::Status)
            .await
            .unwrap()
            .last_failure
            != Some("metadata timeout")
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let drops = execute(&states[1], Action::Status).await.unwrap().drops;
    for packet in frames(12, &[record]) {
        first.send(link, &packet).await.unwrap();
    }
    timeout(Duration::from_secs(2), async {
        while states[1].discovery.peer_metrics().unwrap().round != 12
            && execute(&states[1], Action::Status).await.unwrap().drops == drops
        {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        states[1].discovery.peer_metrics().unwrap().round,
        baseline.round
    );
    mesh.close().await;
}

#[tokio::test]
async fn runtime_dispatch_charges_oversized_and_invalid_inbound_frames() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.round = Duration::from_secs(60);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let before = execute(&states[1], Action::Status).await.unwrap();
    let link = mesh.transports[1]
        .link(mesh.transports[0].id())
        .expect("publisher link");
    let from = hex::encode(mesh.transports[0].id());
    let mut received = before.received;
    let mut drops = before.drops;
    for (payload, metadata) in [
        ([b"LAB1".as_slice(), &[1; 509]].concat(), false),
        (b"LAB1x".to_vec(), false),
        ([b"BMT1".as_slice(), &[1; 1197]].concat(), true),
    ] {
        assert!(mesh.nodes[1].dispatch_discovery_loopback_for_test(&from, link, &payload));
        received += payload.len() as u64;
        drops += 1;
        let after = execute(&states[1], Action::Status).await.unwrap();
        assert_eq!(
            after.received,
            received,
            "rejected bytes must be charged ({metadata}, {})",
            payload.len()
        );
        assert_eq!(after.drops, drops);
        assert_eq!(after.last_failure, Some("rate limit"));
    }
    let links = states[1].discovery.peer_metrics().unwrap().links;
    assert!(links.contains(&from) && links.len() == 2);
    mesh.close().await;
}

#[tokio::test]
async fn pending_introduction_does_not_suppress_new_metadata() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    write_private(&mesh.barriers[1].join("forward.arm"), b"arm");
    let receiver = states[2].clone();
    let task = tokio::spawn(async move { reserve_lookup(&receiver, &listing).await.1 });
    mesh.barrier(1, "forward").await;
    let previous = states[1]
        .discovery
        .peer_metrics()
        .unwrap()
        .metadata_forwarded;
    timeout(Duration::from_secs(3), async {
        while states[1]
            .discovery
            .peer_metrics()
            .unwrap()
            .metadata_forwarded
            == previous
        {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("metadata blocked by an unrelated pending introduction");
    write_private(&mesh.barriers[1].join("forward.release"), b"release");
    assert!(task.await.unwrap().is_ok());
    mesh.close().await;
}

#[tokio::test]
async fn fixture_barriers_pause_without_bypassing_checks() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.window = Duration::from_millis(1200);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    wait_verified(&states, &listing).await;
    let session_id = execute(&states[0], Action::Status).await.unwrap().seeds[0]
        .session_id
        .clone();
    write_private(&mesh.barriers[2].join("confirmed.arm"), b"arm");
    let (_id, peer) = reserve_lookup(&states[2], &listing).await;
    let peer = peer.unwrap();
    let check = tokio::spawn(async move { peer.check_eligible().await });
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[2].join("confirmed.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("confirmed barrier did not appear");
    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id: session_id.clone(),
            enabled: false,
        },
    )
    .await
    .unwrap();
    write_private(&mesh.barriers[2].join("confirmed.release"), b"release");
    assert!(!timeout(Duration::from_secs(5), check)
        .await
        .unwrap()
        .unwrap());
    assert_eq!(states[2].discovery.peer_metrics().unwrap().dial_checks, 1);
    assert!(states[0].discovery.peer_metrics().unwrap().consent_denials >= 1);

    execute(
        &states[0],
        Action::Consent {
            listing: listing.clone(),
            session_id,
            enabled: true,
        },
    )
    .await
    .unwrap();
    let (_id, peer) = reserve_lookup(&states[2], &listing).await;
    let peer = peer.unwrap();
    assert!(peer.check_eligible().await);
    write_private(&mesh.barriers[2].join("fallback.arm"), b"arm");
    let check = tokio::spawn(async move { peer.check_eligible().await });
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[2].join("fallback.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fallback barrier did not appear");
    for enabled in [false, true] {
        execute(
            &states[0],
            Action::Consent {
                listing: listing.clone(),
                session_id: execute(&states[0], Action::Status).await.unwrap().seeds[0]
                    .session_id
                    .clone(),
                enabled,
            },
        )
        .await
        .unwrap();
    }
    write_private(&mesh.barriers[2].join("fallback.release"), b"release");
    assert!(!timeout(Duration::from_secs(5), check)
        .await
        .unwrap()
        .unwrap());
    assert_eq!(states[2].discovery.peer_metrics().unwrap().dial_checks, 3);
    mesh.close().await;
}

#[tokio::test]
async fn metadata_round_reaches_receiver_through_one_hop_without_coordinator() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let listing = enable_roles(&states).await;
    timeout(Duration::from_secs(5), async {
        loop {
            let status = execute(&states[2], Action::Status).await.unwrap();
            let publisher = states[0].discovery.peer_metrics().unwrap();
            let neighbor = states[1].discovery.peer_metrics().unwrap();
            let receiver = states[2].discovery.peer_metrics().unwrap();
            if status.verified.contains(&listing)
                && publisher.metadata_sent > 0
                && neighbor.metadata_received > 0
                && neighbor.metadata_forwarded > 0
                && receiver.metadata_received > 0
                && publisher.round_done
            {
                let pub_status = execute(&states[0], Action::Status).await.unwrap();
                let mid_status = execute(&states[1], Action::Status).await.unwrap();
                assert!(pub_status.sent > 0);
                assert!(mid_status.received > 0 && mid_status.sent > 0);
                assert!(status.received > 0);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("metadata round did not reach receiver");
    mesh.close().await;
}

#[tokio::test]
async fn neighbor_forwards_only_current_round_and_revalidates_catalog() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.round = Duration::from_millis(500);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    timeout(Duration::from_secs(5), async {
        loop {
            if execute(&states[2], Action::Status)
                .await
                .unwrap()
                .verified
                .contains(&listing)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let baseline_forwarded = states[1]
        .discovery
        .peer_metrics()
        .unwrap()
        .metadata_forwarded;
    let baseline_round = states[0].discovery.peer_metrics().unwrap().round;
    sleep(Duration::from_millis(30)).await;
    assert_eq!(
        states[1]
            .discovery
            .peer_metrics()
            .unwrap()
            .metadata_forwarded,
        baseline_forwarded
    );
    states[1].torrent_catalog.write().await.entries.clear();
    states[2].discovery.invalidate();
    timeout(Duration::from_secs(5), async {
        loop {
            let publisher = states[0].discovery.peer_metrics().unwrap();
            let neighbor = states[1].discovery.peer_metrics().unwrap();
            if publisher.round > baseline_round
                && publisher.round_done
                && neighbor.metadata_received > 0
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(100)).await;
    assert!(!execute(&states[2], Action::Status)
        .await
        .unwrap()
        .verified
        .contains(&listing));
    assert_eq!(
        states[1]
            .discovery
            .peer_metrics()
            .unwrap()
            .metadata_forwarded,
        baseline_forwarded
    );
    mesh.close().await;
}

#[tokio::test]
async fn metadata_opt_out_and_generation_change_cancel_send_and_clear_cache() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mut timing = timing();
    timing.round = Duration::from_millis(500);
    let mesh = Mesh::start(states.clone(), timing).await;
    let listing = enable_roles(&states).await;
    timeout(Duration::from_secs(5), async {
        loop {
            if execute(&states[2], Action::Status)
                .await
                .unwrap()
                .verified
                .contains(&listing)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    execute(
        &states[2],
        Action::Settings {
            settings: Settings::default(),
        },
    )
    .await
    .unwrap();
    assert!(execute(&states[2], Action::Status)
        .await
        .unwrap()
        .verified
        .is_empty());
    let sent_before = states[0].discovery.peer_metrics().unwrap().metadata_sent;
    write_private(&mesh.barriers[0].join("withdraw-round.arm"), b"arm");
    timeout(Duration::from_secs(5), async {
        loop {
            if mesh.barriers[0].join("withdraw-round.waiting").is_file() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    execute(
        &states[0],
        Action::Settings {
            settings: Settings::default(),
        },
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let metrics = states[0].discovery.peer_metrics().unwrap();
            if metrics.round_cancelled && metrics.round_done {
                assert_eq!(metrics.metadata_sent, sent_before);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    mesh.close().await;
}

#[tokio::test]
async fn peer_status_metrics_report_links_round_state_and_bounded_queues() {
    let root = tempfile::tempdir().unwrap();
    let states = states(root.path()).await;
    let mesh = Mesh::start(states.clone(), timing()).await;
    let publisher = states[0].discovery.peer_metrics().unwrap();
    let neighbor = states[1].discovery.peer_metrics().unwrap();
    let receiver = states[2].discovery.peer_metrics().unwrap();
    assert_eq!(publisher.links.len(), 1);
    assert_eq!(neighbor.links.len(), 2);
    assert_eq!(receiver.links.len(), 1);
    assert_eq!(publisher.pending_introductions, 0);
    assert_eq!(publisher.confirmed_introductions, 0);
    assert!(!publisher.round_done);
    mesh.close().await;
    assert!(states[0].discovery.peer_metrics().is_none());
    assert!(!execute(&states[0], Action::Status).await.unwrap().available);
}
