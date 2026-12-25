use vtorrent_pq::PqKeypair;
use vtorrent_wallet::tx_builder::{TxBuilder, MIN_ABSOLUTE_FEE_SATS};

pub fn build_payment(
    utxos: &[vtorrent_node::chain::Utxo],
    recipient: &str,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wif: &str,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    TxBuilder::new()
        .recipient(recipient, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS)
        .sign_with_wif(wif)
        .build(utxos)
}

/// Build a payment that may spend outputs owned by any of `wifs`.
///
/// Imported legacy keys are not the wallet's default address, so a
/// default-key-only builder makes those funds visible but unspendable.
pub fn build_payment_with_keys(
    utxos: &[vtorrent_node::chain::Utxo],
    recipient: &str,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .recipient(recipient, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    builder.build(utxos)
}

/// Build a payment that may spend both P2PKH and P2PQH outputs.
///
/// `pq_keys` are the wallet's ML-DSA keys; V… keys stay in `wifs`. The builder
/// chooses a Q change output when the recipient is Q or when only PQ keys sign.
pub fn build_payment_with_keys_and_pq(
    utxos: &[vtorrent_node::chain::Utxo],
    recipient: &str,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
    pq_keys: Vec<PqKeypair>,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .recipient(recipient, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    for key in pq_keys {
        builder = builder.sign_with_pq_key(key);
    }
    builder.build(utxos)
}

/// Build a signed consolidation self-send spending all supplied UTXOs into one
/// output at `destination` with no change.
pub fn build_consolidation(
    utxos: &[vtorrent_node::chain::Utxo],
    destination: &str,
    fee_rate: u64,
    min_stake_amount: u64,
    wifs: &[&str],
    pq_keys: Vec<PqKeypair>,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .consolidate_dust_below(destination, min_stake_amount)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    for key in pq_keys {
        builder = builder.sign_with_pq_key(key);
    }
    builder.build(utxos)
}

/// Build a payment whose recipient output is a raw scriptPubKey (for example a
/// P2CS cold-stake script). The script is used verbatim; callers must validate
/// it before funding.
pub fn build_payment_to_script(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wif: &str,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    TxBuilder::new()
        .recipient_script(script_pubkey, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS)
        .sign_with_wif(wif)
        .build(utxos)
}

/// Build a script-recipient payment that may spend outputs owned by any key.
pub fn build_payment_to_script_with_keys(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .recipient_script(script_pubkey, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    builder.build(utxos)
}

/// Build a script-recipient payment that may spend both P2PKH and P2PQH outputs.
///
/// `pq_keys` are the wallet's ML-DSA keys; V… keys stay in `wifs`. Change goes
/// to `change_address`; pass a Q address if the caller wants PQ change.
pub fn build_payment_to_script_with_keys_and_pq(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    amount_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
    pq_keys: Vec<PqKeypair>,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .recipient_script(script_pubkey, amount_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    for key in pq_keys {
        builder = builder.sign_with_pq_key(key);
    }
    builder.build(utxos)
}

/// Build a transaction that burns `deposit` into a governance OP_RETURN and
/// returns the remainder to `change_address`.
///
/// The proposal/marker script is used verbatim; callers must validate it.
pub fn build_governance_payment(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    deposit_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    build_governance_payments(
        utxos,
        &[(script_pubkey, deposit_satoshis)],
        change_address,
        fee_rate,
        wifs,
    )
}

/// Build a transaction with one or more verbatim script outputs (for example a
/// catalog OP_RETURN plus its tracker OP_RETURN). The caller must validate
/// every script before passing it here.
pub fn build_governance_payments(
    utxos: &[vtorrent_node::chain::Utxo],
    scripts: &[(Vec<u8>, u64)],
    change_address: &str,
    fee_rate: u64,
    wifs: &[&str],
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS);
    for (script, amount) in scripts {
        builder = builder.recipient_script(script.clone(), *amount);
    }
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    builder.build(utxos)
}

/// Build a governance vote transaction carrying an ML-DSA vote witness.
///
/// The witness signs the governance vote digest, not the transaction sighash;
/// the builder places it at auth index 0. The payer inputs are ordinary
/// P2PKH/tx-authorised inputs and are signed normally.
/// Build one or more governance outputs while preserving the node's
/// structural stake reserve. This is the spend path for catalog announcements
/// and governance transactions; a single-coin staker must not submit a tx that
/// conflicts with its coinstake.
pub fn build_governance_payments_with_reserve(
    utxos: &[vtorrent_node::chain::Utxo],
    structural_stakeable: &std::collections::HashSet<([u8; 32], u32)>,
    scripts: &[(Vec<u8>, u64)],
    change_address: &str,
    fee_rate: u64,
    wifs: &[&str],
) -> Result<vtorrent_node::block::Transaction, IncentivePaymentError> {
    build_with_reserve(utxos, structural_stakeable, |candidates| {
        build_governance_payments(candidates, scripts, change_address, fee_rate, wifs)
            .map_err(IncentivePaymentError::Build)
    })
    .map(|(tx, _)| tx)
}

pub fn build_governance_payment_with_auth(
    utxos: &[vtorrent_node::chain::Utxo],
    script_pubkey: Vec<u8>,
    change_address: &str,
    deposit_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
    vote_auth: vtorrent_node::block::AuthWitness,
) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError> {
    let mut builder = TxBuilder::new()
        .recipient_script(script_pubkey, deposit_satoshis)
        .change_address(change_address)
        .fee_rate(fee_rate)
        .min_absolute_fee(MIN_ABSOLUTE_FEE_SATS)
        .auth_witness(vote_auth);
    for wif in wifs {
        builder = builder.sign_with_wif(wif);
    }
    builder.build(utxos)
}

/// Build a witnessed governance vote while preserving the structural stake
/// reserve.
#[allow(clippy::too_many_arguments)]
pub fn build_governance_payment_with_auth_with_reserve(
    utxos: &[vtorrent_node::chain::Utxo],
    structural_stakeable: &std::collections::HashSet<([u8; 32], u32)>,
    script_pubkey: Vec<u8>,
    change_address: &str,
    deposit_satoshis: u64,
    fee_rate: u64,
    wifs: &[&str],
    vote_auth: vtorrent_node::block::AuthWitness,
) -> Result<vtorrent_node::block::Transaction, IncentivePaymentError> {
    build_with_reserve(utxos, structural_stakeable, |candidates| {
        build_governance_payment_with_auth(
            candidates,
            script_pubkey.clone(),
            change_address,
            deposit_satoshis,
            fee_rate,
            wifs,
            vote_auth.clone(),
        )
        .map_err(IncentivePaymentError::Build)
    })
    .map(|(tx, _)| tx)
}

/// Inputs for an incentive settlement payment.
///
/// A plain struct (rather than `vtorrent_torrent::payment::PaymentDue`) so
/// this crate does not depend on the torrent engine.
pub struct IncentivePayment {
    /// The peer's VTR address.
    pub peer_address: String,
    /// Amount owed in satoshis.
    pub amount_satoshis: u64,
}

/// Error type for incentive settlement.
#[derive(Debug, thiserror::Error)]
pub enum IncentivePaymentError {
    #[error("wallet not unlocked")]
    WalletLocked,
    #[error("change address not set")]
    NoChangeAddress,
    #[error("no UTXOs available for wallet address")]
    NoUtxos,
    #[error("payment would spend the last staking-eligible coin; fund a separate payment coin")]
    StakeReserved,
    #[error("tx build failed: {0}")]
    Build(#[from] vtorrent_wallet::error::WalletError),
    #[error("mempool rejected payment: {0}")]
    Mempool(String),
}

/// Build a payment while reserving structurally stakeable coins.
///
/// `structural_stakeable` is the set of outpoints that can ever stake
/// (`is_stakeable_with`, independent of current age). The builder tries the
/// truly non-stakeable coins first; if they cannot cover the amount, it
/// excludes the largest structural stake coin and fails closed if the payment
/// would still spend every structural stake outpoint.
pub fn build_with_reserve<F>(
    utxos: &[vtorrent_node::chain::Utxo],
    structural_stakeable: &std::collections::HashSet<([u8; 32], u32)>,
    build: F,
) -> Result<(vtorrent_node::block::Transaction, bool), IncentivePaymentError>
where
    F: Fn(
        &[vtorrent_node::chain::Utxo],
    ) -> Result<vtorrent_node::block::Transaction, IncentivePaymentError>,
{
    let reserve: std::collections::HashSet<([u8; 32], u32)> = structural_stakeable
        .iter()
        .filter(|outpoint| {
            utxos
                .iter()
                .any(|utxo| (utxo.txid, utxo.vout) == **outpoint)
        })
        .copied()
        .collect();
    let non_stake: Vec<_> = utxos
        .iter()
        .filter(|utxo| !reserve.contains(&(utxo.txid, utxo.vout)))
        .cloned()
        .collect();
    let largest_stakeable = if reserve.len() > 1 {
        utxos
            .iter()
            .filter(|utxo| reserve.contains(&(utxo.txid, utxo.vout)))
            .max_by_key(|utxo| utxo.value)
            .map(|utxo| (utxo.txid, utxo.vout))
    } else {
        None
    };
    let fallback: Vec<_> = utxos
        .iter()
        .filter(|utxo| Some((utxo.txid, utxo.vout)) != largest_stakeable)
        .cloned()
        .collect();
    let (tx, used_stake) = if non_stake.is_empty() {
        (build(&fallback)?, true)
    } else {
        match build(&non_stake) {
            Ok(tx) => (tx, false),
            Err(IncentivePaymentError::Build(
                vtorrent_wallet::error::WalletError::InsufficientFunds { .. },
            )) => (build(&fallback)?, true),
            Err(error) => return Err(error),
        }
    };
    if used_stake && !reserve.is_empty() && spends_entire_reserve(&tx, &reserve) {
        return Err(IncentivePaymentError::StakeReserved);
    }
    Ok((tx, used_stake))
}

/// Whether `tx` would spend every structural stake outpoint available to it.
///
/// Callers must pass the structural set intersected with the transaction's
/// spendable inputs. A structural outpoint that is already mempool-spent is not
/// available and must not weaken the check.
pub fn spends_entire_reserve(
    tx: &vtorrent_node::block::Transaction,
    structural_stakeable: &std::collections::HashSet<([u8; 32], u32)>,
) -> bool {
    !structural_stakeable.is_empty()
        && structural_stakeable.iter().all(|outpoint| {
            tx.inputs
                .iter()
                .any(|input| (input.prev_txid, input.prev_vout) == *outpoint)
        })
}

/// Return the outpoints that can ever stake for `staking_address`.
///
/// Age is deliberately ignored: a freshly created or immature stake coin is
/// still the main stake coin and must be reserved by payments.
pub fn structural_stakeable(
    chain: &vtorrent_node::chain::Chain,
    staking_address: Option<&str>,
    now: u32,
) -> std::collections::HashSet<([u8; 32], u32)> {
    let params = chain.next_block_params(now);
    staking_address
        .map(|address| chain.get_utxos_for_staking_address(address))
        .unwrap_or_default()
        .into_iter()
        .filter(|utxo| vtorrent_node::consensus::is_stakeable_with(&params, utxo))
        .map(|utxo| (utxo.txid, utxo.vout))
        .collect()
}

/// Pick one funding outpoint while keeping the structural stake reserve.
///
/// Non-stakeable coins are always preferred. If the amount can only be funded
/// from stakeable coins, the largest eligible one is preserved and the next
/// largest is used. With a single structural stake outpoint the selection
/// fails closed.
pub fn select_reserved_utxo<'a>(
    utxos: &'a [vtorrent_node::chain::Utxo],
    structural_stakeable: &std::collections::HashSet<([u8; 32], u32)>,
    min_value: u64,
) -> Option<&'a vtorrent_node::chain::Utxo> {
    let reserve: std::collections::HashSet<([u8; 32], u32)> = structural_stakeable
        .iter()
        .filter(|outpoint| {
            utxos
                .iter()
                .any(|utxo| (utxo.txid, utxo.vout) == **outpoint)
        })
        .copied()
        .collect();
    let eligible = |utxo: &&vtorrent_node::chain::Utxo| utxo.value >= min_value;
    if let Some(utxo) = utxos
        .iter()
        .filter(|utxo| eligible(utxo) && !reserve.contains(&(utxo.txid, utxo.vout)))
        .max_by_key(|utxo| utxo.value)
    {
        return Some(utxo);
    }
    if reserve.len() <= 1 {
        return None;
    }
    let largest = utxos
        .iter()
        .filter(|utxo| eligible(utxo) && reserve.contains(&(utxo.txid, utxo.vout)))
        .max_by_key(|utxo| utxo.value)
        .map(|utxo| (utxo.txid, utxo.vout));
    utxos
        .iter()
        .filter(|utxo| eligible(utxo) && Some((utxo.txid, utxo.vout)) != largest)
        .max_by_key(|utxo| utxo.value)
}

/// A signed incentive payment that has not yet been admitted or broadcast.
pub struct PreparedIncentivePayment {
    pub tx: vtorrent_node::block::Transaction,
    pub txid: String,
}

/// Build and sign an incentive payment without admitting or broadcasting it.
///
/// The caller must persist the returned transaction and txid before calling
/// [`broadcast_incentive_payment`], so a crash cannot lose the txid.
pub async fn prepare_incentive_payment(
    wallet_wif: &tokio::sync::RwLock<Option<zeroize::Zeroizing<String>>>,
    wallet_change_address: &tokio::sync::RwLock<Option<String>>,
    chain: &tokio::sync::Mutex<vtorrent_node::chain::Chain>,
    mempool: &tokio::sync::Mutex<vtorrent_node::mempool::Mempool>,
    payment: &IncentivePayment,
    staking_address: Option<&str>,
) -> Result<PreparedIncentivePayment, IncentivePaymentError> {
    let wif = wallet_wif
        .read()
        .await
        .clone()
        .ok_or(IncentivePaymentError::WalletLocked)?;
    let change_address = wallet_change_address
        .read()
        .await
        .clone()
        .ok_or(IncentivePaymentError::NoChangeAddress)?;

    // A payment must not spend the node's last staking-eligible coin. If it
    // did, the staking loop would skip it (the mempool already spends it) and
    // a single-UTXO staker would stop producing blocks until the payment
    // confirmed — which needs a staker that no longer exists.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let (chain_utxos, stakeable) = {
        let chain = chain.lock().await;
        let utxos = chain.get_utxos_for_address(&change_address);
        let stakeable = structural_stakeable(&chain, staking_address, now);
        (utxos, stakeable)
    };
    let (utxos, fee_rate, available_stakeable) = {
        let mempool = mempool.lock().await;
        // The chain's UTXO set does not reflect mempool spends. Without this
        // filter, a second queued incentive payment selects the same outpoint
        // as an earlier broadcast and is rejected as a mempool conflict until
        // the earlier payment confirms.
        let utxos: Vec<_> = chain_utxos
            .into_iter()
            .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
            .collect();
        let available_stakeable: std::collections::HashSet<([u8; 32], u32)> = utxos
            .iter()
            .map(|utxo| (utxo.txid, utxo.vout))
            .filter(|outpoint| stakeable.contains(outpoint))
            .collect();
        (
            utxos,
            mempool.recommended_fee_rate().max(1),
            available_stakeable,
        )
    };
    if utxos.is_empty() {
        return Err(IncentivePaymentError::NoUtxos);
    }

    let structural_stakeable = available_stakeable;
    let build = |candidates: &[vtorrent_node::chain::Utxo]| {
        build_payment(
            candidates,
            &payment.peer_address,
            &change_address,
            payment.amount_satoshis,
            fee_rate,
            &wif,
        )
        .map_err(IncentivePaymentError::from)
    };
    let (tx, _used_stake) = build_with_reserve(&utxos, &structural_stakeable, build)?;
    let txid = hex::encode(tx.txid());
    Ok(PreparedIncentivePayment { tx, txid })
}

/// Admit a prepared payment to the mempool and submit it for P2P broadcast.
pub async fn broadcast_incentive_payment(
    chain: &tokio::sync::Mutex<vtorrent_node::chain::Chain>,
    mempool: &tokio::sync::Mutex<vtorrent_node::mempool::Mempool>,
    tx_submit: Option<&tokio::sync::mpsc::Sender<vtorrent_node::block::Transaction>>,
    tx: &vtorrent_node::block::Transaction,
    txid: &str,
) -> Result<(), IncentivePaymentError> {
    {
        let chain = chain.lock().await;
        let mut mempool = mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| IncentivePaymentError::Mempool(e.to_string()))?;
    }
    if let Some(sender) = tx_submit {
        if sender.try_send(tx.clone()).is_err() {
            tracing::warn!(
                txid = %txid,
                "Incentive payment admitted to mempool but P2P broadcast channel full — tx will relay on next mempool sync",
            );
        }
    }
    Ok(())
}

