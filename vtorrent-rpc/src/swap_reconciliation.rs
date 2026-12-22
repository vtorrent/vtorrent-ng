use crate::error::{RpcError, RpcResult};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use std::sync::Arc;
use vtorrent_node::atomic_swap::{
    Htlc, SwapConfirmation, SwapOrder, SwapState, VtrSettlementState, VtrSwapObservation,
};
use vtorrent_node::block::Transaction;
use vtorrent_node::chain::Chain;
use vtorrent_node::mempool::Mempool;

#[derive(serde::Serialize)]
pub struct SwapStatusResponse {
    pub order_id: String,
    pub vtr: VtrSwapObservation,
    pub btc_reconciled: bool,
    pub btc_claim_recorded: bool,
    pub btc: Option<vtorrent_node::atomic_swap::BtcSwapObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btc_funding: Option<crate::models::BtcFundingInfo>,
}

pub fn btc_funding_info(swap: &SwapState) -> Option<crate::models::BtcFundingInfo> {
    let txid = swap.btc_funding_txid?;
    let refund_address = swap.taker_btc_refund_address.clone()?;
    if swap.btc_amount == 0 || swap.btc_expiry == 0 {
        return None;
    }
    Some(crate::models::BtcFundingInfo {
        txid: crate::handlers::btc_txid_hex(&txid),
        refund_address,
        amount_satoshis: swap.btc_amount,
        expiry: swap.btc_expiry,
    })
}

pub async fn get_swap_status(
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
) -> RpcResult<Json<SwapStatusResponse>> {
    let vtr = status(&state, &order_id).await?;
    let (btc, btc_funding, btc_claim_recorded) = {
        let swaps = state.swaps.read().await;
        let swap = swaps.get(&order_id);
        (
            swap.and_then(|swap| swap.btc_observation.clone()),
            swap.and_then(btc_funding_info),
            swap.is_some_and(|swap| swap.btc_claim_txid.is_some()),
        )
    };
    Ok(Json(SwapStatusResponse {
        btc,
        btc_funding,
        order_id,
        vtr,
        btc_reconciled: false,
        btc_claim_recorded,
    }))
}

pub async fn reconcile_swap(
    State(state): State<Arc<AppState>>,
    Json(req): Json<crate::models::BtcClaimRequest>,
) -> RpcResult<Json<SwapStatusResponse>> {
    let vtr = reconcile(&state, &req.order_id).await?;
    let (btc, btc_funding, btc_claim_recorded) = {
        let swaps = state.swaps.read().await;
        let swap = swaps.get(&req.order_id);
        (
            swap.and_then(|swap| swap.btc_observation.clone()),
            swap.and_then(btc_funding_info),
            swap.is_some_and(|swap| swap.btc_claim_txid.is_some()),
        )
    };
    Ok(Json(SwapStatusResponse {
        btc,
        btc_funding,
        order_id: req.order_id,
        vtr,
        btc_reconciled: false,
        btc_claim_recorded,
    }))
}

pub const SETTLEMENT_CONFIRMATIONS: u32 = 6;

fn confirmed_transaction(
    chain: &Chain,
    txid: &[u8; 32],
) -> Option<(Transaction, SwapConfirmation)> {
    let (tx, block_hash, height) = chain
        .get_transaction(txid)
        .map(|(tx, hash, height)| (tx.clone(), hash, height))
        .or_else(|| chain.get_transaction_owned(txid))?;
    if chain.block_hash_at_height(height) != Some(block_hash) || tx.txid() != *txid {
        return None;
    }
    Some((
        tx,
        SwapConfirmation {
            txid: hex::encode(txid),
            block_hash: hex::encode(block_hash),
            height,
            confirmations: chain.best_height().saturating_sub(height).saturating_add(1),
        },
    ))
}

