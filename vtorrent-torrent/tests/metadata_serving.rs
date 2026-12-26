//! BEP-9 serving: a seeder advertises `ut_metadata` and answers a request with
//! the exact raw info dict it registered.

use std::sync::Arc;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use vtorrent_torrent::engine::PeerConnection;
use vtorrent_torrent::limits::TorrentRateLimiter;
use vtorrent_torrent::metadata::{build_request, parse_data};
use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
use vtorrent_torrent::peer_wire::PeerMessage;
use vtorrent_torrent::seed::{bind_seeder, run_seeder, SeederConfig, SeederRegistry, SeederState};
use vtorrent_torrent::session::{SessionManager, TorrentSession};

const PIECE_LEN: usize = 16 * 1024;
const WALLET: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";

fn raw_info(name: &str, data: &[u8]) -> Vec<u8> {
    let pieces: Vec<u8> = data
        .chunks(PIECE_LEN)
        .flat_map(|chunk| Sha1::digest(chunk).to_vec())
        .collect();
    let mut out = Vec::new();
    out.push(b'd');
    out.extend_from_slice(b"6:lengthi");
    out.extend_from_slice(data.len().to_string().as_bytes());
    out.push(b'e');
    out.extend_from_slice(b"4:name");
    out.extend_from_slice(name.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"12:piece lengthi");
    out.extend_from_slice(PIECE_LEN.to_string().as_bytes());
    out.push(b'e');
    out.extend_from_slice(b"6:pieces");
    out.extend_from_slice(pieces.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(&pieces);
    out.push(b'e');
    out
}

fn metainfo(raw: &[u8], name: &str, data: &[u8]) -> Metainfo {
    let info_hash: [u8; 20] = Sha1::digest(raw).into();
    let pieces: Vec<[u8; 20]> = data
        .chunks(PIECE_LEN)
        .map(|chunk| Sha1::digest(chunk).into())
        .collect();
    Metainfo {
        info_hash,
        name: name.into(),
        total_size: data.len() as u64,
        piece_length: PIECE_LEN as u64,
        piece_count: pieces.len() as u32,
        pieces,
        announce: None,
        announce_list: Vec::new(),
        files: vec![TorrentFile {
            path: vec![name.into()],
            length: data.len() as u64,
            md5sum: None,
        }],
        created_at: None,
        comment: None,
        single_file: false,
        is_private: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeder_serves_the_exact_registered_info_dict() {
    // Loopback peers are rejected by the production policy unless explicitly
    // allowed for a test/local deployment.
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);
    let directory = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
    let name = "metadata-serving";
    let raw = raw_info(name, &data);
    let metainfo = metainfo(&raw, name, &data);

    let listener = bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let seeder_addr = listener.local_addr().unwrap();
    let registry = Arc::new(SeederRegistry::new());
    let sessions = Arc::new(RwLock::new(SessionManager::new()));
    let mut session = TorrentSession::new(metainfo.clone(), WALLET.into());
    session.id = "metadata-seeder".into();
    sessions.write().await.add_session(session);
    registry
        .register(
            "metadata-seeder".into(),
            metainfo.clone(),
            directory.path().to_path_buf(),
            Some(raw.clone()),
        )
        .await;
    let cancel = CancellationToken::new();
    let seeder = tokio::spawn(run_seeder(
        listener,
        SeederConfig {
            listen_addr: seeder_addr,
            advertised_port: None,
            max_connections: 8,
        },
        SeederState {
            registry,
            sessions,
            limits: Arc::new(TorrentRateLimiter::new(0, 0)),
            seed_ratio_target: Arc::new(RwLock::new(0.0)),
            wallet_wif: Arc::new(RwLock::new(None)),
            wallet_key_resolver: None,
            our_peer_id: [0xAB; 20],
            receipt_throttle: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            cancel: cancel.clone(),
        },
    ));

    let mut conn = tokio::time::timeout(
        Duration::from_secs(5),
        PeerConnection::connect(seeder_addr, metainfo.info_hash, [0x11; 20]),
    )
    .await
    .unwrap()
    .unwrap();

    // The seeder sends its bitfield, unchoke, and combined extension handshake.
    assert!(matches!(
        conn.recv().await.unwrap(),
        PeerMessage::Bitfield { .. }
    ));
    assert_eq!(conn.recv().await.unwrap(), PeerMessage::Unchoke);
    let PeerMessage::Extended { id: 0, payload } = conn.recv().await.unwrap() else {
        panic!("expected extension handshake");
    };
    let value: serde_bencode::value::Value = serde_bencode::from_bytes(&payload).unwrap();
    let serde_bencode::value::Value::Dict(dict) = value else {
        panic!("handshake is not a dict");
    };
    let serde_bencode::value::Value::Dict(m) = dict.get(b"m".as_slice()).unwrap() else {
        panic!("missing m");
    };
    let serde_bencode::value::Value::Int(metadata_id) = m.get(b"ut_metadata".as_slice()).unwrap()
    else {
        panic!("missing ut_metadata");
    };
    assert_eq!(
        dict.get(b"metadata_size".as_slice()),
        Some(&serde_bencode::value::Value::Int(raw.len() as i64))
    );

    conn.send(&PeerMessage::Extended {
        id: *metadata_id as u8,
        payload: build_request(0),
    })
    .await
    .unwrap();
    let PeerMessage::Extended { id, payload } = conn.recv().await.unwrap() else {
        panic!("expected metadata data message");
    };
    assert_eq!(id, *metadata_id as u8);
    let (piece, total_size, bytes) = parse_data(&payload).unwrap();
    assert_eq!(piece, 0);
    assert_eq!(total_size, raw.len() as u64);
    assert_eq!(bytes, raw);

    cancel.cancel();
    seeder.await.unwrap().unwrap();
}
