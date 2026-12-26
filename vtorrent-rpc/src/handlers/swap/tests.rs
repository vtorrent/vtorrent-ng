use super::*;
use bitcoin::hashes::Hash;
use std::sync::Mutex;
use vtorrent_node::atomic_swap::{AtomicSwap, Htlc, SwapOrder};

mod refund_bump;
mod refund_network;

const NOW: u64 = 1_800_000_000;

fn vtr_identity(byte: u8) -> (zeroize::Zeroizing<String>, String) {
    let key = vtorrent_core::keys::PrivateKey::from_bytes([byte; 32], true).unwrap();
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
        &key.public_key().unwrap().serialize(),
    )
    .unwrap();
    (key.to_wif(198).into(), address)
}

async fn recovery_fixture(path: &std::path::Path) -> (AppState, String, String) {
    use vtorrent_pq::PqKeypair;

    let (wif, maker) = vtr_identity(1);
    let (taker_wif, taker) = vtr_identity(2);
    let maker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&wif));
    let taker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&taker_wif));
    let mut state = AppState::new();
    *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    state
        .chain
        .lock()
        .await
        .mint_to_address(&maker, 2_000_000)
        .unwrap();
    state.swap_recovery_dir = Some(path.to_path_buf());
    *state.wallet_wif.write().await = Some(wif);
    *state.wallet_change_address.write().await = Some(maker.clone());
    *state.wallet_pq_key.write().await = Some(maker_pq.clone());
    *state.wallet_pq_address.write().await = Some(maker_pq.address().encode());
    *state.wallet_unlock_expiry.write().await = Some(0);
    *state.mock_time.write().await = Some(NOW);
    let secret = AtomicSwap::new();
    let mut order = SwapOrder::new(maker, 1_000_000, "BTC".into(), 100_000, 48 * 3600);
    order.expiry = NOW as u32 + 48 * 3600;
    order.preimage = Some(secret.preimage);
    order.hash_lock = Some(secret.hash_lock);
    order.maker_pq_address = Some(maker_pq.address().encode());
    order.taker_pq_address = Some(taker_pq.address().encode());
    let id = hex::encode(order.order_id);
    state.order_book.write().await.add_order(order);
    (state, id, taker)
}

async fn restart_recovery(state: &AppState) -> AppState {
    let mut restored = AppState::new_with_shared(
        state.chain.clone(),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    restored.swap_recovery_dir = state.swap_recovery_dir.clone();
    *restored.mock_time.write().await = *state.mock_time.read().await;
    *restored.btc_network.write().await = *state.btc_network.read().await;
    let wif = state.wallet_wif.read().await.clone().unwrap();
    crate::swap_recovery::restore_with_wif(&restored, &wif)
        .await
        .unwrap();
    *restored.wallet_wif.write().await = Some(wif);
    *restored.wallet_change_address.write().await =
        state.wallet_change_address.read().await.clone();
    *restored.wallet_pq_key.write().await = state.wallet_pq_key.read().await.clone();
    *restored.wallet_pq_address.write().await = state.wallet_pq_address.read().await.clone();
    *restored.wallet_unlock_expiry.write().await = Some(0);
    restored
}

async fn match_recovery(state: &AppState, id: &str, taker: &str) -> RpcResult<MatchOrderResponse> {
    let wif = state.wallet_wif.read().await.clone().unwrap();
    match_dex_order_with_wif(
        state,
        MatchOrderRequest {
            order_id: id.into(),
            taker_address: taker.into(),
            taker_pq_address: vtorrent_pq::PqKeypair::from_seed(
                crate::handlers::derive_hot_wallet_pq_seed(&vtr_identity(2).0),
            )
            .address()
            .encode(),
            passphrase: String::new().into(),
            otp_code: None,
        },
        &wif,
    )
    .await
}

#[tokio::test]
async fn match_rejects_a_maker_pq_address_the_wallet_does_not_own() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, taker) = recovery_fixture(directory.path()).await;
    let foreign = vtorrent_pq::PqKeypair::from_seed([99u8; 32])
        .address()
        .encode();
    {
        let mut book = state.order_book.write().await;
        let mut order = book.get_order(&id).unwrap().clone();
        order.maker_pq_address = Some(foreign);
        book.replace_order(order);
    }
    let err = match_recovery(&state, &id, &taker).await.unwrap_err();
    assert!(matches!(err, RpcError::Unauthorized(_)), "{err:?}");
    assert!(state.swaps.read().await.get(&id).is_none());
}

#[tokio::test]
async fn encrypted_maker_secret_and_signed_funding_survive_restart() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, taker) = recovery_fixture(directory.path()).await;
    let before = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    crate::swap_recovery::persist(&state, &before, None)
        .await
        .unwrap();
    let restored_open = restart_recovery(&state).await;
    assert_eq!(
        restored_open
            .order_book
            .read()
            .await
            .get_order(&id)
            .unwrap()
            .preimage,
        before.preimage
    );
    let funded = match_recovery(&restored_open, &id, &taker).await.unwrap();
    let raw = bincode::serialize(
        restored_open.swaps.read().await[&id]
            .vtr_funding_tx
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    let restored = restart_recovery(&restored_open).await;
    assert_eq!(restored.mempool.lock().await.size(), 0);
    assert!(match_recovery(&restored, &id, &vtr_identity(3).1)
        .await
        .is_err());
    let retried = match_recovery(&restored, &id, &taker).await.unwrap();
    assert_eq!(retried.funding_txid, funded.funding_txid);
    let txid = parse_hash32(&retried.funding_txid, "txid").unwrap();
    assert_eq!(
        bincode::serialize(
            restored
                .mempool
                .lock()
                .await
                .get_transaction(&txid)
                .unwrap()
        )
        .unwrap(),
        raw
    );
    assert_eq!(
        restored
            .order_book
            .read()
            .await
            .get_order(&id)
            .unwrap()
            .preimage,
        before.preimage
    );
}

#[tokio::test]
async fn vtr_funding_persistence_failure_prevents_admission_and_preserves_retry() {
    let directory = tempfile::tempdir().unwrap();
    let blocker = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    let (mut state, id, taker) = recovery_fixture(blocker.path()).await;
    assert!(match_recovery(&state, &id, &taker).await.is_err());
    assert_eq!(state.mempool.lock().await.size(), 0);
    let prepared = bincode::serialize(
        state.swaps.read().await[&id]
            .vtr_funding_tx
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    state.swap_recovery_dir = Some(directory.path().join("fixed"));
    let result = match_recovery(&state, &id, &taker).await.unwrap();
    let txid = parse_hash32(&result.funding_txid, "txid").unwrap();
    assert_eq!(
        bincode::serialize(state.mempool.lock().await.get_transaction(&txid).unwrap()).unwrap(),
        prepared
    );
}

#[tokio::test]
async fn corrupt_recovery_is_rejected_without_overwrite_or_partial_restore() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, _) = recovery_fixture(directory.path()).await;
    let order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    crate::swap_recovery::persist(&state, &order, None)
        .await
        .unwrap();
    let namespace = std::fs::read_dir(directory.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let path = namespace.join(format!("{id}.json"));
    let encrypted = std::fs::read(&path).unwrap();
    let plaintext = serde_json::to_vec(&order).unwrap();
    assert!(!encrypted.windows(plaintext.len()).any(|w| w == plaintext));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    std::fs::write(&path, b"corrupt").unwrap();
    let mut restored = AppState::new_with_shared(
        state.chain.clone(),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    restored.swap_recovery_dir = state.swap_recovery_dir.clone();
    let wif = state.wallet_wif.read().await.clone().unwrap();
    assert!(crate::swap_recovery::restore_with_wif(&restored, &wif)
        .await
        .is_err());
    assert!(restored.order_book.read().await.get_order(&id).is_none());
    assert!(crate::swap_recovery::persist(&state, &order, None)
        .await
        .is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt");
}

async fn mine_recovery_transaction(
    state: &AppState,
    transaction: vtorrent_node::block::Transaction,
    timestamp: u32,
) {
    let address = state.wallet_change_address.read().await.clone().unwrap();
    let mut chain = state.chain.lock().await;
    chain.mint_to_address(&address, 1).unwrap();
    let mut block = chain
        .get_block_at_height(chain.best_height())
        .unwrap()
        .clone();
    let previous: Vec<_> = (1..chain.best_height())
        .map(|height| chain.get_block_at_height(height).unwrap().clone())
        .collect();
    *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    for block in previous {
        chain.add_block(block).unwrap();
    }
    block.transactions.push(transaction);
    block.header.timestamp = timestamp.max(
        chain
            .get_block_at_height(chain.best_height())
            .unwrap()
            .header
            .timestamp
            + 1,
    );
    block.header.merkle_root = block.compute_merkle_root();
    chain.add_block(block).unwrap();
}

async fn reconciliation_fixture() -> (AppState, String, String) {
    let (mut state, id, taker) = recovery_fixture(std::path::Path::new("unused")).await;
    state.swap_recovery_dir = None;
    (state, id, taker)
}

async fn confirm_vtr(state: &AppState, transaction: vtorrent_node::block::Transaction) {
    let txid = transaction.txid();
    mine_recovery_transaction(state, transaction, vtorrent_core::time::now_secs() as u32).await;
    state.mempool.lock().await.remove_transaction(&txid);
}

async fn add_confirmations(state: &AppState, count: u32) {
    let address = state.wallet_change_address.read().await.clone().unwrap();
    for _ in 0..count {
        state
            .chain
            .lock()
            .await
            .mint_to_address(&address, 1)
            .unwrap();
    }
}

#[tokio::test]
async fn reconciliation_distinguishes_submissions_confirmations_and_reorgs() {
    use crate::swap_reconciliation::{reconcile, status};
    use vtorrent_node::atomic_swap::VtrSettlementState::*;
    let (state, id, taker) = reconciliation_fixture().await;
    match_recovery(&state, &id, &taker).await.unwrap();
    assert_eq!(status(&state, &id).await.unwrap().state, FundingPending);
    let funding = state.swaps.read().await[&id]
        .vtr_funding_tx
        .clone()
        .unwrap();
    state
        .mempool
        .lock()
        .await
        .remove_transaction(&funding.txid());
    assert_eq!(status(&state, &id).await.unwrap().state, FundingPrepared);
    confirm_vtr(&state, funding).await;
    assert_eq!(status(&state, &id).await.unwrap().state, FundingConfirming);
    add_confirmations(&state, 5).await;
    assert_eq!(reconcile(&state, &id).await.unwrap().state, Funded);
    let before_claim: Vec<_> = {
        let chain = state.chain.lock().await;
        (1..=chain.best_height())
            .map(|h| chain.get_block_at_height(h).unwrap().clone())
            .collect()
    };
    let preimage = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .preimage
        .unwrap();
    vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: hex::encode(preimage),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(2).0,
        },
    )
    .await
    .unwrap();
    assert_eq!(status(&state, &id).await.unwrap().state, ClaimPending);
    let claim = state.swaps.read().await[&id].vtr_claim_tx.clone().unwrap();
    confirm_vtr(&state, claim.clone()).await;
    assert_eq!(status(&state, &id).await.unwrap().state, ClaimConfirming);
    add_confirmations(&state, 5).await;
    let settled = reconcile(&state, &id).await.unwrap();
    assert_eq!(settled.state, Claimed);
    assert_eq!(settled.spend.unwrap().confirmations, 6);
    {
        let mut chain = state.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for block in before_claim {
            chain.add_block(block).unwrap();
        }
    }
    let reorged = reconcile(&state, &id).await.unwrap();
    assert_eq!(reorged.state, ClaimPrepared);
    assert!(reorged.spend.is_none());
    assert_eq!(reorged.reorg_count, 1);
    assert_eq!(reconcile(&state, &id).await.unwrap().reorg_count, 1);
    assert_eq!(
        state.swaps.read().await[&id].vtr_claim_txid,
        Some(claim.txid())
    );
    confirm_vtr(&state, claim).await;
    assert_eq!(status(&state, &id).await.unwrap().state, ClaimConfirming);
}