pub(crate) fn claim_preimage_matches(
    tx: &vtorrent_node::block::Transaction,
    funding_txid: &[u8; 32],
    hash_lock: &[u8; 32],
) -> bool {
    let Some(input) = tx
        .inputs
        .iter()
        .find(|input| input.prev_txid == *funding_txid && input.prev_vout == 0)
    else {
        return false;
    };
    let script = &input.script_sig;
    use sha2::{Digest, Sha256};
    // The claim pushes the 32-byte preimage and then any truthy selector.
    // Match the preimage push by its hash rather than a fixed selector byte.
    for start in 0..script.len().saturating_sub(32) {
        let pushed = if script[start] == 0x20 {
            Some((start + 1, start + 33))
        } else if script[start] == 0x4c
            && script.get(start + 1) == Some(&0x20)
            && start + 34 <= script.len()
        {
            Some((start + 2, start + 34))
        } else if script[start] == 0x4d
            && script.get(start + 1) == Some(&0x20)
            && script.get(start + 2) == Some(&0x00)
            && start + 35 <= script.len()
        {
            Some((start + 3, start + 35))
        } else {
            None
        };
        if let Some((from, to)) = pushed {
            if Sha256::digest(&script[from..to]).as_slice() == hash_lock {
                return true;
            }
        }
    }
    false
}

/// Whether any transaction in `transactions` is a VTR claim on the HTLC.
pub(crate) fn any_pending_claim<'a, I>(
    transactions: I,
    funding_txid: &[u8; 32],
    hash_lock: &[u8; 32],
) -> bool
where
    I: IntoIterator<Item = &'a vtorrent_node::block::Transaction>,
{
    transactions
        .into_iter()
        .any(|tx| claim_preimage_matches(tx, funding_txid, hash_lock))
}

fn observes_spend(tx: &vtorrent_node::block::Transaction, funding: &[u8; 32]) -> bool {
    tx.inputs
        .iter()
        .any(|input| input.prev_txid == *funding && input.prev_vout == 0)
}

/// Derive settlement only from the active chain and current mempool, never submission flags.
pub fn observe_vtr(
    chain: &Chain,
    mempool: &Mempool,
    order: &SwapOrder,
    swap: &SwapState,
) -> VtrSwapObservation {
    use VtrSettlementState::*;
    let previous = swap.vtr_observation.as_ref();
    let invalidated_anchor = previous.is_some_and(|old| {
        [&old.funding, &old.spend]
            .into_iter()
            .flatten()
            .any(|anchor| {
                chain
                    .block_hash_at_height(anchor.height)
                    .map(hex::encode)
                    .as_deref()
                    != Some(anchor.block_hash.as_str())
            })
    });
    let mut observation = VtrSwapObservation {
        tip_hash: chain.best_hash().map(hex::encode).unwrap_or_default(),
        tip_height: chain.best_height(),
        state: NotFunded,
        funding: None,
        spend: None,
        pending_spend_txid: None,
        reorg_count: previous
            .map(|old| old.reorg_count)
            .unwrap_or(0)
            .saturating_add(u32::from(invalidated_anchor)),
    };
    if order.order_id != swap.order_id
        || order.hash_lock != Some(swap.hash_lock)
        || order.funding_txid != swap.vtr_funding_txid
    {
        observation.state = InvalidFunding;
        return observation;
    }
    let Some(funding_txid) = swap.vtr_funding_txid else {
        return observation;
    };
    let contract = order
        .hash_lock
        .zip(order.taker_address.as_ref())
        .and_then(|(hash, taker)| {
            Htlc::with_expiry_pq(
                hash,
                taker.clone(),
                order.maker_address.clone(),
                order.taker_pq_address.clone()?,
                order.maker_pq_address.clone()?,
                order.expiry,
                order.vtr_amount,
            )
            .ok()
        });
    let Some(contract) = contract else {
        observation.state = InvalidFunding;
        return observation;
    };
    let Ok(script) = contract.build_script() else {
        observation.state = InvalidFunding;
        return observation;
    };
    let confirmed = confirmed_transaction(chain, &funding_txid);
    let transaction = confirmed
        .as_ref()
        .map(|(tx, _)| tx)
        .or_else(|| mempool.get_transaction(&funding_txid));
    let Some(transaction) = transaction else {
        observation.state = if swap.vtr_funding_tx.is_some() {
            FundingPrepared
        } else {
            FundingMissing
        };
        return observation;
    };
    if !transaction
        .outputs
        .first()
        .is_some_and(|output| output.value == order.vtr_amount && output.script_pubkey == script)
    {
        observation.state = InvalidFunding;
        return observation;
    }
    let Some((_, funding)) = confirmed else {
        observation.state = FundingPending;
        return observation;
    };
    observation.funding = Some(funding.clone());
    if chain.get_utxo(&funding_txid, 0).is_none() {
        let previous_spend = previous
            .and_then(|obs| obs.spend.as_ref())
            .and_then(|anchor| hex::decode(&anchor.txid).ok()?.try_into().ok());
        let recorded_spend = [swap.vtr_claim_txid, swap.vtr_refund_txid, previous_spend]
            .into_iter()
            .flatten()
            .chain(
                swap.vtr_refund_replacements
                    .iter()
                    .map(|r| r.transaction.txid()),
            )
            .find_map(|txid| {
                confirmed_transaction(chain, &txid)
                    .filter(|(tx, _)| observes_spend(tx, &funding_txid))
            });
        let spend = recorded_spend.or_else(|| {
            (funding.height..=chain.best_height())
                .rev()
                .find_map(|height| {
                    let stored;
                    let block = match chain.get_block_at_height(height) {
                        Some(block) => block,
                        None => {
                            stored = chain.get_block_owned(&chain.block_hash_at_height(height)?)?;
                            &stored
                        }
                    };
                    block
                        .transactions
                        .iter()
                        .find(|tx| observes_spend(tx, &funding_txid))
                        .and_then(|tx| confirmed_transaction(chain, &tx.txid()))
                })
        });
        if let Some((tx, anchor)) = spend {
            let txid = tx.txid();
            observation.spend = Some(anchor);
            let settled = observation
                .spend
                .as_ref()
                .is_some_and(|c| c.confirmations >= SETTLEMENT_CONFIRMATIONS);
            let locally_recorded = Some(txid) == swap.vtr_claim_txid;
            let claim = locally_recorded
                || order
                    .hash_lock
                    .is_some_and(|hash| claim_preimage_matches(&tx, &funding_txid, &hash));
            observation.state = if claim {
                if settled {
                    Claimed
                } else {
                    ClaimConfirming
                }
            } else if swap.is_vtr_refund(&txid) || confirmed_refund(&contract, &funding_txid, &tx) {
                if settled {
                    Refunded
                } else {
                    RefundConfirming
                }
            } else {
                SpentElsewhere
            };
        } else {
            observation.state = SpendUnknown;
        }
        return observation;
    }
    if let Some(tx) = mempool
        .get_transactions()
        .iter()
        .find(|tx| observes_spend(tx, &funding_txid))
    {
        let txid = tx.txid();
        observation.pending_spend_txid = Some(hex::encode(txid));
        let claim = Some(txid) == swap.vtr_claim_txid
            || order
                .hash_lock
                .is_some_and(|hash| claim_preimage_matches(tx, &funding_txid, &hash));
        observation.state = if claim {
            ClaimPending
        } else if swap.is_vtr_refund(&txid) {
            RefundPending
        } else {
            CompetingSpendPending
        };
    } else if swap.vtr_claim_tx.is_some() {
        observation.state = ClaimPrepared;
    } else if swap.vtr_refund_tx.is_some() {
        observation.state = RefundPrepared;
    } else {
        observation.state = if funding.confirmations >= SETTLEMENT_CONFIRMATIONS {
            Funded
        } else {
            FundingConfirming
        };
    }
    observation
}

