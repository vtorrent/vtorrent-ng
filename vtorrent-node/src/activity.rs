//! Unified wallet activity: confirmed chain history plus pending mempool
//! transactions that touch the wallet's addresses.

use crate::chain::Chain;
use crate::mempool::Mempool;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEntry {
    pub txid: String,
    pub status: String,
    pub tx_type: String,
    pub amount_satoshis: u64,
    pub timestamp: u32,
    pub block_height: u32,
    pub confirmations: u32,
    pub fee_satoshis: u64,
    pub error: Option<String>,
}

/// Merge confirmed history with pending mempool transactions.
pub fn wallet_activity(
    chain: &Chain,
    mempool: &Mempool,
    addresses: &[String],
    limit: usize,
    now: u32,
) -> Vec<ActivityEntry> {
    wallet_activity_with_scripts(chain, mempool, addresses, &[], limit, now)
}

/// Merge confirmed and pending activity for addresses plus extra scripts such
/// as wallet-owned cold-stake P2CS/P2PQCS scriptPubKeys.
pub fn wallet_activity_with_scripts(
    chain: &Chain,
    mempool: &Mempool,
    addresses: &[String],
    extra_scripts: &[Vec<u8>],
    limit: usize,
    now: u32,
) -> Vec<ActivityEntry> {
    if limit == 0 || (addresses.is_empty() && extra_scripts.iter().all(|script| script.is_empty()))
    {
        return Vec::new();
    }
    let mut scripts: HashSet<Vec<u8>> = addresses
        .iter()
        .map(|address| chain.address_to_script(address))
        .filter(|script| !script.is_empty())
        .collect();
    scripts.extend(
        extra_scripts
            .iter()
            .filter(|script| !script.is_empty())
            .cloned(),
    );
    if scripts.is_empty() {
        return Vec::new();
    }
    let scripts_vec: Vec<Vec<u8>> = scripts.iter().cloned().collect();

    let best = chain.best_height();
    let mut entries: Vec<ActivityEntry> = chain
        .get_recent_transactions_for_scripts(&scripts_vec, limit)
        .into_iter()
        .map(
            |(txid, height, timestamp, tx_type, amount, fee)| ActivityEntry {
                txid,
                status: "confirmed".to_string(),
                tx_type,
                amount_satoshis: amount,
                timestamp,
                block_height: height,
                confirmations: best.saturating_sub(height).saturating_add(1),
                fee_satoshis: fee,
                error: None,
            },
        )
        .collect();

    let confirmed_txids: HashSet<String> = entries.iter().map(|entry| entry.txid.clone()).collect();
    for tx in mempool.get_transactions() {
        let txid = hex::encode(tx.txid());
        if confirmed_txids.contains(&txid) {
            continue;
        }
        let received: u64 = tx
            .outputs
            .iter()
            .filter(|output| scripts.contains(&output.script_pubkey))
            .map(|output| output.value)
            .sum();
        let sent: u64 = tx
            .inputs
            .iter()
            .filter_map(|input| previous_output(chain, mempool, input))
            .filter(|(_, script)| scripts.contains(*script))
            .map(|(value, _)| value)
            .sum();
        if received == 0 && sent == 0 {
            continue;
        }
        let (tx_type, amount) = if sent > received {
            ("send", sent - received)
        } else {
            ("receive", received - sent)
        };
        entries.push(ActivityEntry {
            txid,
            status: "pending".to_string(),
            tx_type: tx_type.to_string(),
            amount_satoshis: amount,
            timestamp: now,
            block_height: 0,
            confirmations: 0,
            fee_satoshis: pending_fee(chain, mempool, &tx),
            error: None,
        });
    }

    entries.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.status.cmp(&a.status))
    });
    entries.truncate(limit);
    entries
}

