use vtorrent_node::{
    atomic_swap::{Htlc, SwapOrder},
    chain::{Chain, Utxo},
};

/// Time reserved for the taker to claim VTR after the maker reveals the secret on BTC.
pub const SWAP_CLAIM_SAFETY_MARGIN: u32 = 6 * 3600;
/// Minimum remaining BTC funding/claim window.
pub const MIN_BTC_SWAP_WINDOW: u32 = vtorrent_btc::sync::MIN_BTC_CLAIM_WINDOW;
/// Required VTR funding depth before the taker commits BTC.
pub const VTR_SWAP_CONFIRMATIONS: u32 = 6;

/// Contract terms checked against the local confirmed VTR chain.
pub struct VerifiedSwapFunding {
    pub(crate) order_id: String,
    pub(crate) hash_lock: [u8; 32],
    pub(crate) maker_btc_address: String,
    pub(crate) btc_amount: u64,
    pub(crate) btc_expiry: u32,
}

impl VerifiedSwapFunding {
    pub fn btc_expiry(&self) -> u32 {
        self.btc_expiry
    }
}

/// Choose a BTC refund deadline before the VTR refund deadline.
pub fn btc_swap_expiry(vtr_expiry: u32, now: u64) -> Result<u32, String> {
    let now = u32::try_from(now).map_err(|_| "Swap clock exceeds u32::MAX")?;
    if now < 500_000_000 {
        return Err("Swap clock must be a Unix timestamp, not a block height".into());
    }
    let latest = vtr_expiry
        .checked_sub(SWAP_CLAIM_SAFETY_MARGIN)
        .ok_or("VTR expiry cannot accommodate the claim safety margin")?;
    let minimum = now
        .checked_add(MIN_BTC_SWAP_WINDOW)
        .ok_or("BTC swap expiry overflow")?;
    if latest <= minimum {
        return Err("VTR expiry is too close to fund BTC safely".into());
    }
    Ok(latest.min(now.saturating_add(vtorrent_btc::htlc::DEFAULT_HTLC_LOCKTIME)))
}

/// Verify the exact unspent VTR output and its confirmation depth before BTC funding.
pub fn verify_vtr_swap_funding(
    chain: &Chain,
    order: &SwapOrder,
    now: u64,
) -> Result<VerifiedSwapFunding, String> {
    let funding_txid = order.funding_txid.ok_or("Order has no VTR funding txid")?;
    let utxo = chain
        .get_utxo(&funding_txid, 0)
        .ok_or("VTR funding output is unconfirmed, missing, or already spent")?;
    verify_output(order, utxo, chain.best_height(), now)
}

/// Both claim outputs must clear the 546-sat dust limit after the HTLC fee is
/// subtracted, or the chain's mempool rejects the claim and the funded leg is
/// stranded.
pub fn validate_vtr_amount(vtr_amount: u64) -> Result<(), String> {
    const DUST: u64 = 546;
    if vtr_amount < vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS.saturating_add(DUST) {
        return Err("VTR claim output would be below the dust limit".into());
    }
    Ok(())
}

pub fn validate_swap_amounts(vtr_amount: u64, target_amount: u64) -> Result<(), String> {
    const DUST: u64 = 546;
    validate_vtr_amount(vtr_amount)?;
    if target_amount < vtorrent_node::atomic_swap::BTC_HTLC_FEE_SATOSHIS.saturating_add(DUST) {
        return Err("BTC claim output would be below the dust limit".into());
    }
    Ok(())
}

