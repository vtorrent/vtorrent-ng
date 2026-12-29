use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use tokio::sync::mpsc;
use vtorrent_chat::{
    ChatDatagram, ChatEngine, ChatIdentity, ChatNetwork, ChatRoute, ChatSecrets, ChatStore,
    MagnetCard, ThreadFilter, ThreadRef,
};
use vtorrent_overlay::{OverlayConfig, OverlayEvent};

use super::chat::{encode_chat_netmessage, ChatOverlay};
use super::overlay::{decode_overlay_message, overlay_peer_addr};
use super::{Node, NodeConfig, OverlayIngress};

/// Serialize the reserve-then-bind window across parallel tests so two tests
/// cannot receive the same ephemeral port before either overlay binds it.
static OVERLAY_PORT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn free_udp_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral UDP port");
    socket.local_addr().expect("local UDP address").port()
}

async fn start_overlay(
    dir: &Path,
    name: &str,
) -> (ChatOverlay, mpsc::Receiver<OverlayEvent>, SocketAddr) {
    let _port_guard = OVERLAY_PORT_LOCK.lock().await;
    let port = free_udp_port();
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let config = OverlayConfig {
        listen_port: port,
        advertised_addr: Some(addr),
        key_file: Some(dir.join(format!("{name}.overlay.key"))),
        ..OverlayConfig::default()
    };
    let (overlay, events) = super::Overlay::start(config).await.expect("overlay starts");
    let chat = crate::node::chat::ChatOverlay::new(overlay);
    (chat, events, addr)
}

async fn overlay_node(dir: &Path) -> Node {
    node_with_chat(dir).await.0
}

async fn node_with_chat(dir: &Path) -> (Node, mpsc::Receiver<super::OverlayChatDatagram>) {
    let _port_guard = OVERLAY_PORT_LOCK.lock().await;
    let port = free_udp_port();
    let mut node = Node::new(NodeConfig {
        regtest: true,
        listen_addr: "127.0.0.1:0".into(),
        data_dir: dir.into(),
        use_overlay: true,
        use_dht: false,
        bootstrap_enabled: false,
        overlay_port: port,
        overlay_advertised_addr: Some(([127, 0, 0, 1], port).into()),
        ..NodeConfig::default()
    })
    .unwrap();
    let (ingress, _) = node.enable_chat();
    node.start_overlay().await;
    assert_eq!(node.overlay.as_ref().unwrap().local_addr.port(), port);
    (node, ingress)
}

#[tokio::test]
async fn chat_nodes_bind_their_advertised_addresses() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let (a, b) = tokio::join!(overlay_node(da.path()), overlay_node(db.path()));
    let a = a.overlay.as_ref().unwrap();
    let b = b.overlay.as_ref().unwrap();
    assert_ne!(a.local_addr, b.local_addr);
    for overlay in [a, b] {
        assert_eq!(overlay.external_addr, Some(overlay.local_addr));
        assert!(overlay.local_addr.ip().is_loopback());
        assert_ne!(overlay.local_addr.port(), 0);
    }
}

#[tokio::test]
#[should_panic(expected = "invalid key file length")]
async fn chat_fixture_reports_invalid_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("overlay.key"), []).unwrap();
    overlay_node(dir.path()).await;
}

fn negotiated(node: &Node, addr: SocketAddr) -> bool {
    node.overlay_peers
        .get(&addr)
        .is_some_and(|p| p.version_deadline.is_none())
}

async fn exchange_versions(node: &mut Node, peer: &str) {
    let addr = overlay_peer_addr(peer).unwrap();
    let mut registered = false;
    loop {
        let event = node.overlay_rx.recv().await.unwrap();
        let connected =
            matches!(&event, OverlayIngress::PeerConnected { node_id,.. } if node_id == peer);
        if let OverlayIngress::Message { msg, .. } = &event {
            if msg.command_str() == "version" {
                assert!(registered, "version arrived before peer registration");
            }
        }
        node.handle_overlay_ingress(event).await.unwrap();
        if connected {
            registered = true;
            assert!(!negotiated(node, addr));
            assert!(!node.peer_versions.contains_key(&addr));
        }
        if registered && negotiated(node, addr) {
            assert_eq!(node.overlay_peers[&addr].node_id, peer);
            assert_eq!(node.peer_manager.peer_count(), 1);
            assert_eq!(
                node.peer_versions[&addr],
                vtorrent_p2p::message::PROTOCOL_VERSION
            );
            return;
        }
    }
}