/// Build, admit, and broadcast a VTR payment for an incentive settlement.
///
/// Kept as the simple one-call path for callers that do not need a durable
/// pre-broadcast intent. It does **not** apply the staking-coin reserve; the
/// daemon must use [`prepare_incentive_payment`] with the staking address so a
/// payment cannot spend the last spendable stake coin.
pub async fn build_incentive_payment(
    wallet_wif: &tokio::sync::RwLock<Option<zeroize::Zeroizing<String>>>,
    wallet_change_address: &tokio::sync::RwLock<Option<String>>,
    chain: &tokio::sync::Mutex<vtorrent_node::chain::Chain>,
    mempool: &tokio::sync::Mutex<vtorrent_node::mempool::Mempool>,
    tx_submit: Option<&tokio::sync::mpsc::Sender<vtorrent_node::block::Transaction>>,
    payment: &IncentivePayment,
) -> Result<String, IncentivePaymentError> {
    let prepared = prepare_incentive_payment(
        wallet_wif,
        wallet_change_address,
        chain,
        mempool,
        payment,
        None,
    )
    .await?;
    broadcast_incentive_payment(chain, mempool, tx_submit, &prepared.tx, &prepared.txid).await?;
    Ok(prepared.txid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_node::chain::Utxo;

    fn utxo_at(txid: [u8; 32], vout: u32, value: u64) -> Utxo {
        let wif = "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS";
        let key = vtorrent_core::keys::PrivateKey::from_wif(wif).unwrap();
        let pubkey = key.public_key().unwrap();
        let address = vtorrent_core::address::Address::from_pubkey(
            &pubkey,
            true,
            vtorrent_core::network::legacy::PUBKEY_ADDRESS_PREFIX,
        );
        Utxo {
            txid,
            vout,
            value,
            script_pubkey: vtorrent_wallet::tx_builder::p2pkh_script_pubkey(&address.to_string())
                .unwrap(),
            height: 1,
            timestamp: 0,
        }
    }

    fn utxo(value: u64) -> Utxo {
        utxo_at([9u8; 32], 0, value)
    }

    #[test]
    fn governance_payment_preserves_the_only_stake_coin() {
        let stake = utxo_at([9u8; 32], 0, 20_000_000_000);
        let change = utxo_at([10u8; 32], 0, 40_000_000);
        let structural = std::collections::HashSet::from([(stake.txid, stake.vout)]);
        let script = vtorrent_script::build_op_return(b"catalog").unwrap();
        let scripts = vec![(script.as_bytes().to_vec(), 1u64)];
        let err = build_governance_payments_with_reserve(
            std::slice::from_ref(&stake),
            &structural,
            &scripts,
            "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            1,
            &["WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"],
        )
        .unwrap_err();
        assert!(matches!(err, IncentivePaymentError::StakeReserved));

        let tx = build_governance_payments_with_reserve(
            &[stake.clone(), change],
            &structural,
            &scripts,
            "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            1,
            &["WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"],
        )
        .unwrap();
        assert!(!tx
            .inputs
            .iter()
            .any(|input| (input.prev_txid, input.prev_vout) == (stake.txid, stake.vout)));
    }

    #[test]
    fn build_payment_enforces_relay_floor() {
        let utxos = vec![utxo(50_000_000_000)];
        let tx = build_payment(
            &utxos,
            "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
            "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
            100_000_000,
            1,
            "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
        )
        .unwrap();
        let fee = 50_000_000_000u64 - tx.outputs.iter().map(|o| o.value).sum::<u64>();
        assert!(
            fee >= MIN_ABSOLUTE_FEE_SATS,
            "fee {} below relay floor",
            fee
        );
    }

    #[test]
    fn immature_stake_coin_is_reserved_for_incentive_payment() {
        let stake = utxo_at([1u8; 32], 0, 20_000_000_000);
        let change = utxo_at([2u8; 32], 0, 50_000_000);
        let utxos = vec![stake.clone(), change];
        let structural = std::collections::HashSet::from([(stake.txid, stake.vout)]);
        let (tx, used_stake) = build_with_reserve(&utxos, &structural, |candidates| {
            build_payment(
                candidates,
                "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
                "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
                585_937,
                1,
                "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            )
            .map_err(IncentivePaymentError::from)
        })
        .unwrap();
        assert!(!used_stake);
        assert!(
            !tx.inputs
                .iter()
                .any(|input| (input.prev_txid, input.prev_vout) == (stake.txid, stake.vout)),
            "the structurally stakeable coin must be preserved"
        );
    }

    #[test]
    fn mempool_spent_stake_outpoint_does_not_bypass_reserve() {
        let stake = utxo_at([3u8; 32], 0, 20_000_000_000);
        let change = utxo_at([4u8; 32], 0, 40_000_000);
        let already_spent = utxo_at([5u8; 32], 0, 20_000_000_000);
        let utxos = vec![stake.clone(), change];
        let structural = std::collections::HashSet::from([
            (stake.txid, stake.vout),
            (already_spent.txid, already_spent.vout),
        ]);
        let result = build_with_reserve(&utxos, &structural, |candidates| {
            build_payment(
                candidates,
                "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
                "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
                60_000_000,
                1,
                "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            )
            .map_err(IncentivePaymentError::from)
        });
        assert!(
            matches!(result, Err(IncentivePaymentError::StakeReserved)),
            "a stale structural entry must not weaken the reserve check"
        );
    }

    #[test]
    fn select_reserved_utxo_ignores_structural_outpoints_not_in_candidates() {
        let stake = utxo_at([6u8; 32], 0, 20_000_000_000);
        let change = utxo_at([7u8; 32], 0, 40_000_000);
        let already_spent = utxo_at([8u8; 32], 0, 20_000_000_000);
        let structural = std::collections::HashSet::from([
            (stake.txid, stake.vout),
            (already_spent.txid, already_spent.vout),
        ]);
        let candidates = [stake, change];
        let selected = select_reserved_utxo(&candidates, &structural, 60_000_000);
        assert!(
            selected.is_none(),
            "the only available stake outpoint must not fund the swap"
        );
    }

    #[test]
    fn multiple_available_stake_coins_preserve_the_largest() {
        let largest = utxo_at([9u8; 32], 0, 20_000_000_000);
        let smaller = utxo_at([10u8; 32], 0, 10_000_000_000);
        let change = utxo_at([11u8; 32], 0, 40_000_000);
        let utxos = vec![largest.clone(), smaller, change];
        let structural = std::collections::HashSet::from([
            (largest.txid, largest.vout),
            (utxos[1].txid, utxos[1].vout),
        ]);
        let (tx, used_stake) = build_with_reserve(&utxos, &structural, |candidates| {
            build_payment(
                candidates,
                "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh",
                "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
                60_000_000,
                1,
                "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS",
            )
            .map_err(IncentivePaymentError::from)
        })
        .unwrap();
        assert!(used_stake);
        assert!(
            !tx.inputs
                .iter()
                .any(|input| (input.prev_txid, input.prev_vout) == (largest.txid, largest.vout)),
            "the largest available stake coin must be preserved"
        );
    }

    #[tokio::test]
    async fn build_incentive_payment_errors_when_wallet_locked() {
        use vtorrent_node::chain::Chain;
        use vtorrent_node::mempool::Mempool;

        let chain = Chain::new().unwrap();
        let wif: tokio::sync::RwLock<Option<zeroize::Zeroizing<String>>> =
            tokio::sync::RwLock::new(None);
        let change: tokio::sync::RwLock<Option<String>> = tokio::sync::RwLock::new(None);
        let chain = tokio::sync::Mutex::new(chain);
        let mempool = tokio::sync::Mutex::new(Mempool::new(100));

        let err = build_incentive_payment(
            &wif,
            &change,
            &chain,
            &mempool,
            None,
            &IncentivePayment {
                peer_address: "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into(),
                amount_satoshis: 1_000,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, IncentivePaymentError::WalletLocked));
    }

    #[tokio::test]
    async fn build_incentive_payment_errors_when_no_utxos() {
        use vtorrent_node::chain::Chain;
        use vtorrent_node::mempool::Mempool;

        let chain = Chain::new().unwrap();
        let wif: tokio::sync::RwLock<Option<zeroize::Zeroizing<String>>> =
            tokio::sync::RwLock::new(Some(
                "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"
                    .to_owned()
                    .into(),
            ));
        let change: tokio::sync::RwLock<Option<String>> =
            tokio::sync::RwLock::new(Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into()));
        let chain = tokio::sync::Mutex::new(chain);
        let mempool = tokio::sync::Mutex::new(Mempool::new(1000));

        let err = build_incentive_payment(
            &wif,
            &change,
            &chain,
            &mempool,
            None,
            &IncentivePayment {
                peer_address: "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into(),
                amount_satoshis: 1_000,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, IncentivePaymentError::NoUtxos));
    }

    #[test]
    fn build_payment_to_script_with_keys_and_pq_spends_a_q_utxo() {
        use vtorrent_pq::PqKeypair;

        let key = PqKeypair::from_seed([0x21; 32]);
        let other = PqKeypair::from_seed([0x22; 32]);
        let change = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
        let recipient =
            vtorrent_script::standard::build_p2pqcs(&key.address().hash, &other.address().hash, 0)
                .unwrap();
        let utxo = Utxo {
            txid: [0x31; 32],
            vout: 0,
            value: 10_000_000,
            script_pubkey: vtorrent_script::build_p2pqh(&key.address().hash)
                .unwrap()
                .as_bytes()
                .to_vec(),
            height: 1,
            timestamp: 0,
        };
        let tx = build_payment_to_script_with_keys_and_pq(
            &[utxo],
            recipient.as_bytes().to_vec(),
            change,
            4_000_000,
            10,
            &[],
            vec![key.clone()],
        )
        .unwrap();
        assert_eq!(tx.inputs.len(), 1);
        assert_eq!(tx.auth[0].public_key, key.public_key_bytes());
        assert!(tx.outputs.iter().any(
            |output| output.value == 4_000_000 && output.script_pubkey == recipient.as_bytes()
        ));
    }
}

pub mod swap_policy;

// ─── BTC HTLC funding (shared by RPC and Tauri swap flows) ──────────────────

/// Build, sign, and broadcast a BTC HTLC funding transaction.
///
/// Shared by the RPC and Tauri `btc_fund` flows. Selects a UTXO from the
/// local BTC wallet, builds and signs the funding tx, and broadcasts it via
/// the provided broadcast hook (the caller decides whether to use the
/// daemon's configured peer or the default seed resolution).
///
/// Reserves the input and saves the signed funding transaction and contract
/// before invoking the broadcast hook. Ambiguous failures retain the reservation.
///
/// Returns the funding txid (internal byte order) and the HTLC expiry used.
pub async fn build_btc_htlc_funding(
    btc_wallet: &vtorrent_btc::wallet::BtcWallet,
    terms: swap_policy::VerifiedSwapFunding,
    btc_refund_address: &str,
    broadcast: impl AsyncFnOnce(&[u8]) -> Result<[u8; 32], String>,
) -> Result<([u8; 32], u32), String> {
    use vtorrent_node::atomic_swap::btc_htlc_fee_satoshis;

    let network = btc_wallet.network();
    let htlc_fee = btc_htlc_fee_satoshis();
    let btc_amount = terms.btc_amount;
    let htlc = vtorrent_btc::htlc::BtcHtlc {
        hash_lock: terms.hash_lock,
        recipient: terms.maker_btc_address,
        refund_address: btc_refund_address.to_string(),
        expiry: terms.btc_expiry,
        amount: btc_amount,
        network,
    };
    let expiry = htlc.expiry;

    let required = btc_amount
        .checked_add(htlc_fee)
        .ok_or("BTC amount plus fee overflow")?;
    let funding_utxo = btc_wallet
        .list_utxos()
        .into_iter()
        .filter(|utxo| utxo.height > 0 && utxo.value >= required)
        .min_by_key(|utxo| utxo.value)
        .ok_or("No single confirmed BTC UTXO can fund this HTLC")?;
    let funder_wif = zeroize::Zeroizing::new(
        btc_wallet
            .derive_wif_for_address(&funding_utxo.address)
            .map_err(|e| e.to_string())?,
    );
    let _refund_wif = zeroize::Zeroizing::new(
        btc_wallet
            .derive_wif_for_address(btc_refund_address)
            .map_err(|e| e.to_string())?,
    );
    let change_address = btc_wallet.current_address().map_err(|e| e.to_string())?;

    let funding_txid_bytes: [u8; 32] = {
        use bitcoin::hashes::Hash;
        funding_utxo
            .txid
            .parse::<bitcoin::Txid>()
            .map(|t| t.to_byte_array())
            .map_err(|e| format!("Invalid UTXO txid: {}", e))?
    };

    let unsigned = htlc
        .build_funding_tx(
            funding_txid_bytes,
            funding_utxo.vout,
            funding_utxo.value,
            htlc_fee,
            &change_address,
        )
        .map_err(|e| format!("Unable to build BTC funding tx: {}", e))?;
    let signed = htlc
        .sign_funding_tx(unsigned, funding_utxo.value, &funder_wif)
        .map_err(|e| format!("Unable to sign BTC funding tx: {}", e))?;
    let raw = bitcoin::consensus::encode::serialize(&signed);
    let txid = {
        use bitcoin::hashes::Hash;
        signed.compute_txid().to_byte_array()
    };
    btc_wallet
        .reserve_swap_input(&funding_utxo, &raw, terms.order_id, &htlc)
        .map_err(|e| e.to_string())?;
    broadcast(&raw).await?;
    Ok((txid, expiry))
}

/// Greedy single-UTXO selection: pick the smallest set of largest UTXOs
/// covering `amount + fee`. Returns `None` when funds are insufficient.
pub fn utxo_select(
    utxos: &[vtorrent_btc::utxo::Utxo],
    amount: u64,
    fee: u64,
) -> Option<Vec<vtorrent_btc::utxo::Utxo>> {
    let required = amount.checked_add(fee)?;
    let mut sorted: Vec<vtorrent_btc::utxo::Utxo> = utxos.to_vec();
    sorted.sort_by_key(|utxo| std::cmp::Reverse(utxo.value));
    let mut selected = Vec::new();
    let mut sum = 0u64;
    for u in sorted {
        sum = sum.saturating_add(u.value);
        selected.push(u);
        if sum >= required {
            return Some(selected);
        }
    }
    None
}

#[cfg(test)]
mod btc_funding_tests {
    use super::*;

    fn btc_utxo(value: u64) -> vtorrent_btc::utxo::Utxo {
        vtorrent_btc::utxo::Utxo {
            txid: format!("{:064x}", value),
            vout: 0,
            value,
            address: String::new(),
            height: 800_000,
        }
    }

    #[test]
    fn utxo_select_prefers_largest_first() {
        let utxos = vec![btc_utxo(1_000), btc_utxo(50_000), btc_utxo(10_000)];
        let selected = utxo_select(&utxos, 20_000, 1_000).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].value, 50_000);
    }

    #[test]
    fn utxo_select_combines_when_single_utxo_insufficient() {
        let utxos = vec![btc_utxo(15_000), btc_utxo(10_000)];
        let selected = utxo_select(&utxos, 20_000, 1_000).unwrap();
        assert_eq!(selected.len(), 2);
        let total: u64 = selected.iter().map(|u| u.value).sum();
        assert!(total >= 21_000);
    }

    #[test]
    fn utxo_select_returns_none_when_insufficient() {
        let utxos = vec![btc_utxo(10_000), btc_utxo(5_000)];
        assert!(utxo_select(&utxos, 20_000, 1_000).is_none());
    }
}
// ─── VTR HTLC claim (shared by RPC and Tauri swap flows) ────────────────────

