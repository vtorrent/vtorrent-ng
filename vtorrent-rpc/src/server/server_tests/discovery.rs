use super::{build_router, get, post_json, testnet_state, AppState, StatusCode, CATALOG_ANNOUNCE};
use crate::chat_host::RpcChatHost;
use crate::handlers::torrent_catalog::index_catalog_block;
use crate::incentive::{ledger::IncentiveLedger, worker};
use axum::{extract::RawQuery, Router};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::sync::atomic::{AtomicU16, Ordering};
use std::{net::Ipv4Addr, path::Path, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;
use vtorrent_chat_runtime::{ChatAccessState, ChatHost};
use vtorrent_node::{block::Transaction, consensus::COIN};
use vtorrent_torrent::{
    engine_disk::{adopt_existing_torrent, resume_file_path},
    metainfo::Metainfo,
    seed::{run_seeder, SeederConfig, SeederRegistry, SeederState},
    session::{SessionState, TorrentSession},
};

#[cfg(feature = "discovery-lab")]
mod hosts;
mod introduction;
#[cfg(feature = "discovery-lab")]
mod peer;

const IP: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);
const PIECE: usize = 16384;
const SIZE: usize = 32 * PIECE;
// 512 KiB at 50,000,000 base units per GiB, rounded down.
const CHARGE: u64 = 24_414;
const ADD: &str = "/api/v1/torrent/add";

async fn client(dir: &Path, key: u8) -> AppState {
    let mut state = testnet_state();
    state.vtr_min_holding_sats = 100 * COIN;
    state.vtr_min_holding_age_secs = 3600;
    state.chat_data_dir = Some(dir.to_owned());
    state.chat_network = Some(vtorrent_chat::ChatNetwork::Testnet);
    state.torrent_state_path = Some(dir.join("torrents.json"));
    state.torrent_catalog_path = Some(dir.join("catalog.json"));
    *state.download_dir.write().await = dir.join("data");
    *state.torrent_seeder.write().await = Some(Arc::new(SeederRegistry::new()));
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([key; 32], true)
        .unwrap()
        .to_wif(198);
    for (route, body) in [
        (
            "import",
            json!({"wif":wif,"passphrase":"catalog-test-pass"}),
        ),
        (
            "unlock",
            json!({"passphrase":"catalog-test-pass","timeout_secs":300}),
        ),
    ] {
        let (status, _) = post_json(app.clone(), &format!("/api/v1/wallet/{route}"), body).await;
        assert_eq!(status, StatusCode::OK);
    }
    state
}

async fn append(
    a: &AppState,
    b: &AppState,
    payee: &AppState,
    amount: u64,
    tx: Option<Transaction>,
) {
    let address = payee.wallet_change_address.read().await.clone().unwrap();
    let script = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
    let mut chain = a.chain.lock().await;
    let height = chain.best_height() + 1;
    let prev = chain.best_hash().unwrap();
    let modifier = chain.get_header(&prev).unwrap().stake_modifier;
    let mut block = crate::handlers::wallet::holding_tests::coinbase_block(
        prev, modifier, height, script, amount,
    );
    block.transactions.extend(tx);
    block.header.merkle_root = block.compute_merkle_root();
    chain.add_block(block.clone()).unwrap();
    drop(chain);
    b.chain.lock().await.add_block(block.clone()).unwrap();
    index_catalog_block(
        b,
        height,
        &block.hash(),
        block.header.timestamp,
        &block.transactions,
    )
    .await;
}

async fn publish(a: &AppState, tracker: &str, data: &[u8]) -> Value {
    publish_named(a, tracker, data, "sample").await
}

