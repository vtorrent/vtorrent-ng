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
use super::overlay::decode_overlay_message;

fn free_udp_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral UDP port");
    socket.local_addr().expect("local UDP address").port()
}

async fn start_overlay(
    dir: &Path,
    name: &str,
) -> (ChatOverlay, mpsc::Receiver<OverlayEvent>, SocketAddr) {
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