#[tokio::test]
async fn header_sync_keeps_the_shared_chat_route() {
    use vtorrent_p2p::message::{decode_v2, HeadersMsg, PROTOCOL_VERSION};
    use vtorrent_p2p::peer::PeerCommand;

    async fn receive(a: &mut Node, b: &mut Node, command: &str) -> super::NetMessage {
        loop {
            tokio::select! {
                event = a.overlay_rx.recv() => {
                    assert!(!matches!(event.unwrap(), OverlayIngress::PeerDisconnected { .. }), "sender disconnected before {command}");
                }
                event = b.overlay_rx.recv() => {
                    if let OverlayIngress::Message { msg, .. } = event.unwrap() {
                        if msg.command_str() == command { return msg; }
                    }
                }
            }
        }
    }
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let (mut b, mut chat_rx) = node_with_chat(db.path()).await;
    let from = ChatOverlay::new(a.overlay.clone().unwrap());
    let to = ChatOverlay::new(b.overlay.clone().unwrap());
    let addr = overlay_peer_addr(to.node_id()).unwrap();
    {
        let mut chain = a.chain.lock().await;
        let mut prev = chain.best_hash().unwrap();
        let mut modifier = chain.get_header(&prev).unwrap().stake_modifier;
        chain.begin_trusted_replay();
        for height in 1..=500 {
            let block = super::handler::tests::coinbase_block(prev, modifier, height);
            prev = block.hash();
            modifier = block.header.stake_modifier;
            chain.add_block(block).unwrap();
            assert_eq!(chain.block_hash_at_height(height), Some(prev));
        }
        assert!(chain.finish_trusted_replay());
        assert_eq!(chain.best_height(), 500);
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        from.connect(to.node_id(), to.endpoint().unwrap())
            .await
            .unwrap();
        tokio::join!(
            exchange_versions(&mut a, to.node_id()),
            exchange_versions(&mut b, from.node_id())
        );
        let request = receive(&mut b, &mut a, "getheaders").await;
        let other = ([127, 0, 0, 1], 22527).into();
        let (tx, mut commands) = mpsc::channel(1);
        a.peer_manager
            .register_virtual_peer(other, "non-overlay".into(), tx)
            .unwrap();
        super::handler::handle_getheaders(&mut a, other, &request, PROTOCOL_VERSION)
            .await
            .unwrap();
        let Some(PeerCommand::Send(full)) = commands.recv().await else {
            panic!("no response");
        };
        assert_eq!(
            decode_v2::<HeadersMsg>(&full.payload)
                .unwrap()
                .headers
                .len(),
            500
        );
        assert!(full.payload.len() > 65_507);
        a.handle_message(addr, request).await.unwrap();
        let reply = receive(&mut a, &mut b, "headers").await;
        let headers = decode_v2::<HeadersMsg>(&reply.payload).unwrap();
        assert_eq!(headers.headers.len(), 8);
        assert!(reply.payload.len() + 16 + 53 <= 1200);
        let first: crate::block::BlockHeader =
            bincode::deserialize(&headers.headers[0].header).unwrap();
        assert_eq!(
            first.prev_block_hash,
            b.chain.lock().await.best_hash().unwrap()
        );
        a.peer_manager
            .send_to(addr, super::NetMessage::new("block", vec![0; 70_000]))
            .await;
        a.peer_manager
            .send_to(addr, super::NetMessage::new("ping", vec![1; 8]))
            .await;
        receive(&mut a, &mut b, "ping").await;
        from.send(to.node_id(), &encode_chat_netmessage(b"chat after sync"))
            .await
            .unwrap();
        let received = chat_rx.recv().await.unwrap();
        assert_eq!(received.from_node_id, from.node_id());
        assert_eq!(received.payload, b"chat after sync");
    })
    .await
    .expect("header response, next command and chat use one connection");
}