#[tokio::test]
async fn reconciliation_does_not_infer_refund_from_expiry_and_detects_external_spends() {
    use crate::swap_reconciliation::status;
    use vtorrent_node::atomic_swap::VtrSettlementState::*;
    use vtorrent_node::block::Block;
    struct Archived(Vec<Block>);
    impl vtorrent_node::chain::BlockBodySource for Archived {
        fn block_body(&self, hash: &[u8; 32]) -> Option<Block> {
            self.0.iter().find(|block| block.hash() == *hash).cloned()
        }
        fn block_body_at_height(&self, height: u32) -> Option<Block> {
            self.0.get(height as usize).cloned()
        }
    }
    let (state, id, taker) = reconciliation_fixture().await;
    let now = vtorrent_core::time::now_secs();
    let mut order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    order.expiry = now as u32 - 3600;
    *state.mock_time.write().await = Some(now - 48 * 3600);
    state.order_book.write().await.replace_order(order);
    match_recovery(&state, &id, &taker).await.unwrap();
    let funding = state.swaps.read().await[&id]
        .vtr_funding_tx
        .clone()
        .unwrap();
    confirm_vtr(&state, funding).await;
    add_confirmations(&state, 5).await;
    assert_eq!(status(&state, &id).await.unwrap().state, Funded);
    *state.mock_time.write().await = Some(now);
    swap_refund_with_state(
        &state,
        SwapRefundRequest {
            order_id: id.clone(),
            leg: Some(SwapLeg::Vtr),
            passphrase: Default::default(),
            otp_code: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(status(&state, &id).await.unwrap().state, RefundPending);
    let refund = state.swaps.read().await[&id].vtr_refund_tx.clone().unwrap();
    state
        .swaps
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .vtr_refund_txid = None;
    assert_eq!(
        status(&state, &id).await.unwrap().state,
        CompetingSpendPending
    );
    confirm_vtr(&state, refund.clone()).await;
    let external = status(&state, &id).await.unwrap();
    assert_eq!(external.state, RefundConfirming);
    assert_eq!(external.spend.unwrap().txid, hex::encode(refund.txid()));
    {
        let mut chain = state.chain.lock().await;
        let bodies = (0..=chain.best_height())
            .map(|h| chain.get_block_at_height(h).unwrap().clone())
            .collect();
        chain.set_body_source(std::sync::Arc::new(Archived(bodies)));
        chain.set_max_reorg_depth(2);
        chain.set_block_body_cache(7);
    }
    add_confirmations(&state, 7).await;
    {
        let chain = state.chain.lock().await;
        for txid in [refund.inputs[0].prev_txid, refund.txid()] {
            assert!(chain.get_transaction(&txid).is_none());
            assert!(chain.get_transaction_owned(&txid).is_some());
        }
    }
    assert_eq!(status(&state, &id).await.unwrap().state, Refunded);
    assert!(state.swaps.read().await[&id].vtr_refund_txid.is_none());
}

#[tokio::test]
async fn reconciliation_rejects_wrong_contract_and_persists_observation() {
    use crate::swap_reconciliation::{reconcile, status};
    use vtorrent_node::atomic_swap::VtrSettlementState::*;
    let directory = tempfile::tempdir().unwrap();
    let (state, id, taker) = recovery_fixture(directory.path()).await;
    match_recovery(&state, &id, &taker).await.unwrap();
    let recorded = reconcile(&state, &id).await.unwrap();
    assert_eq!(recorded.state, FundingPending);
    let restored = restart_recovery(&state).await;
    assert_eq!(
        restored.swaps.read().await[&id].vtr_observation.as_ref(),
        Some(&recorded)
    );
    // The fresh status cannot trust the persisted mempool observation after restart.
    assert_eq!(status(&restored, &id).await.unwrap().state, FundingPrepared);
    let mut wrong = restored
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    wrong.hash_lock = Some([99; 32]);
    restored.order_book.write().await.replace_order(wrong);
    assert_eq!(status(&restored, &id).await.unwrap().state, InvalidFunding);
    assert!(reconcile(&restored, &id).await.is_err());
}

#[tokio::test]
async fn reconciliation_api_is_authenticated_and_does_not_expose_secrets() {
    use tower::ServiceExt;
    let (mut state, id, taker) = reconciliation_fixture().await;
    state.rpc_api_key = Some("reconciliation-test-key".into());
    match_recovery(&state, &id, &taker).await.unwrap();
    let app = crate::server::build_router(state);
    let uri = format!("/api/v1/swap/{id}/status");
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(&uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(uri)
                .header("X-API-Key", "reconciliation-test-key")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 16_384)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["order_id"], id);
    assert_eq!(body["vtr"]["state"], "funding_pending");
    assert_eq!(body["btc_reconciled"], false);
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    for forbidden in ["preimage", "wif", "script_sig", "passphrase"] {
        assert!(!text.contains(forbidden));
    }
}

#[tokio::test]
async fn vtr_claim_and_refund_retry_exact_signed_transactions_after_restart() {
    for claim in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let (state, id, taker) = recovery_fixture(directory.path()).await;
        let wall_now = vtorrent_core::time::now_secs();
        let mut timed_order = state
            .order_book
            .read()
            .await
            .get_order(&id)
            .unwrap()
            .clone();
        timed_order.expiry = if claim {
            wall_now as u32 + 48 * 3600
        } else {
            wall_now as u32 - 3600
        };
        *state.mock_time.write().await = Some(u64::from(timed_order.expiry) - 48 * 3600);
        state.order_book.write().await.replace_order(timed_order);
        match_recovery(&state, &id, &taker).await.unwrap();
        let funding = state.swaps.read().await[&id]
            .vtr_funding_tx
            .clone()
            .unwrap();
        let order = state
            .order_book
            .read()
            .await
            .get_order(&id)
            .unwrap()
            .clone();
        let now = wall_now;
        mine_recovery_transaction(&state, funding, now as u32).await;
        *state.mock_time.write().await = Some(now);
        if claim {
            let invalid = vtr_claim_with_state(
                &state,
                VtrClaimRequest {
                    order_id: id.clone(),
                    preimage: hex::encode(order.preimage.unwrap()),
                    passphrase: String::new().into(),
                    otp_code: None,
                    taker_wif: vtr_identity(3).0,
                },
            )
            .await;
            assert!(invalid.is_err());
            assert!(state.swaps.read().await[&id].vtr_claim_txid.is_none());
        }
        let action = async |s: &AppState| {
            if claim {
                vtr_claim_with_state(
                    s,
                    VtrClaimRequest {
                        order_id: id.clone(),
                        preimage: hex::encode(order.preimage.unwrap()),
                        passphrase: String::new().into(),
                        otp_code: None,
                        taker_wif: vtr_identity(2).0,
                    },
                )
                .await
            } else {
                swap_refund_with_state(
                    s,
                    SwapRefundRequest {
                        order_id: id.clone(),
                        leg: Some(SwapLeg::Vtr),
                        passphrase: Default::default(),
                        otp_code: None,
                    },
                )
                .await
            }
        };
        let first = action(&state).await.unwrap();
        let txid = parse_hash32(&first.txid, "txid").unwrap();
        let raw =
            bincode::serialize(state.mempool.lock().await.get_transaction(&txid).unwrap()).unwrap();
        let restored = restart_recovery(&state).await;
        assert_eq!(restored.mempool.lock().await.size(), 0);
        let retry = action(&restored).await.unwrap();
        assert_eq!(retry.txid, first.txid);
        assert_eq!(
            bincode::serialize(
                restored
                    .mempool
                    .lock()
                    .await
                    .get_transaction(&txid)
                    .unwrap()
            )
            .unwrap(),
            raw
        );
        let other = swap_refund_with_state(
            &restored,
            SwapRefundRequest {
                order_id: id.clone(),
                leg: Some(SwapLeg::Vtr),
                passphrase: Default::default(),
                otp_code: None,
            },
        )
        .await;
        assert_eq!(other.is_err(), claim);
    }
}

async fn claim_fixture() -> (AppState, String) {
    let (state, id, refund_address) = fixture().await;
    fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address,
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    *state.btc_wallet.write().await = Some(vtorrent_btc::wallet::BtcWallet::with_network(
        [1; 64],
        bitcoin::Network::Regtest,
    ));
    (state, id)
}

async fn import_match_fixture(
    announce: bool,
) -> (
    AppState,
    crate::models::ImportMatchRequest,
    zeroize::Zeroizing<String>,
    [u8; 32],
) {
    let (taker_wif, taker) = vtr_identity(2);
    let (maker_wif, maker) = vtr_identity(1);
    let maker_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&maker_wif));
    let taker_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&taker_wif));
    let maker_btc =
        vtorrent_btc::wallet::BtcWallet::with_network([1; 64], bitcoin::Network::Regtest);
    let secret = AtomicSwap::new();
    let mut order = SwapOrder::new(maker.clone(), 1_000_000, "BTC".into(), 100_000, 48 * 3600);
    order.expiry = NOW as u32 + 48 * 3600;
    order.hash_lock = Some(secret.hash_lock);
    order.taker_address = Some(taker.clone());
    order.maker_pq_address = Some(maker_pq.address().encode());
    order.taker_pq_address = Some(taker_pq.address().encode());
    order.maker_btc_address = Some(maker_btc.current_address().unwrap());
    let htlc = Htlc::with_expiry_pq(
        secret.hash_lock,
        taker.clone(),
        maker.clone(),
        taker_pq.address().encode(),
        maker_pq.address().encode(),
        order.expiry,
        order.vtr_amount,
    )
    .unwrap();
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(&maker, order.vtr_amount).unwrap();
    let mut block = chain.get_block_at_height(1).unwrap().clone();
    chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    block.transactions[0].outputs[0].script_pubkey = htlc.build_script().unwrap();
    block.header.merkle_root = block.compute_merkle_root();
    order.funding_txid = Some(block.transactions[0].txid());
    chain.add_block(block).unwrap();
    for _ in 0..5 {
        chain.mint_to_address(&maker, 1).unwrap();
    }

    let state = AppState::new();
    *state.chain.lock().await = chain;
    *state.mock_time.write().await = Some(NOW);
    *state.btc_network.write().await = bitcoin::Network::Regtest;
    *state.wallet_wif.write().await = Some(taker_wif.clone());
    *state.wallet_change_address.write().await = Some(taker.clone());
    *state.wallet_pq_key.write().await = Some(taker_pq.clone());
    *state.wallet_pq_address.write().await = Some(taker_pq.address().encode());
    *state.wallet_unlock_expiry.write().await = Some(0);

    // The taker's local P2P view: a public announcement without the match terms.
    let mut announcement = order.clone();
    announcement.funding_txid = None;
    announcement.taker_address = None;
    announcement.hash_lock = None;
    announcement.status = vtorrent_node::atomic_swap::OrderStatus::Open;
    if announce {
        state.order_book.write().await.add_order(announcement);
    }

    let request = crate::models::ImportMatchRequest {
        order_id: hex::encode(order.order_id),
        maker_address: maker,
        taker_address: taker,
        maker_pq_address: order.maker_pq_address.clone().unwrap(),
        taker_pq_address: order.taker_pq_address.clone().unwrap(),
        vtr_amount: order.vtr_amount,
        target_asset: order.target_asset.clone(),
        target_amount: order.target_amount,
        hash_lock: hex::encode(secret.hash_lock),
        expiry: order.expiry,
        funding_txid: hex::encode(order.funding_txid.unwrap()),
        maker_btc_address: order.maker_btc_address.clone(),
        passphrase: Default::default(),
        otp_code: None,
    };
    (state, request, taker_wif, secret.preimage)
}

