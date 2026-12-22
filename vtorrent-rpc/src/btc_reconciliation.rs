use crate::btc_peers::resolve_btc_peers;
use crate::error::{RpcError, RpcResult};
use crate::state::AppState;
use axum::{extract::State, Json};
use bitcoin::hashes::Hash;
use std::{str::FromStr, sync::Arc};
use vtorrent_btc::{
    htlc::BtcHtlc,
    sync::{SwapAnchor, SwapScan},
};
use vtorrent_node::atomic_swap::{
    BtcSettlementState, BtcSwapObservation, SwapConfirmation, SwapOrder, SwapState,
    VtrSettlementState,
};

pub async fn reconcile_btc_swap(
    State(state): State<Arc<AppState>>,
    Json(req): Json<crate::models::BtcClaimRequest>,
) -> RpcResult<Json<BtcSwapObservation>> {
    reconcile(&state, &req.order_id).await.map(Json)
}

/// Request a fresh BTC scan. This neither signs transactions nor releases input reservations.
pub async fn reconcile(state: &AppState, order_id: &str) -> RpcResult<BtcSwapObservation> {
    reconcile_with_scan(state, order_id, async |htlc, txid, previous| {
        let scan = async {
            let peers = resolve_btc_peers(state, htlc.network).await?;
            let btc = state.btc_wallet.read().await;
            btc.as_ref()
                .ok_or_else(|| RpcError::BadRequest("BTC wallet not initialized".into()))?
                .observe_swap(
                    &htlc,
                    txid,
                    &peers,
                    crate::handlers::now_secs_mock(state).await,
                    &previous,
                )
                .await
                .map_err(|e| RpcError::BadRequest(format!("BTC settlement scan failed: {e}")))
        };
        tokio::time::timeout(std::time::Duration::from_secs(120), scan)
            .await
            .map_err(|_| RpcError::BadRequest("BTC settlement scan timed out".into()))?
    })
    .await
}

fn contract(
    order: &SwapOrder,
    swap: &SwapState,
    network: bitcoin::Network,
) -> RpcResult<(BtcHtlc, [u8; 32])> {
    if order.order_id != swap.order_id
        || order.hash_lock != Some(swap.hash_lock)
        || order.funding_txid != swap.vtr_funding_txid
        || order.maker_btc_address != swap.maker_btc_address
        || order.target_asset != "BTC"
        || order.target_amount != swap.btc_amount
        || swap.btc_amount == 0
        || swap.btc_expiry < 500_000_000
        || swap
            .btc_expiry
            .checked_add(vtorrent_wallet_service::swap_policy::SWAP_CLAIM_SAFETY_MARGIN)
            .is_none_or(|expiry| expiry > order.expiry)
    {
        return Err(RpcError::BadRequest(
            "BTC recovery terms do not match the order".into(),
        ));
    }
    let missing = || RpcError::BadRequest("BTC funding contract metadata missing".into());
    let htlc = BtcHtlc {
        hash_lock: swap.hash_lock,
        recipient: swap.maker_btc_address.clone().ok_or_else(missing)?,
        refund_address: swap.taker_btc_refund_address.clone().ok_or_else(missing)?,
        expiry: swap.btc_expiry,
        amount: swap.btc_amount,
        network,
    };
    htlc.build_script()
        .map_err(|e| RpcError::BadRequest(e.to_string()))?;
    Ok((htlc, swap.btc_funding_txid.ok_or_else(missing)?))
}

fn previous_anchors(swap: &SwapState, network: bitcoin::Network) -> RpcResult<Vec<SwapAnchor>> {
    let Some(old) = &swap.btc_observation else {
        return Ok(vec![]);
    };
    if old.network != network.to_string() {
        return Err(RpcError::BadRequest(
            "BTC observation network mismatch".into(),
        ));
    }
    [&old.funding, &old.spend]
        .into_iter()
        .flatten()
        .map(|anchor| {
            Ok(SwapAnchor {
                txid: bitcoin::Txid::from_str(&anchor.txid)
                    .map_err(|_| RpcError::BadRequest("Invalid BTC transaction anchor".into()))?
                    .to_byte_array(),
                block_hash: bitcoin::BlockHash::from_str(&anchor.block_hash)
                    .map_err(|_| RpcError::BadRequest("Invalid BTC block anchor".into()))?
                    .to_byte_array(),
                height: anchor.height,
            })
        })
        .collect()
}