/// Build and sign a VTR HTLC claim transaction (taker reveals the preimage).
///
/// Shared by the RPC and Tauri `vtr_claim` flows. Reconstructs the HTLC
/// exactly as funded, builds the claim tx, and signs over the HTLC script
/// with the scriptSig `<sig> <pubkey> <preimage> OP_1`.
///
/// Returns the signed claim transaction; the caller admits it to the mempool
/// and updates swap state.
/// Parameters for a VTR HTLC claim.
pub struct VtrClaimParams<'a> {
    /// The HTLC hash lock.
    pub hash_lock: [u8; 32],
    /// The taker's VTR address (HTLC payout recipient).
    pub taker_address: &'a str,
    /// The maker's VTR address (HTLC refund payout).
    pub maker_address: &'a str,
    /// The taker's ML-DSA claim key (`Q…`).
    pub taker_pq_address: &'a str,
    /// The maker's ML-DSA refund key (`Q…`).
    pub maker_pq_address: &'a str,
    /// The exact expiry the funding output was built with.
    pub expiry: u32,
    /// The swap amount in satoshis.
    pub vtr_amount: u64,
    /// The VTR funding txid (internal byte order).
    pub funding_txid: [u8; 32],
    /// The preimage revealing the hash lock.
    pub preimage: [u8; 32],
    /// The taker's PQ key for signing.
    pub taker_pq_key: &'a PqKeypair,
    /// Fee deducted from the HTLC output for this claim.
    pub fee_satoshis: u64,
}