#[tokio::test]
async fn import_match_without_a_local_announcement_uses_the_imported_terms() {
    let (state, request, taker_wif, _) = import_match_fixture(false).await;
    let order_id = request.order_id.clone();
    let expiry = request.expiry;
    import_match_with_wif(&state, request, taker_wif.as_str())
        .await
        .unwrap();
    let order = state
        .order_book
        .read()
        .await
        .get_order(&order_id)
        .unwrap()
        .clone();
    assert_eq!(order.expiry, expiry);
    assert_eq!(
        order.status,
        vtorrent_node::atomic_swap::OrderStatus::Matched
    );
}

#[tokio::test]
async fn imported_match_persists_and_restores_on_the_taker_node() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, request, taker_wif, _) = import_match_fixture(false).await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    let order_id = request.order_id.clone();
    import_match_with_wif(&state, request, taker_wif.as_str())
        .await
        .unwrap();

    let mut restored = AppState::new_with_shared(
        state.chain.clone(),
        Arc::new(tokio::sync::Mutex::new(
            vtorrent_node::mempool::Mempool::new(10_000),
        )),
    );
    restored.swap_recovery_dir = state.swap_recovery_dir.clone();
    *restored.mock_time.write().await = Some(NOW);
    *restored.btc_network.write().await = bitcoin::Network::Regtest;
    crate::swap_recovery::restore_with_wif(&restored, taker_wif.as_str())
        .await
        .unwrap();

    let order = restored
        .order_book
        .read()
        .await
        .get_order(&order_id)
        .unwrap()
        .clone();
    assert_eq!(
        order.status,
        vtorrent_node::atomic_swap::OrderStatus::Matched
    );
    assert_eq!(
        restored.swaps.read().await[&order_id].status,
        SwapStatus::VtrFunded
    );
}

#[tokio::test]
async fn import_match_canonicalizes_the_id_and_does_not_overwrite_on_rejected_terms() {
    let (state, request, taker_wif, _) = import_match_fixture(true).await;
    let order_id = request.order_id.clone();
    let original = state
        .order_book
        .read()
        .await
        .get_order(&order_id)
        .unwrap()
        .clone();
    let other_btc =
        vtorrent_btc::wallet::BtcWallet::with_network([9; 64], bitcoin::Network::Regtest)
            .current_address()
            .unwrap();
    let mut hostile = request;
    hostile.order_id = order_id.to_uppercase();
    hostile.maker_btc_address = Some(other_btc);
    assert!(import_match_with_wif(&state, hostile, taker_wif.as_str())
        .await
        .is_err());
    let after = state
        .order_book
        .read()
        .await
        .get_order(&order_id)
        .unwrap()
        .clone();
    assert_eq!(after.maker_btc_address, original.maker_btc_address);
    assert!(state
        .swaps
        .read()
        .await
        .get(&order_id.to_uppercase())
        .is_none());
}

#[tokio::test]
async fn import_match_creates_taker_state_and_allows_the_vtr_claim() {
    let (state, request, taker_wif, preimage) = import_match_fixture(true).await;
    let order_id = request.order_id.clone();
    let taker = request.taker_address.clone();
    let imported = import_match_with_wif(&state, request, taker_wif.as_str())
        .await
        .unwrap();
    assert!(!imported.funding_txid.is_empty());
    let order = state
        .order_book
        .read()
        .await
        .get_order(&order_id)
        .unwrap()
        .clone();
    assert_eq!(
        order.status,
        vtorrent_node::atomic_swap::OrderStatus::Matched
    );
    assert_eq!(order.taker_address.as_deref(), Some(taker.as_str()));
    let swap = state.swaps.read().await[&order_id].clone();
    assert_eq!(swap.status, SwapStatus::VtrFunded);
    assert_eq!(swap.btc_expiry, NOW as u32 + 42 * 3600);

    // The taker can now build and submit the VTR claim with the observed secret.
    let claim = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: order_id.clone(),
            preimage: hex::encode(preimage),
            passphrase: Default::default(),
            otp_code: None,
            taker_wif,
        },
    )
    .await
    .unwrap();
    assert!(!claim.txid.is_empty());
    assert!(state.swaps.read().await[&order_id].vtr_claim_txid.is_some());
}

#[tokio::test]
async fn btc_claim_verification_failure_never_broadcasts_or_updates_state() {
    let (state, id) = claim_fixture().await;
    let before = state.swaps.read().await[&id].status.clone();
    let result = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| {
            Err(RpcError::BadRequest("unconfirmed or spent funding".into()))
        },
        async |_: &[u8]| panic!("must not disclose secret without verified funding"),
    )
    .await;
    assert!(result.is_err());
    let swaps = state.swaps.read().await;
    assert_eq!(swaps[&id].status, before);
    assert!(swaps[&id].btc_claim_txid.is_none());
}

#[tokio::test]
async fn btc_claim_verifies_exact_public_terms_before_revealing_secret() {
    let (state, id) = claim_fixture().await;
    let funding = state.swaps.read().await[&id].btc_funding_txid.unwrap();
    let order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    let verified = std::sync::atomic::AtomicBool::new(false);
    let result = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |htlc: &vtorrent_btc::htlc::BtcHtlc, txid| {
            assert_eq!(txid, funding);
            assert_eq!(htlc.hash_lock, order.hash_lock.unwrap());
            assert_eq!(htlc.amount, order.target_amount);
            assert_eq!(Some(&htlc.recipient), order.maker_btc_address.as_ref());
            verified.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
        async |raw: &[u8]| {
            assert!(verified.load(std::sync::atomic::Ordering::SeqCst));
            let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(raw).unwrap();
            assert!(tx.input[0]
                .witness
                .iter()
                .any(|item| item == order.preimage.unwrap()));
            Ok(tx.compute_txid().to_byte_array())
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status, "BtcClaimSubmitted");
    assert!(state.swaps.read().await[&id].btc_claim_txid.is_some());
}

#[tokio::test]
async fn btc_claim_rechecks_deadline_after_network_verification() {
    let (state, id) = claim_fixture().await;
    let expiry = state.swaps.read().await[&id].btc_expiry;
    let result = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| {
            *state.mock_time.write().await = Some(u64::from(
                expiry - vtorrent_wallet_service::swap_policy::MIN_BTC_SWAP_WINDOW,
            ));
            Ok(())
        },
        async |_: &[u8]| panic!("must not reveal at deadline"),
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("window expired"));
    assert!(state.swaps.read().await[&id].btc_claim_txid.is_none());
}

#[tokio::test]
async fn btc_claim_does_not_block_order_reads_during_btc_verification() {
    let (state, id) = claim_fixture().await;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let task_state = state.clone();
    let task_id = id.clone();
    let task = tokio::spawn(async move {
        claim_btc_with_verification(
            &task_state,
            BtcClaimRequest {
                passphrase: Default::default(),
                otp_code: None,
                order_id: task_id,
            },
            async move |_: &vtorrent_btc::htlc::BtcHtlc, _| {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                Ok(())
            },
            async |raw: &[u8]| Ok(txid(raw)),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let swaps = tokio::time::timeout(std::time::Duration::from_millis(200), state.swaps.read())
        .await
        .expect("order reads must remain available while BTC verification runs");
    assert!(swaps.contains_key(&id));
    drop(swaps);
    release_tx.send(()).unwrap();
    let response = tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status, "BtcClaimSubmitted");
}

#[tokio::test]
async fn btc_claim_rejects_duplicate_recorded_claim_without_verification() {
    let (state, id, _) = claim_bump_fixture().await;
    let result = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| panic!("recorded claim must fail before scan"),
        async |_: &[u8]| panic!("recorded claim must not be broadcast again"),
    )
    .await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("already recorded"), "{error}");
}

#[tokio::test]
async fn btc_claim_rejects_order_mismatch_before_network_access() {
    for field in 0..4 {
        let (state, id) = claim_fixture().await;
        {
            let mut swaps = state.swaps.write().await;
            let swap = swaps.get_mut(&id).unwrap();
            match field {
                0 => swap.btc_amount += 1,
                1 => swap.hash_lock[0] ^= 1,
                2 => swap.btc_expiry = NOW as u32 + 48 * 3600,
                _ => swap.preimage = Some([0; 32]),
            }
        }
        assert!(claim_btc_with_verification(
            &state,
            BtcClaimRequest {
                order_id: id,
                passphrase: Default::default(),
                otp_code: None
            },
            async |_: &vtorrent_btc::htlc::BtcHtlc, _| panic!("invalid terms must fail locally"),
            async |_: &[u8]| panic!("invalid terms must not reveal secret"),
        )
        .await
        .is_err());
    }
}

#[tokio::test]
async fn btc_claim_rechecks_vtr_funding_after_network_verification() {
    let (state, id) = claim_fixture().await;
    let result = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| {
            *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
            Ok(())
        },
        async |_: &[u8]| panic!("VTR funding disappeared during verification"),
    )
    .await;
    assert!(result.is_err());
    assert!(state.swaps.read().await[&id].btc_claim_txid.is_none());
}

fn txid(raw: &[u8]) -> [u8; 32] {
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(raw).unwrap();
    tx.compute_txid().to_byte_array()
}

