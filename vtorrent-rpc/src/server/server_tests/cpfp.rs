use super::*;
use serde_json::{json, Value};
use vtorrent_node::block::Transaction;

const QUOTE: &str = "/api/v1/wallet/cpfp/quote";
const CONFIRM: &str = "/api/v1/wallet/cpfp";

async fn parent(state: &AppState, address: &str) -> Transaction {
    payment(state, address, false).await
}

async fn payment(state: &AppState, address: &str, split: bool) -> Transaction {
    payment_with_rate(state, address, split, false, 9_999_000).await
}

async fn payment_with_rate(
    state: &AppState,
    address: &str,
    split: bool,
    high_rate: bool,
    amount: u64,
) -> Transaction {
    let (wif, source, _) = multi_key_identity(37);
    let mut chain = state.chain.lock().await;
    chain.mint_to_address(&source, amount + 1000).unwrap();
    let utxo = chain.get_utxos_for_address(&source).pop().unwrap();
    let mut tx = chain.get_block_at_height(utxo.height).unwrap().transactions[0].clone();
    tx.tx_type = vtorrent_node::block::TxType::Standard;
    tx.inputs[0].prev_txid = utxo.txid;
    tx.inputs[0].prev_vout = utxo.vout;
    tx.inputs[0].script_sig.clear();
    tx.outputs[0].value = amount;
    tx.outputs[0].script_pubkey =
        vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
    if split {
        tx.outputs[0].value /= 2;
        tx.outputs.push(tx.outputs[0].clone());
    }
    if high_rate {
        tx.outputs[0].value = utxo.value - (tx.serialized_size() as u64 + 105) * 9900;
    }
    let tx = vtorrent_wallet::tx_builder::sign_custom_transaction(tx, &[utxo], &wif).unwrap();
    state
        .mempool
        .lock()
        .await
        .admit_with_chain_fee(&chain, tx.clone())
        .unwrap();
    tx
}

fn poll(
    chain: &vtorrent_node::chain::Chain,
    pool: &vtorrent_node::mempool::Mempool,
    address: &String,
    parent: &Transaction,
) -> (Value, usize) {
    use crate::cpfp::{eligible_outputs, ELIGIBILITY_VISITS};
    ELIGIBILITY_VISITS.set(0);
    let rows = eligible_outputs(
        chain,
        pool,
        std::slice::from_ref(address),
        &hex::encode(parent.txid()),
    );
    (
        serde_json::to_value(rows).unwrap(),
        ELIGIBILITY_VISITS.take(),
    )
}

#[tokio::test]
async fn cpfp_poll_skips_unneeded_searches() {
    let state = testnet_state();
    let address = multi_key_identity(41).1;
    let p = parent(&state, &address).await;
    let chain = state.chain.lock().await;
    let pool = state.mempool.lock().await;
    let (foreign, foreign_visits) = poll(&chain, &pool, &multi_key_identity(42).1, &p);
    let (owned, large_visits) = poll(&chain, &pool, &address, &p);
    assert_eq!(foreign, json!([]));
    assert_eq!(owned[0]["maximum_fee_sats"], 1_710_000);
    assert_eq!(owned[0]["mixed"], Value::Null);
    assert_eq!((foreign_visits, large_visits), (0, 0));
}

#[tokio::test]
async fn cpfp_poll_fee_cap_boundary() {
    let address = multi_key_identity(41).1;
    for amount in [2_630_545, 2_630_546] {
        let state = testnet_state();
        let p = payment_with_rate(&state, &address, false, false, amount).await;
        let mut chain = state.chain.lock().await;
        chain.mint_to_address(&address, 20_000).unwrap();
        let pool = state.mempool.lock().await;
        let (rows, visits) = poll(&chain, &pool, &address, &p);
        assert_eq!(rows[0]["maximum_fee_sats"], 1_710_000);
        if amount == 2_630_545 {
            assert_eq!(
                rows[0]["mixed"],
                json!({"minimum_fee_sats":2_630_000,"maximum_fee_sats":2_630_000})
            );
        } else {
            assert_eq!(rows[0]["mixed"], Value::Null);
            assert_eq!(visits, 0);
        }
    }
}