pub(crate) async fn reconcile_with_scan(
    state: &AppState,
    order_id: &str,
    scan: impl AsyncFnOnce(BtcHtlc, [u8; 32], Vec<SwapAnchor>) -> RpcResult<SwapScan>,
) -> RpcResult<BtcSwapObservation> {
    let _scan_guard = state
        .btc_swap_scan_lock
        .try_lock()
        .map_err(|_| RpcError::BadRequest("A BTC settlement scan is already running".into()))?;
    if state.swap_recovery_dir.is_some() && !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let wallet_identity = state.wallet_wif.read().await.clone();
    if state.swap_recovery_dir.is_some() && wallet_identity.is_none() {
        return Err(RpcError::WalletLocked);
    }
    let order = state
        .order_book
        .read()
        .await
        .get_order(order_id)
        .cloned()
        .ok_or_else(|| RpcError::NotFound("Swap order not found".into()))?;
    let original = state
        .swaps
        .read()
        .await
        .get(order_id)
        .cloned()
        .ok_or_else(|| RpcError::NotFound("Swap state not found".into()))?;
    let network = *state.btc_network.read().await;
    let (htlc, txid) = contract(&order, &original, network)?;
    let previous = previous_anchors(&original, network)?;
    let evidence = scan(htlc.clone(), txid, previous).await?;

    let order = state
        .order_book
        .read()
        .await
        .get_order(order_id)
        .cloned()
        .ok_or_else(|| RpcError::NotFound("Swap order disappeared".into()))?;
    let mut swaps = state.swaps.write().await;
    let current = swaps
        .get_mut(order_id)
        .ok_or_else(|| RpcError::NotFound("Swap state disappeared".into()))?;
    let (fresh, fresh_txid) = contract(&order, current, *state.btc_network.read().await)?;
    if fresh != htlc || fresh_txid != txid || current.btc_observation != original.btc_observation {
        return Err(RpcError::BadRequest(
            "BTC recovery terms changed during scan; retry".into(),
        ));
    }
    let observation = observe(
        &evidence,
        current,
        network,
        crate::handlers::now_secs_mock(state).await,
    );
    let mut updated = current.clone();
    updated.btc_observation = Some(observation.clone());
    // Record the preimage revealed by a confirmed maker claim in the swap
    // state (never in the observation, which must stay secret-free). This is
    // how a taker on a different node learns the secret and can then call
    // `vtr-claim` without supplying it out of band.
    if matches!(
        observation.state,
        vtorrent_node::atomic_swap::BtcSettlementState::Claimed
            | vtorrent_node::atomic_swap::BtcSettlementState::ClaimConfirming
    ) {
        if let Some(preimage) = evidence.preimage {
            updated.preimage = Some(preimage);
        }
    }
    crate::swap_recovery::persist_for_wallet(
        state,
        &order,
        Some(&updated),
        wallet_identity.as_ref().map(|wif| wif.as_str()),
    )
    .await?;
    current.btc_observation = Some(observation.clone());
    current.preimage = updated.preimage;
    Ok(observation)
}

fn observe(
    scan: &SwapScan,
    swap: &SwapState,
    network: bitcoin::Network,
    now: u64,
) -> BtcSwapObservation {
    use BtcSettlementState::*;
    let anchor = |a: &SwapAnchor| SwapConfirmation {
        txid: bitcoin::Txid::from_byte_array(a.txid).to_string(),
        block_hash: bitcoin::BlockHash::from_byte_array(a.block_hash).to_string(),
        height: a.height,
        confirmations: scan.tip_height.saturating_sub(a.height).saturating_add(1),
    };
    let funding = scan.funding.as_ref().map(anchor);
    let spend = scan.spend.as_ref().map(anchor);
    let settled = spend.as_ref().is_some_and(|a| a.confirmations >= 6);
    let state = if scan.invalid_funding {
        InvalidFunding
    } else if funding.is_none() {
        FundingNotObserved
    } else if let Some(spend) = &scan.spend {
        if Some(spend.txid) == swap.btc_claim_txid || scan.preimage.is_some() {
            if settled {
                Claimed
            } else {
                ClaimConfirming
            }
        } else if Some(spend.txid) == swap.btc_refund_txid || Some(spend.txid) == scan.refund_txid {
            if settled {
                Refunded
            } else {
                RefundConfirming
            }
        } else {
            SpentElsewhere
        }
    } else if scan.coinbase && funding.as_ref().is_some_and(|a| a.confirmations < 100) {
        FundingImmature
    } else if funding.as_ref().is_some_and(|a| a.confirmations >= 6) {
        Funded
    } else {
        FundingConfirming
    };
    BtcSwapObservation {
        network: network.to_string(),
        observed_at: now,
        tip_hash: bitcoin::BlockHash::from_byte_array(scan.tip_hash).to_string(),
        tip_height: scan.tip_height,
        scan_start: scan.scan_start,
        state,
        funding,
        spend,
        reorg_count: swap
            .btc_observation
            .as_ref()
            .map(|o| o.reorg_count)
            .unwrap_or(0)
            .saturating_add(u32::from(scan.invalidated_anchor)),
    }
}