async fn fixture() -> (AppState, String, String) {
    use vtorrent_pq::PqKeypair;

    let maker = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let taker = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
    let maker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(
        &vtr_identity(1).0,
    ));
    let taker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(
        &vtr_identity(2).0,
    ));
    let mut btc = vtorrent_btc::wallet::BtcWallet::with_network([2; 64], bitcoin::Network::Regtest);
    btc.next_address().unwrap();
    let refund_address = btc.current_address().unwrap();
    btc.add_utxo(vtorrent_btc::utxo::Utxo {
        txid: "11".repeat(32),
        vout: 0,
        value: 200_000,
        address: refund_address.clone(),
        height: 100,
    });
    let maker_btc =
        vtorrent_btc::wallet::BtcWallet::with_network([1; 64], bitcoin::Network::Regtest);
    let secret = AtomicSwap::new();
    let mut order = SwapOrder::new(maker.into(), 1_000_000, "BTC".into(), 100_000, 48 * 3600);
    order.expiry = NOW as u32 + 48 * 3600;
    order.hash_lock = Some(secret.hash_lock);
    order.preimage = Some(secret.preimage);
    order.taker_address = Some(taker.into());
    order.maker_pq_address = Some(maker_pq.address().encode());
    order.taker_pq_address = Some(taker_pq.address().encode());
    order.maker_btc_address = Some(maker_btc.current_address().unwrap());
    let htlc = Htlc::with_expiry_pq(
        secret.hash_lock,
        taker.into(),
        maker.into(),
        taker_pq.address().encode(),
        maker_pq.address().encode(),
        order.expiry,
        order.vtr_amount,
    )
    .unwrap();
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(maker, order.vtr_amount).unwrap();
    let mut block = chain.get_block_at_height(1).unwrap().clone();
    chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    block.transactions[0].outputs[0].script_pubkey = htlc.build_script().unwrap();
    block.header.merkle_root = block.compute_merkle_root();
    order.funding_txid = Some(block.transactions[0].txid());
    chain.add_block(block).unwrap();
    for _ in 0..5 {
        chain.mint_to_address(maker, 1).unwrap();
    }
    let state = AppState::new();
    *state.chain.lock().await = chain;
    *state.mock_time.write().await = Some(NOW);
    *state.btc_network.write().await = bitcoin::Network::Regtest;
    *state.btc_wallet.write().await = Some(btc);
    // Funding spends the node's BTC wallet, which now requires an unlocked
    // wallet. The realistic precondition for a taker funding a swap is an
    // unlocked wallet, so the fixture reflects that.
    *state.wallet_unlock_expiry.write().await = Some(0);
    let id = hex::encode(order.order_id);
    let mut swap = SwapState::new(order.order_id, secret.hash_lock);
    swap.vtr_funding_txid = order.funding_txid;
    swap.status = SwapStatus::VtrFunded;
    state.swaps.write().await.insert(id.clone(), swap);
    state.order_book.write().await.add_order(order);
    (state, id, refund_address)
}

async fn btc_reconciliation_fixture() -> (AppState, String, vtorrent_btc::sync::SwapScan) {
    let (state, id, refund) = fixture().await;
    fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund,
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let funding = state.swaps.read().await[&id].btc_funding_txid.unwrap();
    let scan = vtorrent_btc::sync::SwapScan {
        tip_hash: [80; 32],
        tip_height: 20,
        scan_start: 1,
        funding: Some(vtorrent_btc::sync::SwapAnchor {
            txid: funding,
            block_hash: [90; 32],
            height: 15,
        }),
        spend: None,
        invalid_funding: false,
        coinbase: false,
        invalidated_anchor: false,
        refund_txid: None,
        preimage: None,
    };
    (state, id, scan)
}

#[tokio::test]
async fn btc_reconciliation_distinguishes_confirmations_expiry_and_reorgs() {
    use crate::btc_reconciliation::reconcile_with_scan;
    use vtorrent_node::atomic_swap::BtcSettlementState::*;
    let (state, id, mut scan) = btc_reconciliation_fixture().await;
    let raw = state.swaps.read().await[&id].btc_funding_raw.clone();
    let first = reconcile_with_scan(&state, &id, async |_, _, previous| {
        assert!(previous.is_empty());
        Ok(scan.clone())
    })
    .await
    .unwrap();
    assert_eq!(first.state, Funded);
    assert_eq!(first.funding.as_ref().unwrap().confirmations, 6);
    // Expiry and a recorded submission alone are not refund evidence.
    *state.mock_time.write().await = Some(NOW + 100_000);
    state
        .swaps
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .btc_refund_txid = Some([7; 32]);
    let expired = reconcile_with_scan(&state, &id, async |_, _, previous| {
        assert_eq!(previous.len(), 1);
        Ok(scan.clone())
    })
    .await
    .unwrap();
    assert_eq!(expired.state, Funded);
    scan.spend = Some(vtorrent_btc::sync::SwapAnchor {
        txid: [7; 32],
        block_hash: [91; 32],
        height: 20,
    });
    let shallow = reconcile_with_scan(&state, &id, async |_, _, _| Ok(scan.clone()))
        .await
        .unwrap();
    assert_eq!(shallow.state, RefundConfirming);
    scan.tip_height = 25;
    let settled = reconcile_with_scan(&state, &id, async |_, _, _| Ok(scan.clone()))
        .await
        .unwrap();
    assert_eq!(settled.state, Refunded);
    scan.spend = None;
    scan.invalidated_anchor = true;
    let reorg = reconcile_with_scan(&state, &id, async |_, _, previous| {
        assert_eq!(previous.len(), 2);
        Ok(scan.clone())
    })
    .await
    .unwrap();
    assert_eq!(reorg.state, Funded);
    assert_eq!(reorg.reorg_count, 1);
    scan.invalidated_anchor = false;
    scan.funding = None;
    let missing = reconcile_with_scan(&state, &id, async |_, _, _| Ok(scan))
        .await
        .unwrap();
    assert_eq!(missing.state, FundingNotObserved);
    assert_eq!(missing.reorg_count, 1);
    assert_eq!(state.swaps.read().await[&id].btc_funding_raw, raw);
    assert!(state
        .btc_wallet
        .read()
        .await
        .as_ref()
        .unwrap()
        .list_utxos()
        .is_empty());
}

#[tokio::test]
async fn btc_reconciliation_rejects_failed_or_changed_scans_and_preserves_previous_evidence() {
    use crate::btc_reconciliation::reconcile_with_scan;
    let (state, id, scan) = btc_reconciliation_fixture().await;
    let first = reconcile_with_scan(&state, &id, async |_, _, _| Ok(scan.clone()))
        .await
        .unwrap();
    let failed = reconcile_with_scan(&state, &id, async |_, _, _| {
        Err(RpcError::BadRequest("bad filter commitment".into()))
    })
    .await;
    assert!(failed.is_err());
    assert_eq!(
        state.swaps.read().await[&id].btc_observation.as_ref(),
        Some(&first)
    );
    let guard = state.btc_swap_scan_lock.lock().await;
    assert!(reconcile_with_scan(&state, &id, async |_, _, _| {
        panic!("busy scan must not start")
    })
    .await
    .is_err());
    drop(guard);
    let changed = reconcile_with_scan(&state, &id, async |_, _, _| {
        state
            .swaps
            .write()
            .await
            .get_mut(&id)
            .unwrap()
            .taker_btc_refund_address = Some(
            vtorrent_btc::keys::derive_address(&[3; 64], 0, bitcoin::Network::Regtest).unwrap(),
        );
        Ok(scan)
    })
    .await;
    assert!(changed.is_err());
    assert_eq!(
        state.swaps.read().await[&id].btc_observation.as_ref(),
        Some(&first)
    );
    state.swaps.write().await.get_mut(&id).unwrap().hash_lock = [0; 32];
    assert!(reconcile_with_scan(&state, &id, async |_, _, _| {
        panic!("invalid terms must not scan")
    })
    .await
    .is_err());
}

#[tokio::test]
async fn btc_reconciliation_journal_restores_snapshot_without_exposing_secrets() {
    use crate::btc_reconciliation::reconcile_with_scan;
    use tower::ServiceExt;
    let (mut state, id, scan) = btc_reconciliation_fixture().await;
    let directory = tempfile::tempdir().unwrap();
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    *state.wallet_wif.write().await = Some(vtr_identity(1).0);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let observed = reconcile_with_scan(&state, &id, async |_, _, _| Ok(scan.clone()))
        .await
        .unwrap();
    assert!(reconcile_with_scan(&state, &id, async |_, _, _| {
        *state.wallet_wif.write().await = Some(vtr_identity(2).0);
        Ok(scan)
    })
    .await
    .is_err());
    assert_eq!(
        state.swaps.read().await[&id].btc_observation.as_ref(),
        Some(&observed)
    );
    let mut restored = AppState::new_with_shared(state.chain.clone(), state.mempool.clone());
    restored.swap_recovery_dir = state.swap_recovery_dir.clone();
    *restored.btc_network.write().await = bitcoin::Network::Regtest;
    crate::swap_recovery::restore_with_wif(&restored, &vtr_identity(1).0)
        .await
        .unwrap();
    assert_eq!(
        restored.swaps.read().await[&id].btc_observation.as_ref(),
        Some(&observed)
    );
    restored.rpc_api_key = Some("btc-observation-key".into());
    let app = crate::server::build_router(restored);
    let locked = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/swap/btc-reconcile")
                .header("Content-Type", "application/json")
                .header("X-API-Key", "btc-observation-key")
                .body(axum::body::Body::from(format!(r#"{{"order_id":"{id}"}}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(locked.status(), axum::http::StatusCode::FORBIDDEN);
    let unauthorized = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/swap/btc-reconcile")
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(format!(r#"{{"order_id":"{id}"}}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), axum::http::StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/api/v1/swap/{id}/status"))
                .header("X-API-Key", "btc-observation-key")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 16384)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["btc"]["observed_at"], NOW);
    assert_eq!(body["btc_reconciled"], false);
    assert!(!text.contains(&hex::encode(
        state
            .order_book
            .read()
            .await
            .get_order(&id)
            .unwrap()
            .preimage
            .unwrap()
    )));
    for secret in ["preimage", "witness", "private", "raw", "wif"] {
        assert!(!text.contains(secret));
    }
}

#[tokio::test]
async fn funding_failure_reserves_input_and_retries_identical_transaction() {
    let (state, id, refund_address) = fixture().await;
    let attempts = Mutex::new(Vec::new());
    let result = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address.clone(),
        },
        async |raw: &[u8]| {
            attempts.lock().unwrap().push(raw.to_vec());
            Err(RpcError::BadRequest("ambiguous broadcast failure".into()))
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(state.swaps.read().await[&id].status, SwapStatus::BtcFunding);
    let btc = state.btc_wallet.read().await;
    assert!(btc.as_ref().unwrap().list_utxos().is_empty());
    assert_eq!(btc.as_ref().unwrap().pending_swap_transactions().len(), 1);
    drop(btc);
    let response = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address,
        },
        async |raw: &[u8]| {
            attempts.lock().unwrap().push(raw.to_vec());
            Ok(txid(raw))
        },
    )
    .await
    .unwrap();
    let attempts = attempts.lock().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0], attempts[1]);
    assert_eq!(response.btc_funding_txid, btc_txid_hex(&txid(&attempts[0])));
}

