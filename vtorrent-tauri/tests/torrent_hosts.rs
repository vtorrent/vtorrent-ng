#![cfg(all(feature = "discovery-lab", target_os = "linux"))]

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use bitcoin::hashes::{sha1, Hash};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, Mutex},
    time::{sleep, timeout},
};
use tower::ServiceExt;
use vtorrent_node::{
    block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType},
    chain::Chain,
    consensus::{compute_stake_modifier, COIN},
    genesis::GENESIS_BITS,
    mempool::Mempool,
};
use vtorrent_rpc::{
    discovery::Fixture,
    handlers::{torrent::run_torrent_queue_supervisor, torrent_catalog::index_catalog_block},
    server::build_router,
    state::AppState,
};
use vtorrent_tauri_lib::commands::desktop_torrent_discovery;
use vtorrent_torrent::{
    engine_disk::adopt_existing_torrent,
    metainfo::Metainfo,
    seed::SeederRegistry,
    session::{SessionState, TorrentSession},
};

const DISCOVERY: &str = "/api/v1/torrent/discovery";
const PIECE: usize = 16_384;
const FILES: [&str; 2] = ["first.bin", "second.bin"];

async fn post(state: &AppState, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .header("x-api-key", state.rpc_api_key.as_deref().unwrap())
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = build_router(state.clone()).oneshot(request).await.unwrap();
    let code = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    (code, serde_json::from_slice(&bytes).unwrap())
}

enum Host {
    Desktop,
    Daemon,
}

impl Host {
    async fn call(&self, state: &Arc<AppState>, request: Value) -> Result<Value, ()> {
        match self {
            Self::Desktop => {
                let action = serde_json::from_value(request).unwrap();
                desktop_torrent_discovery(state, action)
                    .await
                    .map(|status| serde_json::to_value(status).unwrap())
                    .map_err(|_| ())
            }
            Self::Daemon => {
                let (code, status) = post(state, DISCOVERY, request).await;
                match code {
                    StatusCode::OK => Ok(status),
                    StatusCode::BAD_REQUEST => Err(()),
                    _ => panic!("Unexpected discovery HTTP status {code}"),
                }
            }
        }
    }

    async fn status(&self, state: &Arc<AppState>) -> Value {
        self.call(state, json!({"action":"status"})).await.unwrap()
    }
}

fn testnet() -> AppState {
    let mut state = AppState::new_with_shared(
        Arc::new(Mutex::new(Chain::new_regtest_fast().unwrap())),
        Arc::new(Mutex::new(Mempool::new(1000))),
    );
    state.public_testnet = true;
    state.regtest = false;
    state.network = "vtorrent-testnet".into();
    state.rpc_api_key = Some(hex::encode(rand::random::<[u8; 32]>()));
    state
}

async fn client(dir: &Path, key: u8) -> AppState {
    let mut state = testnet();
    state.vtr_min_holding_sats = 100 * COIN;
    state.vtr_min_holding_age_secs = 3600;
    state.torrent_state_path = Some(dir.join("torrents.json"));
    state.torrent_catalog_path = Some(dir.join("catalog.json"));
    *state.download_dir.write().await = dir.join("data");
    *state.torrent_seeder.write().await = Some(Arc::new(SeederRegistry::new()));
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([key; 32], true)
        .unwrap()
        .to_wif(198);
    for (path, body) in [
        (
            "/api/v1/wallet/import",
            json!({"wif":wif,"passphrase":"fixture-pass"}),
        ),
        (
            "/api/v1/wallet/unlock",
            json!({"passphrase":"fixture-pass","timeout_secs":300}),
        ),
    ] {
        assert_eq!(post(&state, path, body).await.0, StatusCode::OK);
    }
    state
}

async fn append(
    states: &[Arc<AppState>; 3],
    payee: &AppState,
    value: u64,
    tx: Option<Transaction>,
) {
    let address = payee.wallet_change_address.read().await.clone().unwrap();
    let script_pubkey = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
    let chain = states[0].chain.lock().await;
    let height = chain.best_height() + 1;
    let prev = chain.best_hash().unwrap();
    let modifier = chain.get_header(&prev).unwrap().stake_modifier;
    drop(chain);
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: prev,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp: 1_700_000_000 + height,
            bits: GENESIS_BITS,
            nonce: height,
            stake_modifier: compute_stake_modifier(modifier, &prev),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![height as u8],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value,
                script_pubkey,
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    block.transactions.extend(tx);
    block.header.merkle_root = block.compute_merkle_root();
    for state in states {
        state.chain.lock().await.add_block(block.clone()).unwrap();
        index_catalog_block(
            state,
            height,
            &block.hash(),
            block.header.timestamp,
            &block.transactions,
        )
        .await;
    }
}

fn payload(index: usize) -> Vec<u8> {
    (0..32 * PIECE).map(|i| ((i + index) % 241) as u8).collect()
}

async fn publish(seed: &AppState, name: &str, data: &[u8]) {
    let dir = seed.download_dir.read().await.clone();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), data).unwrap();
    let mut info = format!(
        "d6:lengthi{}e4:name{}:{name}12:piece lengthi{PIECE}e6:pieces{}:",
        data.len(),
        name.len(),
        20 * data.len() / PIECE
    )
    .into_bytes();
    for piece in data.chunks(PIECE) {
        info.extend_from_slice(&sha1::Hash::hash(piece).to_byte_array());
    }
    info.push(b'e');
    let bytes = [b"d4:info".as_slice(), &info, b"e"].concat();
    let meta = Metainfo::from_bytes(&bytes).unwrap();
    adopt_existing_torrent(&meta, &dir).await.unwrap();
    let address = seed.wallet_change_address.read().await.clone().unwrap();
    let mut session = TorrentSession::new(meta.clone(), address);
    session.state = SessionState::Seeding;
    session.bytes_downloaded = meta.total_size;
    session.selected_bytes_done = meta.total_size;
    let id = seed
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    let registry = seed.torrent_seeder.read().await.clone().unwrap();
    registry
        .register(id.clone(), meta.clone(), dir, Some(info))
        .await;
    let body = json!({"name":name, "info_hash":meta.info_hash_hex(), "total_size":data.len(),
        "passphrase":"fixture-pass", "selection":{"sessionId":id,"tracker":null}});
    let (code, response) = post(seed, "/api/v1/torrent/catalog/announce", body).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(response["relayed"], true);
}