/// Whether a persisted BTC reservation is a release candidate.
///
/// Requires a tracked input and an expired HTLC. Confirmation status is checked
/// separately against a fresh scan.
fn is_release_candidate(contract: &vtorrent_btc::utxo::SwapContract, now: u64) -> bool {
    contract.input_txid.is_some() && u64::from(contract.expiry) < now
}

/// Whether a full-chain fresh scan proves the funding transaction is not
/// confirmed. Bounded scans cannot establish absence for late funding below
/// their start height, so they never qualify for contract deletion.
fn scan_proves_unfunded(scan: &SwapScan) -> bool {
    scan.scan_start == 1 && scan.funding.is_none()
}

/// Release requires both a full-chain unfunded scan and a confirmed spend of
/// the reserved input. A bounded or confirmed-only scan alone cannot prove the
/// input is free for another swap.
fn reservation_release_proved(scan: &SwapScan, input_spent: bool) -> bool {
    scan_proves_unfunded(scan) && input_spent
}

/// Release BTC input reservations whose funding transaction can no longer be
/// claimed.
///
/// A reservation is only released when all of these hold:
/// 1. The HTLC has expired (`now > contract.expiry`). After expiry the maker
///    can no longer claim, so a funding tx that later confirms can only be
///    refunded by us — it can never be claimed out from under a new swap.
/// 2. A fresh full-chain scan (`scan_start == 1`) reports the funding tx as not
///    observed, so no late funding below a truncated scan window is hidden.
/// 3. A confirmed spend of the reserved input is proven; that makes the signed
///    funding transaction impossible to confirm.
///
/// The scan is BIP-158 (confirmed-only), so it does not prove absence from the
/// mempool; conditions 1 and 3 still make release safe. A truncated scan keeps
/// the contract and reservation for review even when the input is spent,
/// because a late funding transaction below the scan start is indistinguishable
/// from a non-funding spend.
///
/// Returns the number of reservations released. Failures on individual
/// contracts are logged and skipped; they are retried on the next call.
pub async fn release_expired_reservations(state: &AppState) -> usize {
    let now = crate::handlers::now_secs_mock(state).await;
    let network = *state.btc_network.read().await;
    let candidates: Vec<vtorrent_btc::utxo::SwapContract> = {
        let btc = state.btc_wallet.read().await;
        let Some(wallet) = btc.as_ref() else {
            return 0;
        };
        wallet
            .swap_contracts()
            .into_iter()
            .filter(|c| is_release_candidate(c, now))
            .collect()
    };
    let peers = match resolve_btc_peers(state, network).await {
        Ok(peers) => peers,
        Err(error) => {
            tracing::warn!("BTC reservation release peer resolution failed: {}", error);
            return 0;
        }
    };
    let mut released = 0;
    for contract in candidates {
        let htlc = BtcHtlc {
            hash_lock: contract.hash_lock,
            recipient: contract.recipient.clone(),
            refund_address: contract.refund_address.clone(),
            expiry: contract.expiry,
            amount: contract.amount,
            network,
        };
        let funding_txid = match bitcoin::Txid::from_str(&contract.funding_txid) {
            Ok(txid) => txid.to_byte_array(),
            Err(_) => {
                tracing::warn!(
                    order_id = %contract.order_id,
                    "BTC reservation has an invalid funding txid; not releasing"
                );
                continue;
            }
        };
        let scan = match scan_contract(state, &htlc, funding_txid, &peers).await {
            Ok(scan) => scan,
            Err(error) => {
                tracing::debug!(
                    order_id = %contract.order_id,
                    error = %error,
                    "BTC reservation release scan failed; will retry"
                );
                continue;
            }
        };
        if release_contract_with_scan(state, &contract, &scan, &peers).await {
            released += 1;
        }
    }
    released
}