async fn publish_named(a: &AppState, tracker: &str, data: &[u8], name: &str) -> Value {
    let dir = a.download_dir.read().await.clone();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), data).unwrap();
    let mut info = format!(
        "d6:lengthi{SIZE}e4:name{}:{name}12:piece lengthi{PIECE}e6:pieces{}:",
        name.len(),
        20 * SIZE / PIECE
    )
    .into_bytes();
    for chunk in data.chunks(PIECE) {
        info.extend_from_slice(&Sha1::digest(chunk));
    }
    info.push(b'e');
    let mut bytes = if tracker.is_empty() {
        b"d4:info".to_vec()
    } else {
        format!("d8:announce{}:{tracker}4:info", tracker.len()).into_bytes()
    };
    bytes.extend_from_slice(&info);
    bytes.push(b'e');
    if tracker.is_empty() {
        std::fs::write(
            dir.with_file_name(if name == "sample" {
                "original.torrent"
            } else {
                "second.torrent"
            }),
            &bytes,
        )
        .unwrap();
    }
    let meta = Metainfo::from_bytes(&bytes).unwrap();
    adopt_existing_torrent(&meta, &dir).await.unwrap();
    let address = a.wallet_change_address.read().await.clone().unwrap();
    let mut seed = TorrentSession::new(meta.clone(), address);
    seed.state = SessionState::Seeding;
    seed.selected_bytes_done = SIZE as u64;
    seed.bytes_downloaded = SIZE as u64;
    let id = a.torrent_sessions.write().await.add_session(seed).unwrap();
    a.torrent_seeder
        .read()
        .await
        .as_ref()
        .unwrap()
        .register(id.clone(), meta.clone(), dir, Some(info))
        .await;
    let router = build_router(a.clone());
    let (status, sessions) = get(router.clone(), "/api/v1/torrent/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let preview = sessions
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["catalog_preview"])
        .find(|p| p["name"] == name)
        .unwrap();
    let (status, response) = post_json(router, CATALOG_ANNOUNCE, json!({
        "name":preview["name"],"info_hash":meta.info_hash_hex(),"total_size":SIZE,
        "passphrase":"catalog-test-pass","selection":{"sessionId":id,"tracker":preview["tracker"]}
    })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["tracker"], preview["tracker"]);
    assert_eq!(response["relayed"], true);
    response
}

async fn access(b: &AppState, balance: u64, magnet: &str) -> Option<String> {
    let status = RpcChatHost::new(b)
        .status(vtorrent_core::time::now_secs())
        .await
        .unwrap();
    assert_eq!(status.balance_sats, balance);
    let (code, result) = post_json(
        build_router(b.clone()),
        ADD,
        json!({
            "source":magnet, "source_type":"magnet", "wallet_address":""
        }),
    )
    .await;
    if balance < 100 * COIN {
        assert_eq!(status.state, ChatAccessState::Ineligible);
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(result.to_string().contains("requires holding"));
        assert!(b.torrent_sessions.read().await.list_sessions().is_empty());
        assert!(b.torrent_sources.read().await.is_empty());
        None
    } else {
        assert_eq!(status.state, ChatAccessState::Disabled);
        assert!(!status.restore_required);
        assert_eq!(code, StatusCode::OK);
        Some(result["session_id"].as_str().unwrap().to_owned())
    }
}

async fn start_seed(
    a: &AppState,
    listener: TcpListener,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let config = SeederConfig {
        listen_addr: listener.local_addr().unwrap(),
        advertised_port: None,
        max_connections: 8,
    };
    let cancel = CancellationToken::new();
    let state = SeederState {
        registry: a.torrent_seeder.read().await.clone().unwrap(),
        sessions: a.torrent_sessions.clone(),
        limits: a.torrent_limits.clone(),
        seed_ratio_target: a.seed_ratio_target.clone(),
        wallet_wif: a.wallet_wif.clone(),
        wallet_key_resolver: None,
        our_peer_id: [0xAC; 20],
        receipt_throttle: Default::default(),
        cancel: cancel.clone(),
    };
    (
        cancel,
        tokio::spawn(async move { run_seeder(listener, config, state).await.unwrap() }),
    )
}