fn previous_output<'a>(
    chain: &'a Chain,
    pool: &'a Mempool,
    input: &crate::block::TxInput,
) -> Option<(u64, &'a Vec<u8>)> {
    if let Some(utxo) = chain.get_utxo(&input.prev_txid, input.prev_vout) {
        return Some((utxo.value, &utxo.script_pubkey));
    }
    let output = pool
        .get_transaction(&input.prev_txid)?
        .outputs
        .get(input.prev_vout as usize)?;
    Some((output.value, &output.script_pubkey))
}

fn pending_fee(chain: &Chain, pool: &Mempool, tx: &crate::block::Transaction) -> u64 {
    let mut input_total = 0u64;
    for input in &tx.inputs {
        let Some((value, _)) = previous_output(chain, pool, input) else {
            return 0;
        };
        input_total = input_total.saturating_add(value);
    }
    let output_total: u64 = tx.outputs.iter().map(|output| output.value).sum();
    input_total.saturating_sub(output_total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::COIN;

    #[test]
    fn pending_fee_uses_chain_inputs_and_outputs() {
        use crate::block::{Transaction, TxInput, TxOutput, TxType};
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let mut chain = Chain::new_regtest().unwrap();
        chain.mint_to_address(address, 10 * COIN).unwrap();
        let utxo = chain
            .get_utxos_for_address(address)
            .into_iter()
            .next()
            .unwrap();
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: utxo.txid,
                prev_vout: utxo.vout,
                script_sig: vec![1],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 9 * COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert_eq!(pending_fee(&chain, &Mempool::new(10), &tx), COIN);
    }

    #[test]
    fn confirmed_activity_includes_minted_outputs() {
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let mut chain = Chain::new_regtest().unwrap();
        chain.mint_to_address(address, 10 * COIN).unwrap();
        let mempool = Mempool::new(10_000);
        let entries = wallet_activity(&chain, &mempool, &[address.to_string()], 10, 1_700_000_100);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, "confirmed");
        assert_eq!(entries[0].amount_satoshis, 10 * COIN);
        assert_eq!(entries[0].confirmations, 1);
    }

    #[test]
    fn confirmed_activity_and_history_include_pq_outputs() {
        let key = vtorrent_pq::PqKeypair::from_seed([9u8; 32]);
        let address = key.address().encode();
        let script = vtorrent_script::build_p2pqh(&key.address().hash)
            .unwrap()
            .as_bytes()
            .to_vec();
        let mut chain = Chain::new_regtest().unwrap();
        let mut mempool = Mempool::new(10_000);
        crate::testnet::build_testnet_block(&mut chain, &mut mempool, &script, 10 * COIN).unwrap();

        let entries = wallet_activity(
            &chain,
            &mempool,
            std::slice::from_ref(&address),
            10,
            1_700_000_100,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, "confirmed");
        assert_eq!(entries[0].tx_type, "receive");
        assert_eq!(entries[0].amount_satoshis, 10 * COIN);

        let history = chain.get_recent_transactions_for_addresses(&[address], 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].3, "receive");
        assert_eq!(history[0].4, 10 * COIN);
    }

    #[test]
    fn confirmed_activity_and_history_include_cold_stake_scripts() {
        let script = vtorrent_script::standard::build_p2cs(&[1u8; 20], &[2u8; 20], 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let mut chain = Chain::new_regtest().unwrap();
        let mut mempool = Mempool::new(10_000);
        crate::testnet::build_testnet_block(&mut chain, &mut mempool, &script, 5 * COIN).unwrap();

        let entries = wallet_activity_with_scripts(
            &chain,
            &mempool,
            &[],
            std::slice::from_ref(&script),
            10,
            1_700_000_100,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, "confirmed");
        assert_eq!(entries[0].tx_type, "receive");
        assert_eq!(entries[0].amount_satoshis, 5 * COIN);

        let history = chain.get_recent_transactions_for_addresses_and_scripts(&[], &[script], 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].4, 5 * COIN);
    }
}