#[tokio::test]
async fn refreshed_peer_requires_one_fresh_version() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let mut b = overlay_node(db.path()).await;
    let (tx, mut events) = crate::events::channel(64);
    a.set_event_sender(tx);
    let from = ChatOverlay::new(a.overlay.clone().unwrap());
    let to = ChatOverlay::new(b.overlay.clone().unwrap());
    let addr = overlay_peer_addr(to.node_id()).unwrap();
    let mut changes = vec![];
    for round in 0..3 {
        if round == 2 {
            a.send_keepalive_pings().await;
            a.send_keepalive_pings().await;
            assert_eq!(a.peer_manager.peer_count(), 0);
        }
        from.connect(to.node_id(), to.endpoint().unwrap())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = a.overlay_rx.recv().await.unwrap();
                let new = matches!(&event, OverlayIngress::PeerConnected { .. });
                a.handle_overlay_ingress(event).await.unwrap();
                if new {
                    break;
                }
            }
            assert_eq!(
                a.peer_manager.peer_count(),
                0,
                "counted before fresh version"
            );
            assert!(a.overlay_peers.contains_key(&addr));
            assert!(!negotiated(&a, addr));
            tokio::join!(exchange_versions(&mut b, from.node_id()), async {
                while !negotiated(&a, addr) {
                    let event = a.overlay_rx.recv().await.unwrap();
                    a.handle_overlay_ingress(event).await.unwrap();
                }
            });
        })
        .await
        .expect("fresh versions after reconnect");
        assert_eq!(a.peer_manager.peer_count(), 1);
    }
    a.disconnect_overlay_peer(addr).await;
    assert_eq!(a.peer_manager.peer_count(), 0);
    while let Ok(event) = events.try_recv() {
        match &*event {
            crate::events::NodeEvent::PeerConnected { .. } => changes.push(1),
            crate::events::NodeEvent::PeerDisconnected { .. } => changes.push(-1),
            _ => (),
        }
    }
    assert_eq!(changes, [1, -1, 1, -1, 1, -1]);
}

#[tokio::test]
async fn replacement_lost_before_ingress_withdraws_the_announced_peer() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let mut b = overlay_node(db.path()).await;
    let overlay = a.overlay.clone().unwrap();
    let from = ChatOverlay::new(overlay.clone());
    let to = ChatOverlay::new(b.overlay.clone().unwrap());
    let peer = to.node_id();
    tokio::time::timeout(Duration::from_secs(6),async {
        from.connect(peer,to.endpoint().unwrap()).await.unwrap();
        tokio::join!(exchange_versions(&mut a,peer),exchange_versions(&mut b,from.node_id()));
        from.connect(peer,to.endpoint().unwrap()).await.unwrap();
        let next=overlay.current_connection(peer).unwrap();
        assert!(overlay.disconnect_if_current(peer,next).await);
        loop {
            let event=a.overlay_rx.recv().await.unwrap();
            let loss=matches!(&event,OverlayIngress::PeerDisconnected{connection,..} if *connection==next);
            a.handle_overlay_ingress(event).await.unwrap();
            if loss {break;}
        }
        assert_eq!(a.peer_manager.peer_count(),0);
    }).await.unwrap();
}