#[tokio::test]
async fn reserved_funding_retry_requires_more_than_the_minimum_window() {
    let (state, id, refund_address) = fixture().await;
    let _ = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            order_id: id.clone(),
            btc_refund_address: refund_address.clone(),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |_: &[u8]| Err(RpcError::BadRequest("ambiguous broadcast failure".into())),
    )
    .await;
    {
        let mut swaps = state.swaps.write().await;
        let swap = swaps.get_mut(&id).unwrap();
        swap.btc_expiry = NOW as u32 + vtorrent_wallet_service::swap_policy::MIN_BTC_SWAP_WINDOW;
    }
    let result = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            order_id: id.clone(),
            btc_refund_address: refund_address.clone(),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |_: &[u8]| panic!("window at equality must not be broadcast"),
    )
    .await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Reserved BTC funding window has elapsed"));
    {
        let mut swaps = state.swaps.write().await;
        swaps.get_mut(&id).unwrap().btc_expiry =
            NOW as u32 + vtorrent_wallet_service::swap_policy::MIN_BTC_SWAP_WINDOW + 1;
    }
    let response = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            order_id: id,
            btc_refund_address: refund_address,
            passphrase: Default::default(),
            otp_code: None,
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(response.status, "BtcFunded");
}

#[tokio::test]
async fn concurrent_funding_of_same_order_broadcasts_once() {
    let (state, id, refund_address) = fixture().await;
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let first = BtcFundRequest {
        order_id: id.clone(),
        btc_refund_address: refund_address.clone(),
        passphrase: Default::default(),
        otp_code: None,
    };
    let second = BtcFundRequest {
        order_id: id,
        btc_refund_address: refund_address,
        passphrase: Default::default(),
        otp_code: None,
    };
    let (first, second) = tokio::join!(
        fund_btc_with_broadcast(&state, first, async |raw: &[u8]| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(txid(raw))
        }),
        fund_btc_with_broadcast(&state, second, async |raw: &[u8]| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(txid(raw))
        })
    );
    assert_eq!(
        first.unwrap().btc_funding_txid,
        second.unwrap().btc_funding_txid
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn btc_refund_is_independent_and_retry_preserves_raw_transaction() {
    let (state, id, refund_address) = fixture().await;
    fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address,
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let btc_expiry = state.swaps.read().await[&id].btc_expiry;
    *state.mock_time.write().await = Some(u64::from(btc_expiry) + 1);
    // Lock the wallet: the point of this test is that a BTC refund remains
    // possible without an unlocked VTR wallet (docs/rpc-api.md).
    state.lock_wallet().await;
    let result = refund_with_broadcast(
        &state,
        SwapRefundRequest {
            order_id: id.clone(),
            leg: Some(SwapLeg::Vtr),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |_: &[u8]| panic!("VTR refund must not touch BTC"),
    )
    .await;
    assert!(result.is_err());
    assert!(state.swaps.read().await[&id].vtr_refund_txid.is_none());
    assert!(!state.is_wallet_unlocked().await);
    let attempts = Mutex::new(Vec::new());
    let result = refund_with_broadcast(
        &state,
        SwapRefundRequest {
            order_id: id.clone(),
            leg: Some(SwapLeg::Btc),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |raw: &[u8]| {
            attempts.lock().unwrap().push(raw.to_vec());
            Err(RpcError::BadRequest("ambiguous refund broadcast".into()))
        },
    )
    .await;
    assert!(result.is_err());
    {
        let mut swaps = state.swaps.write().await;
        let swap = swaps.get_mut(&id).unwrap();
        assert!(swap.btc_refund_txid.is_some());
        assert!(swap.vtr_refund_txid.is_none());
        swap.vtr_claim_txid = Some([9; 32]);
        swap.refresh_status();
    }
    let result = refund_with_broadcast(
        &state,
        SwapRefundRequest {
            order_id: id.clone(),
            leg: Some(SwapLeg::Btc),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |raw: &[u8]| {
            attempts.lock().unwrap().push(raw.to_vec());
            Ok(txid(raw))
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status, "BtcRefundSubmitted");
    let attempts = attempts.lock().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0], attempts[1]);
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&attempts[0]).unwrap();
    assert_eq!(tx.lock_time.to_consensus_u32(), btc_expiry);
}

#[tokio::test]
async fn input_reservation_and_signed_funding_survive_wallet_reload() {
    let (state, id, refund_address) = fixture().await;
    let path = std::env::temp_dir().join(format!(
        "vtr-swap-reservation-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let input = {
        let mut btc = state.btc_wallet.write().await;
        let wallet = btc.as_mut().unwrap();
        wallet.set_utxo_path(path.clone()).unwrap();
        wallet.list_utxos()[0].clone()
    };
    let response = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address,
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    state.btc_wallet.write().await.take();
    let reloaded = vtorrent_btc::wallet::BtcWallet::with_persistence(
        [2; 64],
        bitcoin::Network::Regtest,
        path.clone(),
    )
    .unwrap();
    assert!(reloaded.list_utxos().is_empty());
    let transactions = reloaded.pending_swap_transactions();
    assert_eq!(transactions.len(), 1);
    let raw = transactions.get(&response.btc_funding_txid).unwrap();
    assert_eq!(btc_txid_hex(&txid(raw)), response.btc_funding_txid);
    reloaded.add_utxo(input);
    assert!(
        reloaded.list_utxos().is_empty(),
        "rescan must not restore a reserved input"
    );
    let expiry = state.swaps.read().await[&id].btc_expiry;
    let restarted = AppState::new();
    *restarted.btc_wallet.write().await = Some(reloaded);
    *restarted.mock_time.write().await = Some(u64::from(expiry) + 1);
    let attempted_refund = Mutex::new(Vec::new());
    let result = refund_with_broadcast(
        &restarted,
        SwapRefundRequest {
            order_id: id.clone(),
            leg: Some(SwapLeg::Btc),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |raw: &[u8]| {
            *attempted_refund.lock().unwrap() = raw.to_vec();
            Err(RpcError::BadRequest("refund acknowledgement lost".into()))
        },
    )
    .await;
    assert!(result.is_err());
    assert!(!attempted_refund.lock().unwrap().is_empty());
    restarted.btc_wallet.write().await.take();
    let restarted_again = AppState::new();
    *restarted_again.btc_wallet.write().await = Some(
        vtorrent_btc::wallet::BtcWallet::with_persistence(
            [2; 64],
            bitcoin::Network::Regtest,
            path.clone(),
        )
        .unwrap(),
    );
    *restarted_again.mock_time.write().await = Some(u64::from(expiry) + 1);
    let response = refund_with_broadcast(
        &restarted_again,
        SwapRefundRequest {
            order_id: id,
            leg: Some(SwapLeg::Btc),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |raw: &[u8]| {
            assert_eq!(raw, attempted_refund.lock().unwrap().as_slice());
            Ok(txid(raw))
        },
    )
    .await
    .unwrap();
    assert_eq!(response.status, "BtcRefundSubmitted");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn competing_orders_cannot_reuse_reserved_btc_input() {
    let (state, id, refund_address) = fixture().await;
    let mut other = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    other.order_id[0] ^= 1;
    let other_id = hex::encode(other.order_id);
    let mut other_swap = SwapState::new(other.order_id, other.hash_lock.unwrap());
    other_swap.vtr_funding_txid = other.funding_txid;
    other_swap.status = SwapStatus::VtrFunded;
    state.order_book.write().await.add_order(other);
    state
        .swaps
        .write()
        .await
        .insert(other_id.clone(), other_swap);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let (first, second) = tokio::join!(
        fund_btc_with_broadcast(
            &state,
            BtcFundRequest {
                passphrase: Default::default(),
                otp_code: None,
                order_id: id,
                btc_refund_address: refund_address.clone()
            },
            async |raw: &[u8]| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok(txid(raw))
            }
        ),
        fund_btc_with_broadcast(
            &state,
            BtcFundRequest {
                passphrase: Default::default(),
                otp_code: None,
                order_id: other_id,
                btc_refund_address: refund_address
            },
            async |raw: &[u8]| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(txid(raw))
            }
        )
    );
    assert_ne!(first.is_ok(), second.is_ok());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistence_failure_never_broadcasts_or_consumes_input() {
    let (state, id, refund_address) = fixture().await;
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("state");
    std::fs::create_dir(&parent).unwrap();
    let path = parent.join("utxos.json");
    state
        .btc_wallet
        .write()
        .await
        .as_mut()
        .unwrap()
        .set_utxo_path(path.clone())
        .unwrap();
    // Removing the parent after the path is adopted makes the next save fail
    // with a real filesystem error for every user, including root.
    std::fs::remove_dir_all(&parent).unwrap();
    let result = fund_btc_with_broadcast(
        &state,
        BtcFundRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
            btc_refund_address: refund_address,
        },
        async |_: &[u8]| panic!("must persist before broadcast"),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        state
            .btc_wallet
            .read()
            .await
            .as_ref()
            .unwrap()
            .list_utxos()
            .len(),
        1
    );
    assert!(state
        .btc_wallet
        .read()
        .await
        .as_ref()
        .unwrap()
        .pending_swap_transactions()
        .is_empty());
    assert_eq!(state.swaps.read().await[&id].status, SwapStatus::VtrFunded);
}

// ─── BTC claim RBF bump ─────────────────────────────────────────────────────

/// Build a swap whose BTC claim has been submitted, ready to be bumped.
async fn claim_bump_fixture() -> (AppState, String, [u8; 32]) {
    let (state, id) = claim_fixture().await;
    // The recovery journal requires an unlocked wallet to persist.
    *state.wallet_wif.write().await = Some(vtr_identity(1).0);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let funding = state.swaps.read().await[&id].btc_funding_txid.unwrap();
    claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| Ok(()),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let claim = state.swaps.read().await[&id].btc_claim_txid.unwrap();
    assert_ne!(claim, funding);
    (state, id, claim)
}

fn bump_request(id: &str, parent: [u8; 32], fee: u64) -> crate::models::BtcClaimBumpRequest {
    crate::models::BtcClaimBumpRequest {
        order_id: id.into(),
        replaces_txid: hex::encode(parent),
        total_fee_satoshis: fee,
        approve: true,
        passphrase: Default::default(),
        otp_code: None,
    }
}

#[tokio::test]
async fn btc_claim_bump_rejects_changed_order_amount_before_broadcast() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    state.swaps.write().await.get_mut(&id).unwrap().btc_amount -= 100;
    let called = std::sync::atomic::AtomicBool::new(false);
    let result = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(txid(raw))
        },
    )
    .await;
    assert!(result.is_err(), "changed amount must not be signed");
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    assert!(state.swaps.read().await[&id]
        .btc_claim_replacements
        .is_empty());
}

#[tokio::test]
async fn btc_claim_bump_rejects_changed_destination_or_unsafe_expiry() {
    for change_destination in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, id, claim) = claim_bump_fixture().await;
        state.swap_recovery_dir = Some(directory.path().to_path_buf());
        {
            let mut swaps = state.swaps.write().await;
            let swap = swaps.get_mut(&id).unwrap();
            if change_destination {
                swap.maker_btc_address = swap.taker_btc_refund_address.clone();
            } else {
                swap.btc_expiry = u32::MAX;
            }
        }
        let result = crate::btc_claim_bump::bump_with_broadcast(
            &state,
            bump_request(&id, claim, 6_000),
            async |_: &[u8]| panic!("changed terms must not be broadcast"),
        )
        .await;
        assert!(result.is_err());
        assert!(state.swaps.read().await[&id]
            .btc_claim_replacements
            .is_empty());
    }
}