/// Build and sign a VTR HTLC claim transaction (taker reveals the preimage).
///
/// Shared by the RPC and Tauri `vtr_claim` flows. Reconstructs the HTLC
/// exactly as funded, builds the claim tx, and signs over the HTLC script
/// with the scriptSig `<sig> <pubkey> <preimage> OP_1`.
///
/// Returns the signed claim transaction; the caller admits it to the mempool
/// and updates swap state.
pub fn build_vtr_htlc_claim(
    params: VtrClaimParams<'_>,
) -> Result<vtorrent_node::block::Transaction, String> {
    let VtrClaimParams {
        hash_lock,
        taker_address,
        maker_address,
        taker_pq_address,
        maker_pq_address,
        expiry,
        vtr_amount,
        funding_txid,
        preimage,
        taker_pq_key,
        fee_satoshis,
    } = params;

    crate::swap_policy::validate_vtr_amount(vtr_amount)?;

    let htlc = vtorrent_node::atomic_swap::Htlc::with_expiry_pq(
        hash_lock,
        taker_address.to_string(),
        maker_address.to_string(),
        taker_pq_address.to_string(),
        maker_pq_address.to_string(),
        expiry,
        vtr_amount,
    )
    .map_err(|e| format!("Unable to reconstruct HTLC: {}", e))?;

    let mut claim_tx = htlc
        .build_claim_tx_unsigned(funding_txid, &preimage, fee_satoshis)
        .map_err(|e| format!("Unable to build VTR claim tx: {}", e))?;

    let htlc_script = htlc
        .build_script()
        .map_err(|e| format!("Invalid HTLC addresses: {}", e))?;
    claim_tx.auth = vec![vtorrent_node::block::AuthWitness {
        public_key: taker_pq_key.public_key_bytes(),
        signature: Vec::new(),
    }];
    let sighash = claim_tx.sighash(0, &htlc_script);
    claim_tx.auth[0].signature = taker_pq_key.sign_digest(&sighash);

    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_int(0);
    script_sig
        .push_data(&preimage)
        .map_err(|e| format!("Unable to push the preimage: {}", e))?;
    script_sig.push_opcode(0x51); // OP_1
    claim_tx.inputs[0].script_sig = script_sig.as_bytes().to_vec();
    Ok(claim_tx)
}