#[tokio::test]
async fn cpfp_poll_tracks_reservations() {
    let state = testnet_state();
    let (wif, address, _) = multi_key_identity(41);
    let p = payment_with_rate(&state, &address, true, false, 2_000).await;
    let mut chain = state.chain.lock().await;
    let smaller = chain.mint_to_address(&address, 8_546).unwrap();
    chain.mint_to_address(&address, 7_000).unwrap();
    chain.mint_to_address(&address, 6_000).unwrap();
    let larger = chain.mint_to_address(&address, 20_000).unwrap();
    let distribution = chain.genesis_block().transactions[1].txid();
    assert!(smaller < distribution && distribution < larger);

    let mut pool = state.mempool.lock().await;
    let (before, visits) = poll(&chain, &pool, &address, &p);
    let mut spend = p.clone();
    spend.inputs[0].prev_txid = larger;
    spend.outputs.truncate(1);
    spend.outputs[0].value = 19_000;
    let coin = chain.get_utxo(&larger, 0).unwrap();
    let spend = vtorrent_wallet::tx_builder::sign_custom_transaction(
        spend,
        std::slice::from_ref(coin),
        &wif,
    )
    .unwrap();
    pool.admit_with_chain_fee(&chain, spend.clone()).unwrap();
    let (reserved, reserved_visits) = poll(&chain, &pool, &address, &p);
    pool.remove_transaction(&spend.txid());
    let (after, after_visits) = poll(&chain, &pool, &address, &p);
    assert_eq!(after, before);
    for (rows, maximum) in [(&before, 20_454), (&reserved, 9_000)] {
        assert_eq!(rows.as_array().unwrap().len(), 2);
        for vout in 0..2 {
            assert_eq!(rows[vout]["vout"], vout);
            assert_eq!(rows[vout]["mixed"]["maximum_fee_sats"], maximum);
            assert!(rows[vout].get("minimum_fee_sats").is_none());
        }
    }
    let limit = chain.best_height() as usize + chain.genesis_block().transactions.len();
    for count in [visits, reserved_visits, after_visits] {
        assert!(
            (1..=limit).contains(&count),
            "visited {count} entries, limit {limit}"
        );
    }
}

#[tokio::test]
async fn cpfp_poll_respects_vote_unlock_height() {
    let state = testnet_state();
    let address = multi_key_identity(41).1;
    let other = multi_key_identity(42).1;
    let p = payment_with_rate(&state, &address, false, false, 1_000).await;
    let mut chain = state.chain.lock().await;
    chain.mint_to_address(&other, 20_000).unwrap();
    let extra = chain.mint_to_address(&address, 8_546).unwrap();
    let height = chain.best_height();
    chain.set_governance_test_activation(0);
    chain.governance.locked_utxos.insert(
        (extra, 0),
        vtorrent_node::governance::VoteLock {
            txid: extra,
            vout: 0,
            unlock_height: height + 2,
            voter: address.clone(),
            proposal_id: [0; 8],
            voting_origin: (extra, 0),
            voting_value: 8_546,
            voting_origin_height: height,
        },
    );
    let pool = state.mempool.lock().await;
    let owners = [address, other];
    let id = hex::encode(p.txid());
    assert!(crate::cpfp::eligible_outputs(&chain, &pool, &owners, &id).is_empty());
    chain.mint_to_address(&owners[1], 10_000).unwrap();
    let rows = crate::cpfp::eligible_outputs(&chain, &pool, &owners, &id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address, owners[0]);
    assert_eq!(
        serde_json::to_value(rows).unwrap()[0]["mixed"]["maximum_fee_sats"],
        9_000
    );
}

#[tokio::test]
async fn cpfp_high_parent_rate_cannot_offer_impossible_compressed_child() {
    let state = testnet_state();
    let address = multi_key_identity(41).1;
    let p = payment_with_rate(&state, &address, false, true, 9_999_000).await;
    let chain = state.chain.lock().await;
    let pool = state.mempool.lock().await;
    let rate = chain.compute_tx_fee(&p).unwrap() / p.serialized_size() as u64;
    assert!((9500..10000).contains(&rate));
    assert!(p.outputs[0].value > 5_000_000);
    assert!(
        crate::cpfp::eligible_outputs(&chain, &pool, &[address], &hex::encode(p.txid())).is_empty()
    );
}