fn verify_output(
    order: &SwapOrder,
    utxo: &Utxo,
    tip_height: u32,
    now: u64,
) -> Result<VerifiedSwapFunding, String> {
    if order.target_asset == "BTC" {
        validate_swap_amounts(order.vtr_amount, order.target_amount)?;
    } else {
        validate_vtr_amount(order.vtr_amount)?;
    }
    let hash_lock = order.hash_lock.ok_or("Order has no hash lock")?;
    let taker = order
        .taker_address
        .as_ref()
        .ok_or("Order has no taker address")?;
    let maker_pq = order
        .maker_pq_address
        .as_ref()
        .ok_or("Order has no maker PQ address")?;
    let taker_pq = order
        .taker_pq_address
        .as_ref()
        .ok_or("Order has no taker PQ address")?;
    let maker_btc_address = order
        .maker_btc_address
        .clone()
        .ok_or("Order has no maker BTC address")?;
    let htlc = Htlc::with_expiry_pq(
        hash_lock,
        taker.clone(),
        order.maker_address.clone(),
        taker_pq.clone(),
        maker_pq.clone(),
        order.expiry,
        order.vtr_amount,
    )
    .map_err(|e| e.to_string())?;
    if Some(utxo.txid) != order.funding_txid
        || utxo.vout != 0
        || utxo.value != order.vtr_amount
        || utxo.script_pubkey != htlc.build_script().map_err(|e| e.to_string())?
    {
        return Err("Confirmed VTR funding output does not match the order contract".into());
    }
    let confirmations = tip_height
        .checked_sub(utxo.height)
        .map(|depth| u64::from(depth) + 1)
        .unwrap_or(0);
    if confirmations < u64::from(VTR_SWAP_CONFIRMATIONS) {
        return Err(format!(
            "VTR funding requires {VTR_SWAP_CONFIRMATIONS} confirmations; found {confirmations}"
        ));
    }
    Ok(VerifiedSwapFunding {
        order_id: hex::encode(order.order_id),
        hash_lock,
        maker_btc_address,
        btc_amount: order.target_amount,
        btc_expiry: btc_swap_expiry(order.expiry, now)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u32 = 1_800_000_000;

    fn funded_order() -> (SwapOrder, Utxo) {
        funded_order_with_vtr(100_000_000)
    }

    fn funded_order_with_vtr(vtr_amount: u64) -> (SwapOrder, Utxo) {
        use vtorrent_pq::PqKeypair;

        let claim = PqKeypair::from_seed([7u8; 32]);
        let refund = PqKeypair::from_seed([8u8; 32]);
        let mut order = SwapOrder::new(
            "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
            vtr_amount,
            "BTC".into(),
            100_000,
            48 * 3600,
        );
        order.expiry = NOW + 48 * 3600;
        order.hash_lock = Some([42; 32]);
        order.funding_txid = Some([7; 32]);
        order.taker_address = Some("VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into());
        order.taker_pq_address = Some(claim.address().encode());
        order.maker_pq_address = Some(refund.address().encode());
        order.maker_btc_address = Some("bcrt1q50rtrmj2f8vl9tem8qpfw36ylw5jg9j2dkku3w".into());
        let htlc = Htlc::with_expiry_pq(
            order.hash_lock.unwrap(),
            order.taker_address.clone().unwrap(),
            order.maker_address.clone(),
            order.taker_pq_address.clone().unwrap(),
            order.maker_pq_address.clone().unwrap(),
            order.expiry,
            order.vtr_amount,
        )
        .unwrap();
        let utxo = Utxo {
            txid: [7; 32],
            vout: 0,
            value: order.vtr_amount,
            script_pubkey: htlc.build_script().unwrap(),
            height: 100,
            timestamp: NOW - 600,
        };
        (order, utxo)
    }

    #[test]
    fn expiry_preserves_margin_and_caps_btc_window() {
        assert_eq!(
            btc_swap_expiry(NOW + 48 * 3600, NOW.into()).unwrap(),
            NOW + 42 * 3600
        );
        assert_eq!(
            btc_swap_expiry(NOW + 7 * 24 * 3600, NOW.into()).unwrap(),
            NOW + 48 * 3600
        );
        for extra in [0u32, 1] {
            let boundary = NOW + SWAP_CLAIM_SAFETY_MARGIN + MIN_BTC_SWAP_WINDOW + extra;
            let result = btc_swap_expiry(boundary, NOW.into());
            if extra == 0 {
                assert!(result.is_err(), "exactly the minimum window is unsafe");
            } else {
                assert_eq!(result.unwrap(), NOW + MIN_BTC_SWAP_WINDOW + 1);
            }
        }
        assert!(btc_swap_expiry(
            NOW + SWAP_CLAIM_SAFETY_MARGIN + MIN_BTC_SWAP_WINDOW - 1,
            NOW.into()
        )
        .is_err());
        for (expiry, now) in [
            (NOW, NOW.into()),
            (u32::MAX, u64::MAX),
            (u32::MAX, u32::MAX.into()),
            (NOW, 0),
        ] {
            assert!(btc_swap_expiry(expiry, now).is_err());
        }
    }

    #[test]
    fn verifies_exact_contract_and_confirmation_boundary() {
        let (order, utxo) = funded_order();
        assert!(verify_output(&order, &utxo, 105, NOW.into()).is_ok());
        assert!(verify_output(&order, &utxo, 104, NOW.into()).is_err());
        assert!(verify_output(&order, &utxo, 99, NOW.into()).is_err());
        for field in 0..4 {
            let mut wrong = utxo.clone();
            match field {
                0 => wrong.value -= 1,
                1 => wrong.script_pubkey[0] ^= 1,
                2 => wrong.vout = 1,
                _ => wrong.txid = [8; 32],
            }
            assert!(verify_output(&order, &wrong, 105, NOW.into()).is_err());
        }
        let mut changed_order = order.clone();
        changed_order.expiry += 1;
        assert!(verify_output(&changed_order, &utxo, 105, NOW.into()).is_err());
        let mut dust_order = order.clone();
        // Just above the fee floor but still leaving a sub-546-sat claim output.
        dust_order.target_amount = vtorrent_node::atomic_swap::BTC_HTLC_FEE_SATOSHIS + 1;
        assert!(verify_output(&dust_order, &utxo, 105, NOW.into()).is_err());
    }

    #[test]
    fn rejects_a_vtr_claim_output_below_dust() {
        let (order, utxo) =
            funded_order_with_vtr(vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS + 1);
        assert!(verify_output(&order, &utxo, 105, NOW.into()).is_err());
        let (order, utxo) =
            funded_order_with_vtr(vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS + 546);
        assert!(verify_output(&order, &utxo, 105, NOW.into()).is_ok());
    }

    #[test]
    fn verifies_the_strict_funding_window_and_time_elapsed_during_verification() {
        let (order, utxo) = funded_order();
        let latest = NOW + 42 * 3600;
        let equality_now = latest - MIN_BTC_SWAP_WINDOW;
        assert!(verify_output(&order, &utxo, 105, (equality_now - 1).into()).is_ok());
        assert!(verify_output(&order, &utxo, 105, equality_now.into()).is_err());
        for (remaining, ok) in [(3_599u32, false), (3_600, false), (3_601, true)] {
            let expiry = NOW + SWAP_CLAIM_SAFETY_MARGIN + remaining;
            assert_eq!(btc_swap_expiry(expiry, NOW.into()).is_ok(), ok);
        }
    }

    #[test]
    fn rejects_claimed_funded_flag_without_chain_output() {
        let (order, _) = funded_order();
        let chain = Chain::new_regtest().unwrap();
        assert!(verify_vtr_swap_funding(&chain, &order, NOW.into()).is_err());
    }
}
