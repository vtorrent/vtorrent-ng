use super::*;
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use tower::ServiceExt; // for `oneshot`

mod cpfp;
#[cfg(target_os = "linux")]
mod discovery;

async fn get(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

async fn post_json(
    app: axum::Router,
    uri: &str,
    payload: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .extension(ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    40000,
                ))))
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

async fn post_json_from(
    app: axum::Router,
    uri: &str,
    payload: serde_json::Value,
    headers: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .extension(ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))));
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .oneshot(
            builder
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

async fn get_text(app: axum::Router, uri: &str) -> (StatusCode, String) {
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn delete(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

#[tokio::test]
async fn test_cors_allows_vite_dev_origin() {
    for origin in ["http://127.0.0.1:3000", "http://localhost:3000"] {
        let app = build_router(AppState::new());
        let response = app
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("/api/v1/wallet/cold-stake")
                    .header("origin", origin)
                    .header("access-control-request-method", "POST")
                    .header("access-control-request-headers", "content-type,x-api-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .and_then(|value| value.to_str().ok()),
            Some(origin)
        );
    }
}

#[tokio::test]
async fn test_get_node_info() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/info").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["network"], "vtorrent-mainnet");
    assert!(body["block_height"].is_number());
}

#[tokio::test]
async fn test_get_block_height() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/blockchain/height").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["height"].is_number());
}

#[tokio::test]
async fn test_get_mempool() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/mempool").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn test_get_genesis_block_by_height() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/blockchain/block/height/0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["height"], 0);
    assert!(body["hash"].as_str().unwrap().len() == 64);
}

#[tokio::test]
async fn test_get_genesis_transaction_by_id() {
    let state = AppState::new();
    let txid = {
        let chain = state.chain.lock().await;
        hex::encode(chain.genesis_block().transactions[0].txid())
    };
    let app = build_router(state);
    let (status, body) = get(app, &format!("/api/v1/blockchain/tx/{}", txid)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["txid"], txid);
    assert_eq!(body["block_height"], 0);
}