async fn await_settlement_cycle(b: &AppState) {
    // Each tick checks confirmations before draining retries. Two drains for
    // an unrelated hash bracket a full cycle without retrying the test debt.
    timeout(Duration::from_secs(25), async {
        for _ in 0..2 {
            b.incentive_retry_requests.lock().unwrap().push([0; 20]);
            while !b.incentive_retry_requests.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    })
    .await
    .expect("settlement worker stopped processing requests");
}

async fn settle(a: &AppState, b: &AppState, id: &str, payments: &mut mpsc::Receiver<Transaction>) {
    let tx = timeout(Duration::from_secs(20), payments.recv())
        .await
        .expect("worker did not submit payment")
        .unwrap();
    let recipient = a.wallet_change_address.read().await.clone().unwrap();
    let script = vtorrent_wallet::tx_builder::output_script_for_address(&recipient).unwrap();
    let amounts: Vec<_> = tx
        .outputs
        .iter()
        .filter(|o| o.script_pubkey == script)
        .map(|o| o.value)
        .collect();
    assert_eq!(amounts, [CHARGE]);
    let txid = tx.txid();
    for confirmations in 1..=6 {
        let (block, _) = vtorrent_node::testnet::build_testnet_block(
            &mut *b.chain.lock().await,
            &mut *b.mempool.lock().await,
            &[0x51],
            1,
        )
        .unwrap();
        assert_eq!(
            block
                .transactions
                .iter()
                .filter(|t| t.txid() == txid)
                .count(),
            usize::from(confirmations == 1)
        );
        a.chain.lock().await.add_block(block).unwrap();
        if confirmations == 5 {
            await_settlement_cycle(b).await;
            let sessions = b.torrent_sessions.read().await;
            let account = &sessions.get_session(id).unwrap().incentive_accounts[&recipient];
            assert_eq!(account.pending_payment.unwrap().txid, txid);
            assert_eq!(account.total_paid_satoshis, 0);
        }
    }
    timeout(Duration::from_secs(15), async {
        loop {
            {
                let sessions = b.torrent_sessions.read().await;
                let account = &sessions.get_session(id).unwrap().incentive_accounts[&recipient];
                if account.last_confirmed_payment == Some(txid) {
                    assert_eq!(account.total_paid_satoshis, CHARGE);
                    assert_eq!(account.unpaid_satoshis, 0);
                    assert!(account.pending_payment.is_none());
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("payment was not confirmed");
    assert!(a.chain.lock().await.get_transaction_owned(&txid).is_some());
}

struct Tracker {
    url: String,
    available: Arc<AtomicU16>,
    requests: mpsc::UnboundedReceiver<u16>,
    server: tokio::task::JoinHandle<()>,
}

async fn tracker(seed_port: u16) -> Tracker {
    let listener = TcpListener::bind((IP, 0)).await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    let available = Arc::new(AtomicU16::new(seed_port));
    let port = available.clone();
    let (events, requests) = mpsc::unbounded_channel();
    let route = axum::routing::get(move |RawQuery(query): RawQuery| {
        let query = query.unwrap_or_default();
        let peer = port.load(Ordering::SeqCst);
        let port_field = format!("port={seed_port}");
        let seeding = query.split('&').any(|p| p == port_field);
        if !seeding {
            events.send(peer).unwrap();
        }
        async move {
            if peer == 0 {
                return (StatusCode::SERVICE_UNAVAILABLE, Vec::new());
            }
            let mut body = b"d8:intervali60e5:peers6:".to_vec();
            body.extend(IP.octets());
            body.extend(peer.to_be_bytes());
            body.push(b'e');
            (StatusCode::OK, body)
        }
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/announce", route))
            .await
            .unwrap()
    });
    Tracker {
        url,
        available,
        requests,
        server,
    }
}

async fn journey(omit: bool) {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut a = client(source.path(), 9).await;
    let mut b = client(target.path(), 10).await;
    let (pay, mut payments) = mpsc::channel(4);
    b.tx_submit = Some(pay);
    let (tx, mut submitted) = mpsc::channel(1);
    a.tx_submit = Some(tx);
    append(&a, &b, &a, 150 * COIN, None).await;
    let listener = TcpListener::bind((IP, 0)).await.unwrap();
    let seed_port = listener.local_addr().unwrap().port();
    b.torrent_announce_port.store(
        if seed_port == 22630 { 22631 } else { 22630 },
        Ordering::Relaxed,
    );
    let Tracker {
        url,
        available,
        mut requests,
        server,
    } = tracker(seed_port).await;
    let data: Vec<_> = (0..SIZE).map(|i| (i / PIECE + i % 251) as u8).collect();
    let endpoint = if omit {
        format!("{url}?token=synthetic")
    } else {
        url.clone()
    };
    let published = publish(&a, &endpoint, &data).await;
    let signed = submitted.try_recv().unwrap();
    assert_eq!(published["txid"], hex::encode(signed.txid()));
    assert_eq!(a.mempool.lock().await.size(), 1);
    assert!(!signed
        .outputs
        .iter()
        .any(|o| o.script_pubkey.windows(9).any(|w| w == b"synthetic")));
    append(&a, &b, &a, COIN, Some(signed)).await;
    let (code, rows) = get(build_router(b.clone()), "/api/v1/torrent/catalog").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let row = &rows[0];
    for key in ["txid", "info_hash", "name", "total_size", "tracker"] {
        assert_eq!(row[key], published[key]);
    }
    assert_eq!(row["tracker"], if omit { Value::Null } else { json!(url) });
    assert!(!rows.to_string().contains("synthetic"));
    let hash = row["info_hash"].as_str().unwrap();
    let name = row["name"].as_str().unwrap();
    let mut magnet = format!("magnet:?xt=urn:btih:{hash}&dn={name}");
    if let Some(tracker) = row["tracker"].as_str() {
        magnet.push_str("&tr=");
        magnet.push_str(&tracker.replace(':', "%3A").replace('/', "%2F"));
    }
    assert!(!magnet.contains("synthetic"));
    let (mut cancel, mut task) = start_seed(&a, listener).await;
    access(&b, 0, &magnet).await;
    let cent = COIN / 100;
    append(&a, &b, &b, 100 * COIN - cent, None).await;
    access(&b, 100 * COIN - cent, &magnet).await;
    let extra = if omit { cent } else { 0 };
    append(&a, &b, &b, cent + extra, None).await;
    a.torrent_limits.set_rates(0, 64 * 1024);
    let worker = worker::start(&b, target.path(), COIN, COIN, worker::RetryPolicy::Daemon)
        .await
        .unwrap();
    let id = access(&b, 100 * COIN + extra, &magnet).await.unwrap();
    let dir = b.download_dir.read().await.clone();
    if omit {
        await_settlement_cycle(&b).await;
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let sessions = b.torrent_sessions.read().await;
        let session = sessions.get_session(&id).unwrap();
        assert!(session.metainfo.all_trackers().is_empty());
        assert!(session.peers.is_empty());
        assert!(session.metainfo.pieces.is_empty());
        assert_eq!(session.bytes_downloaded, 0);
        assert!(!dir.join(name).exists());
        drop(sessions);
        crate::handlers::torrent::pause_torrent_session(&b, &id)
            .await
            .unwrap();
        b.torrent_tasks.close();
        b.torrent_tasks.wait().await;
    } else {
        assert_eq!(
            timeout(Duration::from_secs(6), requests.recv())
                .await
                .expect("listed tracker was never contacted"),
            Some(seed_port)
        );
        let info_hash = hex::decode(hash).unwrap().try_into().unwrap();
        let resume = resume_file_path(&dir, &info_hash);
        timeout(Duration::from_secs(15), async {
            loop {
                let done = b
                    .torrent_sessions
                    .read()
                    .await
                    .get_session(&id)
                    .unwrap()
                    .bytes_downloaded;
                if done >= PIECE as u64 {
                    assert!(done < SIZE as u64);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("no partial transfer");
        available.store(0, Ordering::SeqCst);
        cancel.cancel();
        task.await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(20), requests.recv())
                .await
                .expect("no tracker retry during outage"),
            Some(0)
        );
        let bits = std::fs::read(resume).unwrap();
        let count: u32 = bits.iter().map(|b| b.count_ones()).sum();
        assert!((1..SIZE / PIECE).contains(&(count as usize)));
        a.torrent_limits.set_rates(0, 0);
        let listener = TcpListener::bind((IP, seed_port)).await.unwrap();
        (cancel, task) = start_seed(&a, listener).await;
        available.store(seed_port, Ordering::SeqCst);
        assert_eq!(
            timeout(Duration::from_secs(20), requests.recv())
                .await
                .unwrap(),
            Some(seed_port)
        );
        b.torrent_tasks.close();
        timeout(Duration::from_secs(65), b.torrent_tasks.wait())
            .await
            .expect("download did not recover");
        let sessions = b.torrent_sessions.read().await;
        let session = sessions.get_session(&id).unwrap();
        assert_eq!(session.state, SessionState::Seeding);
        assert_eq!(session.bytes_downloaded, SIZE as u64);
        assert!(std::fs::read(dir.join(name)).unwrap() == data);
        drop(sessions);
        assert_eq!(
            b.torrent_seeder
                .read()
                .await
                .as_ref()
                .unwrap()
                .info_hashes()
                .await,
            [info_hash]
        );
        settle(&a, &b, &id, &mut payments).await;
    }
    cancel.cancel();
    task.await.unwrap();
    assert!(worker::shutdown(worker).await);
    assert!(payments.try_recv().is_err());
    assert_eq!(b.mempool.lock().await.size(), 0);
    let ledger = IncentiveLedger::load(&target.path().join("incentive-ledger.json")).unwrap();
    assert_eq!(ledger.emitted_total, if omit { 0 } else { CHARGE });
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[tokio::test]
#[ignore = "requires the isolated namespace in scripts/test-torrent-discovery.sh"]
async fn publish_discover_and_recover() {
    assert!(std::fs::read_to_string("/proc/net/dev")
        .unwrap()
        .lines()
        .skip(2)
        .all(|line| line.trim_start().starts_with("lo:")));
    vtorrent_torrent::dht::set_dht_enabled(false);
    assert!(!vtorrent_torrent::tracker::private_targets_allowed());
    timeout(Duration::from_secs(240), async {
        journey(true).await;
        journey(false).await;
    })
    .await
    .expect("discovery journey timed out");
}