// The active chain already verified the PQ signature against the funding script.
fn confirmed_refund(
    contract: &Htlc,
    funding: &[u8; 32],
    tx: &vtorrent_node::block::Transaction,
) -> bool {
    let ([input], [output]) = (tx.inputs.as_slice(), tx.outputs.as_slice()) else {
        return false;
    };
    if input.prev_txid != *funding
        || input.prev_vout != 0
        || input.script_sig != [0, 0]
        || tx.lock_time != contract.expiry
        || output.value == 0
        || output.value >= contract.amount
    {
        return false;
    }
    contract
        .build_refund_tx_unsigned(*funding, contract.amount - output.value)
        .is_ok_and(|expected| {
            tx.outputs == expected.outputs
                && tx.claim_address == expected.claim_address
                && tx.tx_type == expected.tx_type
        })
}

/// Read current chain evidence without transmitting transactions or changing the journal.
pub async fn status(state: &AppState, order_id: &str) -> RpcResult<VtrSwapObservation> {
    let order = state
        .order_book
        .read()
        .await
        .get_order(order_id)
        .cloned()
        .ok_or_else(|| {
            RpcError::NotFound(
                "Swap order not found; unlock its wallet to restore recovery records".into(),
            )
        })?;
    let swap = state
        .swaps
        .read()
        .await
        .get(order_id)
        .cloned()
        .ok_or_else(|| RpcError::NotFound("Swap state not found".into()))?;
    let chain = state.chain.lock().await;
    let mempool = state.mempool.lock().await;
    Ok(observe_vtr(&chain, &mempool, &order, &swap))
}