async fn journey(sender: Host, receiver: Host) {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut seed = client(source.path(), 11).await;
    let mut down = client(target.path(), 12).await;
    down.max_active_downloads = 1;
    let (tx, mut rx) = mpsc::channel(1);
    seed.tx_submit = Some(tx);
    let states = [Arc::new(seed), Arc::new(testnet()), Arc::new(down)];
    let [seed, middle, down] = &states;
    for (i, name) in FILES.iter().enumerate() {
        append(&states, seed, 150 * COIN, None).await;
        for last in seed.catalog_announce_cooldowns.lock().unwrap().values_mut() {
            *last -= Duration::from_secs(3600);
        }
        publish(seed, name, &payload(i)).await;
        append(&states, seed, COIN, Some(rx.try_recv().unwrap())).await;
    }
    append(&states, down, 100 * COIN, None).await;
    let listener = TcpListener::bind("9.9.9.9:0").await.unwrap();
    let lab = Fixture::start(source.path(), states.clone(), listener)
        .await
        .unwrap();
    for (i, (host, state)) in [(&sender, seed), (&Host::Daemon, middle), (&receiver, down)]
        .into_iter()
        .enumerate()
    {
        let request = json!({
            "action": "settings",
            "settings": {"find": i == 2, "help": i == 1, "share": i == 0, "kib": 8}
        });
        let st = host.call(state, request).await.unwrap();
        assert_eq!(st["available"], true);
        assert_eq!(st["verified"], json!([]));
    }
    let status = sender.status(seed).await;
    let seeds = status["seeds"].as_array().unwrap();
    assert_eq!(seeds.len(), FILES.len());
    let add = |listing: &Value| json!({"action":"add","listing":listing,"walletAddress":""});
    assert!(receiver
        .call(down, add(&seeds[0]["listing"]))
        .await
        .is_err());
    assert!(down
        .torrent_sessions
        .read()
        .await
        .list_sessions()
        .is_empty());
    for row in seeds {
        assert_eq!(row["enabled"], false);
        let request = json!({
            "action": "consent", "listing": row["listing"],
            "sessionId": row["sessionId"], "enabled": true
        });
        sender.call(seed, request).await.unwrap();
    }
    lab.round().await.unwrap();
    let status = receiver.status(down).await;
    assert_eq!(status["sent"], 0);
    let verified = status["verified"].as_array().unwrap();
    assert_eq!(verified.len(), FILES.len());
    for listing in verified {
        receiver.call(down, add(listing)).await.unwrap();
    }
    let supervisor = tokio::spawn(run_torrent_queue_supervisor((**down).clone()));
    let registry = down.torrent_seeder.read().await.clone().unwrap();
    timeout(Duration::from_secs(90), async {
        loop {
            let completed = {
                let sessions = down.torrent_sessions.read().await;
                assert_eq!(sessions.list_sessions().len(), FILES.len());
                assert_eq!(sessions.count_by_state(SessionState::Paused), 0);
                sessions
                    .list_sessions()
                    .into_iter()
                    .filter(|s| s.can_seed())
                    .map(|s| (s.id.clone(), s.metainfo.clone()))
                    .collect::<Vec<_>>()
            };
            let mut registered = 0;
            for (id, m) in completed {
                if registry
                    .is_registered_seed(
                        &id,
                        &m.info_hash,
                        &m.name,
                        m.total_size,
                        m.piece_count,
                        &m.pieces,
                    )
                    .await
                {
                    registered += 1;
                }
            }
            if registered == FILES.len() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("downloads did not become registered seeds");
    for (i, name) in FILES.iter().enumerate() {
        assert!(std::fs::read(target.path().join("data").join(name)).unwrap() == payload(i));
    }
    assert!(receiver.status(down).await["sent"].as_u64().unwrap() > 0);
    supervisor.abort();
    assert!(supervisor.await.unwrap_err().is_cancelled());
    lab.shutdown().await;
    vtorrent_rpc::services::cancel_torrents(down).await;
    down.torrent_tasks.wait().await;
    assert_eq!(receiver.status(down).await["available"], false);
    assert_eq!(sender.status(seed).await["available"], false);
}

#[tokio::test]
#[ignore = "scripts/test-torrent-hosts.sh"]
async fn cross_host_transfers() {
    let interfaces = std::fs::read_to_string("/proc/net/dev").unwrap();
    let mut names = interfaces
        .lines()
        .skip(2)
        .map(|line| line.split(':').next().unwrap().trim());
    assert!(
        names.next() == Some("lo") && names.next().is_none(),
        "Use scripts/test-torrent-hosts.sh in a fresh namespace"
    );
    vtorrent_torrent::dht::set_dht_enabled(false);
    timeout(
        Duration::from_secs(180),
        journey(Host::Desktop, Host::Daemon),
    )
    .await
    .expect("desktop to daemon timed out");
    timeout(
        Duration::from_secs(180),
        journey(Host::Daemon, Host::Desktop),
    )
    .await
    .expect("daemon to desktop timed out");
}