#[tokio::test]
async fn btc_claim_bump_requires_explicit_approval() {
    let (state, id, claim) = claim_bump_fixture().await;
    let mut req = bump_request(&id, claim, 6_000);
    req.approve = false;
    assert!(crate::btc_claim_bump::bump(&state, req).await.is_err());
    // State must be untouched.
    assert_eq!(state.swaps.read().await[&id].btc_claim_txid, Some(claim));
}

#[tokio::test]
async fn btc_claim_bump_requires_durable_recovery() {
    let (state, id, claim) = claim_bump_fixture().await;
    // claim_fixture does not set swap_recovery_dir.
    assert!(state.swap_recovery_dir.is_none());
    let err = crate::btc_claim_bump::bump(&state, bump_request(&id, claim, 6_000))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("recovery"));
}

#[tokio::test]
async fn btc_claim_bump_rejects_non_increasing_fee() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    // The original claim paid BTC_HTLC_FEE_SATOSHIS; an equal fee must fail
    // BIP-125 rule 4.
    let err = crate::btc_claim_bump::bump(
        &state,
        bump_request(
            &id,
            claim,
            vtorrent_node::atomic_swap::BTC_HTLC_FEE_SATOSHIS,
        ),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("strictly increase"));
}

#[tokio::test]
async fn btc_claim_bump_persists_when_recovery_was_enabled_before_claim() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id) = claim_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    *state.wallet_wif.write().await = Some(vtr_identity(1).0);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let funding = state.swaps.read().await[&id].btc_funding_txid.unwrap();
    claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            passphrase: Default::default(),
            otp_code: None,
            order_id: id.clone(),
        },
        async |_: &vtorrent_btc::htlc::BtcHtlc, _| Ok(()),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let claim = state.swaps.read().await[&id].btc_claim_txid.unwrap();
    assert_ne!(claim, funding);

    let response = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(response.replaces_txid, btc_txid_hex(&claim));
}

#[tokio::test]
async fn btc_claim_bump_replaces_with_higher_fee_and_signals_rbf() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    let response = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(response.status, "BtcClaimReplaced");
    assert_eq!(response.replaces_txid, btc_txid_hex(&claim));

    let swaps = state.swaps.read().await;
    let swap = &swaps[&id];
    let replacement = swap.latest_btc_claim().unwrap();
    assert_eq!(response.txid, btc_txid_hex(&replacement.txid));
    assert_eq!(replacement.replaces_txid, claim);
    assert_eq!(replacement.total_fee_satoshis, 6_000);
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&replacement.raw).unwrap();
    assert!(tx.input[0].sequence.is_rbf(), "replacement must signal RBF");
    // The replacement pays the higher fee, so its output is smaller.
    assert_eq!(tx.output[0].value.to_sat(), swap.btc_amount - 6_000);
    assert_eq!(swap.btc_claim_txid, Some(replacement.replaces_txid));
}

#[tokio::test]
async fn btc_claim_bump_round_trips_display_order_and_accepts_raw_parents() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    assert_ne!(btc_txid_hex(&claim), hex::encode(claim));
    let display_parent = btc_txid_hex(&claim);
    let mut request = bump_request(&id, claim, 6_000);
    request.replaces_txid = display_parent.clone();
    let first = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        request.clone(),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(first.replaces_txid, display_parent);
    let raw_first = state.swaps.read().await[&id]
        .latest_btc_claim()
        .unwrap()
        .txid;
    assert_eq!(first.txid, btc_txid_hex(&raw_first));

    let retried =
        crate::btc_claim_bump::bump_with_broadcast(&state, request, async |raw: &[u8]| {
            Ok(txid(raw))
        })
        .await
        .unwrap();
    assert_eq!(retried.txid, first.txid);
    let raw_retry = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(raw_retry.txid, first.txid);
    assert_eq!(raw_retry.replaces_txid, display_parent);

    let mut second = bump_request(&id, raw_first, 7_000);
    second.replaces_txid = first.txid.clone();
    let next = crate::btc_claim_bump::bump_with_broadcast(&state, second, async |raw: &[u8]| {
        Ok(txid(raw))
    })
    .await
    .unwrap();
    assert_eq!(next.replaces_txid, first.txid);
    let swaps = state.swaps.read().await;
    let replacements = &swaps[&id].btc_claim_replacements;
    assert_eq!(replacements.len(), 2);
    assert_eq!(replacements[1].replaces_txid, raw_first);
}

#[tokio::test]
async fn btc_claim_bump_rejects_stale_parent() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    // First bump succeeds.
    crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    // A second bump naming the original (now superseded) parent must fail.
    let err = crate::btc_claim_bump::bump(&state, bump_request(&id, claim, 7_000))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Stale"));
}

#[tokio::test]
async fn btc_claim_persist_refuses_a_shorter_lineage() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    let mut shortened = state.swaps.read().await[&id].clone();
    shortened.btc_claim_replacements.pop();
    assert!(
        crate::swap_recovery::persist(&state, &order, Some(&shortened))
            .await
            .is_err(),
        "a persisted claim chain must not be discarded or replaced"
    );
}

#[tokio::test]
async fn restore_adopts_the_latest_signed_claim_raw() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, claim) = claim_bump_fixture().await;
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    let first = crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, claim, 6_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let first_txid: [u8; 32] = hex::decode(&first.txid).unwrap().try_into().unwrap();
    let mut first_raw = first_txid;
    first_raw.reverse();
    crate::btc_claim_bump::bump_with_broadcast(
        &state,
        bump_request(&id, first_raw, 7_000),
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    let saved_raw = state.swaps.read().await[&id].btc_claim_raw.clone().unwrap();

    // Simulate memory holding the first replacement while the record holds
    // both. Restore must take the longer chain and its raw transaction.
    let mut shortened = state.swaps.read().await[&id].clone();
    shortened.btc_claim_replacements.truncate(1);
    shortened.btc_claim_raw = shortened.btc_claim_replacements[0].raw.clone().into();
    state.swaps.write().await.insert(id.clone(), shortened);

    crate::swap_recovery::restore_with_wif(&state, &vtr_identity(1).0)
        .await
        .unwrap();
    let merged = &state.swaps.read().await[&id];
    assert_eq!(merged.btc_claim_replacements.len(), 2);
    assert_eq!(
        merged.btc_claim_raw.as_deref(),
        Some(saved_raw.as_slice()),
        "the restored raw must price the latest replacement"
    );
}

// ─── Cross-node preimage handoff (S5) ───────────────────────────────────────

/// A funded swap whose taker is `vtr_identity(2)`, so its WIF signs the claim.
async fn cross_node_fixture(path: &std::path::Path) -> (AppState, String, [u8; 32]) {
    let (state, id, taker) = recovery_fixture(path).await;
    let wall_now = vtorrent_core::time::now_secs();
    let mut order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    order.expiry = wall_now as u32 + 48 * 3600;
    *state.mock_time.write().await = Some(u64::from(order.expiry) - 48 * 3600);
    state.order_book.write().await.replace_order(order);
    match_recovery(&state, &id, &taker).await.unwrap();
    let funding = state.swaps.read().await[&id]
        .vtr_funding_tx
        .clone()
        .unwrap();
    mine_recovery_transaction(&state, funding, wall_now as u32).await;
    *state.mock_time.write().await = Some(wall_now);
    let preimage = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .preimage
        .unwrap();
    (state, id, preimage)
}

#[tokio::test]
async fn vtr_claim_uses_preimage_recovered_from_the_observed_btc_claim() {
    // A taker on a different node does not hold the preimage. Once the maker's
    // BTC claim is confirmed and the taker's own scan has recorded it, the
    // claim must succeed with an empty `preimage` field.
    let directory = tempfile::tempdir().unwrap();
    let (state, id, preimage) = cross_node_fixture(directory.path()).await;
    // Simulate the reconciliation scan having recorded the revealed preimage.
    state.swaps.write().await.get_mut(&id).unwrap().preimage = Some(preimage);

    let result = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: String::new(),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(2).0,
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status, "VtrClaimSubmitted");
    assert!(state.swaps.read().await[&id].vtr_claim_txid.is_some());
}

#[tokio::test]
async fn vtr_claim_rejects_a_taker_pq_key_the_wallet_does_not_hold() {
    let (state, id) = claim_fixture().await;
    let preimage = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .preimage
        .unwrap();
    let err = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: hex::encode(preimage),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(3).0,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::Unauthorized(_)), "{err:?}");
    assert!(state.swaps.read().await[&id].vtr_claim_txid.is_none());
}

#[tokio::test]
async fn vtr_claim_without_preimage_or_observation_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, _preimage) = cross_node_fixture(directory.path()).await;
    // Clear any recorded preimage and supply none.
    state.swaps.write().await.get_mut(&id).unwrap().preimage = None;
    let err = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: String::new(),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(2).0,
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("no confirmed BTC claim"), "{err}");
}

#[tokio::test]
async fn automatic_claim_retries_after_recovery_write_failure() {
    let directory = tempfile::tempdir().unwrap();
    let (mut state, id, preimage) = cross_node_fixture(directory.path()).await;
    *state.wallet_wif.write().await = Some(vtr_identity(2).0);
    {
        let mut swaps = state.swaps.write().await;
        let swap = swaps.get_mut(&id).unwrap();
        swap.preimage = Some(preimage);
        swap.btc_observation = Some(vtorrent_node::atomic_swap::BtcSwapObservation {
            network: "regtest".into(),
            observed_at: 0,
            tip_hash: "00".repeat(32),
            tip_height: 1,
            scan_start: 1,
            state: vtorrent_node::atomic_swap::BtcSettlementState::Claimed,
            funding: None,
            spend: None,
            reorg_count: 0,
        });
    }
    let blocked = directory.path().join("not-a-directory");
    std::fs::write(&blocked, b"blocked").unwrap();
    state.swap_recovery_dir = Some(blocked);
    crate::btc_reconciliation::maybe_auto_claim_vtr(&state, &id, true).await;
    let claim = state.swaps.read().await[&id]
        .vtr_claim_txid
        .expect("claim built");
    assert!(state.mempool.lock().await.get_transaction(&claim).is_none());
    state.swap_recovery_dir = Some(directory.path().to_path_buf());
    crate::btc_reconciliation::maybe_auto_claim_vtr(&state, &id, true).await;
    assert!(
        state.mempool.lock().await.get_transaction(&claim).is_some(),
        "claim must be retried"
    );
}