fn request(tx: &Transaction) -> Value {
    json!({"txid":hex::encode(tx.txid()),"vout":0,"fee_sats":9000})
}

async fn preview(app: &axum::Router, tx: &Transaction) -> Value {
    let (status, body) = post_json(app.clone(), QUOTE, request(tx)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fee_sats"], 9000);
    assert_eq!(body["return_sats"], 9_990_000);
    assert_eq!(body["parent_fee_sats"], 1000);
    let mut confirm = request(tx);
    confirm["quote_id"] = body["quote_id"].clone();
    confirm["confirm"] = json!(true);
    confirm["passphrase"] = json!(MULTI_KEY_PASS);
    confirm
}

#[tokio::test]
async fn cpfp_mixed_consent_and_exact_selection() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _, _, _, address, _) = multi_key_fixture(dir.path()).await;
    let p = payment_with_rate(&state, &address, false, false, 1000).await;
    let app = build_router(state.clone());
    let mut data = request(&p);
    let mut chain = state.chain.lock().await;
    chain.mint_to_address(&address, 8545).unwrap();
    drop(chain);
    data["allow_confirmed_input"] = json!(true);
    assert_eq!(
        post_json(app.clone(), QUOTE, data.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    state
        .chain
        .lock()
        .await
        .mint_to_address(&address, 10000)
        .unwrap();
    assert_eq!(
        post_json(app.clone(), QUOTE, request(&p)).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, old) = post_json(app.clone(), QUOTE, data.clone()).await;
    assert_eq!(status, StatusCode::OK, "{old}");
    let mut chain = state.chain.lock().await;
    let a = chain.mint_to_address(&address, 8546).unwrap();
    let b = chain.mint_to_address(&address, 8546).unwrap();
    drop(chain);
    let mut confirm = data.clone();
    confirm["confirm"] = json!(true);
    confirm["passphrase"] = json!(MULTI_KEY_PASS);
    confirm["quote_id"] = old["quote_id"].clone();
    assert_eq!(
        post_json(app.clone(), CONFIRM, confirm.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    for consent in [false, true] {
        let (_, quote) = post_json(app.clone(), QUOTE, data.clone()).await;
        assert_eq!(quote["confirmed_input"]["txid"], hex::encode(a.min(b)));
        confirm["quote_id"] = quote["quote_id"].clone();
        confirm["allow_confirmed_input"] = json!(consent);
        let (status, receipt) = post_json(app.clone(), CONFIRM, confirm.clone()).await;
        if !consent {
            assert_eq!(status, StatusCode::BAD_REQUEST);
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["return_sats"], 546);
        assert_eq!(receipt["total_input_sats"], 9546);
        assert_eq!(receipt["relay_queued"], false);
        assert_eq!(receipt["confirmed_input"], quote["confirmed_input"]);
        assert_eq!(
            post_json(app.clone(), CONFIRM, confirm.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let pool = state.mempool.lock().await;
    assert_eq!(pool.total_fees(), 10000);
    let tx = pool.get_transactions().pop().unwrap();
    assert_eq!(tx.inputs.len(), 2);
    assert_eq!(tx.total_output(), 546);
}

#[tokio::test]
async fn cpfp_protected_and_locked() {
    let mut state = AppState::new();
    state.rpc_api_key = Some("test-key".into());
    let app = build_router(state);
    for path in [QUOTE, CONFIRM] {
        assert_eq!(
            post_json(app.clone(), path, json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let data = json!({"txid":"00".repeat(32),"vout":0,"fee_sats":9000});
    assert_eq!(
        post_json_from(app, QUOTE, data, &[("x-api-key", "test-key")])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn cpfp_exact_fee_extra_key_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, _, _, _, address, _) = multi_key_fixture(dir.path()).await;
    let (sender, mut rx) = tokio::sync::mpsc::channel(1);
    state.tx_submit = Some(sender);
    let app = build_router(state.clone());
    let p = parent(&state, &address).await;
    let confirm = preview(&app, &p).await;
    assert_eq!(state.mempool.lock().await.size(), 1);
    assert!(rx.try_recv().is_err());
    for (field, value, expected) in [
        ("fee_sats", json!(9200), StatusCode::BAD_REQUEST),
        ("confirm", json!(false), StatusCode::BAD_REQUEST),
        ("passphrase", json!("wrong"), StatusCode::UNAUTHORIZED),
    ] {
        let mut bad = confirm.clone();
        bad[field] = value;
        assert_eq!(post_json(app.clone(), CONFIRM, bad).await.0, expected);
    }
    let (status, body) = post_json(app.clone(), CONFIRM, confirm.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let child = rx.try_recv().unwrap();
    assert_eq!(child.inputs.len(), 1);
    assert_eq!(child.inputs[0].prev_txid, p.txid());
    assert!(!child.signals_rbf());
    assert_eq!(child.outputs.len(), 1);
    assert_eq!(child.outputs[0].script_pubkey, p.outputs[0].script_pubkey);
    assert_eq!(child.outputs[0].value, 9_990_000);
    assert_eq!(body["child_txid"], hex::encode(child.txid()));
    assert_eq!(body["relay_queued"], true);
    assert_eq!(body["child_bytes"], child.serialized_size());
    assert_eq!(state.mempool.lock().await.total_fees(), 10_000);
    state.mempool.lock().await.remove_transaction(&child.txid());
    assert_eq!(
        post_json(app, CONFIRM, confirm).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn cpfp_bounds_expiry_and_confirmed_parent() {
    let dir = tempfile::tempdir().unwrap();
    let (state, app, address, _, _, _) = multi_key_fixture(dir.path()).await;
    let p = parent(&state, &address).await;
    for fee in [999, 1000, 5_000_000, 9_998_455, u64::MAX] {
        let mut bad = request(&p);
        bad["fee_sats"] = json!(fee);
        assert_eq!(
            post_json(app.clone(), QUOTE, bad).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    *state.mock_time.write().await = Some(1000);
    let expired = preview(&app, &p).await;
    *state.mock_time.write().await = Some(1300);
    assert_eq!(
        post_json(app.clone(), CONFIRM, expired).await.0,
        StatusCode::BAD_REQUEST
    );
    let confirm = preview(&app, &p).await;
    {
        let mut chain = state.chain.lock().await;
        let mut pool = state.mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
        assert!(chain.get_utxo(&p.txid(), 0).is_some());
    }
    assert_eq!(
        post_json(app, CONFIRM, confirm).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state.mempool.lock().await.size(), 0);
}

#[tokio::test]
async fn cpfp_rechecks_spends_and_reports_unavailable_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (state, app, address, _, _, _) = multi_key_fixture(dir.path()).await;
    let foreign = parent(&state, &multi_key_identity(38).1).await;
    assert_eq!(
        post_json(app.clone(), QUOTE, request(&foreign)).await.0,
        StatusCode::BAD_REQUEST
    );
    let p = parent(&state, &address).await;
    let first = preview(&app, &p).await;
    let second = preview(&app, &p).await;
    let (status, body) = post_json(app.clone(), CONFIRM, first).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["relay_queued"], false);
    assert_eq!(
        post_json(app.clone(), CONFIRM, second.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state.mempool.lock().await.size(), 3);
    let id: [u8; 32] = hex::decode(body["child_txid"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    state.mempool.lock().await.remove_transaction(&id);
    assert_eq!(
        post_json(app, CONFIRM, second).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn cpfp_sibling_and_full_relay_queue() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, _, address, _, _, _) = multi_key_fixture(dir.path()).await;
    let p = payment(&state, &address, true).await;
    let (sender, mut rx) = tokio::sync::mpsc::channel(1);
    sender.try_send(p.clone()).unwrap();
    state.tx_submit = Some(sender);
    let app = build_router(state.clone());
    let mut confirmations = Vec::new();
    for index in [0, 1] {
        let mut data = request(&p);
        data["vout"] = json!(index);
        let (status, quote) = post_json(app.clone(), QUOTE, data.clone()).await;
        assert_eq!(status, StatusCode::OK);
        data["quote_id"] = quote["quote_id"].clone();
        data["passphrase"] = json!(MULTI_KEY_PASS);
        data["confirm"] = json!(true);
        confirmations.push(data);
    }
    let (status, receipt) = post_json(app.clone(), CONFIRM, confirmations.pop().unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["relay_queued"], false);
    assert_eq!(rx.try_recv().unwrap().txid(), p.txid());
    assert_eq!(
        post_json(app.clone(), QUOTE, request(&p)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_json(app, CONFIRM, confirmations.pop().unwrap())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let pool = state.mempool.lock().await;
    assert!(pool.is_outpoint_spent(&p.txid(), 1));
    assert!(!pool.is_outpoint_spent(&p.txid(), 0));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn cpfp_signed_ceiling_and_admission_failure_do_not_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, _, address, _, _, _) = multi_key_fixture(dir.path()).await;
    *state.mempool.lock().await = vtorrent_node::mempool::Mempool::new(1);
    let (sender, mut rx) = tokio::sync::mpsc::channel(1);
    state.tx_submit = Some(sender);
    let app = build_router(state.clone());
    let p = payment_with_rate(&state, &address, false, false, 2_000_000).await;
    state
        .chain
        .lock()
        .await
        .mint_to_address(&address, 100_000)
        .unwrap();
    let mut data = request(&p);
    data["fee_sats"] = json!(1_800_000);
    for consent in [false, true] {
        data["allow_confirmed_input"] = json!(consent);
        assert_eq!(
            post_json(app.clone(), QUOTE, data.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    {
        let mut data = request(&p);
        let (status, quote) = post_json(app.clone(), QUOTE, data.clone()).await;
        assert_eq!(status, StatusCode::OK);
        data["quote_id"] = quote["quote_id"].clone();
        data["passphrase"] = json!(MULTI_KEY_PASS);
        data["confirm"] = json!(true);
        let (status, error) = post_json(app.clone(), CONFIRM, data).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error.to_string().contains("Mempool rejected"), "{error}");
        assert!(rx.try_recv().is_err());
        assert_eq!(state.mempool.lock().await.total_fees(), 1000);
    }
}

#[tokio::test]
async fn cpfp_requires_enabled_totp_and_lock_invalidates_quotes() {
    if std::env::var_os("VTR_CPFP_TEST_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let replay = dir.path().canonicalize().unwrap().join("replay");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("cpfp_requires_enabled_totp_and_lock_invalidates_quotes")
            .env("VTR_CPFP_TEST_CHILD", "1")
            .env("VTORRENT_TOTP_STATE_DIR", &replay)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(replay.read_dir().unwrap().next().is_some());
        return;
    }
    let state = testnet_state();
    let (wif, address, _) = multi_key_identity(39);
    let secret = vtorrent_wallet::otp::TotpSecret::generate();
    *state.wallet_encrypted.write().await =
        Some(vtorrent_wallet::encryption::encrypt_wallet(wif.as_bytes(), MULTI_KEY_PASS).unwrap());
    *state.wallet_totp_secret.write().await = Some(secret.clone());
    *state.wallet_change_address.write().await = Some(address.clone());
    *state.wallet_unlock_expiry.write().await = Some(0);
    let app = build_router(state.clone());
    let p = parent(&state, &address).await;
    let mut confirm = preview(&app, &p).await;
    assert_eq!(
        post_json(app.clone(), CONFIRM, confirm.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    confirm["otp_code"] = json!(secret.current_code().unwrap());
    assert_eq!(
        post_json(app.clone(), CONFIRM, confirm).await.0,
        StatusCode::OK
    );
    let fresh = parent(&state, &address).await;
    preview(&app, &fresh).await;
    state.lock_wallet().await;
    assert!(state.cpfp_quotes.lock().await.is_empty());
}