async fn release_contract_with_scan(
    state: &AppState,
    contract: &vtorrent_btc::utxo::SwapContract,
    scan: &SwapScan,
    peers: &[std::net::SocketAddr],
) -> bool {
    if !scan_proves_unfunded(scan) {
        tracing::info!(
            order_id = %contract.order_id,
            scan_start = scan.scan_start,
            "BTC scan does not prove funding absent; keeping reservation for review"
        );
        return false;
    }
    let (Some(input_txid), Some(input_vout)) =
        (contract.input_txid.as_deref(), contract.input_vout)
    else {
        return false;
    };
    let spent = {
        let btc = state.btc_wallet.read().await;
        let Some(wallet) = btc.as_ref() else {
            return false;
        };
        // Bound the network scan while this read guard is held; an
        // unresponsive peer set must not block BTC wallet writes forever.
        match tokio::time::timeout(
            std::time::Duration::from_secs(120),
            wallet.scan_reserved_input_spent(input_txid, input_vout, peers),
        )
        .await
        {
            Ok(result) => result.unwrap_or(false),
            Err(_) => {
                tracing::warn!(
                    order_id = %contract.order_id,
                    "BTC reserved-input spend scan timed out; keeping reservation"
                );
                return false;
            }
        }
    };
    if !reservation_release_proved(scan, spent) {
        tracing::info!(
            order_id = %contract.order_id,
            scan_start = scan.scan_start,
            "BTC reserved input is not observed spent; keeping reservation for review"
        );
        return false;
    }
    let btc = state.btc_wallet.read().await;
    let Some(wallet) = btc.as_ref() else {
        return false;
    };
    match wallet.release_swap_reservation(&contract.order_id) {
        Ok(true) => {
            tracing::info!(
                order_id = %contract.order_id,
                "Released expired BTC input reservation"
            );
            true
        }
        Ok(false) => false,
        Err(error) => {
            tracing::warn!(
                order_id = %contract.order_id,
                error = %error,
                "Could not persist BTC reservation release"
            );
            false
        }
    }
}

/// Run a BTC settlement scan for a contract using already-resolved peers.
async fn scan_contract(
    state: &AppState,
    htlc: &BtcHtlc,
    funding_txid: [u8; 32],
    peers: &[std::net::SocketAddr],
) -> RpcResult<SwapScan> {
    let btc = state.btc_wallet.read().await;
    let wallet = btc
        .as_ref()
        .ok_or_else(|| RpcError::BadRequest("BTC wallet not initialized".into()))?;
    let scan = wallet
        .observe_swap(
            htlc,
            funding_txid,
            peers,
            crate::handlers::now_secs_mock(state).await,
            &[],
        )
        .await
        .map_err(|e| RpcError::BadRequest(format!("BTC settlement scan failed: {e}")))?;
    Ok(scan)
}

/// Confirmations after which a settled BTC observation is treated as final.
///
/// A claim or refund seen at 6 confirmations can still be reorged out; if
/// monitoring stopped immediately the swap would stay stuck believing it
/// settled. Keep re-checking until the settling transaction is buried this
/// deep, then stop. 100 blocks is the same depth Bitcoin uses for coinbase
/// maturity and is far beyond any realistic reorg.
pub const BTC_SETTLEMENT_FINALITY_CONFIRMATIONS: u32 = 100;

/// Whether a swap's BTC leg still needs periodic monitoring.
///
/// Stops once the BTC leg is settled (claimed or refunded) and buried past
/// `BTC_SETTLEMENT_FINALITY_CONFIRMATIONS`, or provably unspendable (invalid
/// funding / spent elsewhere), so the expensive BIP-158 scan is not repeated
/// forever. A settled-but-shallow observation keeps being monitored so a reorg
/// that removes the settling transaction is detected.
pub fn btc_leg_needs_monitoring(swap: &SwapState) -> bool {
    if swap.btc_funding_txid.is_none() {
        return false;
    }
    let Some(observation) = swap.btc_observation.as_ref() else {
        // Funded but never observed: keep monitoring.
        return true;
    };
    match observation.state {
        BtcSettlementState::SpentElsewhere | BtcSettlementState::InvalidFunding => false,
        BtcSettlementState::Claimed | BtcSettlementState::Refunded => {
            // Settled, but only final once deeply buried. The settling anchor
            // is the spend; fall back to funding if it is somehow absent.
            let depth = observation
                .spend
                .as_ref()
                .or(observation.funding.as_ref())
                .map(|anchor| anchor.confirmations)
                .unwrap_or(0);
            depth < BTC_SETTLEMENT_FINALITY_CONFIRMATIONS
        }
        _ => true,
    }
}