#[tokio::test]
async fn automatic_claim_is_attempted_during_final_hour() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, preimage) = cross_node_fixture(directory.path()).await;
    *state.wallet_wif.write().await = Some(vtr_identity(2).0);
    let expiry = state.order_book.read().await.get_order(&id).unwrap().expiry;
    *state.mock_time.write().await = Some(u64::from(expiry) - 1800);
    {
        let mut swaps = state.swaps.write().await;
        let swap = swaps.get_mut(&id).unwrap();
        swap.preimage = Some(preimage);
        swap.btc_observation = Some(vtorrent_node::atomic_swap::BtcSwapObservation {
            network: "regtest".into(),
            observed_at: 0,
            tip_hash: "00".repeat(32),
            tip_height: 1,
            scan_start: 1,
            state: vtorrent_node::atomic_swap::BtcSettlementState::Claimed,
            funding: None,
            spend: None,
            reorg_count: 0,
        });
    }
    crate::btc_reconciliation::maybe_auto_claim_vtr(&state, &id, true).await;
    let claim = state.swaps.read().await[&id]
        .vtr_claim_txid
        .expect("claim built");
    assert!(state.mempool.lock().await.get_transaction(&claim).is_some());
}

#[tokio::test]
async fn automatic_claim_survives_a_failed_btc_scan() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, preimage) = cross_node_fixture(directory.path()).await;
    *state.wallet_wif.write().await = Some(vtr_identity(2).0);
    {
        let mut swaps = state.swaps.write().await;
        let swap = swaps.get_mut(&id).unwrap();
        swap.preimage = Some(preimage);
        swap.btc_observation = Some(vtorrent_node::atomic_swap::BtcSwapObservation {
            network: "regtest".into(),
            observed_at: 0,
            tip_hash: "00".repeat(32),
            tip_height: 1,
            scan_start: 1,
            state: vtorrent_node::atomic_swap::BtcSettlementState::Claimed,
            funding: None,
            spend: Some(vtorrent_node::atomic_swap::SwapConfirmation {
                txid: "11".repeat(32),
                block_hash: "22".repeat(32),
                height: 1,
                confirmations: 100,
            }),
            reorg_count: 0,
        });
    }
    // No BTC wallet is installed, so the scan fails before the claim attempt.
    crate::btc_reconciliation::reconcile_and_maybe_claim(&state, &id).await;
    let claim = state.swaps.read().await[&id]
        .vtr_claim_txid
        .expect("claim built");
    assert!(state.mempool.lock().await.get_transaction(&claim).is_some());
}

#[tokio::test]
async fn conflicted_vtr_claim_is_replaced_with_a_higher_fee() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, preimage) = cross_node_fixture(directory.path()).await;
    state.swaps.write().await.get_mut(&id).unwrap().preimage = Some(preimage);
    let first = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: String::new(),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(2).0,
        },
    )
    .await
    .unwrap();
    let old_value = state.swaps.read().await[&id]
        .vtr_claim_tx
        .as_ref()
        .unwrap()
        .outputs[0]
        .value;
    state
        .swaps
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .vtr_claim_conflicted = true;

    let second = vtr_claim_with_state(
        &state,
        VtrClaimRequest {
            order_id: id.clone(),
            preimage: String::new(),
            passphrase: String::new().into(),
            otp_code: None,
            taker_wif: vtr_identity(2).0,
        },
    )
    .await
    .unwrap();

    let swap = state.swaps.read().await[&id].clone();
    assert_ne!(first.txid, second.txid);
    assert_eq!(swap.vtr_claim_bumps, 1);
    assert!(
        swap.vtr_claim_tx.as_ref().unwrap().outputs[0].value < old_value,
        "the replacement must pay a higher fee"
    );
}

async fn import_funding_fixture(
    recovery_root: &std::path::Path,
) -> (AppState, String, String, String, String) {
    import_funding_fixture_with_expiry(recovery_root, NOW as u32 + 48 * 3600).await
}

async fn import_funding_fixture_with_expiry(
    recovery_root: &std::path::Path,
    order_expiry: u32,
) -> (AppState, String, String, String, String) {
    use vtorrent_pq::PqKeypair;

    let (wif, maker) = vtr_identity(1);
    let (_, taker) = vtr_identity(2);
    let maker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&wif));
    let taker_pq = PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(
        &vtr_identity(2).0,
    ));
    let refund_btc =
        vtorrent_btc::wallet::BtcWallet::with_network([2; 64], bitcoin::Network::Regtest);
    let refund_address = refund_btc.current_address().unwrap();
    let maker_btc =
        vtorrent_btc::wallet::BtcWallet::with_network([1; 64], bitcoin::Network::Regtest);
    let maker_btc_address = maker_btc.current_address().unwrap();
    let secret = AtomicSwap::new();
    let mut order = SwapOrder::new(maker.clone(), 1_000_000, "BTC".into(), 100_000, 48 * 3600);
    order.expiry = order_expiry;
    order.hash_lock = Some(secret.hash_lock);
    order.preimage = Some(secret.preimage);
    order.taker_address = Some(taker.clone());
    order.maker_pq_address = Some(maker_pq.address().encode());
    order.taker_pq_address = Some(taker_pq.address().encode());
    order.maker_btc_address = Some(maker_btc_address.clone());
    let htlc = Htlc::with_expiry_pq(
        secret.hash_lock,
        taker,
        maker.clone(),
        taker_pq.address().encode(),
        maker_pq.address().encode(),
        order.expiry,
        order.vtr_amount,
    )
    .unwrap();
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(&maker, order.vtr_amount).unwrap();
    let mut block = chain.get_block_at_height(1).unwrap().clone();
    chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    block.transactions[0].outputs[0].script_pubkey = htlc.build_script().unwrap();
    block.header.merkle_root = block.compute_merkle_root();
    order.funding_txid = Some(block.transactions[0].txid());
    chain.add_block(block).unwrap();
    for _ in 0..5 {
        chain.mint_to_address(&maker, 1).unwrap();
    }
    let mut state = AppState::new();
    *state.chain.lock().await = chain;
    *state.mock_time.write().await = Some(NOW);
    *state.btc_network.write().await = bitcoin::Network::Regtest;
    *state.btc_wallet.write().await = Some(maker_btc);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let wif_string = (*wif).clone();
    *state.wallet_wif.write().await = Some(wif);
    *state.wallet_change_address.write().await = Some(maker);
    *state.wallet_pq_key.write().await = Some(maker_pq.clone());
    *state.wallet_pq_address.write().await = Some(maker_pq.address().encode());
    let id = hex::encode(order.order_id);
    let mut swap = SwapState::new(order.order_id, secret.hash_lock);
    swap.vtr_funding_txid = order.funding_txid;
    swap.status = SwapStatus::VtrFunded;
    state.swaps.write().await.insert(id.clone(), swap);
    state.order_book.write().await.add_order(order);
    state.swap_recovery_dir = Some(recovery_root.to_path_buf());
    (state, id, wif_string, refund_address, maker_btc_address)
}

fn valid_import_expiry() -> u32 {
    NOW as u32 + 42 * 3600
}

fn import_request(
    id: &str,
    txid_display: &str,
    refund_address: &str,
    expiry: u32,
) -> ImportBtcFundingRequest {
    ImportBtcFundingRequest {
        order_id: id.to_string(),
        btc_funding_txid: txid_display.to_string(),
        btc_refund_address: refund_address.to_string(),
        btc_expiry: expiry,
        passphrase: Default::default(),
        otp_code: None,
    }
}

#[tokio::test]
async fn import_btc_funding_records_verified_terms_and_journals() {
    use bitcoin::hashes::Hash as _;
    let directory = tempfile::tempdir().unwrap();
    let (state, id, wif, refund_address, maker_btc_address) =
        import_funding_fixture(directory.path()).await;
    let txid_bytes = [0x55; 32];
    let txid_display = bitcoin::Txid::from_byte_array(txid_bytes).to_string();
    let expiry = valid_import_expiry();
    let order = state
        .order_book
        .read()
        .await
        .get_order(&id)
        .unwrap()
        .clone();
    let request = import_request(&id, &txid_display, &refund_address, expiry);
    let response = import_btc_funding_with_verification(
        &state,
        request,
        &wif,
        async |htlc: &vtorrent_btc::htlc::BtcHtlc, txid| {
            assert_eq!(txid, txid_bytes);
            assert_eq!(htlc.hash_lock, order.hash_lock.unwrap());
            assert_eq!(htlc.recipient, maker_btc_address);
            assert_eq!(htlc.refund_address, refund_address);
            assert_eq!(htlc.expiry, expiry);
            assert_eq!(htlc.amount, order.target_amount);
            assert_eq!(htlc.network, bitcoin::Network::Regtest);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(response.order_id, id);
    assert_eq!(response.btc_funding.txid, txid_display);
    assert_eq!(response.btc_funding.refund_address, refund_address);
    assert_eq!(response.btc_funding.amount_satoshis, order.target_amount);
    assert_eq!(response.btc_funding.expiry, expiry);
    assert_eq!(response.status, "BtcFunded");
    {
        let swaps = state.swaps.read().await;
        let swap = &swaps[&id];
        assert_eq!(swap.btc_funding_txid, Some(txid_bytes));
        assert_eq!(
            swap.taker_btc_refund_address.as_deref(),
            Some(refund_address.as_str())
        );
        assert_eq!(swap.btc_amount, order.target_amount);
        assert_eq!(swap.btc_expiry, expiry);
        assert_eq!(swap.status, SwapStatus::BtcFunded);
    }

    let claimed = claim_btc_with_verification(
        &state,
        BtcClaimRequest {
            order_id: id.clone(),
            passphrase: Default::default(),
            otp_code: None,
        },
        async |htlc: &vtorrent_btc::htlc::BtcHtlc, txid| {
            assert_eq!(txid, txid_bytes);
            assert_eq!(htlc.expiry, expiry);
            Ok(())
        },
        async |raw: &[u8]| Ok(txid(raw)),
    )
    .await
    .unwrap();
    assert_eq!(claimed.status, "BtcClaimSubmitted");

    let restored = restart_recovery(&state).await;
    {
        let swaps = restored.swaps.read().await;
        let swap = &swaps[&id];
        assert_eq!(swap.btc_funding_txid, Some(txid_bytes));
        assert_eq!(swap.btc_expiry, expiry);
    }
    let status = crate::swap_reconciliation::get_swap_status(
        axum::extract::State(Arc::new(restored)),
        axum::extract::Path(id.clone()),
    )
    .await
    .unwrap()
    .0;
    let json = serde_json::to_value(status).unwrap();
    assert_eq!(json["btc_claim_recorded"], true);
    assert_eq!(json["btc_funding"]["txid"], txid_display);
    assert_eq!(json["btc_funding"]["refund_address"], refund_address);
    assert_eq!(json["btc_funding"]["amount_satoshis"], order.target_amount);
    assert_eq!(json["btc_funding"]["expiry"], expiry);
}

#[tokio::test]
async fn import_btc_funding_is_idempotent_and_rejects_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, wif, refund_address, _) = import_funding_fixture(directory.path()).await;
    let txid_bytes = [0x66; 32];
    let txid_display = bitcoin::Txid::from_byte_array(txid_bytes).to_string();
    let expiry = valid_import_expiry();
    let request = import_request(&id, &txid_display, &refund_address, expiry);
    import_btc_funding_with_verification(&state, request.clone(), &wif, async |_, _| Ok(()))
        .await
        .unwrap();
    let before = state.swaps.read().await[&id].clone();
    let repeated = import_btc_funding_with_verification(&state, request, &wif, async |_, _| {
        panic!("idempotent import must not re-verify")
    })
    .await
    .unwrap();
    assert_eq!(repeated.btc_funding.txid, txid_display);
    assert_eq!(
        state.swaps.read().await[&id].btc_funding_txid,
        before.btc_funding_txid
    );

    let other_refund =
        vtorrent_btc::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let conflict = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &other_refund, expiry),
        &wif,
        async |_, _| panic!("conflict must fail before verification"),
    )
    .await;
    assert!(
        matches!(conflict, Err(RpcError::BadRequest(_))),
        "{conflict:?}"
    );
    let after = state.swaps.read().await[&id].clone();
    assert_eq!(
        after.taker_btc_refund_address,
        before.taker_btc_refund_address
    );
    assert_eq!(after.btc_funding_txid, before.btc_funding_txid);
}