#[tokio::test]
async fn test_broadcast_raw_transaction_and_lookup() {
    use secp256k1::{Message, Secp256k1, SecretKey};
    use vtorrent_node::block::{Transaction, TxInput, TxOutput, TxType};
    use vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address;

    // Fund a real UTXO so the broadcast path's fee verification passes.
    let mut state = AppState::new();
    state.chain = std::sync::Arc::new(tokio::sync::Mutex::new(
        vtorrent_node::chain::Chain::new_regtest().unwrap(),
    ));
    let secret = SecretKey::from_slice(&[42u8; 32]).unwrap();
    let secp = Secp256k1::new();
    let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret);
    let address = pubkey_to_vtorrent_address(&pubkey.serialize()).unwrap();
    let funding_txid = state
        .chain
        .lock()
        .await
        .mint_to_address(&address, 100_000)
        .unwrap();

    let mut tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: funding_txid,
            prev_vout: 0,
            script_sig: vec![],
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            value: 95_000,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    // Sign the input so the mempool's script validation accepts it. The
    // subscript is the funding UTXO's P2PKH scriptPubKey (same script the
    // chain uses at validation time).
    let funding_script = {
        let chain = state.chain.lock().await;
        chain
            .get_utxo(&funding_txid, 0)
            .map(|u| u.script_pubkey.clone())
            .unwrap_or_default()
    };
    let sighash = tx.sighash(0, &funding_script);
    let msg = Message::from_digest(sighash);
    let sig = secp.sign_ecdsa(&msg, &secret);
    let mut sig_der = sig.serialize_der().to_vec();
    sig_der.push(0x01);
    let mut script_sig = Vec::new();
    script_sig.push(sig_der.len() as u8);
    script_sig.extend_from_slice(&sig_der);
    script_sig.push(pubkey.serialize().len() as u8);
    script_sig.extend_from_slice(&pubkey.serialize());
    tx.inputs[0].script_sig = script_sig;

    let txid = hex::encode(tx.txid());
    let app = build_router(state);
    let (status, body) = post_json(
        app.clone(),
        "/api/v1/blockchain/broadcast",
        serde_json::json!({ "raw_tx": hex::encode(bincode::serialize(&tx).unwrap()) }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accepted"], true);
    assert_eq!(body["relayed"], false);

    let (status, body) = get(app, &format!("/api/v1/blockchain/tx/{}", txid)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["block_hash"], serde_json::Value::Null);
    assert_eq!(body["tx_type"], "transfer");
}

#[tokio::test]
async fn broadcast_rejects_an_oversized_raw_tx_before_hex_decode() {
    let app = build_router(AppState::new());
    let raw_tx = "00".repeat(vtorrent_node::consensus::MAX_BLOCK_SIZE + 1);
    let (status, body) = post_json(
        app,
        "/api/v1/blockchain/broadcast",
        serde_json::json!({ "raw_tx": raw_tx }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body.to_string();
    assert!(
        message.contains("hex characters") || message.contains("exceeds"),
        "{message}"
    );
}

#[tokio::test]
async fn history_fee_rpc() {
    use vtorrent_node::{block::TxType, testnet::build_testnet_block};
    use vtorrent_wallet::tx_builder::sign_custom_transaction;
    let state = testnet_state();
    let chain = state.chain.clone();
    let pool = state.mempool.clone();
    let app = build_router(state);
    let url = "/api/v1/fee/estimate";
    let (_, cold) = get(app.clone(), url).await;
    let target = &cold["targets"][0];
    assert_eq!(target["source"], "mempool");
    assert!(target["confidence"].is_null());
    let legacy = serde_json::json!({"target_blocks":1,"sat_per_byte":1});
    serde_json::from_value::<crate::models::FeeTarget>(legacy).unwrap();
    let (wif, source, _) = multi_key_identity(38);
    let mut chain = chain.lock().await;
    let mut pool = pool.lock().await;
    chain.mint_to_address(&source, 22_000_000).unwrap();
    let coin = chain.get_utxos_for_address(&source).pop().unwrap();
    let mut template = chain.get_block_at_height(coin.height).unwrap().transactions[0].clone();
    template.tx_type = TxType::Standard;
    template.inputs[0].script_sig.clear();
    template.inputs[0].prev_txid = coin.txid;
    template.inputs[0].prev_vout = coin.vout;
    template.outputs[0].value = 1_000_000;
    let mut split = template.clone();
    split.outputs = vec![template.outputs[0].clone(); 21];
    let split = sign_custom_transaction(split, &[coin], &wif).unwrap();
    let split_id = hex::encode(split.txid());
    pool.admit_with_chain_fee(&chain, split).unwrap();
    build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    let coins = chain.get_utxos_for_address(&source);
    assert_eq!(coins.len(), 21);
    for group in coins.chunks(7) {
        for coin in group {
            let mut tx = template.clone();
            tx.inputs[0].prev_txid = coin.txid;
            tx.inputs[0].prev_vout = coin.vout;
            tx.outputs[0].value = coin.value - (tx.serialized_size() as u64 + 110) * 5;
            let tx = sign_custom_transaction(tx, std::slice::from_ref(coin), &wif).unwrap();
            pool.admit_with_chain_fee(&chain, tx).unwrap();
        }
        build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    }
    for _ in 0..5 {
        build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    }
    drop(pool);
    drop(chain);
    let (status, body) = get(app, url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["recommended_sat_per_byte"],
        cold["recommended_sat_per_byte"]
    );
    assert!(!body.to_string().contains(&split_id));
    let targets = body["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 4);
    for target in targets {
        assert_eq!(target["source"], "history");
        assert_eq!(target["sat_per_byte"], 5);
        assert_eq!(
            target["confidence"],
            serde_json::json!({"samples":21,"met_target":21,"distinct_heights":3})
        );
    }
}

#[tokio::test]
async fn test_fee_estimate_and_wallet_utxos() {
    let app = build_router(AppState::new());
    let (status, fee_body) = get(app.clone(), "/api/v1/fee/estimate").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fee_body["recommended_sat_per_byte"], 1);
    assert_eq!(fee_body["mempool_transactions"], 0);

    let (status, utxo_body) = get(app, "/api/v1/wallet/utxos?address=VTestAddress").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(utxo_body["total_satoshis"], 0);
    assert!(utxo_body["utxos"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_wallet_lock_unlock() {
    let app = build_router(AppState::new());
    // Import a wallet with a passphrase (wallet starts locked).
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unlock with the wrong passphrase is rejected.
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "wrong", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Unlock with the correct passphrase succeeds.
    let (status, body) = post_json(
        app,
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "testpassphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
}

async fn catalog_publisher() -> (
    AppState,
    tokio::sync::mpsc::Receiver<vtorrent_node::block::Transaction>,
) {
    let mut state = testnet_state();
    let (tx, relayed) = tokio::sync::mpsc::channel(1);
    state.tx_submit = Some(tx);
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([9; 32], true)
        .unwrap()
        .to_wif(198);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": wif, "passphrase": "catalog-test-pass"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({
            "passphrase": "catalog-test-pass", "timeout_secs": 300
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let address = state.wallet_change_address.read().await.clone().unwrap();
    let script = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
    {
        let mut chain = state.chain.lock().await;
        let mut pool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut pool, &script, 100_000_000)
            .unwrap();
    }
    (state, relayed)
}

const CATALOG_ANNOUNCE: &str = "/api/v1/torrent/catalog/announce";

fn catalog_seed() -> vtorrent_torrent::session::TorrentSession {
    use vtorrent_torrent::{
        metainfo::Metainfo,
        session::{SessionState, TorrentSession},
    };
    let meta = Metainfo::from_bytes(
        b"d4:infod6:lengthi4096e4:name6:sample12:piece lengthi4096e6:pieces20:12345678901234567890ee",
    ).unwrap();
    let mut seed = TorrentSession::new(meta, String::new());
    seed.state = SessionState::Seeding;
    seed.selected_bytes_done = 4096;
    seed.bytes_downloaded = 4096;
    seed
}

fn catalog_tracker(seed: &vtorrent_torrent::session::TorrentSession) -> Option<String> {
    seed.metainfo
        .all_trackers()
        .into_iter()
        .take(vtorrent_torrent::tracker::SEED_TRACKER_ATTEMPTS)
        .find(|url| {
            url.len() <= crate::handlers::torrent_catalog::MAX_PAYLOAD - 6
                && vtorrent_torrent::tracker::is_public_http_tracker_url(url)
        })
}

fn catalog_request(seed: &vtorrent_torrent::session::TorrentSession) -> serde_json::Value {
    serde_json::json!({
        "info_hash": seed.metainfo.info_hash_hex(), "name": seed.metainfo.name,
        "total_size": 4096, "passphrase": "catalog-test-pass",
        "selection": { "sessionId": seed.id, "tracker": catalog_tracker(seed) }
    })
}

async fn add_catalog_seed(
    state: &crate::state::AppState,
    seed: vtorrent_torrent::session::TorrentSession,
) -> String {
    let id = seed.id.clone();
    let meta = seed.metainfo.clone();
    state
        .torrent_sessions
        .write()
        .await
        .add_session(seed)
        .unwrap();
    let existing = { state.torrent_seeder.read().await.clone() };
    let registry = match existing {
        Some(registry) => registry,
        None => {
            let registry = Arc::new(vtorrent_torrent::seed::SeederRegistry::new());
            *state.torrent_seeder.write().await = Some(Arc::clone(&registry));
            registry
        }
    };
    registry
        .register(id.clone(), meta, std::path::PathBuf::new(), None)
        .await;
    id
}

#[tokio::test]
async fn catalog_announcement_requires_hot_wallet_auth_and_mempool_admission() {
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    *state.mempool.lock().await = vtorrent_node::mempool::Mempool::with_byte_limit(100, 1);
    let seed = catalog_seed();
    let mut request = catalog_request(&seed);
    request["passphrase"] = "incorrect".into();
    let (status, _) = post_json(app.clone(), CATALOG_ANNOUNCE, request.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    add_catalog_seed(&state, seed).await;
    request["passphrase"] = "catalog-test-pass".into();
    let (status, body) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("mempool byte budget"));
    assert!(relayed.try_recv().is_err());
    assert_eq!(state.mempool.lock().await.size(), 0);
}

#[tokio::test]
async fn catalog_rejects_missing_private_unresolved_partial_paused_and_mismatched_seeds() {
    use vtorrent_torrent::session::SessionState;
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    for case in [
        "missing",
        "private",
        "magnet",
        "partial",
        "selection",
        "paused",
        "stopped",
        "name",
        "size",
    ] {
        let mut seed = catalog_seed();
        let mut request = catalog_request(&seed);
        match case {
            "missing" => (),
            "private" => seed.metainfo.is_private = true,
            "magnet" => {
                seed.metainfo.piece_length = 0;
                seed.metainfo.piece_count = 0;
                seed.metainfo.pieces.clear();
            }
            "partial" | "selection" => {
                seed.selected_bytes_total = 2048;
                seed.selected_bytes_done = 2048;
                if case == "partial" {
                    seed.bytes_downloaded = 2048;
                }
            }
            "paused" => seed.state = SessionState::Paused,
            "stopped" => seed.state = SessionState::Stopped,
            "name" => request["name"] = "different".into(),
            "size" => request["total_size"] = 2048.into(),
            _ => unreachable!(),
        }
        let id = seed.id.clone();
        if case != "missing" {
            add_catalog_seed(&state, seed).await;
            if !matches!(case, "name" | "size") {
                let (_, rows) = get(app.clone(), "/api/v1/torrent/sessions").await;
                assert!(
                    rows[0]
                        .get("catalog_preview")
                        .is_some_and(serde_json::Value::is_null),
                    "{case}"
                );
            }
        }
        let (status, _) = post_json(app.clone(), CATALOG_ANNOUNCE, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}");
        assert!(relayed.try_recv().is_err());
        assert_eq!(state.mempool.lock().await.size(), 0);
        assert!(state.catalog_announce_cooldowns.lock().unwrap().is_empty());
        state.torrent_sessions.write().await.remove_session(&id);
    }
}

#[tokio::test]
async fn catalog_publishes_the_first_plain_tracker_shown_in_the_preview() {
    use crate::handlers::torrent_catalog::{decode_tracker, op_return_payload};
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    let mut seed = catalog_seed();
    seed.metainfo.announce = Some("https://9.9.9.9/custom/announce".into());
    let plain = "https://8.8.8.8/announce";
    seed.metainfo.announce_list = vec![vec![plain.into(), "udp://other.example:80".into()]];
    let request = catalog_request(&seed);
    add_catalog_seed(&state, seed).await;
    let (_, rows) = get(app.clone(), "/api/v1/torrent/sessions").await;
    assert_eq!(rows[0]["catalog_preview"]["tracker"], plain);
    let (status, response) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["tracker"], plain);
    assert_eq!(response["relayed"], true);
    let tx = relayed.try_recv().unwrap();
    let trackers: Vec<_> = tx
        .outputs
        .iter()
        .filter_map(|o| decode_tracker(op_return_payload(&o.script_pubkey)?))
        .collect();
    assert_eq!(trackers, [plain]);
    assert_eq!(state.catalog_announce_cooldowns.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn catalog_preview_and_signed_outputs_omit_tracker_credentials() {
    use crate::handlers::torrent_catalog::{decode_announcement, op_return_payload};
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    let mut seed = catalog_seed();
    seed.metainfo.name = "é".repeat(26);
    seed.metainfo.announce = Some("https://8.8.8.8/announce?token=synthetic".into());
    let request = catalog_request(&seed);
    add_catalog_seed(&state, seed).await;
    let (_, sessions) = get(app.clone(), "/api/v1/torrent/sessions").await;
    let (status, response) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::OK);
    let tx = relayed.try_recv().unwrap();
    let records: Vec<_> = tx
        .outputs
        .iter()
        .filter_map(|o| op_return_payload(&o.script_pubkey))
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(decode_announcement(records[0]).unwrap().1, "é".repeat(21));
    assert_eq!(
        sessions[0]["catalog_preview"],
        serde_json::json!({"name":"é".repeat(21),"tracker":null})
    );
    assert_eq!(response["name"], "é".repeat(21));
    assert!(response
        .get("tracker")
        .is_some_and(serde_json::Value::is_null));
}

#[tokio::test]
async fn catalog_preview_omits_unregistered_ratio_limited_and_unusable_trackers() {
    use vtorrent_torrent::session::SessionState;
    let http = "https://8.8.8.8/announce";
    let udp = "udp://tracker.example:6969/announce";
    let local = "http://127.0.0.1:8080/announce";
    for case in [
        "disabled", "ratio", "udp", "ninth", "local", "hostname", "paused",
    ] {
        let (state, _relayed) = catalog_publisher().await;
        let app = build_router(state.clone());
        let mut seed = catalog_seed();
        seed.metainfo.announce = Some(http.into());
        if case == "paused" {
            seed.state = SessionState::Paused;
        }
        if case == "local" {
            seed.metainfo.announce = Some(local.into());
            seed.metainfo.announce_list = vec![vec![http.into()]];
        }
        if case == "ratio" {
            *state.seed_ratio_target.write().await = 1.0;
            seed.bytes_uploaded = seed.bytes_downloaded;
        }
        if case == "udp" {
            seed.metainfo.announce = Some(udp.into());
            seed.metainfo.announce_list = vec![vec![http.into()]];
        }
        if case == "hostname" {
            seed.metainfo.announce = Some("http://127.0.0.1.nip.io/announce".into());
        }
        if case == "ninth" {
            seed.metainfo.announce = None;
            let mut list: Vec<_> = (0..8)
                .map(|n| format!("https://test{n}.example/custom/announce"))
                .collect();
            list.push(http.into());
            seed.metainfo.announce_list = vec![list];
        }
        if case == "disabled" {
            state
                .torrent_sessions
                .write()
                .await
                .add_session(seed)
                .unwrap();
            *state.torrent_seeder.write().await =
                Some(Arc::new(vtorrent_torrent::seed::SeederRegistry::new()));
        } else {
            add_catalog_seed(&state, seed).await;
        }
        let (_, rows) = get(app, "/api/v1/torrent/sessions").await;
        let preview = &rows[0]["catalog_preview"];
        match case {
            "disabled" | "ratio" | "paused" => assert!(preview.is_null(), "{case}"),
            "udp" | "local" => assert_eq!(preview["tracker"], http, "{case}"),
            "ninth" | "hostname" => assert!(preview["tracker"].is_null(), "{case}"),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn catalog_requires_matching_selection_and_releases_cooldown_on_failed_admission() {
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    let mut seed = catalog_seed();
    let tracker = "https://8.8.8.8/announce";
    seed.metainfo.announce = Some(tracker.into());
    let request = catalog_request(&seed);
    add_catalog_seed(&state, seed).await;
    let mut wrong = request.clone();
    wrong["selection"]["tracker"] = "https://1.1.1.1/announce".into();
    let (status, _) = post_json(app.clone(), CATALOG_ANNOUNCE, wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(relayed.try_recv().is_err());
    assert!(state.catalog_announce_cooldowns.lock().unwrap().is_empty());

    *state.mempool.lock().await = vtorrent_node::mempool::Mempool::with_byte_limit(100, 1);
    let (status, body) = post_json(app.clone(), CATALOG_ANNOUNCE, request.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("mempool byte budget"));
    assert!(relayed.try_recv().is_err());
    assert!(state.catalog_announce_cooldowns.lock().unwrap().is_empty());

    *state.mempool.lock().await = vtorrent_node::mempool::Mempool::new(100);
    let (status, response) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["relayed"], true);
    assert!(relayed.try_recv().is_ok());
    assert_eq!(state.catalog_announce_cooldowns.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn catalog_reports_unrelayed_local_admission() {
    let (mut state, mut relayed) = catalog_publisher().await;
    state.tx_submit = None;
    let app = build_router(state.clone());
    let mut seed = catalog_seed();
    seed.metainfo.announce = Some("https://8.8.8.8/announce".into());
    let request = catalog_request(&seed);
    add_catalog_seed(&state, seed).await;
    let (status, response) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["relayed"], false);
    assert_eq!(state.mempool.lock().await.size(), 1);
    assert!(relayed.try_recv().is_err());
}

#[tokio::test]
async fn catalog_announcement_requires_hot_wallet_auth_and_mempool_admission_accepts_selection() {
    let (state, mut relayed) = catalog_publisher().await;
    let app = build_router(state.clone());
    let mut seed = catalog_seed();
    seed.metainfo.announce = Some("https://8.8.8.8/announce".into());
    let mut request = catalog_request(&seed);
    request.as_object_mut().unwrap().remove("selection");
    add_catalog_seed(&state, seed).await;
    let (status, _) = post_json(app, CATALOG_ANNOUNCE, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(relayed.try_recv().is_err());
    assert!(state.mempool.lock().await.size() == 0);
}

#[tokio::test]
async fn test_send_requires_unlock() {
    let app = build_router(AppState::new());
    let (status, _body) = post_json(
        app,
        "/api/v1/wallet/send",
        serde_json::json!({
            "to_address": "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT",
            "amount_satoshis": 1000000,
            "passphrase": "test"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_send_rejects_wrong_passphrase() {
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "correct-passphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "correct-passphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Sending with the wrong passphrase is rejected even though unlocked.
    let (status, _) = post_json(
        app,
        "/api/v1/wallet/send",
        serde_json::json!({
            "to_address": "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT",
            "amount_satoshis": 1000000,
            "passphrase": "wrong-passphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_totp_survives_persisted_wallet_restart() {
    let path = std::env::temp_dir().join(format!(
        "vtr-totp-restart-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut state = AppState::new();
    state.wallet_path = Some(path.clone());
    let secret = vtorrent_wallet::otp::TotpSecret::generate();
    let secret_text = secret.to_base32();
    let (status, body) = post_json(
        build_router(state),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "restart-pass", "otp_secret": secret_text
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(!saved.contains(&secret_text));
    let blob: serde_json::Value = serde_json::from_str(&saved).unwrap();
    let restarted = AppState::new();
    *restarted.wallet_encrypted.write().await =
        Some(serde_json::from_value(blob["wallet"].clone()).unwrap());
    assert!(restarted.wallet_totp_secret.read().await.is_none());
    let app = build_router(restarted);
    for otp_code in [None, Some("invalid")] {
        let (status, _) = post_json(
            app.clone(),
            "/api/v1/wallet/unlock",
            serde_json::json!({
                "passphrase": "restart-pass", "timeout_secs": 300, "otp_code": otp_code
            }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, body) = post_json(app, "/api/v1/wallet/unlock", serde_json::json!({
        "passphrase": "restart-pass", "timeout_secs": 300, "otp_code": secret.current_code().unwrap()
    })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn test_invalid_totp_import_preserves_existing_wallet() {
    let state = AppState::new();
    let encrypted = Arc::clone(&state.wallet_encrypted);
    let change = Arc::clone(&state.wallet_change_address);
    let app = build_router(state);
    let wif = "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS";
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": wif, "passphrase": "original-pass"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let original = serde_json::to_value(encrypted.read().await.as_ref().unwrap()).unwrap();
    let address = change.read().await.clone();
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": wif, "passphrase": "replacement-pass", "otp_secret": "!invalid!"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::to_value(encrypted.read().await.as_ref().unwrap()).unwrap(),
        original
    );
    assert_eq!(*change.read().await, address);
    let (status, _) = post_json(
        app,
        "/api/v1/wallet/unlock",
        serde_json::json!({
            "passphrase": "original-pass", "timeout_secs": 300
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_legacy_wif_only_wallet_still_unlocks() {
    let state = AppState::new();
    *state.wallet_encrypted.write().await = Some(
        vtorrent_wallet::encryption::encrypt_wallet(
            b"WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "legacy-pass",
        )
        .unwrap(),
    );
    let (status, body) = post_json(
        build_router(state),
        "/api/v1/wallet/unlock",
        serde_json::json!({
            "passphrase": "legacy-pass", "timeout_secs": 300
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn test_unlock_requires_totp_when_enabled() {
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "testpassphrase",
            "otp_secret": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unlock without a TOTP code is rejected.
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "testpassphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Unlock with the correct passphrase and a valid TOTP code succeeds.
    let secret =
        vtorrent_wallet::otp::TotpSecret::from_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
    let code = secret.current_code().unwrap();
    let (status, body) = post_json(
        app,
        "/api/v1/wallet/unlock",
        serde_json::json!({
            "passphrase": "testpassphrase",
            "otp_code": code,
            "timeout_secs": 300
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
}

#[tokio::test]
async fn test_staking_status() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/staking/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["blocks_staked"], 0);
    assert!(body["last_stake_time"].is_null());
}

#[tokio::test]
async fn test_staking_rewards_empty_chain() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/staking/rewards?limit=5").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["rewards"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_staking_rewards_limit_clamp_on_empty_chain() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/staking/rewards?limit=101").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["rewards"].as_array().unwrap().is_empty());
    assert!(body["tip_height"].is_number());
}

/// Shaped rewards test: build a chain with real PoS blocks (signed coinstake
/// via StakingEngine, mirroring chain_tests::test_pos_block_with_signed_coinstake_accepted)
/// and assert response shape, newest-first ordering, limit, and address filter.
#[tokio::test]
async fn test_staking_rewards_shaped_with_pos_blocks() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::consensus::compute_stake_modifier;
    use vtorrent_node::staking::StakingEngine;

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 42;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let wif = key.to_wif(198);
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();

    let mut chain = vtorrent_node::chain::Chain::new_regtest_fast().unwrap();
    let genesis_hash = chain.best_hash().unwrap();
    let genesis_modifier = chain
        .get_block_at_height(0)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    // Old funding timestamp leaves ample headroom for the kernel search to
    // stay below the future-timestamp limit.
    let funding_ts = now - 200_000;
    let script = vtorrent_core::address::Address::parse(&address)
        .unwrap()
        .p2pkh_script_pubkey();
    let funding_block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: funding_ts,
            bits: vtorrent_node::genesis::GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(genesis_modifier, &genesis_hash),
        },
        transactions: vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0u8; 32],
                prev_vout: 0xffffffff,
                script_sig: vec![1u8],
                sequence: 0xffffffff,
            }],
            outputs: vec![TxOutput {
                value: 1_000 * vtorrent_node::consensus::COIN,
                script_pubkey: script,
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }],
    };
    let mut funding_block = funding_block;
    funding_block.header.merkle_root = funding_block.compute_merkle_root();
    chain.add_block(funding_block).unwrap();
    assert_eq!(chain.best_height(), 1);

    let engine = StakingEngine::with_wif_fast(address.clone(), wif);
    // Two consecutive PoS blocks; each search starts once the staked coins
    // mature under the fast-regtest 60s minimum age.
    let mut prev_ts = funding_ts;
    for height in [2u32, 3u32] {
        let prev_modifier = chain
            .get_block_at_height(height - 1)
            .map(|b| b.header.stake_modifier)
            .unwrap_or(0);
        let mut stake_block = None;
        for ts in (prev_ts + 61..).take(100_000) {
            let utxos = chain.get_utxo_set().values().cloned().collect::<Vec<_>>();
            if let Some(block) = engine.build_stake_block(
                chain.best_hash().unwrap(),
                prev_modifier,
                height,
                ts,
                chain.total_staked(),
                utxos,
                vec![],
            ) {
                stake_block = Some((ts, block));
                break;
            }
        }
        let (ts, block) = stake_block.expect("should find a valid stake kernel");
        chain.add_block(block).unwrap();
        prev_ts = ts;
    }
    assert_eq!(chain.best_height(), 3);

    let state = AppState::new();
    *state.chain.lock().await = chain;
    let app = build_router(state);

    let (status, body) = get(app.clone(), "/api/v1/staking/rewards?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tip_height"], 3);
    let rewards = body["rewards"].as_array().unwrap();
    assert_eq!(rewards.len(), 2);
    assert_eq!(rewards[0]["height"], 3);
    assert_eq!(rewards[1]["height"], 2);
    for item in rewards {
        assert!(item["reward_sats"].as_u64().unwrap() > 0);
        assert_eq!(item["block_hash"].as_str().unwrap().len(), 64);
    }
    let staker = rewards[0]["staker_address"].as_str().unwrap().to_string();
    assert!(!staker.is_empty());

    let (status, body) = get(
        app.clone(),
        &format!("/api/v1/staking/rewards?address={}", staker),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["rewards"].as_array().unwrap().len(), 2);

    let (status, body) = get(
        app,
        "/api/v1/staking/rewards?address=V000000000000000000000000000000000",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["rewards"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn torrent_settings_keep_startup_limits_across_http_updates() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.incentive_policy = Some(crate::models::IncentivePolicy {
        incentive_payments_enabled: false,
        incentive_budget_sats: 800_000_007,
        incentive_payment_cap_sats: 70_000_003,
    });
    let app = build_router(state);
    let url = "/api/v1/torrent/settings";
    let update = serde_json::json!({
        "download_dir": dir.path(), "download_limit_bytes_per_sec": 123,
        "upload_limit_bytes_per_sec": 0, "seed_ratio_target": 2,
        "incentive_payments_enabled": true, "incentive_budget_sats": 9, "incentive_payment_cap_sats": 1,
    });
    let (status, posted) = post_json(app.clone(), url, update).await;
    assert_eq!(status, StatusCode::OK);
    let (status, fetched) = get(app, url).await;
    assert_eq!(status, StatusCode::OK);
    for body in [posted, fetched] {
        assert_eq!(body["download_limit_bytes_per_sec"], 123);
        assert_eq!(body["incentive_payments_enabled"], false);
        assert_eq!(body["incentive_budget_sats"], 800_000_007);
        assert_eq!(body["incentive_payment_cap_sats"], 70_000_003);
    }
}

#[tokio::test]
async fn torrent_settings_report_review_holds_and_unreadable_ledgers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let mut state = AppState::new();
    state.incentive_ledger_path = Some(path.clone());
    let app = build_router(state);
    let url = "/api/v1/torrent/settings";
    let (status, clean) = get(app.clone(), url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(clean["settlement_ledger_unavailable"], false);
    assert_eq!(clean["settlement_review_required"], 0);
    assert!(clean.get("incentive_payments_enabled").is_none());
    assert!(clean.get("incentive_budget_sats").is_none());
    assert!(clean.get("incentive_payment_cap_sats").is_none());
    std::fs::write(&path, b"invalid").unwrap();
    let (_, unreadable) = get(app.clone(), url).await;
    assert_eq!(unreadable["settlement_ledger_unavailable"], true);
    let mut ledger = crate::incentive::ledger::IncentiveLedger::default();
    ledger.debts.push(crate::incentive::ledger::IncentiveDebt {
        review_required: true,
        next_attempt_at: 1,
        last_error: Some("internal review detail".into()),
        ..Default::default()
    });
    ledger.save(&path).unwrap();
    let (_, held) = get(app.clone(), url).await;
    assert_eq!(held["settlement_review_required"], 1);
    assert_eq!(held["settlement_failed_debts"], 0);
    assert_eq!(held["settlement_next_attempt_at"], 0);
    assert!(!held.to_string().contains("internal review detail"));
    ledger.debts.push(crate::incentive::ledger::IncentiveDebt {
        failures: 1,
        next_attempt_at: 42,
        ..Default::default()
    });
    ledger.save(&path).unwrap();
    let (_, mixed) = get(app, url).await;
    assert_eq!(mixed["settlement_review_required"], 1);
    assert_eq!(mixed["settlement_failed_debts"], 1);
    assert_eq!(mixed["settlement_next_attempt_at"], 42);
    assert!(!mixed.to_string().contains("internal review detail"));
}

#[tokio::test]
async fn test_list_torrent_sessions_empty() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/torrent/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn retry_route_queues_only_existing_session_once_and_is_protected() {
    use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
    use vtorrent_torrent::session::TorrentSession;

    fn metainfo(info_hash: [u8; 20]) -> Metainfo {
        Metainfo {
            info_hash,
            name: "retry-test.iso".into(),
            total_size: 1024,
            piece_length: 1024,
            piece_count: 1,
            pieces: Vec::new(),
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["retry-test.iso".into()],
                length: 1024,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    async fn state_with_session(api_key: Option<&str>) -> (AppState, String, [u8; 20]) {
        let mut state = AppState::new();
        state.rpc_api_key = api_key.map(str::to_string);
        let info_hash = [0xAB; 20];
        let session = TorrentSession::new(
            metainfo(info_hash),
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
        );
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        (state, id, info_hash)
    }

    let (mut disabled, id, _) = state_with_session(None).await;
    disabled.incentive_policy = Some(crate::models::IncentivePolicy {
        incentive_payments_enabled: false,
        incentive_budget_sats: 1_000_000,
        incentive_payment_cap_sats: 100_000,
    });
    let uri = format!("/api/v1/torrent/{id}/retry-payment");
    let (status, _) = post_json(build_router(disabled.clone()), &uri, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(disabled.incentive_retry_requests.lock().unwrap().is_empty());

    let (state, id, info_hash) = state_with_session(None).await;
    let app = build_router(state.clone());
    let uri = format!("/api/v1/torrent/{id}/retry-payment");
    let (status, body) = post_json(app.clone(), &uri, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    assert_eq!(body["message"], "payment retry requested");
    assert_eq!(
        state.incentive_retry_requests.lock().unwrap().as_slice(),
        &[info_hash]
    );

    let (status, _) = post_json(app.clone(), &uri, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        state.incentive_retry_requests.lock().unwrap().as_slice(),
        &[info_hash],
        "duplicate retry requests must not duplicate the queued info hash"
    );

    let (status, body) = post_json(
        app,
        "/api/v1/torrent/missing-session/retry-payment",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], true);
    assert_eq!(state.incentive_retry_requests.lock().unwrap().len(), 1);
    assert!(state.wallet_unlock_expiry.read().await.is_none());
    assert!(state.wallet_wif.read().await.is_none());

    let (state, id, info_hash) = state_with_session(Some("test-key")).await;
    let app = build_router(state.clone());
    let uri = format!("/api/v1/torrent/{id}/retry-payment");
    let (status, _) = post_json(app.clone(), &uri, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(state.incentive_retry_requests.lock().unwrap().is_empty());
    let (status, body) = post_json_from(
        app,
        &uri,
        serde_json::json!({}),
        &[("x-api-key", "test-key")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    assert_eq!(
        state.incentive_retry_requests.lock().unwrap().as_slice(),
        &[info_hash]
    );

    let (state, id, info_hash) = state_with_session(None).await;
    let cap = crate::incentive_failures::MAX_INCENTIVE_RETRY_REQUESTS;
    {
        let mut queue = state.incentive_retry_requests.lock().unwrap();
        for index in 0..cap as u32 {
            let mut queued = [0u8; 20];
            queued[0] = (index >> 8) as u8;
            queued[1] = index as u8;
            assert_ne!(queued, info_hash);
            queue.push(queued);
        }
    }
    let app = build_router(state.clone());
    let uri = format!("/api/v1/torrent/{id}/retry-payment");
    let (status, body) = post_json(app, &uri, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("retry queue is full"), "{body}");
    assert_eq!(state.incentive_retry_requests.lock().unwrap().len(), cap);
}

#[tokio::test]
async fn test_dex_orders_empty() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/dex/orders").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn daemon_dex_orders_include_recorded_claim_and_public_match_details() {
    use vtorrent_node::atomic_swap::{AtomicSwap, OrderStatus, SwapOrder, SwapState};
    let state = AppState::new();
    let mut order = SwapOrder::new("VMaker".into(), 100_000_000, "BTC".into(), 50_000, 86_400);
    let secret = AtomicSwap::new();
    order.status = OrderStatus::Matched;
    order.hash_lock = Some(secret.hash_lock);
    order.preimage = Some(secret.preimage);
    order.funding_txid = Some([7; 32]);
    order.maker_pq_address = Some("QMaker".into());
    order.taker_pq_address = Some("QTaker".into());
    order.taker_address = Some("VTaker".into());
    let id = hex::encode(order.order_id);
    let mut swap = SwapState::new(order.order_id, secret.hash_lock);
    swap.btc_claim_txid = Some([8; 32]);
    state.swaps.write().await.insert(id, swap);
    state.order_book.write().await.add_order(order);
    let (status, body) = get(build_router(state), "/api/v1/dex/orders").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["btc_claim_recorded"], true);
    assert_eq!(body[0]["match_details"]["funding_txid"], "07".repeat(32));
    assert_eq!(body[0]["match_details"]["taker_address"], "VTaker");
    assert!(body[0]["match_details"].get("preimage").is_none());
}

#[tokio::test]
async fn test_swap_btc_fund_unknown_order() {
    let state = AppState::new();
    // Funding requires an unlocked wallet; unlock so this exercises the
    // unknown-order path rather than the wallet-locked guard.
    *state.wallet_unlock_expiry.write().await = Some(0);
    let app = build_router(state);
    let (status, body) = post_json(
        app,
        "/api/v1/swap/btc-fund",
        serde_json::json!({ "order_id": "00".repeat(32), "btc_refund_address": "bc1qtest" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], true);
}

/// Regression: btc-fund on an order whose VTR leg was never funded must be
/// rejected (previously it passed the lifecycle guard and let the taker
/// lock BTC into an HTLC for an unfunded order).
#[tokio::test]
async fn test_swap_btc_fund_requires_vtr_funded() {
    let app = build_router(AppState::new());

    // Import + unlock the maker wallet.
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "testpassphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Place an order (maker = the imported wallet's address).
    let (status, body) = post_json(
        app.clone(),
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            "offer_asset": "VTR",
            "offer_amount_satoshis": 1_000_000,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": "testpassphrase",
            "maker_btc_address": "bcrt1q50rtrmj2f8vl9tem8qpfw36ylw5jg9j2dkku3w"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let order_id = body["order_id"].as_str().unwrap().to_string();

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            "offer_asset": "VTR",
            "offer_amount_satoshis": 10_001,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": "testpassphrase",
            "maker_btc_address": "bcrt1q50rtrmj2f8vl9tem8qpfw36ylw5jg9j2dkku3w"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "dust VTR claim must be rejected"
    );

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
            "offer_asset": "VTR",
            "offer_amount_satoshis": 1_000_000,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "an order must use the unlocked wallet's maker address"
    );

    // btc-fund without a prior match: swap state does not exist → 400.
    let (status, body) = post_json(
        app,
        "/api/v1/swap/btc-fund",
        serde_json::json!({ "order_id": order_id, "btc_refund_address": "bcrt1qtest", "passphrase": "testpassphrase" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("VTR leg not funded"),
        "unexpected error: {}",
        body["message"]
    );
}

/// Regression: cancelling a DEX order with the wallet locked must be
/// refused — previously the ownership check was skipped when the maker
/// address was unknown, letting any caller cancel any order.
#[tokio::test]
async fn test_dex_cancel_requires_unlocked_wallet() {
    let app = build_router(AppState::new());

    // Import + unlock + place an order.
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "testpassphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = post_json(
        app.clone(),
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            "offer_asset": "VTR",
            "offer_amount_satoshis": 1_000_000,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let order_id = body["order_id"].as_str().unwrap().to_string();

    // Lock the wallet — cancellation must now be refused.
    let (status, _) = post_json(app.clone(), "/api/v1/wallet/lock", serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = delete(app, &format!("/api/v1/dex/order/{}", order_id)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        body["message"].as_str().unwrap().contains("Wallet locked"),
        "unexpected error: {}",
        body["message"]
    );
}

#[tokio::test]
async fn test_block_not_found() {
    let app = build_router(AppState::new());
    let (status, _body) = get(
        app,
        "/api/v1/blockchain/block/deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_spv_status_empty() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/spv/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["header_count"], 0);
    assert_eq!(body["best_height"], 0);
}

#[tokio::test]
async fn governance_rpc_uses_accepted_state_without_reconstructing_votes() {
    use vtorrent_node::governance::{ParamId, Proposal, ProposalRecord};
    let state = AppState::new();
    state.chain.lock().await.governance.proposals.insert(
        [7; 8],
        ProposalRecord {
            proposal: Proposal {
                param: ParamId::PosAnnualRateBps,
                new_value: 300,
                activation_height: 6000,
                voting_end: 3000,
                deposit: 100_000_000,
            },
            created_height: 1,
            yes: 123,
            no: 10,
            abstain: 2,
            decided: false,
            passed: false,
            applied: false,
            activation_failed: false,
            quorum_supply: 1000,
            voted_outpoints: Default::default(),
        },
    );
    let (status, body) = get(build_router(state), "/api/v1/governance/proposals").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(body["proposals"][0]["yes"], 123);
    assert_eq!(body["proposals"][0]["quorum_supply"], 1000);
    assert_eq!(body["proposals"][0]["applied"], false);
}

#[tokio::test]
async fn test_spv_proof_is_routed() {
    // The endpoint returns 404 because AppState has no SPV data, but the
    // response body contains the handler's error message (not a routing 404).
    let app = build_router(AppState::new());
    let (status, body) = get(
        app,
        "/api/v1/spv/proof/0000000000000000000000000000000000000000000000000000000000000000",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let msg = body["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("not found"),
        "expected handler 404, got routing 404: {msg}"
    );
}

#[tokio::test]
async fn test_btc_status_uninitialized() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/btc/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["initialized"], false);
    assert_eq!(body["balance_satoshis"], 0);
}

#[tokio::test]
async fn test_get_peers_empty() {
    let app = build_router(AppState::new());
    let (status, body) = get(app, "/api/v1/peers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["peers"].as_array().unwrap().is_empty());
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn test_spv_add_headers() {
    let app = build_router(AppState::new());
    // Genesis header: prev_hash = all zeros. Headers must satisfy their
    // own PoW target, so use the easiest target and mine a nonce.
    let bits = 0x207f_ffffu32;
    let mut nonce = 1u32;
    let meets_target = |nonce: u32| -> bool {
        use sha2::Digest as _;
        let mut buf = Vec::with_capacity(120);
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&[0x01u8; 32]);
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&1_700_000_000u32.to_le_bytes());
        buf.extend_from_slice(&bits.to_le_bytes());
        buf.extend_from_slice(&nonce.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        let h1 = sha2::Sha256::digest(&buf);
        let h2 = sha2::Sha256::digest(h1);
        let exponent = (bits >> 24) as usize;
        let mantissa = bits & 0x00ff_ffff;
        let mut target = [0u8; 32];
        let low_zeros = exponent - 3;
        let mb = mantissa.to_le_bytes();
        target[low_zeros] = mb[0];
        target[low_zeros + 1] = mb[1];
        target[low_zeros + 2] = mb[2];
        for i in (0..32).rev() {
            match h2[i].cmp(&target[i]) {
                std::cmp::Ordering::Less => return true,
                std::cmp::Ordering::Greater => return false,
                _ => {}
            }
        }
        true
    };
    while !meets_target(nonce) {
        nonce += 1;
    }
    let (status, body) = post_json(
        app,
        "/api/v1/spv/headers",
        serde_json::json!({
            "headers": [{
                "version": 1,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000",
                "merkle_root": "0101010101010101010101010101010101010101010101010101010101010101",
                "timestamp": 1700000000u32,
                "bits": bits,
                "nonce": nonce,
                "height": 0u32
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["added"], 1);
    assert_eq!(body["best_height"], 0);
}

#[tokio::test]
async fn test_api_key_protects_sensitive_endpoints() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("s3cret".into());
    let app = build_router(state);

    // Without the key: sensitive endpoint rejected, read-only endpoint open.
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "test", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = get(app.clone(), "/api/v1/info").await;
    assert_eq!(status, StatusCode::OK);

    // Wallet/staking/DEX read endpoints must also require the key: they expose
    // the hot wallet address, balances, UTXO set and order book.
    for path in [
        "/api/v1/wallet/balance",
        "/api/v1/wallet/addresses",
        "/api/v1/wallet/utxos",
        "/api/v1/wallet/transactions",
        "/api/v1/staking/status",
        "/api/v1/staking/rewards",
        "/api/v1/dex/orders",
    ] {
        let (status, _) = get(app.clone(), path).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} must require the API key"
        );
    }

    // Wrong key rejected.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/wallet/unlock")
                .header("content-type", "application/json")
                .header("x-api-key", "wrong")
                .body(Body::from(
                    serde_json::to_vec(&serde_json::json!({
                        "passphrase": "test", "timeout_secs": 300
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Correct key accepted: import then unlock.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/wallet/import")
                .header("content-type", "application/json")
                .header("x-api-key", "s3cret")
                .body(Body::from(
                    serde_json::to_vec(&serde_json::json!({
                        "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
                        "passphrase": "test-pass"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/wallet/unlock")
                .header("content-type", "application/json")
                .header("x-api-key", "s3cret")
                .body(Body::from(
                    serde_json::to_vec(&serde_json::json!({
                        "passphrase": "test-pass", "timeout_secs": 300
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_faucet_is_gated_by_the_api_key_in_every_mode() {
    // Minting is regtest-only, but the API key is the outer barrier so a single
    // misconfigured flag cannot expose a coin-minting route unauthenticated.
    for regtest in [false, true] {
        let mut state = AppState::new();
        state.regtest = regtest;
        state.rpc_api_key = Some("debug-secret".into());
        let app = build_router(state);
        for key in [None, Some("wrong")] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/v1/faucet")
                .header("content-type", "application/json");
            if let Some(key) = key {
                request = request.header("x-api-key", key);
            }
            let response = app
                .clone()
                .oneshot(
                    request
                        .body(Body::from(
                            serde_json::to_vec(&serde_json::json!({
                                "address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
                                "amount_satoshis": 1_000u64,
                            }))
                            .unwrap(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
}

#[tokio::test]
async fn test_regtest_debug_routes_require_api_key() {
    for regtest in [false, true] {
        let mut state = AppState::new();
        state.regtest = regtest;
        state.rpc_api_key = Some("debug-secret".into());
        let mock_time = Arc::clone(&state.mock_time);
        let app = build_router(state);

        for (method, uri) in [
            ("GET", "/api/v1/debug/order/missing/preimage"),
            ("POST", "/api/v1/debug/mocktime"),
        ] {
            for key in [None, Some("wrong"), Some("debug-secret")] {
                let mut request = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json");
                if let Some(key) = key {
                    request = request.header("x-api-key", key);
                }
                let response = app
                    .clone()
                    .oneshot(
                        request
                            .body(Body::from(r#"{"timestamp":1700000000}"#))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let expected = if key != Some("debug-secret") {
                    StatusCode::UNAUTHORIZED
                } else if !regtest {
                    StatusCode::FORBIDDEN
                } else if method == "GET" {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::OK
                };
                assert_eq!(response.status(), expected, "{method} {uri}, key={key:?}");
                if method == "POST" && expected != StatusCode::OK {
                    assert_eq!(*mock_time.read().await, None);
                }
            }
        }
    }
}

#[tokio::test]
async fn test_mocktime_rejects_invalid_numbers_without_resetting_clock() {
    let mut state = AppState::new();
    state.regtest = true;
    let mock_time = Arc::clone(&state.mock_time);
    *mock_time.write().await = Some(1_700_000_000);
    let app = build_router(state);
    for timestamp in [
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!(u64::MAX),
    ] {
        let (status, _) = post_json(
            app.clone(),
            "/api/v1/debug/mocktime",
            serde_json::json!({"timestamp": timestamp}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(*mock_time.read().await, Some(1_700_000_000));
    }
    let (status, _) = post_json(
        app,
        "/api/v1/debug/mocktime",
        serde_json::json!({"timestamp": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(*mock_time.read().await, None);
}

#[tokio::test]
async fn test_dex_funding_preserves_order_expiry_with_offset_clock() {
    use vtorrent_node::atomic_swap::{AtomicSwap, Htlc, SwapOrder};

    let maker = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let taker = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
    let wif = "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS";
    let state = AppState::new();
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(maker, 100_000_000).unwrap();
    *state.chain.lock().await = chain;
    *state.wallet_encrypted.write().await =
        Some(vtorrent_wallet::encryption::encrypt_wallet(wif.as_bytes(), "test-pass").unwrap());
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.wallet_change_address.write().await = Some(maker.into());

    let swap = AtomicSwap::new();
    let maker_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(wif));
    let taker_pq = vtorrent_pq::PqKeypair::from_seed([8u8; 32]);
    let mut order = SwapOrder::new(maker.into(), 1_000_000, "BTC".into(), 10_000, 7200);
    order.hash_lock = Some(swap.hash_lock);
    order.preimage = Some(swap.preimage);
    order.maker_pq_address = Some(maker_pq.address().encode());
    order.taker_pq_address = Some(taker_pq.address().encode());
    let expiry = order.expiry;
    let order_id = hex::encode(order.order_id);
    *state.mock_time.write().await = Some(order.created_at - 600);
    *state.wallet_pq_key.write().await = Some(maker_pq.clone());
    *state.wallet_pq_address.write().await = Some(maker_pq.address().encode());
    state.order_book.write().await.add_order(order);
    let mempool = Arc::clone(&state.mempool);
    let (status, body) = post_json(build_router(state), "/api/v1/dex/match",
        serde_json::json!({"order_id": order_id, "taker_address": taker, "taker_pq_address": taker_pq.address().encode(), "passphrase": "test-pass"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["expiry"], expiry);
    let txid: [u8; 32] = hex::decode(body["funding_txid"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let pool = mempool.lock().await;
    let funding = pool.get_transaction(&txid).unwrap();
    let reconstructed = Htlc::with_expiry_pq(
        swap.hash_lock,
        taker.into(),
        maker.into(),
        taker_pq.address().encode(),
        maker_pq.address().encode(),
        expiry,
        1_000_000,
    )
    .unwrap();
    assert_eq!(
        funding.outputs[0].script_pubkey,
        reconstructed.build_script().unwrap()
    );
}

#[tokio::test]
async fn test_api_key_disabled_by_default() {
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({
            "wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            "passphrase": "test-pass"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = post_json(
        app,
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "test-pass", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
}

#[tokio::test]
async fn test_start_staking_warns_on_foreign_address() {
    use crate::models::StakingStartRequest;
    use axum::{extract::State, Json};

    let mut state = AppState::new();
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.wallet_change_address.write().await = Some("Vours11111111111111111111111111".into());
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    state.staking_control = Some(tx);
    let req = StakingStartRequest {
        address: "Vother2222222222222222222222222".into(),
        staking_wif: None,
        passphrase: zeroize::Zeroizing::new(String::new()),
        otp_code: None,
    };
    let res = start_staking(State(Arc::new(state)), Json(req)).await;
    let body = res.expect("foreign address must still start (warning, not rejection)");
    assert_eq!(body["success"], true);
    assert_eq!(body["owned"], false);
    assert!(
        body["warning"].is_string(),
        "foreign address must carry a warning"
    );
}

#[tokio::test]
async fn test_start_staking_errors_on_dead_engine() {
    use crate::error::RpcError;
    use crate::models::StakingStartRequest;
    use axum::{extract::State, Json};

    let mut state = AppState::new();
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.wallet_change_address.write().await = Some("Vours11111111111111111111111111".into());
    // Channel with no receiver: send fails, must error instead of reporting
    // success while nothing will ever stake.
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    drop(rx);
    state.staking_control = Some(tx);
    let req = StakingStartRequest {
        address: "Vours11111111111111111111111111".into(),
        staking_wif: None,
        passphrase: zeroize::Zeroizing::new(String::new()),
        otp_code: None,
    };
    let res = start_staking(State(Arc::new(state)), Json(req)).await;
    assert!(
        matches!(res, Err(RpcError::Internal(_))),
        "dead staking engine must error instead of reporting success",
    );
}

#[tokio::test]
async fn test_start_staking_accepts_own_address() {
    use crate::models::StakingStartRequest;
    use axum::{extract::State, Json};

    let mut state = AppState::new();
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.wallet_change_address.write().await = Some("Vours11111111111111111111111111".into());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.staking_control = Some(tx);
    let req = StakingStartRequest {
        address: "Vours11111111111111111111111111".into(),
        staking_wif: None,
        passphrase: zeroize::Zeroizing::new(String::new()),
        otp_code: None,
    };
    let res = start_staking(State(Arc::new(state)), Json(req)).await;
    assert!(res.is_ok(), "own staking address must be accepted");
    match rx.recv().await {
        Some(vtorrent_node::staking::StakingCommand::Start { address, .. }) => {
            assert_eq!(address, "Vours11111111111111111111111111");
        }
        other => panic!("expected Start command, got {:?}", other.is_some()),
    }
}

#[tokio::test]
async fn test_unban_peer_rejects_bad_ip() {
    use crate::error::RpcError;
    use crate::models::UnbanRequest;
    use axum::{extract::State, Json};

    let state = AppState::new();
    let req = UnbanRequest {
        ip: "not-an-ip".into(),
    };
    let res = unban_peer(State(Arc::new(state)), Json(req)).await;
    assert!(matches!(res, Err(RpcError::BadRequest(_))));
}

#[tokio::test]
async fn test_unban_peer_errors_without_node() {
    use crate::error::RpcError;
    use crate::models::UnbanRequest;
    use axum::{extract::State, Json};

    let state = AppState::new();
    let req = UnbanRequest {
        ip: "10.0.0.9".into(),
    };
    let res = unban_peer(State(Arc::new(state)), Json(req)).await;
    assert!(matches!(res, Err(RpcError::Internal(_))));
}

#[tokio::test]
async fn test_unban_peer_clears_ban() {
    use crate::models::UnbanRequest;
    use axum::{extract::State, Json};
    use std::time::Duration;

    let mut state = AppState::new();
    let mgr = vtorrent_p2p::ban_manager::BanManager::new(100, Duration::from_secs(3600));
    let handle = std::sync::Arc::new(tokio::sync::RwLock::new(mgr));
    let ip: std::net::IpAddr = "10.0.0.9".parse().unwrap();
    handle.write().await.ban_ip(ip, "test".into());
    assert!(handle.read().await.is_banned(ip));
    state.ban_manager = Some(handle.clone());
    let req = UnbanRequest {
        ip: "10.0.0.9".into(),
    };
    let res = unban_peer(State(Arc::new(state)), Json(req)).await;
    assert!(res.is_ok());
    assert!(!handle.read().await.is_banned(ip));
}

#[tokio::test]
async fn wallet_import_refuses_to_overwrite_without_opt_in() {
    let state = AppState::new();
    let app = build_router(state);
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([9u8; 32], true)
        .unwrap()
        .to_wif(198);
    let body = serde_json::json!({
        "wif": wif.to_string(),
        "passphrase": "pass-word",
    });
    // First import succeeds.
    let (status, _) = post_json(app.clone(), "/api/v1/wallet/import", body.clone()).await;
    assert_eq!(status, StatusCode::OK);

    // A second import without `overwrite` must be refused.
    let (status, body) = post_json(app.clone(), "/api/v1/wallet/import", body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("already imported")),
        "expected an overwrite refusal, got {body}"
    );

    // With the explicit opt-in it succeeds.
    let overwrite = serde_json::json!({
        "wif": wif.to_string(),
        "passphrase": "pass-word",
        "overwrite": true,
        "current_passphrase": "pass-word",
    });
    let (status, _) = post_json(app, "/api/v1/wallet/import", overwrite).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn btc_send_requires_an_unlocked_wallet() {
    // The API key is a transport credential; it must not by itself authorize
    // moving BTC. A locked wallet must be rejected before any signing.
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app,
        "/api/v1/btc/send",
        serde_json::json!({ "to_address": "bcrt1qtest", "amount_satoshis": 1000 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn external_vtr_claim_rejects_a_mismatched_preimage() {
    let app = build_router(AppState::new());
    let (status, body) = post_json(
        app,
        "/api/v1/swap/vtr-claim-external",
        serde_json::json!({
            "hash_lock": "00".repeat(32),
            "taker_address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            "taker_pq_address": vtorrent_pq::PqKeypair::from_seed([7u8; 32]).address().encode(),
            "maker_address": "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
            "maker_pq_address": vtorrent_pq::PqKeypair::from_seed([8u8; 32]).address().encode(),
            "expiry": 1_800_000_000u32,
            "vtr_amount": 100_000_000u64,
            "funding_txid": "11".repeat(32),
            "preimage": "22".repeat(32),
            "taker_wif": "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("Preimage"));
}

#[tokio::test]
async fn btc_send_requires_passphrase_even_when_unlocked() {
    let state = AppState::new();
    *state.wallet_unlock_expiry.write().await = Some(0);
    let app = build_router(state);
    let (status, _) = post_json(
        app,
        "/api/v1/btc/send",
        serde_json::json!({ "to_address": "bcrt1qtest", "amount_satoshis": 1000 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn btc_pending_sends_reports_a_retained_send() {
    let state = AppState::new();
    let mut wallet =
        vtorrent_btc::wallet::BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = vtorrent_btc::utxo::Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned);
    let recipient =
        vtorrent_btc::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, _, _) = wallet.send_to(&recipient, 50_000, 1_000).unwrap();
    *state.btc_wallet.write().await = Some(wallet);
    let app = build_router(state);
    let (status, body) = get(app, "/api/v1/btc/pending-sends").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["txid"], txid);
    assert_eq!(body[0]["has_raw_tx"], true);
}

#[tokio::test]
async fn btc_rebroadcast_requires_an_unlocked_wallet() {
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app,
        "/api/v1/btc/rebroadcast",
        serde_json::json!({ "txid": "00".repeat(32) }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn btc_rebroadcast_rejects_an_unknown_transaction() {
    let state = AppState::new();
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.btc_wallet.write().await = Some(vtorrent_btc::wallet::BtcWallet::with_network(
        [7u8; 64],
        bitcoin::Network::Regtest,
    ));
    let app = build_router(state);
    let (status, _) = post_json(
        app,
        "/api/v1/btc/rebroadcast",
        serde_json::json!({ "txid": "00".repeat(32) }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn btc_fund_requires_an_unlocked_wallet() {
    let app = build_router(AppState::new());
    let (status, _) = post_json(
        app,
        "/api/v1/swap/btc-fund",
        serde_json::json!({ "order_id": "00".repeat(32), "btc_refund_address": "bcrt1qtest" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[test]
fn constant_time_eq_matches_and_rejects() {
    assert!(super::constant_time_eq("secret-key", "secret-key"));
    assert!(!super::constant_time_eq("secret-key", "secret-kez"));
    assert!(!super::constant_time_eq("secret-key", "secret"));
    assert!(!super::constant_time_eq("secret", "secret-key"));
    assert!(!super::constant_time_eq("", "secret-key"));
    assert!(super::constant_time_eq("", ""));
}

/// Regression: every handler added in the feature batch must be **routed**.
///
/// A handler can exist and compile while its `.route(...)` was never wired
/// (a silent no-op edit), leaving the endpoint unreachable (404). This test
/// asserts each returns something other than 404.
#[tokio::test]
async fn test_feature_endpoints_are_routed() {
    // (method, uri) — GET endpoints.
    let gets = [
        "/api/v1/earnings/summary",
        "/api/v1/staking/health",
        "/api/v1/diagnostics",
        "/api/v1/deployments",
        "/api/v1/governance/params",
        "/api/v1/governance/proposals",
        "/api/v1/governance/locks",
        "/api/v1/wallet/contacts",
        "/api/v1/wallet/notes",
        "/api/v1/wallet/export",
        "/api/v1/wallet/statement",
        "/api/v1/swap/deadlines",
    ];
    for uri in gets {
        let app = build_router(AppState::new());
        let (status, _) = get(app, uri).await;
        assert_ne!(status, StatusCode::NOT_FOUND, "GET {uri} is not routed");
    }

    // POST endpoints (empty body is fine — we only assert it is routed, not 404).
    let posts = [
        "/api/v1/wallet/preview",
        "/api/v1/wallet/consolidation/quote",
        "/api/v1/wallet/consolidation",
        "/api/v1/wallet/sign-message",
        "/api/v1/wallet/verify-message",
        "/api/v1/wallet/cold-stake",
        "/api/v1/wallet/payment-request",
    ];
    for uri in posts {
        let app = build_router(AppState::new());
        let (status, _) = post_json(app, uri, serde_json::json!({})).await;
        assert_ne!(status, StatusCode::NOT_FOUND, "POST {uri} is not routed");
    }
}

#[tokio::test]
async fn sensitive_read_routes_require_api_key() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("test-key".into());
    let app = build_router(state);
    for uri in [
        "/api/v1/btc/status",
        "/api/v1/btc/address",
        "/api/v1/torrent/sessions",
        "/api/v1/peers",
    ] {
        let (status, _) = get(app.clone(), uri).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[cfg(feature = "test-util")]
#[tokio::test]
async fn test_test_miner_requires_api_key() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("test-key".into());
    let app = build_router(state);
    let (status, _) = post_json(
        app,
        "/api/v1/blockchain/mine",
        serde_json::json!({"address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn metrics_export_alert_dependencies() {
    let app = build_router(AppState::new());
    let (status, body) = get_text(app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    for name in [
        "vtorrent_best_peer_height",
        "vtorrent_btc_best_height",
        "vtorrent_btc_synced",
        "vtorrent_process_rss_bytes",
    ] {
        assert!(
            body.lines()
                .any(|line| line.starts_with(&format!("{name} "))),
            "alert dependency {name} is not exported"
        );
    }
}

#[tokio::test]
async fn websocket_requires_api_key_when_configured() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("test-key".into());
    let app = build_router(state);
    let token_app = app.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let missing = tokio_tungstenite::connect_async(format!("ws://{address}/ws")).await;
    assert!(
        missing.is_err(),
        "unauthenticated WebSocket upgrade must be rejected"
    );

    let query =
        tokio_tungstenite::connect_async(format!("ws://{address}/ws?api_key=test-key")).await;
    assert!(query.is_err(), "query-string API keys must be rejected");

    let response = token_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ws-token")
                .header("x-api-key", "test-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let token = body["token"].as_str().expect("token in response");

    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{address}/ws?token={token}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Origin", "http://tauri.localhost".parse().unwrap());
    let authorized = tokio_tungstenite::connect_async(request).await;
    assert!(
        authorized.is_ok(),
        "authorized WebSocket upgrade must succeed"
    );
    drop(authorized);

    let reuse = tokio_tungstenite::connect_async(format!("ws://{address}/ws?token={token}")).await;
    assert!(reuse.is_err(), "WebSocket tokens must be single-use");
    server.abort();
}

// A cheap liveness probe. Every other probe is either authenticated or does
// real work: `/api/v1/info` needs the API key on a public bind, takes three
// locks, and computes sync state. A probe must be unauthenticated (systemd,
// Docker, and load balancers have no key), must not touch the wallet, and must
// stay cheap under a tight interval.
#[tokio::test]
async fn health_is_unauthenticated_and_reports_the_tip() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("secret".into());
    let (status, body) = get(build_router(state), "/health").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "health must not require the API key"
    );
    assert_eq!(body["status"], "ok");
    assert!(
        body["height"].is_u64(),
        "health should report the tip height: {body}"
    );
}

#[tokio::test]
async fn health_leaks_no_operational_detail() {
    let (status, body) = get(build_router(AppState::new()), "/health").await;
    assert_eq!(status, StatusCode::OK);
    // A public endpoint gets exactly two facts; no version, peers, wallet, or
    // path detail that would help map a deployment.
    let object = body.as_object().expect("health returns an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["height", "status"],
        "unexpected health fields: {keys:?}"
    );
}

fn testnet_state() -> AppState {
    let chain = Arc::new(tokio::sync::Mutex::new(
        vtorrent_node::chain::Chain::new_regtest_fast().unwrap(),
    ));
    let mempool = Arc::new(tokio::sync::Mutex::new(
        vtorrent_node::mempool::Mempool::new(1_000),
    ));
    let mut state = AppState::new_with_shared(chain, mempool);
    state.regtest = false;
    state.public_testnet = true;
    state.testnet_faucet = true;
    state
}

#[tokio::test]
async fn testnet_faucet_status_does_not_mint() {
    let state = testnet_state();
    let chain = state.chain.clone();
    let app = build_router(state);
    let (status, body) = get(app, "/api/v1/testnet/faucet").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    assert_eq!(
        body["drip_satoshis"].as_u64().unwrap(),
        100 * vtorrent_node::consensus::COIN
    );
    assert_eq!(body["global_remaining"].as_u64().unwrap(), 200);
    assert_eq!(chain.lock().await.best_height(), 0);
}

#[tokio::test]
async fn testnet_faucet_mints_once_per_address_and_respects_the_global_cap() {
    let state = testnet_state();
    let chain = state.chain.clone();
    let app = build_router(state);
    let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": address }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["amount_satoshis"].as_u64().unwrap(),
        100 * vtorrent_node::consensus::COIN
    );
    assert_eq!(body["block_height"].as_u64().unwrap(), 1);
    assert_eq!(body["txid"].as_str().unwrap().len(), 64);
    assert_eq!(chain.lock().await.best_height(), 1);

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": address }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("cooldown"), "{body}");
    assert_eq!(chain.lock().await.best_height(), 1);

    let state = testnet_state();
    {
        let mut faucet = state.testnet_faucet_state.lock().await;
        for _ in 0..crate::state::TESTNET_FAUCET_GLOBAL_LIMIT {
            faucet.global.push(tokio::time::Instant::now());
        }
    }
    let chain = state.chain.clone();
    let app = build_router(state);
    let (status, body) = post_json(
        app,
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("daily cap"), "{body}");
    assert_eq!(chain.lock().await.best_height(), 0);
}

#[tokio::test]
async fn testnet_faucet_is_forbidden_outside_the_public_profile() {
    let app = build_router(AppState::new());
    let (status, _) = get(app, "/api/v1/testnet/faucet").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn testnet_faucet_stays_public_while_sensitive_routes_require_the_key() {
    let mut state = testnet_state();
    state.rpc_api_key = Some("s3cret".into());
    let app = build_router(state);
    let (status, _) = get(app.clone(), "/api/v1/testnet/faucet").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = get(app, "/api/v1/wallet/addresses").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn testnet_faucet_mints_to_a_q_address_in_one_block() {
    let state = testnet_state();
    let chain = state.chain.clone();
    let app = build_router(state);
    let pq = vtorrent_pq::PqKeypair::from_seed([1u8; 32]);
    let q_address = pq.address().encode();
    let expected_script = vtorrent_script::build_p2pqh(&pq.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": q_address.clone() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["block_height"].as_u64().unwrap(), 1);
    {
        let chain = chain.lock().await;
        assert_eq!(chain.best_height(), 1);
        let block = chain.get_block_at_height(1).expect("faucet block");
        assert_eq!(
            block.transactions[0].outputs[0].script_pubkey,
            expected_script
        );
    }

    let (status, body) = post_json(
        app,
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": q_address }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("cooldown"), "{body}");
    assert_eq!(chain.lock().await.best_height(), 1);
}

#[tokio::test]
async fn testnet_faucet_q_drip_is_spendable_by_the_hot_wallet_pq_key() {
    let state = testnet_state();
    let mempool = state.mempool.clone();
    let app = build_router(state);
    let wif = "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS";
    let pq = vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(wif));
    let q_address = pq.address().encode();

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({ "wif": wif, "passphrase": "testpassphrase" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({ "passphrase": "testpassphrase", "timeout_secs": 300 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": q_address.clone() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let faucet_txid: [u8; 32] = hex::decode(body["txid"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();

    let (status, body) = get(app.clone(), "/api/v1/wallet/addresses").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pq_entry = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["address"] == q_address.as_str())
        .expect("Q address is listed");
    assert_eq!(
        pq_entry["balance"].as_u64().unwrap(),
        100 * vtorrent_node::consensus::COIN,
        "the Q faucet drip must be visible in the address balance"
    );

    let (status, body) = get(
        app.clone(),
        &format!("/api/v1/wallet/utxos?address={q_address}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total_satoshis"].as_u64().unwrap(),
        100 * vtorrent_node::consensus::COIN,
        "the Q faucet drip must be listed as a spendable UTXO"
    );

    let (status, body) = get(app.clone(), "/api/v1/wallet/balance").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["confirmed"].as_u64().unwrap(),
        100 * vtorrent_node::consensus::COIN,
        "the Q faucet drip must count toward the confirmed balance"
    );

    let (status, body) = post_json(
        app,
        "/api/v1/wallet/send",
        serde_json::json!({
            "to_address": "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT",
            "amount_satoshis": 50 * vtorrent_node::consensus::COIN,
            "passphrase": "testpassphrase"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["txid"].as_str().unwrap().len(), 64);

    let mempool = mempool.lock().await;
    let txs = mempool.get_transactions();
    assert_eq!(txs.len(), 1);
    let tx = &txs[0];
    assert_eq!(tx.inputs.len(), 1);
    assert_eq!(
        tx.inputs[0].prev_txid, faucet_txid,
        "the send must spend the Q-address faucet coinbase"
    );
    assert!(
        !tx.auth.is_empty(),
        "spending a P2PQH output must carry an ML-DSA auth entry"
    );
}

#[tokio::test]
async fn testnet_faucet_rejects_a_non_vtr_address_without_minting() {
    let state = testnet_state();
    let chain = state.chain.clone();
    let app = build_router(state);
    let (status, body) = post_json(
        app,
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": "bc1qnotavtorrentaddress" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("Invalid address"), "{body}");
    assert_eq!(chain.lock().await.best_height(), 0);
}

fn v_address(seed: u8) -> String {
    let key = vtorrent_core::keys::PrivateKey::from_bytes([seed; 32], true).unwrap();
    let pubkey = key.public_key().unwrap();
    vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string()
}

#[tokio::test]
async fn testnet_faucet_enforces_the_per_ip_cap_behind_a_trusted_proxy() {
    let mut state = testnet_state();
    state.testnet_faucet_trust_proxy = true;
    let chain = state.chain.clone();
    let app = build_router(state);
    let headers = [("x-forwarded-for", "203.0.113.9")];

    for seed in 1..=3u8 {
        let (status, body) = post_json_from(
            app.clone(),
            "/api/v1/testnet/faucet",
            serde_json::json!({ "address": v_address(seed) }),
            &headers,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = post_json_from(
        app,
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": v_address(4) }),
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("per-IP"), "{body}");
    assert_eq!(chain.lock().await.best_height(), 3);
}

#[tokio::test]
async fn public_testnet_does_not_enable_the_legacy_faucet() {
    let mut state = testnet_state();
    state.regtest = false;
    let app = build_router(state);
    let (status, _) = post_json(
        app,
        "/api/v1/faucet",
        serde_json::json!({ "address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn testnet_faucet_metrics_record_claims_and_remaining_budget() {
    let state = testnet_state();
    let app = build_router(state);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/testnet/faucet",
        serde_json::json!({ "address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = get_text(app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("vtorrent_testnet_faucet_claims_total{process_start_time=")
            && body.lines().any(
                |line| line.starts_with("vtorrent_testnet_faucet_claims_total")
                    && line.ends_with(" 1")
            ),
        "{body}"
    );
    assert!(
        body.lines()
            .any(|line| line == "vtorrent_testnet_faucet_global_remaining 199"),
        "{body}"
    );
}

#[tokio::test]
async fn wallet_history_activity_export_include_pq_address() {
    let key = vtorrent_pq::PqKeypair::from_seed([17u8; 32]);
    let address = key.address().encode();
    let script = vtorrent_script::build_p2pqh(&key.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();
    let state = AppState::new_with_shared(
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::chain::Chain::new_regtest().unwrap(),
        )),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    *state.wallet_pq_address.write().await = Some(address);
    let amount = 7 * vtorrent_node::consensus::COIN;
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, amount)
            .unwrap();
    }
    let app = build_router(state);

    let (status, transactions) = get(app.clone(), "/api/v1/wallet/transactions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(transactions.as_array().unwrap().len(), 1);
    assert_eq!(transactions[0]["amount_satoshis"].as_u64(), Some(amount));
    assert_eq!(transactions[0]["tx_type"], "receive");

    let (status, activity) = get(app.clone(), "/api/v1/wallet/activity").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(activity[0]["amount_satoshis"].as_u64(), Some(amount));
    assert_eq!(activity[0]["tx_type"], "receive");

    let (status, export) = get_text(app, "/api/v1/wallet/export?format=json").await;
    assert_eq!(status, StatusCode::OK);
    let items: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["amount_sats"].as_u64(), Some(amount));
}

#[tokio::test]
async fn wallet_history_activity_export_include_cold_stake_script() {
    let script = vtorrent_script::standard::build_p2cs(&[1u8; 20], &[2u8; 20], 0)
        .unwrap()
        .as_bytes()
        .to_vec();
    let state = AppState::new_with_shared(
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::chain::Chain::new_regtest().unwrap(),
        )),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    state
        .cold_stake_scripts
        .write()
        .await
        .insert(script.clone());
    let amount = 5 * vtorrent_node::consensus::COIN;
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, amount)
            .unwrap();
    }
    let app = build_router(state);

    let (status, transactions) = get(app.clone(), "/api/v1/wallet/transactions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(transactions.as_array().unwrap().len(), 1);
    assert_eq!(transactions[0]["amount_satoshis"].as_u64(), Some(amount));

    let (status, activity) = get(app.clone(), "/api/v1/wallet/activity").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(activity[0]["amount_satoshis"].as_u64(), Some(amount));

    let (status, export) = get_text(app, "/api/v1/wallet/export?format=json").await;
    assert_eq!(status, StatusCode::OK);
    let items: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["amount_sats"].as_u64(), Some(amount));
}

#[tokio::test]
async fn wallet_history_loads_persisted_cold_stake_scripts_only_when_unlocked() {
    let dir = tempfile::tempdir().unwrap();
    let wallet_path = dir.path().join("wallet.json");
    let script = vtorrent_script::standard::build_p2cs(&[1u8; 20], &[2u8; 20], 0)
        .unwrap()
        .as_bytes()
        .to_vec();
    vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &script).unwrap();
    let mut state = AppState::new_with_shared(
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::chain::Chain::new_regtest().unwrap(),
        )),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    state.wallet_path = Some(wallet_path);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let amount = 5 * vtorrent_node::consensus::COIN;
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, amount)
            .unwrap();
    }
    let app = build_router(state.clone());

    let (status, transactions) = get(app.clone(), "/api/v1/wallet/transactions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(transactions.as_array().unwrap().len(), 1);
    assert_eq!(transactions[0]["amount_satoshis"].as_u64(), Some(amount));
    let (status, activity) = get(app.clone(), "/api/v1/wallet/activity").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(activity[0]["amount_satoshis"].as_u64(), Some(amount));
    let (status, export) = get_text(app.clone(), "/api/v1/wallet/export?format=json").await;
    assert_eq!(status, StatusCode::OK);
    let items: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);

    state.lock_wallet().await;
    let (status, transactions) = get(app, "/api/v1/wallet/transactions").await;
    assert_eq!(status, StatusCode::OK);
    assert!(transactions.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn wallet_statement_reports_period_flows_and_deterministic_exports() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.wallet_path = Some(dir.path().join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([9u8; 32], true)
        .unwrap()
        .to_wif(198);
    let (status, imported) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({"wif": wif, "passphrase": "statement-pass"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let address = imported["address"].as_str().unwrap().to_string();
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "statement-pass", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let receive_amount = 100_000_000u64;
    state
        .chain
        .lock()
        .await
        .mint_to_address(&address, receive_amount)
        .unwrap();
    let t_receive = state
        .chain
        .lock()
        .await
        .get_header_at_height(1)
        .unwrap()
        .timestamp;

    let external = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    let send_amount = 10_000_000u64;
    let (status, sent) = post_json(
        app.clone(),
        "/api/v1/wallet/send",
        serde_json::json!({
            "to_address": external,
            "amount_satoshis": send_amount,
            "passphrase": "statement-pass"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let send_txid = sent["txid"].as_str().unwrap().to_string();
    let fee = sent["fee_satoshis"].as_u64().unwrap();
    let producer_script = vtorrent_wallet::tx_builder::output_script_for_address(external).unwrap();
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(
            &mut chain,
            &mut mempool,
            &producer_script,
            vtorrent_node::consensus::COIN,
        )
        .unwrap();
    }
    let t_send = state
        .chain
        .lock()
        .await
        .get_header_at_height(2)
        .unwrap()
        .timestamp;
    assert!(t_send > t_receive);

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/contacts",
        serde_json::json!({"name": "Bob", "address": external}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/notes",
        serde_json::json!({"txid": send_txid, "note": "lunch"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, first_json) = get_text(app.clone(), "/api/v1/wallet/statement").await;
    assert_eq!(status, StatusCode::OK);
    let (_, second_json) = get_text(app.clone(), "/api/v1/wallet/statement").await;
    assert_eq!(
        first_json, second_json,
        "statement JSON must be deterministic"
    );
    let statement: serde_json::Value = serde_json::from_str(&first_json).unwrap();
    assert_eq!(statement["from"], serde_json::Value::Null);
    assert_eq!(statement["to"], serde_json::Value::Null);
    assert_eq!(statement["as_of_height"], 2);
    assert_eq!(statement["opening_balance_sats"], 0);
    assert_eq!(statement["total_in_sats"], receive_amount);
    assert_eq!(statement["total_out_sats"], send_amount);
    assert_eq!(statement["total_fees_sats"], fee);
    assert_eq!(
        statement["closing_balance_sats"].as_i64().unwrap(),
        receive_amount as i64 - send_amount as i64 - fee as i64
    );
    let txs = statement["transactions"].as_array().unwrap();
    assert_eq!(txs.len(), 2);
    assert_eq!(txs[0]["category"], "receive");
    assert_eq!(txs[1]["category"], "send");
    assert_eq!(txs[1]["counterparty"], "Bob");
    assert_eq!(txs[1]["note"], serde_json::Value::Null);
    assert_eq!(txs[1]["direction"], "out");
    assert_eq!(txs[1]["amount_sats"], send_amount);
    assert_eq!(txs[1]["fee_sats"], fee);

    let ranged = format!("/api/v1/wallet/statement?from={t_send}&to={t_send}&include_notes=1");
    let (status, ranged_json) = get_text(app.clone(), &ranged).await;
    assert_eq!(status, StatusCode::OK);
    let ranged_statement: serde_json::Value = serde_json::from_str(&ranged_json).unwrap();
    assert_eq!(
        ranged_statement["opening_balance_sats"].as_i64().unwrap(),
        receive_amount as i64
    );
    assert_eq!(ranged_statement["total_in_sats"], 0);
    assert_eq!(ranged_statement["total_out_sats"], send_amount);
    assert_eq!(ranged_statement["total_fees_sats"], fee);
    assert_eq!(
        ranged_statement["closing_balance_sats"].as_i64().unwrap(),
        receive_amount as i64 - send_amount as i64 - fee as i64
    );
    let ranged_txs = ranged_statement["transactions"].as_array().unwrap();
    assert_eq!(ranged_txs.len(), 1);
    assert_eq!(ranged_txs[0]["txid"], send_txid);
    assert_eq!(ranged_txs[0]["note"], "lunch");

    let csv_url =
        format!("/api/v1/wallet/statement?from={t_send}&to={t_send}&format=csv&include_notes=1");
    let (status, csv_first) = get_text(app.clone(), &csv_url).await;
    assert_eq!(status, StatusCode::OK);
    let (_, csv_second) = get_text(app.clone(), &csv_url).await;
    assert_eq!(csv_first, csv_second, "statement CSV must be deterministic");
    assert_eq!(
        csv_first.lines().next().unwrap(),
        "date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note"
    );
    assert_eq!(csv_first.lines().count(), 2);
    assert!(csv_first.contains(&send_txid));
    assert!(csv_first.contains(",out,Bob,"));
    assert!(csv_first.contains(",send,lunch"));

    let (status, _) = get_text(
        app.clone(),
        &format!(
            "/api/v1/wallet/statement?from={t_receive}&to={}",
            t_receive - 1
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = get_text(app, "/api/v1/wallet/statement?format=pdf").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn payment_requests_prefer_exact_amount_attribution() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.wallet_path = Some(dir.path().join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";

    let (status, open) = post_json(
        app.clone(),
        "/api/v1/wallet/payment-request",
        serde_json::json!({"address": address}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{open}");
    let open_id = open["request"]["id"].as_str().unwrap().to_string();
    let (status, exact) = post_json(
        app.clone(),
        "/api/v1/wallet/payment-request",
        serde_json::json!({"address": address, "amount_sats": 5_000_000}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exact}");
    let exact_id = exact["request"]["id"].as_str().unwrap().to_string();

    let script = vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, 5_000_000)
            .unwrap();
    }
    let (status, listed) = get(app.clone(), "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    let requests = listed.as_array().unwrap();
    let exact_row = requests.iter().find(|row| row["id"] == exact_id).unwrap();
    let open_row = requests.iter().find(|row| row["id"] == open_id).unwrap();
    assert_eq!(exact_row["status"], "paid");
    assert_eq!(exact_row["received_sats"], 5_000_000);
    assert_eq!(open_row["status"], "pending");
    assert_eq!(open_row["received_sats"], 0);
    assert!(open_row["matched_txid"].is_null());
}

#[tokio::test]
async fn payment_requests_match_on_time_payment_after_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let wallet_path = dir.path().join("wallet.json");
    let mut state = AppState::new();
    state.wallet_path = Some(wallet_path.clone());
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let now = vtorrent_core::time::now_secs();
    let store = serde_json::json!({
        "version": 1,
        "requests": [{
            "id": "req-expired",
            "address": address,
            "amount_sats": 5_000_000,
            "label": null,
            "message": null,
            "created_at": now - 100,
            "expires_at": now - 10,
            "status": "pending",
            "matched_txid": null,
            "received_sats": 0
        }]
    });
    std::fs::write(
        wallet_path.with_file_name("payment_requests.json"),
        serde_json::to_vec(&store).unwrap(),
    )
    .unwrap();

    let (status, listed) = get(app.clone(), "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["status"], "expired");

    let script = vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
    {
        use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
        let mut chain = state.chain.lock().await;
        let prev_hash = chain.best_hash().unwrap();
        let prev_header = chain
            .get_header_at_height(chain.best_height())
            .unwrap()
            .clone();
        let height = chain.best_height() + 1;
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0; 32],
                prev_vout: u32::MAX,
                script_sig: vec![height as u8],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 5_000_000,
                script_pubkey: script,
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: (now - 20) as u32,
                bits: vtorrent_node::genesis::GENESIS_BITS,
                nonce: height,
                stake_modifier: vtorrent_node::consensus::compute_stake_modifier(
                    prev_header.stake_modifier,
                    &prev_hash,
                ),
            },
            transactions: vec![coinbase],
        };
        block.header.merkle_root = block.compute_merkle_root();
        chain.add_block(block).unwrap();
    }

    let (status, listed) = get(app, "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["status"], "paid");
    assert_eq!(listed[0]["received_sats"], 5_000_000);
    assert!(listed[0]["matched_txid"].is_string());
}

#[tokio::test]
async fn wallet_consolidation_quote_and_confirm_sweep_dust() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.wallet_path = Some(dir.path().join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([12u8; 32], true)
        .unwrap()
        .to_wif(198);
    let (status, imported) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({"wif": wif, "passphrase": "consolidation-passphrase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let address = imported["address"].as_str().unwrap().to_string();
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "consolidation-passphrase", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let locked_txid = {
        let mut chain = state.chain.lock().await;
        chain.mint_to_address(&address, 60_000_000).unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
        let locked_txid = chain.mint_to_address(&address, 60_000_000).unwrap();
        chain.set_governance_test_activation(0);
        chain.governance.locked_utxos.insert(
            (locked_txid, 0),
            vtorrent_node::governance::VoteLock {
                txid: locked_txid,
                vout: 0,
                unlock_height: 100,
                voter: address.clone(),
                proposal_id: [0u8; 8],
                voting_origin: ([0u8; 32], 0),
                voting_value: 60_000_000,
                voting_origin_height: 0,
            },
        );
        locked_txid
    };

    let (status, quote) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation/quote",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    assert_eq!(quote["destination"], address);
    assert_eq!(quote["input_count"], 2, "locked dust is excluded");
    assert_eq!(quote["input_sats"], 120_000_000);
    assert_eq!(quote["meets_minimum"], true);
    assert!(quote["quote_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(quote["expires_at"].as_u64().unwrap() > vtorrent_core::time::now_secs());
    let quote_id = quote["quote_id"].as_str().unwrap().to_string();
    let output_sats = quote["output_sats"].as_u64().unwrap();
    assert!(output_sats >= 100_000_000);
    assert!(output_sats < 120_000_000);
    assert!(quote["fee_sats"].as_u64().unwrap() > 0);

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({"quote_id": quote_id, "passphrase": "consolidation-passphrase", "confirm": false}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({"quote_id": "wrong-quote", "passphrase": "consolidation-passphrase", "confirm": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({"quote_id": quote_id, "passphrase": "wrong-passphrase", "confirm": true}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, result) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({"quote_id": quote_id, "passphrase": "consolidation-passphrase", "confirm": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let txid = result["txid"].as_str().unwrap().to_string();
    assert_eq!(result["input_count"], 2);
    assert_eq!(result["output_sats"], output_sats);
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    {
        let mempool = state.mempool.lock().await;
        let tx = mempool.get_transaction(&txid_bytes).unwrap();
        assert_eq!(tx.inputs.len(), 2);
        assert!(!tx
            .inputs
            .iter()
            .any(|input| input.prev_txid == locked_txid && input.prev_vout == 0));
        assert_eq!(tx.outputs.len(), 1);
        assert_eq!(tx.outputs[0].value, output_sats);
        assert_eq!(
            tx.outputs[0].script_pubkey,
            vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap()
        );
    }
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({"quote_id": quote_id, "passphrase": "consolidation-passphrase", "confirm": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "quote is single-use");
    let (status, _) = post_json(
        app,
        "/api/v1/wallet/consolidation/quote",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wallet_consolidation_rejects_stale_quote() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.wallet_path = Some(dir.path().join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([13u8; 32], true)
        .unwrap()
        .to_wif(198);
    let (status, imported) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({"wif": wif, "passphrase": "stale-quote-passphrase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let address = imported["address"].as_str().unwrap().to_string();
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "stale-quote-passphrase", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    {
        let mut chain = state.chain.lock().await;
        chain.mint_to_address(&address, 60_000_000).unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
    }
    let (status, quote) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation/quote",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let old_quote_id = quote["quote_id"].as_str().unwrap().to_string();
    {
        let mut chain = state.chain.lock().await;
        chain.mint_to_address(&address, 60_000_000).unwrap();
    }
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation",
        serde_json::json!({
            "quote_id": old_quote_id,
            "passphrase": "stale-quote-passphrase",
            "confirm": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, fresh) = post_json(
        app.clone(),
        "/api/v1/wallet/consolidation/quote",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["input_count"], 3);
    let (status, result) = post_json(
        app,
        "/api/v1/wallet/consolidation",
        serde_json::json!({
            "quote_id": fresh["quote_id"],
            "passphrase": "stale-quote-passphrase",
            "confirm": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["input_count"], 3);
}

#[tokio::test]
async fn stake_health_endpoint_reports_wallet_utxo_maturity() {
    let state = AppState::new();
    let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    *state.wallet_change_address.write().await = Some(address.to_string());
    {
        let mut chain = state.chain.lock().await;
        chain
            .mint_to_address(address, 2 * vtorrent_node::consensus::COIN)
            .unwrap();
    }
    let app = build_router(state);
    let (status, body) = get(app.clone(), "/api/v1/staking/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["address"], address);
    assert_eq!(body["immature_utxos"], 1);
    assert_eq!(body["eligible_utxos"], 0);
    assert_eq!(body["dust_utxos"], 0);
    assert_eq!(body["utxos"][0]["status"], "immature");
    assert!(body["utxos"][0]["seconds_until_eligible"].as_u64().unwrap() > 0);
    assert!(body["consolidation"]["timing_guidance"]
        .as_str()
        .unwrap()
        .contains("after a successful stake"));
}

#[tokio::test]
async fn swap_import_btc_funding_route_requires_api_key_when_configured() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("test-key".into());
    let app = build_router(state);
    let body = serde_json::json!({
        "order_id": "00".repeat(32),
        "btc_funding_txid": "11".repeat(32),
        "btc_refund_address": "bcrt1qtest",
        "btc_expiry": 1_800_000_000u32,
    });
    let (status, _) = post_json(app.clone(), "/api/v1/swap/import-btc-funding", body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/swap/import-btc-funding")
                .header("content-type", "application/json")
                .header("x-api-key", "test-key")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wallet_change_passphrase_reencrypts_persisted_wallet_and_requires_current_auth() {
    let dir = tempfile::tempdir().unwrap();
    let wallet_path = dir.path().join("wallet.json");
    let mut state = AppState::new();
    state.wallet_path = Some(wallet_path.clone());
    let app = build_router(state.clone());
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([6u8; 32], true)
        .unwrap()
        .to_wif(198);
    let (status, imported) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({"wif": wif, "passphrase": "old-passphrase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let address = imported["address"].as_str().unwrap().to_string();

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/change-passphrase",
        serde_json::json!({
            "current_passphrase": "wrong-passphrase",
            "new_passphrase": "new-passphrase",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/change-passphrase",
        serde_json::json!({
            "current_passphrase": "old-passphrase",
            "new_passphrase": "short",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "old-passphrase", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = post_json(
        app.clone(),
        "/api/v1/wallet/change-passphrase",
        serde_json::json!({
            "current_passphrase": "old-passphrase",
            "new_passphrase": "new-passphrase",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);

    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&wallet_path).unwrap()).unwrap();
    let encrypted: vtorrent_wallet::encryption::EncryptedWallet =
        serde_json::from_value(persisted["wallet"].clone()).unwrap();
    assert!(vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "old-passphrase").is_err());
    let plaintext =
        vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "new-passphrase").unwrap();
    assert!(!plaintext.is_empty());

    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "old-passphrase", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": "new-passphrase", "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, addresses) = get(app, "/api/v1/wallet/addresses").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(addresses["addresses"][0]["address"], address);
}

#[tokio::test]
async fn payment_requests_persist_and_match_confirmed_payments_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state.wallet_path = Some(dir.path().join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";

    let (status, created) = post_json(
        app.clone(),
        "/api/v1/wallet/payment-request",
        serde_json::json!({"address": address, "amount_sats": 5_000_000}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["request"]["status"], "pending");
    assert!(created["uri"].as_str().unwrap().contains("req=req-"));
    let first_id = created["request"]["id"].as_str().unwrap().to_string();

    let (status, listed) = get(app.clone(), "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["id"], first_id);
    assert_eq!(listed[0]["status"], "pending");

    let script = vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, 5_000_000)
            .unwrap();
    }
    let (status, listed) = get(app.clone(), "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["status"], "paid");
    assert_eq!(listed[0]["received_sats"], 5_000_000);
    assert!(listed[0]["matched_txid"].is_string());

    let (status, created) = post_json(
        app.clone(),
        "/api/v1/wallet/payment-request",
        serde_json::json!({"address": address, "amount_sats": 7_000_000}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let second_id = created["request"]["id"].as_str().unwrap().to_string();
    {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut mempool, &script, 6_000_000)
            .unwrap();
    }
    let (status, listed) = get(app.clone(), "/api/v1/wallet/payment-requests").await;
    assert_eq!(status, StatusCode::OK);
    let second = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["id"] == second_id)
        .unwrap();
    assert_eq!(second["status"], "underpaid");
    assert_eq!(second["received_sats"], 6_000_000);
    let first = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["id"] == first_id)
        .unwrap();
    assert_eq!(first["status"], "paid");
    let (status, _) = post_json(
        app,
        "/api/v1/wallet/payment-request",
        serde_json::json!({"address": address, "req": first_id}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

const MULTI_KEY_PASS: &str = "multi-key-passphrase";

fn multi_key_identity(byte: u8) -> (String, String, String) {
    let key = vtorrent_core::keys::PrivateKey::from_bytes([byte; 32], true).unwrap();
    let wif = key.to_wif(198);
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
        &key.public_key().unwrap().serialize(),
    )
    .unwrap();
    let pq_address =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&wif))
            .address()
            .encode();
    (wif, address, pq_address)
}

async fn multi_key_fixture(
    dir: &std::path::Path,
) -> (AppState, axum::Router, String, String, String, String) {
    let mut state = AppState::new();
    state.wallet_path = Some(dir.join("wallet.json"));
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let app = build_router(state.clone());
    let (primary_wif, _primary_address, _) = multi_key_identity(31);
    let (extra_wif, extra_address, extra_pq) = multi_key_identity(32);
    let (status, imported) = post_json(
        app.clone(),
        "/api/v1/wallet/import",
        serde_json::json!({"wif": primary_wif, "passphrase": MULTI_KEY_PASS}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/unlock",
        serde_json::json!({"passphrase": MULTI_KEY_PASS, "timeout_secs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, added) = post_json(
        app.clone(),
        "/api/v1/wallet/address/import",
        serde_json::json!({"wif": extra_wif, "passphrase": MULTI_KEY_PASS}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["address"], extra_address);
    assert_eq!(added["pq_address"], extra_pq);
    (
        state,
        app,
        imported["address"].as_str().unwrap().to_string(),
        extra_wif,
        extra_address,
        extra_pq,
    )
}

#[tokio::test]
async fn chat_identity_selection_accepts_only_owned_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let (_state, app, primary, _extra_wif, extra, _extra_pq) = multi_key_fixture(dir.path()).await;

    let (status, initial) = get(app.clone(), "/api/v1/chat/identity").await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert!(initial["address"].is_null());
    assert_eq!(initial["primary_address"], primary);

    let (status, selected) = post_json(
        app.clone(),
        "/api/v1/chat/identity",
        serde_json::json!({"address": extra}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{selected}");
    assert_eq!(selected["address"], extra);
    let (status, current) = get(app.clone(), "/api/v1/chat/identity").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current["address"], extra);

    let (_foreign_wif, foreign, _) = multi_key_identity(33);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/chat/identity",
        serde_json::json!({"address": foreign}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, removed) = post_json(
        app.clone(),
        "/api/v1/wallet/address/remove",
        serde_json::json!({"address": extra, "passphrase": MULTI_KEY_PASS}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    let (status, after_removal) = get(app.clone(), "/api/v1/chat/identity").await;
    assert_eq!(status, StatusCode::OK);
    assert!(after_removal["address"].is_null());

    let (status, reset) = post_json(
        app,
        "/api/v1/chat/identity",
        serde_json::json!({"address": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reset}");
    assert!(reset["address"].is_null());
}

#[tokio::test]
async fn multi_key_sign_message_and_governance_use_extra_address() {
    let dir = tempfile::tempdir().unwrap();
    let (state, app, _primary, _extra_wif, extra, _extra_pq) = multi_key_fixture(dir.path()).await;

    let (status, signed) = post_json(
        app.clone(),
        "/api/v1/wallet/sign-message",
        serde_json::json!({
            "message": "multi-key proof",
            "passphrase": MULTI_KEY_PASS,
            "address": extra,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{signed}");
    assert_eq!(signed["address"], extra);

    let (_foreign_wif, foreign, _) = multi_key_identity(33);
    let (status, _) = post_json(
        app.clone(),
        "/api/v1/wallet/sign-message",
        serde_json::json!({
            "message": "foreign proof",
            "passphrase": MULTI_KEY_PASS,
            "address": foreign,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let deposit_utxo = state
        .chain
        .lock()
        .await
        .mint_to_address(&extra, 150 * vtorrent_node::consensus::COIN)
        .unwrap();
    let (status, proposal) = post_json(
        app.clone(),
        "/api/v1/governance/propose",
        serde_json::json!({
            "param": "TargetBlockTime",
            "new_value": 30,
            "voting_blocks": 2880,
            "activation_delay_blocks": 2016,
            "passphrase": MULTI_KEY_PASS,
            "address": extra,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{proposal}");
    let txid: [u8; 32] = hex::decode(proposal["txid"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let tx = state
        .mempool
        .lock()
        .await
        .get_transaction(&txid)
        .unwrap()
        .clone();
    assert!(tx
        .inputs
        .iter()
        .any(|input| input.prev_txid == deposit_utxo && input.prev_vout == 0));
    let extra_script = vtorrent_wallet::tx_builder::output_script_for_address(&extra).unwrap();
    assert!(tx
        .outputs
        .iter()
        .any(|output| output.script_pubkey == extra_script));

    let vote_utxo = state
        .chain
        .lock()
        .await
        .mint_to_address(&extra, 5 * vtorrent_node::consensus::COIN)
        .unwrap();
    let (status, vote) = post_json(
        app.clone(),
        "/api/v1/governance/vote",
        serde_json::json!({
            "proposal_id": proposal["proposal_id"],
            "choice": "yes",
            "passphrase": MULTI_KEY_PASS,
            "address": extra,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vote}");
    let vote_txid: [u8; 32] = hex::decode(vote["txid"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let vote_tx = state
        .mempool
        .lock()
        .await
        .get_transaction(&vote_txid)
        .unwrap()
        .clone();
    assert!(vote_tx
        .inputs
        .iter()
        .any(|input| input.prev_txid == vote_utxo && input.prev_vout == 0));

    let (status, _) = post_json(
        app,
        "/api/v1/governance/propose",
        serde_json::json!({
            "param": "TargetBlockTime",
            "new_value": 30,
            "voting_blocks": 2880,
            "activation_delay_blocks": 2016,
            "passphrase": MULTI_KEY_PASS,
            "address": foreign,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn multi_key_dex_order_and_cancel_accept_extra_maker_address() {
    let dir = tempfile::tempdir().unwrap();
    let (_state, app, _primary, _extra_wif, extra, extra_pq) = multi_key_fixture(dir.path()).await;

    let (status, order) = post_json(
        app.clone(),
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": extra,
            "offer_asset": "VTR",
            "offer_amount_satoshis": 1_000_000,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": MULTI_KEY_PASS,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{order}");
    assert_eq!(order["maker_pq_address"], extra_pq);
    let order_id = order["order_id"].as_str().unwrap().to_string();
    let (status, orders) = get(app.clone(), "/api/v1/dex/orders").await;
    assert_eq!(status, StatusCode::OK);
    assert!(orders
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["id"] == order_id && entry["maker_address"] == extra));
    let (status, cancelled) = delete(app.clone(), &format!("/api/v1/dex/order/{order_id}")).await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");

    let (_foreign_wif, foreign, _) = multi_key_identity(33);
    let (status, _) = post_json(
        app,
        "/api/v1/dex/order",
        serde_json::json!({
            "maker_address": foreign,
            "offer_asset": "VTR",
            "offer_amount_satoshis": 1_000_000,
            "request_asset": "BTC",
            "request_amount_satoshis": 100_000,
            "expiry_secs": 3600,
            "passphrase": MULTI_KEY_PASS,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
