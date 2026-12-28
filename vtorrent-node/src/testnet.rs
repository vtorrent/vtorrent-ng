//! Public-testnet block construction.
//!
//! The public testnet is the regtest fast-stake chain over the VTRP magic. Its
//! faucet and producer build blocks the same way the regtest test miner does:
//! a coinbase mint plus every current mempool transaction.

use crate::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
use crate::chain::{BlockAcceptance, Chain};
use crate::consensus::{compute_stake_modifier, MAX_SUPPLY};
use crate::error::NodeError;
use crate::genesis::GENESIS_BITS;
use crate::mempool::Mempool;

/// Errors from public-testnet block construction that callers must map to
/// their own API errors.
#[derive(Debug, thiserror::Error)]
pub enum TestnetBlockError {
    #[error("Mining would exceed maximum supply")]
    Supply,
    #[error("Chain error: {0}")]
    Chain(String),
}

impl From<NodeError> for TestnetBlockError {
    fn from(error: NodeError) -> Self {
        Self::Chain(error.to_string())
    }
}

/// Build and append a public-testnet block containing a coinbase paying
/// `script_pubkey` and every current mempool transaction.
///
/// Callers hold the chain and mempool locks for the whole call, so faucet and
/// producer blocks can never race on the same tip.
pub fn build_testnet_block(
    chain: &mut Chain,
    mempool: &mut Mempool,
    script_pubkey: &[u8],
    amount: u64,
) -> std::result::Result<(Block, u32), TestnetBlockError> {
    if amount == 0 {
        return Err(TestnetBlockError::Chain(
            "Mining amount must be non-zero".into(),
        ));
    }
    if chain.total_supply().saturating_add(amount) > MAX_SUPPLY {
        return Err(TestnetBlockError::Supply);
    }
    let height = chain.best_height() + 1;
    let prev_hash = chain
        .best_hash()
        .ok_or_else(|| TestnetBlockError::Chain("Chain has no tip".into()))?;
    let parent = chain
        .get_header_at_height(chain.best_height())
        .ok_or_else(|| TestnetBlockError::Chain("Parent header missing".into()))?;
    let parent_timestamp = parent.timestamp;
    let parent_stake_modifier = parent.stake_modifier;
    let timestamp = (vtorrent_core::time::now_secs().min(u64::from(u32::MAX)) as u32)
        .max(parent_timestamp.saturating_add(1));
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
            value: amount,
            script_pubkey: script_pubkey.to_vec(),
        }],
        lock_time: height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let txs = mempool.get_transactions();
    let selected = chain
        .select_block_transactions(&coinbase, txs, height, timestamp)
        .map_err(|error| TestnetBlockError::Chain(error.to_string()))?;
    let included: Vec<[u8; 32]> = selected.iter().map(|tx| tx.txid()).collect();
    let mut transactions = vec![coinbase];
    transactions.extend(selected);
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: prev_hash,
            merkle_root: [0; 32],
            utxo_root: [0; 32],
            timestamp,
            bits: GENESIS_BITS,
            nonce: height,
            stake_modifier: compute_stake_modifier(parent_stake_modifier, &prev_hash),
        },
        transactions,
    };
    block.header.merkle_root = block.compute_merkle_root();
    match chain.add_block(block.clone()) {
        Ok(BlockAcceptance::MainChain { .. }) => {}
        Ok(_) => {
            return Err(TestnetBlockError::Chain(
                "Test miner produced a non-main-chain block".into(),
            ))
        }
        Err(error) => return Err(TestnetBlockError::Chain(error.to_string())),
    }
    mempool.observe_block(&block, false, &included);
    mempool.handle_confirmed_block(&included, &[]);
    Ok((block, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::COIN;
    use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
    use vtorrent_core::address::Address;

    fn test_script() -> Vec<u8> {
        Address::parse("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k")
            .unwrap()
            .p2pkh_script_pubkey()
    }

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_slice(&[byte; 32]).unwrap()
    }

    fn script_for(byte: u8) -> Vec<u8> {
        let public = PublicKey::from_secret_key(&Secp256k1::new(), &key(byte));
        Address::from_pubkey(&public, true, 70).p2pkh_script_pubkey()
    }

    fn sign(tx: &mut Transaction, utxo_script: &[u8], byte: u8) {
        let secp = Secp256k1::new();
        let mut signature = secp
            .sign_ecdsa(
                &Message::from_digest(tx.sighash(0, utxo_script)),
                &key(byte),
            )
            .serialize_der()
            .to_vec();
        signature.push(1);
        let mut script = vtorrent_script::Script::new();
        script.push_data(&signature).unwrap();
        script
            .push_data(&PublicKey::from_secret_key(&secp, &key(byte)).serialize())
            .unwrap();
        tx.inputs[0].script_sig = script.as_bytes().to_vec();
    }

    #[test]
    fn build_testnet_block_includes_mempool_transactions() {
        let mut chain = Chain::new_regtest_fast().unwrap();
        let funded_script = script_for(1);
        let prev_hash = chain.best_hash().unwrap();
        let parent = chain.get_header_at_height(0).unwrap();
        let mut funding = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 1_700_000_001,
                bits: GENESIS_BITS,
                nonce: 1,
                stake_modifier: compute_stake_modifier(parent.stake_modifier, &prev_hash),
            },
            transactions: vec![Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0; 32],
                    prev_vout: u32::MAX,
                    script_sig: vec![1],
                    sequence: u32::MAX,
                }],
                outputs: vec![TxOutput {
                    value: 10 * COIN,
                    script_pubkey: funded_script.clone(),
                }],
                lock_time: 1,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }],
        };
        funding.header.merkle_root = funding.compute_merkle_root();
        chain.add_block(funding).unwrap();
        let funded = chain
            .get_utxos_for_script(&funded_script)
            .into_iter()
            .next()
            .expect("funding output")
            .clone();

        let mut spend = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: funded.txid,
                prev_vout: funded.vout,
                script_sig: Vec::new(),
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: funded.value - 10_000,
                script_pubkey: script_for(2),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        sign(&mut spend, &funded.script_pubkey, 1);
        let spend_txid = spend.txid();

        let mut mempool = Mempool::new(1_000);
        mempool.admit_with_chain_fee(&chain, spend).unwrap();
        assert_eq!(mempool.size(), 1);

        let (block, height) =
            build_testnet_block(&mut chain, &mut mempool, &test_script(), COIN).unwrap();
        assert_eq!(height, 2);
        assert_eq!(chain.best_height(), 2);
        assert_eq!(block.transactions.len(), 2);
        assert!(
            block.transactions.iter().any(|tx| tx.txid() == spend_txid),
            "the producer block must include the pending mempool spend"
        );
        assert!(mempool.get_transactions().is_empty());
    }

    #[test]
    fn build_testnet_block_appends_a_coinbase_to_the_requested_script() {
        let mut chain = Chain::new_regtest_fast().unwrap();
        let mut mempool = Mempool::new(1_000);
        let script = test_script();
        let (block, height) = build_testnet_block(&mut chain, &mut mempool, &script, COIN).unwrap();
        assert_eq!(height, 1);
        assert_eq!(chain.best_height(), 1);
        assert_eq!(block.transactions.len(), 1);
        assert_eq!(block.transactions[0].tx_type, TxType::Coinbase);
        assert_eq!(block.transactions[0].outputs[0].value, COIN);
        assert_eq!(block.transactions[0].outputs[0].script_pubkey, script);
        assert!(mempool.get_transactions().is_empty());
    }

    #[test]
    fn build_testnet_block_rejects_zero_amount() {
        let mut chain = Chain::new_regtest_fast().unwrap();
        let mut mempool = Mempool::new(1_000);
        let error = build_testnet_block(&mut chain, &mut mempool, &test_script(), 0).unwrap_err();
        assert!(error.to_string().contains("non-zero"), "{error}");
        assert_eq!(chain.best_height(), 0);
    }
}