// ─── BTC HTLC claim (shared by RPC and Tauri swap flows) ────────────────────

/// Parameters for a BTC HTLC claim (maker reclaims BTC with the preimage).
pub struct BtcClaimParams<'a> {
    /// The BTC funding txid (internal byte order).
    pub funding_txid: [u8; 32],
    /// The preimage revealed by the taker.
    pub preimage: [u8; 32],
    /// The maker's BTC address (HTLC recipient).
    pub maker_btc_address: &'a str,
    /// The taker's BTC refund address embedded in the witness script.
    pub refund_address: &'a str,
    /// The exact expiry the funding output was built with.
    pub expiry: u32,
    /// The swap amount in satoshis.
    pub amount: u64,
    /// The BTC network the HTLC was funded on.
    pub network: bitcoin::Network,
}

/// Build and sign a BTC HTLC claim transaction.
///
/// Shared by the RPC and Tauri `btc_claim` flows. The maker's WIF is derived
/// for the recorded recipient address. Returns the raw serialized tx and its
/// internal txid; the caller broadcasts and updates swap state.
pub fn build_btc_htlc_claim(
    btc_wallet: &vtorrent_btc::wallet::BtcWallet,
    params: BtcClaimParams<'_>,
) -> Result<(Vec<u8>, [u8; 32]), String> {
    use vtorrent_node::atomic_swap::btc_htlc_fee_satoshis;
    build_btc_htlc_claim_with_fee(btc_wallet, params, btc_htlc_fee_satoshis())
}