/// Persist a fresh observation without changing the original signed recovery transactions.
pub async fn reconcile(state: &AppState, order_id: &str) -> RpcResult<VtrSwapObservation> {
    let order = state
        .order_book
        .read()
        .await
        .get_order(order_id)
        .cloned()
        .ok_or_else(|| RpcError::NotFound("Swap order not found".into()))?;
    let mut swaps = state.swaps.write().await;
    let swap = swaps
        .get_mut(order_id)
        .ok_or_else(|| RpcError::NotFound("Swap state not found".into()))?;
    if order.order_id != swap.order_id
        || order.hash_lock != Some(swap.hash_lock)
        || order.funding_txid != swap.vtr_funding_txid
    {
        return Err(RpcError::BadRequest(
            "Order and swap recovery metadata disagree; use the read-only status check".into(),
        ));
    }
    let observation = {
        let chain = state.chain.lock().await;
        let mempool = state.mempool.lock().await;
        observe_vtr(&chain, &mempool, &order, swap)
    };
    let mut updated = swap.clone();
    updated.vtr_observation = Some(observation.clone());
    let changed = swap.vtr_observation.as_ref().is_none_or(|old| {
        let anchor = |confirmation: &Option<SwapConfirmation>| {
            confirmation
                .as_ref()
                .map(|c| (c.txid.clone(), c.block_hash.clone(), c.height))
        };
        old.state != observation.state
            || old.reorg_count != observation.reorg_count
            || old.pending_spend_txid != observation.pending_spend_txid
            || anchor(&old.funding) != anchor(&observation.funding)
            || anchor(&old.spend) != anchor(&observation.spend)
    });
    if changed {
        crate::swap_recovery::persist(state, &order, Some(&updated)).await?;
    }
    swap.vtr_observation = Some(observation.clone());
    Ok(observation)
}

/// Refresh local VTR evidence while unlocked; this never signs or transmits funds.
pub async fn run_reconciler(state: AppState) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if !state.is_wallet_unlocked().await {
            continue;
        }
        let ids: Vec<_> = state.swaps.read().await.keys().cloned().collect();
        for id in ids {
            if !state.is_wallet_unlocked().await {
                break;
            }
            if let Err(error) = reconcile(&state, &id).await {
                tracing::warn!(order_id = %id, error = %error, "VTR swap reconciliation failed");
            }
        }
    }
}

// ─── Swap deadlines (for notifications) ──────────────────────────────────────