/// Interval between automatic BTC settlement scans.
///
/// Each BIP-158 scan can take up to 120 seconds, so this runs less often
/// than the 30-second VTR reconciler.
const BTC_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// Periodically scan every swap with a live BTC leg.
///
/// Without this, a maker's BTC claim (which reveals the preimage the taker
/// needs) and refunds are only observed when someone calls the RPC endpoint by
/// hand. Mirrors `swap_reconciliation::run_reconciler`, but at the slower
/// cadence BTC scanning requires and gated on the wallet being unlocked.
pub async fn run_btc_reconciler(state: AppState) {
    let mut interval = tokio::time::interval(BTC_RECONCILE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if !state.is_wallet_unlocked().await {
            continue;
        }
        let local_address = local_claim_address(&state).await;
        let candidates: Vec<(String, Option<[u8; 32]>)> = {
            let order_book = state.order_book.read().await;
            let swaps = state.swaps.read().await;
            swaps
                .iter()
                .filter_map(|(id, swap)| {
                    let is_local_taker = order_book.get_order(id).is_some_and(|order| {
                        order.taker_address.as_deref() == local_address.as_deref()
                    });
                    let vtr_settled = swap.vtr_observation.as_ref().is_some_and(|observation| {
                        matches!(
                            observation.state,
                            vtorrent_node::atomic_swap::VtrSettlementState::Claimed
                                | vtorrent_node::atomic_swap::VtrSettlementState::Refunded
                                | vtorrent_node::atomic_swap::VtrSettlementState::RefundConfirming
                                | vtorrent_node::atomic_swap::VtrSettlementState::RefundPending
                                | vtorrent_node::atomic_swap::VtrSettlementState::SpentElsewhere
                        )
                    });
                    let needs_claim = is_local_taker
                        && swap.preimage.is_some()
                        && swap.vtr_refund_txid.is_none()
                        && !vtr_settled;
                    (btc_leg_needs_monitoring(swap) || needs_claim)
                        .then(|| (id.clone(), swap.vtr_claim_txid))
                })
                .collect()
        };
        // A settled BTC leg is still worth revisiting until the taker's VTR
        // claim is on-chain; otherwise a deeply buried claim stops monitoring
        // exactly when a retry may still be needed.
        let ids: Vec<String> = {
            let chain = state.chain.lock().await;
            candidates
                .into_iter()
                .filter(|(_, claim)| {
                    claim.is_none_or(|txid| chain.get_transaction_owned(&txid).is_none())
                })
                .map(|(id, _)| id)
                .collect()
        };
        for id in ids {
            if !state.is_wallet_unlocked().await {
                break;
            }
            reconcile_and_maybe_claim(&state, &id).await;
        }
    }
}

/// Refresh a swap's BTC evidence, then attempt the taker's VTR claim.
///
/// The claim attempt must not depend on a successful scan: a transient BTC peer
/// or wallet read failure would otherwise defer a claim that is already
/// authorized by a previously recorded claim observation and preimage.
pub(crate) async fn reconcile_and_maybe_claim(state: &AppState, order_id: &str) {
    let scan_ok = match reconcile(state, order_id).await {
        Ok(_) => true,
        Err(error) => {
            tracing::debug!(
                order_id = %order_id,
                error = %error,
                "Automatic BTC swap reconciliation failed"
            );
            false
        }
    };
    maybe_auto_claim_vtr(state, order_id, scan_ok).await;
}