/// Build and sign a BTC HTLC claim with an explicit fee.
///
/// Used for RBF fee bumps: the claim is RBF-signalling, so a stalled claim can
/// be rebuilt at a higher fee and replaced. The caller must ensure the new fee
/// strictly exceeds the previous one (BIP-125 rule 4).
pub fn build_btc_htlc_claim_with_fee(
    btc_wallet: &vtorrent_btc::wallet::BtcWallet,
    params: BtcClaimParams<'_>,
    fee: u64,
) -> Result<(Vec<u8>, [u8; 32]), String> {
    let BtcClaimParams {
        funding_txid,
        preimage,
        maker_btc_address,
        refund_address,
        expiry,
        amount,
        network,
    } = params;

    let hash_lock = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(preimage);
        let d = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&d);
        out
    };

    let htlc = vtorrent_btc::htlc::BtcHtlc {
        hash_lock,
        recipient: maker_btc_address.to_string(),
        refund_address: refund_address.to_string(),
        expiry,
        amount,
        network,
    };

    let unsigned = htlc
        .build_claim_tx(funding_txid, &preimage, fee)
        .map_err(|e| format!("Unable to build BTC claim tx: {}", e))?;
    let maker_wif = zeroize::Zeroizing::new(
        btc_wallet
            .derive_wif_for_address(maker_btc_address)
            .map_err(|e| e.to_string())?,
    );
    let signed = htlc
        .sign_claim_tx(unsigned, &preimage, &maker_wif)
        .map_err(|e| format!("Unable to sign BTC claim tx: {}", e))?;
    let raw = bitcoin::consensus::encode::serialize(&signed);
    let txid = {
        use bitcoin::hashes::Hash;
        signed.compute_txid().to_byte_array()
    };
    Ok((raw, txid))
}