#[tokio::test]
async fn import_btc_funding_rejects_unauthorized_or_wrong_order() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, wif, refund_address, _) = import_funding_fixture(directory.path()).await;
    let txid_display = bitcoin::Txid::from_byte_array([0x77; 32]).to_string();
    let expiry = valid_import_expiry();
    let req = import_request(&id, &txid_display, &refund_address, expiry);

    let wrong_wif = (*vtr_identity(3).0).clone();
    let err =
        import_btc_funding_with_verification(&state, req.clone(), &wrong_wif, async |_, _| {
            panic!("wrong wallet must fail before verification")
        })
        .await
        .unwrap_err();
    assert!(matches!(err, RpcError::Unauthorized(_)), "{err:?}");

    let missing_order = import_request(&"00".repeat(32), &txid_display, &refund_address, expiry);
    let err = import_btc_funding_with_verification(&state, missing_order, &wif, async |_, _| {
        panic!("unknown order must fail before verification")
    })
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::NotFound(_)), "{err:?}");

    {
        let mut book = state.order_book.write().await;
        let mut order = book.get_order(&id).unwrap().clone();
        order.preimage = None;
        book.replace_order(order);
    }
    let err = import_btc_funding_with_verification(&state, req.clone(), &wif, async |_, _| {
        panic!("no-preimage order must fail before verification")
    })
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
}

#[tokio::test]
async fn import_btc_funding_validates_expiry_and_funding_verification() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, wif, refund_address, _) = import_funding_fixture(directory.path()).await;
    let txid_display = bitcoin::Txid::from_byte_array([0x88; 32]).to_string();
    let valid = valid_import_expiry();
    for (expiry, label) in [
        (NOW as u32 + 3600, "minimum window"),
        (NOW as u32 + 43 * 3600, "VTR safety margin"),
    ] {
        let err = import_btc_funding_with_verification(
            &state,
            import_request(&id, &txid_display, &refund_address, expiry),
            &wif,
            async |_, _| panic!("{label} expiry must fail before verification"),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::BadRequest(_)), "{label}: {err:?}");
    }
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, "not-a-txid", &refund_address, valid),
        &wif,
        async |_, _| panic!("malformed txid must fail before verification"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, "not-an-address", valid),
        &wif,
        async |_, _| panic!("malformed refund must fail before verification"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
    let wrong_network_refund =
        vtorrent_btc::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Bitcoin).unwrap();
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &wrong_network_refund, valid),
        &wif,
        async |_, _| panic!("wrong-network refund must fail before verification"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, valid),
        &wif,
        async |_, _| Err(RpcError::BadRequest("unconfirmed or spent funding".into())),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
    let swap = state.swaps.read().await[&id].clone();
    assert!(swap.btc_funding_txid.is_none());
    assert_eq!(swap.btc_expiry, 0);

    // A taker may fund earlier and the maker import after its own clock moved;
    // the supplied expiry stays authoritative as long as it remains safe.
    *state.mock_time.write().await = Some(NOW + 2 * 3600);
    import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, valid),
        &wif,
        async |_, _| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(state.swaps.read().await[&id].btc_expiry, valid);
}

#[tokio::test]
async fn import_btc_funding_persistence_failure_leaves_memory_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let blocker = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    let (state, id, wif, refund_address, _) = import_funding_fixture(blocker.path()).await;
    let txid_display = bitcoin::Txid::from_byte_array([0x99; 32]).to_string();
    let expiry = valid_import_expiry();
    let result = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, expiry),
        &wif,
        async |_, _| Ok(()),
    )
    .await;
    assert!(result.is_err(), "persistence failure must be returned");
    let swap = state.swaps.read().await[&id].clone();
    assert!(swap.btc_funding_txid.is_none());
    assert!(swap.taker_btc_refund_address.is_none());
    assert_eq!(swap.btc_amount, 0);
    assert_eq!(swap.btc_expiry, 0);
}

#[tokio::test]
async fn import_btc_funding_rejects_locked_wallet_and_missing_swap() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, wif, refund_address, _) = import_funding_fixture(directory.path()).await;
    let txid_display = bitcoin::Txid::from_byte_array([0xaa; 32]).to_string();
    let expiry = valid_import_expiry();
    *state.wallet_unlock_expiry.write().await = Some(1);
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, expiry),
        &wif,
        async |_, _| panic!("locked wallet must fail before verification"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::WalletLocked), "{err:?}");
    *state.wallet_unlock_expiry.write().await = Some(0);
    state.swaps.write().await.remove(&id);
    let err = import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, expiry),
        &wif,
        async |_, _| panic!("missing swap must fail before verification"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RpcError::BadRequest(_)), "{err:?}");
}

#[tokio::test]
async fn import_btc_funding_accepts_capped_long_order_expiry() {
    let directory = tempfile::tempdir().unwrap();
    let order_expiry = NOW as u32 + 96 * 3600;
    let (state, id, wif, refund_address, _) =
        import_funding_fixture_with_expiry(directory.path(), order_expiry).await;
    // The taker funded at NOW with the 48-hour cap; the maker imports later.
    *state.mock_time.write().await = Some(NOW + 2 * 3600);
    let supplied_expiry = NOW as u32 + 48 * 3600;
    let txid_display = bitcoin::Txid::from_byte_array([0xbb; 32]).to_string();
    import_btc_funding_with_verification(
        &state,
        import_request(&id, &txid_display, &refund_address, supplied_expiry),
        &wif,
        async |htlc: &vtorrent_btc::htlc::BtcHtlc, _| {
            assert_eq!(htlc.expiry, supplied_expiry);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(
        state.swaps.read().await[&id].btc_expiry,
        supplied_expiry,
        "the taker's funded expiry must not be recomputed from import time"
    );
}

#[tokio::test]
async fn match_funds_order_from_extra_wallet_key() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, taker) = recovery_fixture(directory.path()).await;
    let extra_wif = state.wallet_wif.read().await.clone().unwrap();
    let extra_key =
        crate::handlers::derive_hot_wallet_key_material(extra_wif.as_str(), Some("Extra".into()))
            .unwrap();
    let (primary_wif, primary_address) = vtr_identity(7);
    let primary_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&primary_wif));
    *state.wallet_wif.write().await = Some(primary_wif.clone());
    *state.wallet_change_address.write().await = Some(primary_address);
    *state.wallet_pq_key.write().await = Some(primary_pq.clone());
    *state.wallet_pq_address.write().await = Some(primary_pq.address().encode());
    *state.wallet_extra_keys.write().await = vec![extra_key];

    let (taker_wif, _) = vtr_identity(2);
    let taker_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&taker_wif))
            .address()
            .encode();
    match_dex_order_with_wif(
        &state,
        MatchOrderRequest {
            order_id: id.clone(),
            taker_address: taker,
            taker_pq_address: taker_pq,
            passphrase: String::new().into(),
            otp_code: None,
        },
        primary_wif.as_str(),
    )
    .await
    .unwrap();
    assert!(state.swaps.read().await.contains_key(&id));
}

#[tokio::test]
async fn import_match_accepts_extra_taker_key() {
    let (state, request, taker_wif, _) = import_match_fixture(false).await;
    let order_id = request.order_id.clone();
    let extra_key =
        crate::handlers::derive_hot_wallet_key_material(taker_wif.as_str(), Some("Extra".into()))
            .unwrap();
    let (primary_wif, primary_address) = vtr_identity(8);
    let primary_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&primary_wif));
    *state.wallet_wif.write().await = Some(primary_wif.clone());
    *state.wallet_change_address.write().await = Some(primary_address);
    *state.wallet_pq_key.write().await = Some(primary_pq.clone());
    *state.wallet_pq_address.write().await = Some(primary_pq.address().encode());
    *state.wallet_extra_keys.write().await = vec![extra_key];

    import_match_with_wif(&state, request, primary_wif.as_str())
        .await
        .unwrap();
    assert!(state.swaps.read().await.contains_key(&order_id));
}

#[tokio::test]
async fn extra_key_swap_recovery_is_restored_with_all_wallet_keys() {
    let directory = tempfile::tempdir().unwrap();
    let (state, id, taker) = recovery_fixture(directory.path()).await;
    let extra_wif = state.wallet_wif.read().await.clone().unwrap();
    let extra_key =
        crate::handlers::derive_hot_wallet_key_material(extra_wif.as_str(), Some("Extra".into()))
            .unwrap();
    let (primary_wif, primary_address) = vtr_identity(7);
    let primary_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&primary_wif));
    *state.wallet_wif.write().await = Some(primary_wif.clone());
    *state.wallet_change_address.write().await = Some(primary_address);
    *state.wallet_pq_key.write().await = Some(primary_pq.clone());
    *state.wallet_pq_address.write().await = Some(primary_pq.address().encode());
    *state.wallet_extra_keys.write().await = vec![extra_key];
    let (taker_wif, _) = vtr_identity(2);
    let taker_pq =
        vtorrent_pq::PqKeypair::from_seed(crate::handlers::derive_hot_wallet_pq_seed(&taker_wif))
            .address()
            .encode();
    match_dex_order_with_wif(
        &state,
        MatchOrderRequest {
            order_id: id.clone(),
            taker_address: taker,
            taker_pq_address: taker_pq,
            passphrase: String::new().into(),
            otp_code: None,
        },
        primary_wif.as_str(),
    )
    .await
    .unwrap();

    let restored_state = || async {
        let mut restored = AppState::new_with_shared(
            state.chain.clone(),
            Arc::new(tokio::sync::Mutex::new(
                vtorrent_node::mempool::Mempool::new(10_000),
            )),
        );
        restored.swap_recovery_dir = state.swap_recovery_dir.clone();
        *restored.mock_time.write().await = *state.mock_time.read().await;
        *restored.btc_network.write().await = *state.btc_network.read().await;
        restored
    };

    let restored_primary = restored_state().await;
    crate::swap_recovery::restore_with_wif(&restored_primary, primary_wif.as_str())
        .await
        .unwrap();
    assert!(restored_primary
        .order_book
        .read()
        .await
        .get_order(&id)
        .is_none());

    let restored_all = restored_state().await;
    crate::swap_recovery::restore_with_wifs(
        &restored_all,
        &[primary_wif.to_string(), extra_wif.to_string()],
    )
    .await
    .unwrap();
    assert!(restored_all
        .order_book
        .read()
        .await
        .get_order(&id)
        .is_some());
    assert!(restored_all.swaps.read().await.contains_key(&id));
}