/// The VTR address controlled by the currently loaded hot wallet.
async fn local_claim_address(state: &AppState) -> Option<String> {
    let wif = state.wallet_wif.read().await.clone()?;
    let key = vtorrent_core::keys::PrivateKey::from_wif(&wif).ok()?;
    let pubkey = key.public_key().ok()?;
    Some(
        vtorrent_core::address::Address::from_pubkey(
            &pubkey,
            key.is_compressed(),
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string(),
    )
}

/// After the maker's BTC claim reveals the preimage, submit the taker's VTR
/// claim automatically instead of relying on an operator to press Claim before
/// the VTR refund deadline.
pub(crate) async fn maybe_auto_claim_vtr(state: &AppState, order_id: &str, scan_ok: bool) {
    let (order, ready, wif) = {
        let order_book = state.order_book.read().await;
        let Some(order) = order_book.get_order(order_id).cloned() else {
            return;
        };
        let swaps = state.swaps.read().await;
        let Some(swap) = swaps.get(order_id) else {
            return;
        };
        // A restored observation can outlive a reorg. Only a fresh scan may
        // authorize a six-confirmation claim; a stale observation must reach
        // the code's finality threshold first.
        let observation = swap.btc_observation.as_ref();
        let claim_observed =
            observation.is_some_and(|observation| observation.state == BtcSettlementState::Claimed);
        let final_claim = observation
            .and_then(|observation| observation.spend.as_ref())
            .is_some_and(|spend| spend.confirmations >= BTC_SETTLEMENT_FINALITY_CONFIRMATIONS);
        let vtr_settled = swap.vtr_observation.as_ref().is_some_and(|observation| {
            matches!(
                observation.state,
                VtrSettlementState::Claimed
                    | VtrSettlementState::Refunded
                    | VtrSettlementState::RefundConfirming
                    | VtrSettlementState::RefundPending
                    | VtrSettlementState::SpentElsewhere
            )
        });
        let ready = swap.preimage.is_some()
            && claim_observed
            && swap.vtr_refund_txid.is_none()
            && !vtr_settled
            && (scan_ok || final_claim);
        let wif = state.wallet_wif.read().await.clone();
        (order, ready, wif)
    };
    if !ready {
        return;
    }
    if !state.is_wallet_unlocked().await {
        return;
    }
    let Some(wif) = wif else {
        return;
    };
    let Some(address) = local_claim_address(state).await else {
        return;
    };
    // Only the taker can claim the VTR HTLC; the maker's wallet key does not
    // control the taker address.
    if order.taker_address.as_deref() != Some(address.as_str()) {
        return;
    }
    let request = crate::models::VtrClaimRequest {
        order_id: order_id.to_string(),
        preimage: String::new(),
        passphrase: zeroize::Zeroizing::new(String::new()),
        otp_code: None,
        taker_wif: zeroize::Zeroizing::new(wif.to_string()),
    };
    match crate::handlers::swap::vtr_claim_with_state(state, request).await {
        Ok(response) => tracing::info!(
            order_id = %order_id,
            txid = %response.txid,
            "Automatically submitted the VTR claim after the BTC claim"
        ),
        Err(error) => tracing::warn!(
            order_id = %order_id,
            %error,
            "Automatic VTR claim failed; a manual claim may still be required"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btc_observation_classifies_depth_maturity_and_unknown_spends() {
        use BtcSettlementState::*;
        let mut swap = SwapState::new([1; 32], [2; 32]);
        swap.btc_claim_txid = Some([3; 32]);
        let mut scan = SwapScan {
            tip_hash: [8; 32],
            tip_height: 20,
            scan_start: 1,
            funding: Some(SwapAnchor {
                txid: [4; 32],
                block_hash: [5; 32],
                height: 16,
            }),
            spend: None,
            invalid_funding: false,
            coinbase: false,
            invalidated_anchor: false,
            refund_txid: None,
            preimage: None,
        };
        let observe =
            |scan: &SwapScan| super::observe(scan, &swap, bitcoin::Network::Regtest, 1_800_000_000);
        assert_eq!(observe(&scan).state, FundingConfirming);
        scan.tip_height = 21;
        assert_eq!(observe(&scan).state, Funded);
        scan.coinbase = true;
        assert_eq!(observe(&scan).state, FundingImmature);
        scan.tip_height = 115;
        assert_eq!(observe(&scan).state, Funded);
        scan.invalid_funding = true;
        assert_eq!(observe(&scan).state, InvalidFunding);
        scan.invalid_funding = false;
        scan.spend = Some(SwapAnchor {
            txid: [3; 32],
            block_hash: [6; 32],
            height: 115,
        });
        assert_eq!(observe(&scan).state, ClaimConfirming);
        scan.tip_height = 120;
        assert_eq!(observe(&scan).state, Claimed);
        scan.spend.as_mut().unwrap().txid = [7; 32];
        assert_eq!(observe(&scan).state, SpentElsewhere);
        scan.refund_txid = Some([7; 32]);
        assert_eq!(observe(&scan).state, Refunded);
        scan.tip_height = 119;
        assert_eq!(observe(&scan).state, RefundConfirming);
        scan.preimage = Some([1; 32]);
        assert_eq!(observe(&scan).state, ClaimConfirming);
        scan.funding = None;
        assert_eq!(observe(&scan).state, FundingNotObserved);
        assert!(observe(&scan).spend.is_some());
    }

    fn contract(expiry: u32, input: Option<&str>) -> vtorrent_btc::utxo::SwapContract {
        vtorrent_btc::utxo::SwapContract {
            order_id: "order".into(),
            funding_txid: "ab".repeat(32),
            hash_lock: [0u8; 32],
            recipient: "bc1q".into(),
            refund_address: "bc1q".into(),
            expiry,
            amount: 1000,
            refund_raw: None,
            input_txid: input.map(str::to_string),
            input_vout: input.map(|_| 0),
            input_released: false,
        }
    }

    #[test]
    fn release_candidate_requires_expiry_and_tracked_input() {
        // Expired + tracked input: a candidate.
        assert!(is_release_candidate(&contract(100, Some("cd")), 101));
        // Not yet expired: never released.
        assert!(!is_release_candidate(&contract(100, Some("cd")), 100));
        assert!(!is_release_candidate(&contract(100, Some("cd")), 99));
        // No tracked input (legacy contract): never released.
        assert!(!is_release_candidate(&contract(100, None), 101));
    }

    #[test]
    fn release_requires_full_chain_unconfirmed_funding() {
        let mut scan = SwapScan {
            tip_hash: [8; 32],
            tip_height: 20,
            scan_start: 1,
            funding: None,
            spend: None,
            invalid_funding: false,
            coinbase: false,
            invalidated_anchor: false,
            refund_txid: None,
            preimage: None,
        };
        assert!(scan_proves_unfunded(&scan));
        scan.scan_start = 2;
        assert!(
            !scan_proves_unfunded(&scan),
            "a bounded scan cannot prove late funding absent"
        );
        scan.scan_start = 1;
        scan.funding = Some(SwapAnchor {
            txid: [4; 32],
            block_hash: [5; 32],
            height: 16,
        });
        assert!(!scan_proves_unfunded(&scan));
    }

    #[test]
    fn release_requires_full_scan_and_spent_input() {
        let mut scan = SwapScan {
            tip_hash: [8; 32],
            tip_height: 5_342,
            scan_start: 1,
            funding: None,
            spend: None,
            invalid_funding: false,
            coinbase: false,
            invalidated_anchor: false,
            refund_txid: None,
            preimage: None,
        };
        assert!(!reservation_release_proved(&scan, false));
        assert!(reservation_release_proved(&scan, true));
        scan.funding = Some(SwapAnchor {
            txid: [4; 32],
            block_hash: [5; 32],
            height: 1_300,
        });
        assert!(!reservation_release_proved(&scan, true));

        scan.funding = None;
        scan.scan_start = 1_311;
        assert!(!reservation_release_proved(&scan, false));
        assert!(
            !reservation_release_proved(&scan, true),
            "a truncated scan missing late funding below its start must retain the contract even when the input is spent"
        );
    }

    async fn persisted_spent_reservation() -> (
        AppState,
        tempfile::TempDir,
        vtorrent_btc::utxo::SwapContract,
        String,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("utxos.json");
        let input_txid = "cd".repeat(32);
        let state_json = serde_json::json!({
            "utxos": [],
            "reserved": [],
            "reserved_utxos": [],
            "spent_reserved": [[input_txid, 0]],
            "swap_contracts": {
                "order-1": {
                    "order_id": "order-1",
                    "funding_txid": "ab".repeat(32),
                    "hash_lock": vec![0u8; 32],
                    "recipient": "bc1qrecipient",
                    "refund_address": "bc1qrefund",
                    "expiry": 100,
                    "amount": 1_000,
                    "refund_raw": null,
                    "input_txid": input_txid,
                    "input_vout": 0,
                    "input_released": false
                }
            },
            "journal_version": 3
        });
        std::fs::write(&path, serde_json::to_vec(&state_json).unwrap()).unwrap();
        let wallet = vtorrent_btc::wallet::BtcWallet::with_persistence(
            [1u8; 64],
            bitcoin::Network::Regtest,
            path,
        )
        .unwrap();
        let state = AppState::new();
        *state.btc_network.write().await = bitcoin::Network::Regtest;
        *state.mock_time.write().await = Some(1_000);
        *state.btc_wallet.write().await = Some(wallet);
        let contract = state
            .btc_wallet
            .read()
            .await
            .as_ref()
            .unwrap()
            .swap_contract("order-1")
            .unwrap();
        (state, directory, contract, input_txid)
    }

    fn release_scan(scan_start: u32, tip_height: u32) -> SwapScan {
        SwapScan {
            tip_hash: [8; 32],
            tip_height,
            scan_start,
            funding: None,
            spend: None,
            invalid_funding: false,
            coinbase: false,
            invalidated_anchor: false,
            refund_txid: None,
            preimage: None,
        }
    }

    #[tokio::test]
    async fn truncated_scan_retains_contract_when_late_funding_may_explain_the_spend() {
        let (state, _directory, contract, _) = persisted_spent_reservation().await;
        let scan = release_scan(1_311, 5_342);
        let released = release_contract_with_scan(&state, &contract, &scan, &[]).await;
        assert!(!released);
        assert!(
            state
                .btc_wallet
                .read()
                .await
                .as_ref()
                .unwrap()
                .swap_contract("order-1")
                .is_some(),
            "late funding recovery must survive a truncated scan"
        );
    }

    #[tokio::test]
    async fn stale_persisted_reserved_spend_does_not_release_expired_contract() {
        let (state, _directory, contract, input_txid) = persisted_spent_reservation().await;
        let scan = release_scan(1, 20);
        let released = release_contract_with_scan(&state, &contract, &scan, &[]).await;
        assert!(
            !released,
            "a persisted spend marker without a current scan is not confirmation proof"
        );
        let btc = state.btc_wallet.read().await;
        let wallet = btc.as_ref().unwrap();
        assert!(!wallet.reserved_input_spent(&input_txid, 0));
        assert!(
            wallet.swap_contract("order-1").is_some(),
            "late funding recovery must survive a stale persisted marker"
        );
    }

    fn observation(state: BtcSettlementState, confirmations: u32) -> BtcSwapObservation {
        let anchor = |confirmations| SwapConfirmation {
            txid: "11".repeat(32),
            block_hash: "22".repeat(32),
            height: 100,
            confirmations,
        };
        BtcSwapObservation {
            network: "regtest".into(),
            observed_at: 0,
            tip_hash: "00".repeat(32),
            tip_height: 1,
            scan_start: 1,
            state,
            funding: Some(anchor(confirmations)),
            spend: Some(anchor(confirmations)),
            reorg_count: 0,
        }
    }

    #[test]
    fn monitoring_stops_once_btc_leg_is_settled_and_final() {
        use BtcSettlementState::*;
        let mut swap = SwapState::new([1; 32], [2; 32]);
        // No BTC funding yet: nothing to monitor.
        assert!(!btc_leg_needs_monitoring(&swap));
        swap.btc_funding_txid = Some([3; 32]);
        // Funded but unobserved: keep monitoring.
        assert!(btc_leg_needs_monitoring(&swap));
        swap.btc_observation = Some(observation(FundingConfirming, 1));
        assert!(btc_leg_needs_monitoring(&swap));

        // Provably unspendable: stop immediately.
        for terminal in [SpentElsewhere, InvalidFunding] {
            swap.btc_observation = Some(observation(terminal, 1));
            assert!(
                !btc_leg_needs_monitoring(&swap),
                "{terminal:?} must stop monitoring"
            );
        }

        // Settled but shallow: keep monitoring so a reorg is detected.
        for settled in [Claimed, Refunded] {
            swap.btc_observation = Some(observation(settled, 6));
            assert!(
                btc_leg_needs_monitoring(&swap),
                "{settled:?} at 6 confirmations must keep monitoring"
            );
            // Deeply buried: final, stop.
            swap.btc_observation =
                Some(observation(settled, BTC_SETTLEMENT_FINALITY_CONFIRMATIONS));
            assert!(
                !btc_leg_needs_monitoring(&swap),
                "{settled:?} at finality depth must stop monitoring"
            );
        }

        // Non-terminal states keep monitoring.
        for active in [
            Funded,
            FundingNotObserved,
            ClaimConfirming,
            RefundConfirming,
        ] {
            swap.btc_observation = Some(observation(active, 50));
            assert!(
                btc_leg_needs_monitoring(&swap),
                "{active:?} must keep monitoring"
            );
        }
    }

    #[test]
    fn reorg_downgrade_keeps_the_swap_monitored() {
        // A claim observed at 6 confirmations, then reorged out, is downgraded
        // to a non-terminal state. The swap must stay monitored so the lost
        // settlement is not treated as final.
        let mut swap = SwapState::new([1; 32], [2; 32]);
        swap.btc_funding_txid = Some([3; 32]);
        swap.btc_observation = Some(observation(BtcSettlementState::Claimed, 6));
        assert!(
            btc_leg_needs_monitoring(&swap),
            "shallow claim is monitored"
        );

        // The reorg removes the spend: state falls back to funded, and the
        // reorg counter increments. Monitoring continues.
        let mut reorged = observation(BtcSettlementState::Funded, 7);
        reorged.spend = None;
        reorged.reorg_count = 1;
        swap.btc_observation = Some(reorged);
        assert!(
            btc_leg_needs_monitoring(&swap),
            "a reorged-out claim must keep the swap monitored"
        );

        // Once a fresh claim is deeply buried, monitoring stops.
        swap.btc_observation = Some(observation(
            BtcSettlementState::Claimed,
            BTC_SETTLEMENT_FINALITY_CONFIRMATIONS,
        ));
        assert!(!btc_leg_needs_monitoring(&swap));
    }
}