#[tokio::test]
async fn incomplete_version_expires_without_retiring_a_replacement() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let b = overlay_node(db.path()).await;
    let (tx, mut events) = crate::events::channel(32);
    a.set_event_sender(tx);
    let overlay = a.overlay.clone().unwrap();
    let from = ChatOverlay::new(overlay.clone());
    let to = ChatOverlay::new(b.overlay.clone().unwrap());
    let peer = to.node_id();
    let addr = overlay_peer_addr(peer).unwrap();
    for replaced in [true, false] {
        from.connect(peer, to.endpoint().unwrap()).await.unwrap();
        loop {
            let ingress = a.overlay_rx.recv().await.unwrap();
            a.handle_overlay_ingress(ingress).await.unwrap();
            if a.overlay_peers.contains_key(&addr) {
                break;
            }
        }
        let deadline = a.overlay_peers[&addr].version_deadline.unwrap();
        let old = a.overlay_peers[&addr].connection;
        a.expire_overlay_handshakes(deadline - Duration::from_millis(1))
            .await;
        assert!(a.overlay_peers.contains_key(&addr));
        assert_eq!(a.peer_manager.peer_count(), 0);
        if replaced {
            from.connect(peer, to.endpoint().unwrap()).await.unwrap();
        }
        a.expire_overlay_handshakes(deadline).await;
        assert!(!a.overlay_peers.contains_key(&addr));
        assert_eq!(from.is_connected(peer).await, replaced);
        assert!(!overlay.disconnect_if_current(peer, old).await);
        assert!(overlay.send_on(peer, old, b"stale").await.is_err());
        if replaced {
            let ingress = a.overlay_rx.recv().await.unwrap();
            a.handle_overlay_ingress(ingress).await.unwrap();
            let version = vtorrent_p2p::message::VersionMsg::new(0, "127.0.0.1:0");
            a.handle_overlay_ingress(OverlayIngress::Message {
                node_id: peer.into(),
                connection: old,
                msg: super::NetMessage::new("version", serde_json::to_vec(&version).unwrap()),
            })
            .await
            .unwrap();
            a.handle_overlay_ingress(OverlayIngress::PeerDisconnected {
                node_id: peer.into(),
                connection: old,
            })
            .await
            .unwrap();
            assert!(a.overlay_peers.contains_key(&addr) && !negotiated(&a, addr));
            a.disconnect_overlay_peer(addr).await;
        }
    }
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn immediate_responder_version_follows_registration() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let mut b = overlay_node(db.path()).await;
    let from = ChatOverlay::new(a.overlay.clone().unwrap());
    let to = ChatOverlay::new(b.overlay.clone().unwrap());
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, (), ()) = tokio::join!(
            from.connect(to.node_id(), to.endpoint().unwrap()),
            exchange_versions(&mut a, to.node_id()),
            exchange_versions(&mut b, from.node_id()),
        );
        result.unwrap();
    })
    .await
    .expect("both peers complete the version exchange");
}

#[tokio::test]
async fn overlay_reconnect_requires_a_fresh_version_and_preserves_peer_limits() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut a = overlay_node(da.path()).await;
    let from = ChatOverlay::new(a.overlay.clone().unwrap());
    for attempt in 0..2 {
        let mut b = overlay_node(db.path()).await;
        let to = ChatOverlay::new(b.overlay.clone().unwrap());
        let peer = to.node_id();
        let addr = overlay_peer_addr(peer).unwrap();
        let previous = a.overlay_peers.get(&addr).map(|p| p.node_id.clone());
        from.connect(peer, to.endpoint().unwrap()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                exchange_versions(&mut a, peer),
                exchange_versions(&mut b, from.node_id())
            );
        })
        .await
        .expect("both peers complete the version exchange");
        if attempt == 1 {
            assert_eq!(previous.as_deref(), Some(peer));
            assert!(!a.peer_ping_nonces.contains_key(&addr));
            assert!(!a.peer_fee_filters.contains_key(&addr));
            assert_eq!(a.peer_data_msg_counts[&addr], (5, 100));
        }
        a.peer_ping_nonces.insert(addr, 42);
        a.peer_fee_filters.insert(addr, 1000);
        a.peer_data_msg_counts.insert(addr, (5, 100));
        let mut collision = hex::decode(peer).unwrap();
        collision[31] ^= 1;
        let node_id = hex::encode(collision);
        assert_eq!(overlay_peer_addr(&node_id).unwrap(), addr);
        assert!(a
            .handle_overlay_ingress(OverlayIngress::PeerConnected {
                node_id,
                connection: vtorrent_overlay::ConnectionId::fresh()
            })
            .await
            .is_err());
        assert_eq!(a.overlay_peers[&addr].node_id, peer);
        assert!(negotiated(&a, addr));
        assert_eq!(a.peer_manager.peer_count(), 1);
        if attempt == 1 {
            let local = from.node_id().to_owned();
            let local_addr = overlay_peer_addr(&local).unwrap();
            let connection = b.overlay_peers[&local_addr].connection;
            let mut incompatible = vtorrent_p2p::message::VersionMsg::new(0, "127.0.0.1:0");
            incompatible.version -= 1;
            b.handle_overlay_ingress(OverlayIngress::Message {
                node_id: local,
                connection,
                msg: super::NetMessage::new("version", serde_json::to_vec(&incompatible).unwrap()),
            })
            .await
            .unwrap();
            assert!(!negotiated(&b, local_addr));
            assert_eq!(b.peer_manager.peer_count(), 0);
            a.peer_manager.ban_peer(addr, "test ban".into()).await;
            a.handle_overlay_ingress(OverlayIngress::PeerConnected {
                node_id: peer.into(),
                connection: a.overlay_peers[&addr].connection,
            })
            .await
            .unwrap();
            assert!(
                !negotiated(&a, addr),
                "a banned reconnect retained the old handshake"
            );
            assert!(!a.overlay_peers.contains_key(&addr));
            assert_eq!(a.peer_manager.peer_count(), 0);
        }
    }
}