// ─── VTR HTLC refund (shared by RPC and Tauri swap flows) ───────────────────

/// Parameters for a VTR HTLC refund (maker reclaims VTR after expiry).
pub struct VtrRefundParams<'a> {
    /// The HTLC hash lock.
    pub hash_lock: [u8; 32],
    /// The taker's VTR address (HTLC payout recipient).
    pub taker_address: &'a str,
    /// The maker's VTR address (HTLC refund payout).
    pub maker_address: &'a str,
    /// The taker's ML-DSA claim key (`Q…`).
    pub taker_pq_address: &'a str,
    /// The maker's ML-DSA refund key (`Q…`).
    pub maker_pq_address: &'a str,
    /// The exact expiry the funding output was built with.
    pub expiry: u32,
    /// The swap amount in satoshis.
    pub vtr_amount: u64,
    /// The VTR funding txid (internal byte order).
    pub funding_txid: [u8; 32],
    /// The maker's PQ key for signing.
    pub maker_pq_key: &'a PqKeypair,
}

/// Build and sign a VTR HTLC refund transaction (maker reclaims after expiry).
///
/// Shared by the RPC and Tauri `swap_refund` VTR legs. scriptSig is
/// `<sig> <pubkey> OP_0` (the false/timelock branch).
///
/// Returns the signed refund transaction.
pub fn build_vtr_htlc_refund(
    params: VtrRefundParams<'_>,
) -> Result<vtorrent_node::block::Transaction, String> {
    build_vtr_refund_with_fee(
        params,
        vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS,
        false,
    )
}

/// Build a fee-approved refund replacement, preserving its contract and destination.
pub fn build_vtr_htlc_refund_replacement(
    params: VtrRefundParams<'_>,
    total_fee: u64,
) -> Result<vtorrent_node::block::Transaction, String> {
    build_vtr_refund_with_fee(params, total_fee, true)
}

fn build_vtr_refund_with_fee(
    params: VtrRefundParams<'_>,
    total_fee: u64,
    replaceable: bool,
) -> Result<vtorrent_node::block::Transaction, String> {
    if params
        .vtr_amount
        .checked_sub(total_fee)
        .is_none_or(|value| value < 546)
    {
        return Err("Refund fee leaves a dust or missing output".into());
    }

    let VtrRefundParams {
        hash_lock,
        taker_address,
        maker_address,
        taker_pq_address,
        maker_pq_address,
        expiry,
        vtr_amount,
        funding_txid,
        maker_pq_key,
    } = params;

    let htlc = vtorrent_node::atomic_swap::Htlc::with_expiry_pq(
        hash_lock,
        taker_address.to_string(),
        maker_address.to_string(),
        taker_pq_address.to_string(),
        maker_pq_address.to_string(),
        expiry,
        vtr_amount,
    )
    .map_err(|e| format!("Unable to reconstruct HTLC: {}", e))?;

    let mut refund_tx = htlc
        .build_refund_tx_unsigned(funding_txid, total_fee)
        .map_err(|e| format!("Unable to build VTR refund tx: {}", e))?;
    if replaceable {
        refund_tx.inputs[0].sequence = u32::MAX - 2;
    }

    let htlc_script = htlc
        .build_script()
        .map_err(|e| format!("Invalid HTLC addresses: {}", e))?;
    refund_tx.auth = vec![vtorrent_node::block::AuthWitness {
        public_key: maker_pq_key.public_key_bytes(),
        signature: Vec::new(),
    }];
    let sighash = refund_tx.sighash(0, &htlc_script);
    refund_tx.auth[0].signature = maker_pq_key.sign_digest(&sighash);

    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_int(0);
    script_sig.push_opcode(0x00); // OP_FALSE
    refund_tx.inputs[0].script_sig = script_sig.as_bytes().to_vec();
    Ok(refund_tx)
}