#[derive(Debug, serde::Serialize)]
pub struct SwapDeadline {
    pub order_id: String,
    pub status: String,
    /// BTC HTLC expiry (unix seconds).
    pub btc_expiry: u32,
    /// Seconds until expiry (negative if already past).
    pub seconds_remaining: i64,
    /// Whether the swap still has funds at risk (not yet claimed/refunded).
    pub at_risk: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct SwapDeadlinesResponse {
    pub now: u32,
    pub deadlines: Vec<SwapDeadline>,
}

/// GET /api/v1/swap/deadlines
///
/// Read-only: every open swap with its BTC HTLC expiry and time remaining, so
/// the UI can raise escalating, money-critical notifications. A missed
/// `btc_expiry` can strand funds. See `docs/notifications-design.md`.
fn swap_at_risk(swap: &vtorrent_node::atomic_swap::SwapState) -> bool {
    use vtorrent_node::atomic_swap::{BtcSettlementState, VtrSettlementState};
    let vtr_settled = swap.vtr_observation.as_ref().is_some_and(|observation| {
        matches!(
            observation.state,
            VtrSettlementState::Claimed | VtrSettlementState::Refunded
        )
    });
    let btc_settled = swap.btc_observation.as_ref().is_some_and(|observation| {
        matches!(
            observation.state,
            BtcSettlementState::Claimed | BtcSettlementState::Refunded
        )
    });
    !(vtr_settled && btc_settled)
}

pub async fn get_swap_deadlines(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<SwapDeadlinesResponse>> {
    let now = vtorrent_core::time::now_secs() as u32;
    let swaps = state.swaps.read().await;
    let mut deadlines: Vec<SwapDeadline> = swaps
        .iter()
        .map(|(order_id, swap)| {
            let at_risk = swap_at_risk(swap);
            SwapDeadline {
                order_id: order_id.clone(),
                status: format!("{:?}", swap.status),
                btc_expiry: swap.btc_expiry,
                seconds_remaining: swap.btc_expiry as i64 - now as i64,
                at_risk,
            }
        })
        .collect();
    // Most urgent first.
    deadlines.sort_by_key(|d| d.seconds_remaining);
    Ok(Json(SwapDeadlinesResponse { now, deadlines }))
}

#[cfg(test)]
#[test]
fn counterparty_refund_requires_the_maker_output_and_refund_branch() {
    let contract = Htlc::with_expiry_pq(
        [7; 32],
        "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        "QejevRZD5h2GQ7kGxgCEUv76weKQ3akJ13".into(),
        "QhcsVJb6dbxxYNMdropi6b1r1oktLpANrG".into(),
        1_797_602_205,
        100_000_000,
    )
    .unwrap();
    let funding = [8; 32];
    let mut tx = contract.build_refund_tx_unsigned(funding, 20_000).unwrap();
    tx.inputs[0].sequence = u32::MAX - 2;
    tx.inputs[0].script_sig = vec![0, 0];
    assert!(confirmed_refund(&contract, &funding, &tx));
    tx.inputs[0].script_sig = vec![0, 1];
    assert!(!confirmed_refund(&contract, &funding, &tx));
    tx.inputs[0].script_sig = vec![0, 0];
    tx.outputs[0].script_pubkey.clear();
    assert!(!confirmed_refund(&contract, &funding, &tx));
}

#[cfg(test)]
mod deadline_tests {
    use super::swap_at_risk;
    use vtorrent_node::atomic_swap::{
        BtcSettlementState, BtcSwapObservation, SwapState, SwapStatus, VtrSettlementState,
        VtrSwapObservation,
    };

    fn vtr(state: VtrSettlementState) -> VtrSwapObservation {
        VtrSwapObservation {
            tip_hash: "00".into(),
            tip_height: 1,
            state,
            funding: None,
            spend: None,
            pending_spend_txid: None,
            reorg_count: 0,
        }
    }

    fn btc(state: BtcSettlementState) -> BtcSwapObservation {
        BtcSwapObservation {
            network: "regtest".into(),
            observed_at: 1,
            tip_hash: "00".into(),
            tip_height: 1,
            scan_start: 0,
            state,
            funding: None,
            spend: None,
            reorg_count: 0,
        }
    }

    #[test]
    fn submitted_txids_alone_do_not_clear_risk() {
        let mut swap = SwapState::new([1; 32], [2; 32]);
        swap.status = SwapStatus::Claimed;
        assert!(swap_at_risk(&swap));
        swap.vtr_observation = Some(vtr(VtrSettlementState::Claimed));
        swap.btc_observation = Some(btc(BtcSettlementState::ClaimConfirming));
        assert!(swap_at_risk(&swap));
        swap.btc_observation = Some(btc(BtcSettlementState::Claimed));
        assert!(!swap_at_risk(&swap));
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use vtorrent_node::block::{Transaction, TxInput, TxOutput, TxType};

    fn spend(script_sig: Vec<u8>) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::AtomicSwap,
            inputs: vec![TxInput {
                prev_txid: [4u8; 32],
                prev_vout: 0,
                script_sig,
                sequence: u32::MAX - 2,
            }],
            outputs: vec![TxOutput {
                value: 1_000,
                script_pubkey: vec![0x51],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    #[test]
    fn pending_claim_detection_accepts_a_hash_match_and_rejects_a_refund() {
        let preimage = [7u8; 32];
        let hash_lock: [u8; 32] = Sha256::digest(preimage).into();
        let mut claim_script = vec![0x20];
        claim_script.extend_from_slice(&preimage);
        claim_script.extend_from_slice(&[0x02]);
        let claim = spend(claim_script);
        assert!(any_pending_claim([&claim], &[4u8; 32], &hash_lock));

        let refund = spend(vec![0x00, 0x63]);
        assert!(!any_pending_claim([&refund], &[4u8; 32], &hash_lock));

        let mut wrong = vec![0x20];
        wrong.extend_from_slice(&[9u8; 32]);
        wrong.extend_from_slice(&[0x51]);
        assert!(!any_pending_claim([&spend(wrong)], &[4u8; 32], &hash_lock));
    }
}