fn chat_engine(chat: &ChatOverlay, dir: &Path, seed: u8, now: u64) -> ChatEngine {
    let network = ChatNetwork::Testnet;
    let secrets = ChatSecrets::from_parts(
        [seed; 16],
        [seed.wrapping_add(1); 32],
        [seed.wrapping_add(2); 32],
        [seed.wrapping_add(3); 32],
        now,
    );
    let identity = ChatIdentity::from_secrets(&secrets).expect("chat identity");
    let store = ChatStore::new(dir, network, &secrets).expect("chat store");
    let overlay_node_id: [u8; 32] = hex::decode(chat.node_id())
        .expect("overlay node id hex")
        .try_into()
        .expect("32-byte overlay node id");
    let route = ChatRoute {
        overlay_node_id,
        endpoint: chat.endpoint(),
    };
    ChatEngine::new(identity, store, route)
}

async fn recv_chat_frame(events: &mut mpsc::Receiver<OverlayEvent>) -> (String, Vec<u8>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("overlay event timeout")
            .expect("overlay event channel open");
        if let OverlayEvent::DataReceived {
            from_node_id,
            payload,
            ..
        } = event
        {
            let message = decode_overlay_message(&payload).expect("NetMessage envelope");
            assert_eq!(message.command, *b"chat\0\0\0\0\0\0\0\0");
            return (from_node_id, message.payload);
        }
    }
}

async fn exchange(
    sender: &ChatOverlay,
    receiver_events: &mut mpsc::Receiver<OverlayEvent>,
    receiver_engine: &mut ChatEngine,
    datagrams: Vec<ChatDatagram>,
    now: u64,
) -> Vec<ChatDatagram> {
    let mut replies = Vec::new();
    for datagram in datagrams {
        let wrapped = encode_chat_netmessage(&datagram.payload);
        sender
            .send(&datagram.to_node_id, &wrapped)
            .await
            .expect("overlay send");
        let (from_node_id, frame) = recv_chat_frame(receiver_events).await;
        let output = receiver_engine
            .handle_datagram(&from_node_id, &frame, now)
            .expect("chat engine handles frame");
        replies.extend(output.datagrams);
    }
    replies
}