#[cfg(test)]
mod pq_vtr_htlc_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use vtorrent_pq::PqKeypair;
    use vtorrent_script::{Engine, Script, ScriptEnv};

    const TAKER: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    const MAKER: &str = "VU3QSqAqM7tP3QXZ8sT7v8sQSdAxUZvqdS";
    const EXPIRY: u32 = 1_700_000_000;
    const AMOUNT: u64 = 1_000_000;

    fn keys() -> (PqKeypair, PqKeypair, [u8; 32], [u8; 32]) {
        let claim = PqKeypair::from_seed([7u8; 32]);
        let refund = PqKeypair::from_seed([8u8; 32]);
        let preimage = [9u8; 32];
        let hash: [u8; 32] = Sha256::digest(preimage).into();
        (claim, refund, preimage, hash)
    }

    fn verify(
        tx: &vtorrent_node::block::Transaction,
        script: &[u8],
        lock_time: u32,
        block_time: u32,
    ) {
        let env = ScriptEnv {
            tx_hash: tx.sighash(0, script),
            tx_lock_time: tx.lock_time,
            input_sequence: tx.inputs[0].sequence,
            block_time,
            auth: Arc::new(tx.auth.clone()),
            ..Default::default()
        };
        assert_eq!(tx.lock_time, lock_time);
        Engine::new(env)
            .execute(
                &Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap(),
                &Script::from_bytes(script.to_vec()).unwrap(),
            )
            .expect("PQ HTLC input must verify");
    }

    #[test]
    fn pq_vtr_claim_signs_with_the_taker_key_and_pays_v() {
        let (claim, refund, preimage, hash) = keys();
        let claim_address = claim.address().encode();
        let refund_address = refund.address().encode();
        let tx = build_vtr_htlc_claim(VtrClaimParams {
            hash_lock: hash,
            taker_address: TAKER,
            maker_address: MAKER,
            taker_pq_address: &claim_address,
            maker_pq_address: &refund_address,
            expiry: EXPIRY,
            vtr_amount: AMOUNT,
            funding_txid: [1; 32],
            preimage,
            taker_pq_key: &claim,
            fee_satoshis: vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS,
        })
        .unwrap();
        assert_eq!(
            tx.outputs[0].script_pubkey,
            vtorrent_wallet::tx_builder::p2pkh_script_pubkey(TAKER).unwrap()
        );
        assert_eq!(tx.auth[0].public_key, claim.public_key_bytes());
        let htlc = vtorrent_node::atomic_swap::Htlc::with_expiry_pq(
            hash,
            TAKER.into(),
            MAKER.into(),
            claim_address,
            refund_address,
            EXPIRY,
            AMOUNT,
        )
        .unwrap();
        let script = htlc.build_script().unwrap();
        verify(&tx, &script, 0, 0);
        assert!(
            tx.serialized_size() * 10
                <= vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS as usize
        );
    }

    #[test]
    fn pq_vtr_refund_signs_with_the_maker_key_and_pays_v() {
        let (claim, refund, _, hash) = keys();
        let claim_address = claim.address().encode();
        let refund_address = refund.address().encode();
        let tx = build_vtr_htlc_refund(VtrRefundParams {
            hash_lock: hash,
            taker_address: TAKER,
            maker_address: MAKER,
            taker_pq_address: &claim_address,
            maker_pq_address: &refund_address,
            expiry: EXPIRY,
            vtr_amount: AMOUNT,
            funding_txid: [1; 32],
            maker_pq_key: &refund,
        })
        .unwrap();
        assert_eq!(
            tx.outputs[0].script_pubkey,
            vtorrent_wallet::tx_builder::p2pkh_script_pubkey(MAKER).unwrap()
        );
        assert_eq!(tx.auth[0].public_key, refund.public_key_bytes());
        let htlc = vtorrent_node::atomic_swap::Htlc::with_expiry_pq(
            hash,
            TAKER.into(),
            MAKER.into(),
            claim_address,
            refund_address,
            EXPIRY,
            AMOUNT,
        )
        .unwrap();
        let script = htlc.build_script().unwrap();
        verify(&tx, &script, EXPIRY, EXPIRY);
    }

    #[test]
    fn pq_vtr_claim_rejects_a_premature_or_wrong_key() {
        let (claim, refund, preimage, hash) = keys();
        let claim_address = claim.address().encode();
        let refund_address = refund.address().encode();
        let tx = build_vtr_htlc_claim(VtrClaimParams {
            hash_lock: hash,
            taker_address: TAKER,
            maker_address: MAKER,
            taker_pq_address: &claim_address,
            maker_pq_address: &refund_address,
            expiry: EXPIRY,
            vtr_amount: AMOUNT,
            funding_txid: [1; 32],
            preimage,
            taker_pq_key: &claim,
            fee_satoshis: vtorrent_node::atomic_swap::VTR_PQ_HTLC_FEE_SATOSHIS,
        })
        .unwrap();
        let htlc = vtorrent_node::atomic_swap::Htlc::with_expiry_pq(
            hash,
            TAKER.into(),
            MAKER.into(),
            claim_address,
            refund_address,
            EXPIRY,
            AMOUNT,
        )
        .unwrap();
        let script = htlc.build_script().unwrap();
        let mut wrong = tx.clone();
        wrong.auth[0].public_key = refund.public_key_bytes();
        wrong.auth[0].signature = refund.sign_digest(&wrong.sighash(0, &script));
        let env = ScriptEnv {
            tx_hash: wrong.sighash(0, &script),
            auth: Arc::new(wrong.auth.clone()),
            input_sequence: wrong.inputs[0].sequence,
            ..Default::default()
        };
        assert!(Engine::new(env)
            .execute(
                &Script::from_bytes(wrong.inputs[0].script_sig.clone()).unwrap(),
                &Script::from_bytes(script.clone()).unwrap(),
            )
            .is_err());
    }
}