#[tokio::test]
async fn request_accept_and_message_cross_a_real_overlay() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir_a = dir.path().join("a");
    let dir_b = dir.path().join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let (chat_a, mut events_a, _addr_a) = start_overlay(dir.path(), "a").await;
    let (chat_b, mut events_b, _addr_b) = start_overlay(dir.path(), "b").await;
    let b_id = chat_b.node_id().to_string();
    let b_addr = chat_b.endpoint().expect("advertised endpoint");
    chat_a
        .connect(&b_id, b_addr)
        .await
        .expect("overlay connect");

    let now = 1_700_000_000u64;
    let mut engine_a = chat_engine(&chat_a, &dir_a, 0x11, now);
    let mut engine_b = chat_engine(&chat_b, &dir_b, 0x55, now);
    let (profile_a, _) = engine_a.enable(now).expect("enable A");
    let (profile_b, _) = engine_b.enable(now).expect("enable B");
    let a_signing = profile_a.signing_key.clone();
    let b_signing = profile_b.signing_key.clone();
    let b_qr = profile_b.qr.clone().expect("B invitation QR");

    engine_a
        .import_contact(&b_qr, Some("B"), false, now)
        .expect("A imports B");
    let request = engine_a.request_contact(&b_signing, now).expect("request");
    let handshake_reply = exchange(&chat_a, &mut events_b, &mut engine_b, request, now).await;
    let _ = exchange(&chat_b, &mut events_a, &mut engine_a, handshake_reply, now).await;

    let accept = engine_b.accept_contact(&a_signing, now).expect("accept");
    let _ = exchange(&chat_b, &mut events_a, &mut engine_a, accept, now).await;

    let (message, frames) = engine_a
        .queue_message(&b_signing, "hello through the overlay", now + 1)
        .expect("queue message");
    assert_eq!(message.body, "hello through the overlay");
    let acks = exchange(&chat_a, &mut events_b, &mut engine_b, frames, now + 1).await;
    let _ = exchange(&chat_b, &mut events_a, &mut engine_a, acks, now + 1).await;

    let received = engine_b
        .list_messages(&a_signing, 10, None, ThreadFilter::All)
        .expect("B history");
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].body, "hello through the overlay");
    assert_eq!(received[0].message_id, message.message_id);

    let info_hash = "ab".repeat(20);
    let magnet = format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO");
    let expected_magnet = magnet.clone();
    let share = engine_a
        .queue_structured_message(
            &b_signing,
            "magnet for you",
            Some(ThreadRef::Torrent {
                info_hash: info_hash.clone(),
                name: Some("Linux ISO".into()),
            }),
            Some(MagnetCard {
                info_hash: info_hash.clone(),
                name: "Linux ISO".into(),
                total_size: Some(1234),
                magnet,
            }),
            now + 2,
        )
        .expect("queue structured message");
    let acks = exchange(&chat_a, &mut events_b, &mut engine_b, share.1, now + 2).await;
    let _ = exchange(&chat_b, &mut events_a, &mut engine_a, acks, now + 2).await;

    let received = engine_b
        .list_messages(
            &a_signing,
            10,
            None,
            ThreadFilter::Thread {
                thread: ThreadRef::Torrent {
                    info_hash: info_hash.clone(),
                    name: Some("different label".into()),
                },
            },
        )
        .expect("B structured history");
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].body, "magnet for you");
    match received[0].thread.as_ref().expect("torrent thread") {
        ThreadRef::Torrent {
            info_hash: got,
            name,
        } => {
            assert_eq!(got, &info_hash);
            assert_eq!(name.as_deref(), Some("Linux ISO"));
        }
        other => panic!("unexpected thread: {other:?}"),
    }
    let card = received[0].magnet.as_ref().expect("magnet card");
    assert_eq!(card.info_hash, info_hash);
    assert_eq!(card.name, "Linux ISO");
    assert_eq!(card.total_size, Some(1234));
    assert_eq!(card.magnet, expected_magnet);

    let sent = engine_a
        .list_messages(&b_signing, 10, None, ThreadFilter::All)
        .expect("A history");
    assert_eq!(sent.len(), 2);
    assert!(sent
        .iter()
        .all(|message| message.state == vtorrent_chat::DeliveryState::Delivered));

    let blocked = engine_b.block(&a_signing, now + 2).expect("block A");
    assert!(blocked.contacts.is_empty());
    assert_eq!(blocked.blocks.len(), 1);
    assert_eq!(
        engine_b
            .list_messages(&a_signing, 10, None, ThreadFilter::All)
            .expect("local history survives blocking")
            .len(),
        2
    );
}

#[tokio::test]
async fn send_chat_relay_wrapper_maps_outcome_and_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (chat, _events, _addr) = start_overlay(dir.path(), "relay-wrapper").await;
    let target = "22".repeat(32);

    assert!(!chat
        .send_chat_relay(&target, b"frame")
        .await
        .expect("unavailable relay target is not an error"));

    let secret = b"super-secret-payload";
    let error = chat
        .send_chat_relay("bad-target", secret)
        .await
        .expect_err("invalid target rejected")
        .to_string();
    assert!(
        !error.contains("super-secret-payload"),
        "relay errors must not include chat payload bytes"
    );

    assert!(chat
        .send_chat_relay(chat.node_id(), b"frame")
        .await
        .is_err());
    assert!(chat.send_chat_relay(&target, &[]).await.is_err());
    assert!(chat
        .send_chat_relay(
            &target,
            &vec![0u8; vtorrent_overlay::MAX_CHAT_RELAY_FRAME + 1]
        )
        .await
        .is_err());
}
