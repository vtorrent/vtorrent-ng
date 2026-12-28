use super::chain_reorg::apply_block_journaled;
use super::*;
use crate::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
use crate::consensus::{check_stake_kernel, compute_pos_reward, compute_stake_modifier};
use vtorrent_script::standard::{build_p2pkh, build_p2sh};

impl Chain {
    pub(crate) fn with_test_rent(mut self, lifetime: u32) -> Self {
        self.params.state_rent_expiry_blocks = lifetime;
        self
    }
}

fn make_block(prev_hash: [u8; 32], prev_stake_modifier: u64, height: u32) -> Block {
    make_block_paying(
        prev_hash,
        prev_stake_modifier,
        height,
        vec![
            0x76, 0xa9, 0x14, 0xab, 0xcd, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0x88, 0xac,
        ],
    )
}

fn make_block_paying(
    prev_hash: [u8; 32],
    prev_stake_modifier: u64,
    height: u32,
    script_pubkey: Vec<u8>,
) -> Block {
    let transactions = vec![Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0u8; 32],
            prev_vout: 0xffffffff,
            script_sig: vec![height as u8], // unique per height
            sequence: 0xffffffff,
        }],
        outputs: vec![TxOutput {
            value: 1_000_000,
            script_pubkey,
        }],
        lock_time: height, // height is encoded in the first tx's lock_time
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    }];
    // Build a partial block to compute the merkle root
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: prev_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: 1_700_000_000 + height,
            bits: crate::genesis::GENESIS_BITS,
            nonce: height, // PoW-style: non-zero nonce for a coinbase block
            stake_modifier: compute_stake_modifier(prev_stake_modifier, &prev_hash),
        },
        transactions,
    };
    block.header.merkle_root = block.compute_merkle_root();
    block
}

#[test]
fn sigop_limit_counts_p2sh_outputs_created_in_the_same_block() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // A redeem script with 100 sigops in a branch that is never executed, so
    // each input verifies cheaply while still counting toward the limit.
    let mut redeem_bytes = vec![0x51, 0x63, 0x51, 0x67]; // OP_1 OP_IF OP_1 OP_ELSE
    redeem_bytes.extend(std::iter::repeat_n(0xac, 100)); // OP_CHECKSIG
    redeem_bytes.push(0x68); // OP_ENDIF
    let redeem = vtorrent_script::Script::from_bytes(redeem_bytes.clone()).unwrap();
    let p2sh = build_p2sh(&vtorrent_core::crypto::hash160(&redeem_bytes)).unwrap();
    let p2pkh = build_p2pkh(&[0x11; 20]).unwrap();

    let coinbase = Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0; 32],
            prev_vout: u32::MAX,
            script_sig: vec![],
            sequence: u32::MAX,
        }],
        outputs: (0..401)
            .map(|_| TxOutput {
                value: 1,
                script_pubkey: p2sh.as_bytes().to_vec(),
            })
            .collect(),
        lock_time: 1,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let coinbase_txid = coinbase.txid();

    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_data(redeem.as_bytes()).unwrap();
    let spend = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: (0..401)
            .map(|vout| TxInput {
                prev_txid: coinbase_txid,
                prev_vout: vout,
                script_sig: script_sig.as_bytes().to_vec(),
                sequence: u32::MAX,
            })
            .collect(),
        outputs: vec![TxOutput {
            value: 401,
            script_pubkey: p2pkh.as_bytes().to_vec(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: genesis_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: 1_700_000_001,
            bits: crate::genesis::GENESIS_BITS,
            nonce: 1,
            stake_modifier: compute_stake_modifier(0, &genesis_hash),
        },
        transactions: vec![coinbase, spend],
    };
    block.header.merkle_root = block.compute_merkle_root();

    let error = apply_block_journaled(&mut chain, &block, 1, false).unwrap_err();
    assert!(error.to_string().contains("sigop"), "{error}");
    assert!(
        chain.get_utxo(&coinbase_txid, 0).is_none(),
        "the rejected block must not leave its coinbase outputs"
    );
}

#[test]
fn test_chain_initialization() {
    let chain = Chain::new().expect("Chain init failed");
    assert_eq!(chain.best_height(), 0);
    assert!(chain.best_hash().is_some());
    // Genesis embeds the legacy snapshot (~11.59M VTR).
    assert_eq!(
        chain.total_supply(),
        crate::genesis::LEGACY_TOTAL_SUPPLY_SATOSHIS
    );
}

#[test]
fn test_total_supply_tracks_minted_value() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let base = chain.total_supply();

    // A 1M-satoshi coinbase block mints value into the supply.
    let block = make_block(genesis_hash, 0, 1);
    chain.add_block(block).unwrap();
    assert_eq!(chain.total_supply(), base + 1_000_000);

    // Rolling the block back restores the supply.
    chain.rollback_one_block().unwrap();
    assert_eq!(chain.total_supply(), base);
}

#[test]
fn test_block_exceeding_max_supply_rejected() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // A block minting 10M VTR would push total supply over the 20M cap
    // (genesis already embeds ~11.59M VTR).
    let mut block = make_block(genesis_hash, 0, 1);
    block.transactions[0].outputs[0].value = 10_000_000 * crate::consensus::COIN;
    block.header.merkle_root = block.compute_merkle_root();
    let result = chain.add_block(block);
    assert!(
        result.is_err(),
        "block exceeding MAX_SUPPLY must be rejected"
    );
    assert_eq!(chain.best_height(), 0);

    // A block minting a small amount is still accepted.
    let block = make_block(genesis_hash, 0, 1);
    chain.add_block(block).unwrap();
    assert_eq!(chain.best_height(), 1);
}

#[test]
fn test_rejected_block_does_not_corrupt_utxo_set() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // Mint a spendable UTXO to a known address.
    let addr = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    chain
        .mint_to_address(addr, 100 * crate::consensus::COIN)
        .unwrap();
    let utxos_before = chain.get_utxos_for_address(addr);
    assert_eq!(utxos_before.len(), 1);
    let utxo = utxos_before[0].clone();

    // Build a block that spends the UTXO with an invalid scriptSig, so
    // script verification fails *after* the input is removed.
    let spend = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: vec![0x00], // invalid: empty signature
            sequence: 0xffffffff,
        }],
        outputs: vec![TxOutput {
            value: utxo.value,
            script_pubkey: utxo.script_pubkey.clone(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let mut block = make_block(genesis_hash, 0, 2);
    block.transactions.push(spend);
    block.header.merkle_root = block.compute_merkle_root();

    let result = chain.add_block(block);
    assert!(
        result.is_err(),
        "block with invalid scriptSig must be rejected"
    );

    // The UTXO must still be present and unspent.
    let utxos_after = chain.get_utxos_for_address(addr);
    assert_eq!(
        utxos_after.len(),
        1,
        "rejected block must not delete the UTXO"
    );
    assert_eq!(utxos_after[0].txid, utxo.txid);
}

#[test]
fn test_add_block_main_chain() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let block = make_block(genesis_hash, 0, 1);
    let result = chain.add_block(block).unwrap();
    assert!(matches!(
        result,
        BlockAcceptance::MainChain { height: 1, .. }
    ));
    assert_eq!(chain.best_height(), 1);
}

#[test]
fn test_duplicate_block_ignored() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let block = make_block(genesis_hash, 0, 1);
    chain.add_block(block.clone()).unwrap();
    let stored = chain.get_block_at_height(1).unwrap().clone();
    let result = chain.add_block(stored).unwrap();
    assert_eq!(result, BlockAcceptance::Duplicate);
}

#[test]
fn test_fork_block_stored() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // Add block 1 to main chain
    let block1 = make_block(genesis_hash, 0, 1);
    chain.add_block(block1).unwrap();

    // Add a competing block 1 (fork)
    let mut fork_block = make_block(genesis_hash, 0, 1);
    fork_block.header.nonce = 999; // make it different
    let result = chain.add_block(fork_block).unwrap();
    assert!(matches!(result, BlockAcceptance::Fork { .. }));
    assert_eq!(chain.best_height(), 1); // main chain unchanged
}

#[test]
fn future_checkpoint_allows_reorg_before_checkpoint_height() {
    let mut chain = Chain::new().unwrap();
    let genesis = chain.best_hash().unwrap();
    chain.set_checkpoint(10, [0xaa; 32]).unwrap();
    chain.add_block(make_block(genesis, 0, 1)).unwrap();
    let old_tip = chain.best_hash().unwrap();
    let mut competing = make_block(genesis, 0, 1);
    while competing.hash() >= old_tip {
        competing.header.nonce = competing.header.nonce.wrapping_add(1);
    }
    let winning_tip = competing.hash();
    assert!(matches!(
        chain.add_block(competing).unwrap(),
        BlockAcceptance::Reorg { .. }
    ));
    assert_eq!(chain.best_hash(), Some(winning_tip));
}

#[test]
fn distant_future_checkpoint_blocks_a_deep_pre_checkpoint_reorg() {
    let mut chain = Chain::new().unwrap();
    let genesis = chain.best_hash().unwrap();
    let checkpoint = chain.max_reorg_depth + 2;
    chain.set_checkpoint(checkpoint, [0xaa; 32]).unwrap();
    chain.add_block(make_block(genesis, 0, 1)).unwrap();
    let old_tip = chain.best_hash().unwrap();
    let mut competing = make_block(genesis, 0, 1);
    while competing.hash() >= old_tip {
        competing.header.nonce = competing.header.nonce.wrapping_add(1);
    }
    let error = chain.add_block(competing).unwrap_err();
    assert!(
        error.to_string().contains("below the pinned checkpoint"),
        "a reorg too far below a future checkpoint must be refused: {error}"
    );
    assert_eq!(chain.best_hash(), Some(old_tip));
}

#[test]
fn future_checkpoint_rejects_mismatched_fork_at_checkpoint_height() {
    let mut chain = Chain::new().unwrap();
    let genesis = chain.best_hash().unwrap();
    chain.set_checkpoint(2, [0xaa; 32]).unwrap();
    chain.add_block(make_block(genesis, 0, 1)).unwrap();
    let old_tip = chain.best_hash().unwrap();
    let mut fork = make_block(genesis, 0, 1);
    while fork.hash() <= old_tip {
        fork.header.nonce = fork.header.nonce.wrapping_add(1);
    }
    let fork_hash = fork.hash();
    let modifier = fork.header.stake_modifier;
    assert!(matches!(
        chain.add_block(fork).unwrap(),
        BlockAcceptance::Fork { .. }
    ));
    let invalid_checkpoint = make_block(fork_hash, modifier, 2);
    let error = chain.add_block(invalid_checkpoint).unwrap_err();
    assert!(error.to_string().contains("does not match the pinned hash"));
    assert_eq!(chain.best_hash(), Some(old_tip));
}

#[test]
fn test_rollback_restores_utxo() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let utxo_count_before = chain.utxo_set.len();

    let block = make_block(genesis_hash, 0, 1);
    chain.add_block(block).unwrap();
    assert!(chain.utxo_set.len() > utxo_count_before);

    // Roll back
    chain.rollback_one_block().unwrap();
    assert_eq!(chain.best_height(), 0);
    assert_eq!(chain.utxo_set.len(), utxo_count_before);
}

#[test]
fn test_transaction_index_tracks_main_chain_and_reorgs() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let genesis_txid = chain.genesis_block().transactions[0].txid();
    assert_eq!(chain.get_transaction(&genesis_txid).unwrap().2, 0);

    // Main chain: genesis → A.
    let block_a = make_block(genesis_hash, 0, 1);
    let hash_a = block_a.hash();
    let txid_a = block_a.transactions[0].txid();
    chain.add_block(block_a).unwrap();
    assert_eq!(chain.get_transaction(&txid_a).unwrap().2, 1);

    // Longer fork: genesis → B → C, with B using a distinct coinbase txid.
    // Keep B above A at equal work; the lower hash wins the tie-break, and the
    // test is about the longer fork winning, not the tie-break.
    let mut block_b = make_block(genesis_hash, 0, 1);
    block_b.header.nonce = 777;
    block_b.transactions[0].inputs[0].script_sig = vec![1, 42];
    block_b.header.merkle_root = block_b.compute_merkle_root();
    while block_b.hash() <= hash_a {
        block_b.header.nonce = block_b.header.nonce.wrapping_add(1);
    }
    let txid_b = block_b.transactions[0].txid();
    let hash_b = block_b.hash();
    let b_modifier = block_b.header.stake_modifier;
    chain.add_block(block_b).unwrap();
    assert!(chain.get_transaction(&txid_b).is_none());

    let block_c = make_block(hash_b, b_modifier, 2);
    let txid_c = block_c.transactions[0].txid();
    chain.add_block(block_c).unwrap();

    assert!(chain.get_transaction(&txid_a).is_none());
    assert_eq!(chain.get_transaction(&txid_b).unwrap().2, 1);
    assert_eq!(chain.get_transaction(&txid_c).unwrap().2, 2);
}

#[test]
fn test_reorg_to_longer_fork() {
    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // Main chain: genesis → A
    let block_a = make_block(genesis_hash, 0, 1);
    chain.add_block(block_a.clone()).unwrap();
    let tip_a = chain.best_hash().unwrap();

    // Fork: genesis → B (different nonce)
    let mut block_b = make_block(genesis_hash, 0, 1);
    block_b.header.nonce = 999;
    chain.add_block(block_b.clone()).unwrap();
    let hash_b = block_b.hash();

    // Fork extension: B → C (makes fork longer)
    let block_c = make_block(hash_b, block_b.header.stake_modifier, 2);
    let result = chain.add_block(block_c).unwrap();

    assert!(matches!(result, BlockAcceptance::Reorg { .. }));
    assert_eq!(chain.best_height(), 2);
    assert_ne!(chain.best_hash(), Some(tip_a));
}

#[test]
fn test_invalid_fork_reorg_restores_original_state() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let mut chain = Chain::new().unwrap();
    let genesis_hash = chain.best_hash().unwrap();

    // Mint a *stakeable* output (>= MIN_STAKE_AMOUNT) so `total_staked` is
    // non-zero and the assertion below actually exercises the restore path.
    // The previous fixture minted 1_000_000 sat, below MIN_STAKE_AMOUNT
    // (100_000_000), so `total_staked` stayed 0 and the assertion was vacuous.
    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 77;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();
    chain
        .mint_to_address(&address, crate::consensus::MIN_STAKE_AMOUNT)
        .unwrap();

    // The mint block is the main chain tip at height 1. The fork below is a
    // competing height-1 block, and its height-2 extension is longer than
    // main, so adding it triggers a reorg that must then fail on the invalid
    // spend and restore all state.
    let original_tip = chain.best_hash().unwrap();
    let original_supply = chain.total_supply();
    let original_staked = chain.total_staked();
    assert!(
        original_staked >= crate::consensus::MIN_STAKE_AMOUNT,
        "fixture must produce a non-zero staked supply, got {original_staked}"
    );
    let original_utxos = chain.utxo_set.clone();

    let invalid_spend = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: [0x55; 32],
            prev_vout: 0,
            script_sig: vec![0x51],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: 1_000,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let mut fork = make_block(genesis_hash, 0, 1);
    fork.header.nonce = 991;
    fork.transactions.push(invalid_spend);
    fork.header.merkle_root = fork.compute_merkle_root();
    let fork_hash = fork.hash();
    let fork_modifier = fork.header.stake_modifier;
    let acceptance = chain.add_block(fork);
    if let Err(error) = acceptance {
        // The equal-work tie-break can try to apply this invalid fork
        // immediately; the failed application must leave the original state.
        assert!(
            error.to_string().contains("not found in UTXO set"),
            "unexpected error: {error}"
        );
        assert_eq!(chain.best_hash(), Some(original_tip));
        assert_eq!(chain.total_supply(), original_supply);
        assert_eq!(chain.total_staked(), original_staked);
        assert_eq!(chain.utxo_set, original_utxos);
        return;
    }
    assert!(matches!(acceptance.unwrap(), BlockAcceptance::Fork { .. }));

    let extension = make_block(fork_hash, fork_modifier, 2);
    assert!(chain.add_block(extension).is_err());
    assert_eq!(chain.best_hash(), Some(original_tip));
    assert_eq!(chain.total_supply(), original_supply);
    // The staked-supply denominator must be restored too: a reorg that left it
    // drifted would corrupt the v2 kernel probability for every later block.
    assert_eq!(chain.total_staked(), original_staked);
    assert_eq!(chain.utxo_set, original_utxos);
}

#[test]
fn test_address_to_p2pkh_script() {
    let chain = Chain::new().expect("Chain init failed");
    let script = chain.address_to_p2pkh_script("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT");
    // Standard P2PKH: OP_DUP OP_HASH160 <20-byte-hash> OP_EQUALVERIFY OP_CHECKSIG
    assert_eq!(script.len(), 25);
    assert_eq!(&script[..3], &[0x76, 0xa9, 0x14]);
    assert_eq!(&script[23..], &[0x88, 0xac]);
}

#[test]
fn test_mint_to_address() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 9;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_height = chain.best_height();

    let txid = chain
        .mint_to_address(&address, 100 * crate::consensus::COIN)
        .expect("mint should succeed");

    assert_eq!(chain.best_height(), genesis_height + 1);
    let utxos = chain.get_utxos_for_address(&address);
    assert_eq!(utxos.len(), 1);
    assert_eq!(utxos[0].value, 100 * crate::consensus::COIN);
    assert_eq!(utxos[0].txid, txid);
}

#[test]
fn checkpoint_must_match_the_local_chain_and_blocks_reorg_below_it() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 9;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();

    let mut chain = Chain::new().expect("Chain init failed");
    chain
        .mint_to_address(&address, 100 * crate::consensus::COIN)
        .expect("mint should succeed");
    let anchor = chain
        .get_header_at_height(1)
        .expect("height 1 header")
        .hash();

    assert!(chain.set_checkpoint(1, [0xAA; 32]).is_err());
    chain
        .set_checkpoint(1, anchor)
        .expect("matching checkpoint should install");
    assert_eq!(chain.checkpoint(), Some((1, anchor)));
    assert!(chain.checkpoint_accepts(1, &anchor));
    assert!(!chain.checkpoint_accepts(1, &[0xBB; 32]));
    assert!(chain.checkpoint_accepts(2, &[0xBB; 32]));
    assert!(chain.checkpoint_blocks_reorg(0));
    assert!(!chain.checkpoint_blocks_reorg(1));

    // A future checkpoint is enforced when the chain reaches that height.
    let mut fresh = Chain::new().expect("Chain init failed");
    fresh
        .set_checkpoint(1, [0xAA; 32])
        .expect("future checkpoint should install");
    assert!(fresh
        .mint_to_address(&address, 100 * crate::consensus::COIN)
        .is_err());
}

#[test]
fn equal_work_forks_prefer_the_lower_hash() {
    let lower = [0x11; 32];
    let higher = [0x22; 32];
    assert!(super::equal_work_tie_break(&lower, &higher, 10, 10));
    assert!(!super::equal_work_tie_break(&higher, &lower, 10, 10));
    assert!(!super::equal_work_tie_break(&lower, &higher, 9, 10));
}

#[test]
fn test_total_staked_tracks_stakeable_utxos() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 21;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();

    let mut chain = Chain::new().expect("Chain init failed");
    // Genesis distribution outputs are OP_RETURN and must not count.
    assert_eq!(chain.total_staked(), 0);

    chain
        .mint_to_address(&address, 100 * crate::consensus::COIN)
        .expect("mint should succeed");
    assert_eq!(
        chain.total_staked(),
        100 * crate::consensus::COIN,
        "a stakeable P2PKH output must count toward the denominator"
    );

    // A sub-minimum output must not count.
    chain
        .mint_to_address(&address, crate::consensus::MIN_STAKE_AMOUNT - 1)
        .expect("mint should succeed");
    assert_eq!(
        chain.total_staked(),
        100 * crate::consensus::COIN,
        "dust below MIN_STAKE_AMOUNT must not dilute the denominator"
    );
}

#[test]
fn test_mint_to_address_rejects_invalid() {
    let mut chain = Chain::new().expect("Chain init failed");
    assert!(chain.mint_to_address("not-an-address", 1000).is_err());
    assert!(chain
        .mint_to_address("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT", 0)
        .is_err());
}

/// Build a coinbase block paying to a specific P2PKH script.
fn make_coinbase_to_script(
    prev_hash: [u8; 32],
    prev_stake_modifier: u64,
    height: u32,
    timestamp: u32,
    script_pubkey: Vec<u8>,
    value: u64,
) -> Block {
    let transactions = vec![Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0u8; 32],
            prev_vout: 0xffffffff,
            script_sig: vec![height as u8],
            sequence: 0xffffffff,
        }],
        outputs: vec![TxOutput {
            value,
            script_pubkey,
        }],
        lock_time: height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    }];
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: prev_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp,
            bits: crate::genesis::GENESIS_BITS,
            nonce: height,
            stake_modifier: compute_stake_modifier(prev_stake_modifier, &prev_hash),
        },
        transactions,
    };
    block.header.merkle_root = block.compute_merkle_root();
    block
}

#[test]
fn test_pos_block_with_signed_coinstake_accepted() {
    use crate::staking::StakingEngine;
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    // Generate a staking key pair.
    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 42;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let wif = key.to_wif(198);
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();

    // Fund the staking address with a large coinbase UTXO at an old
    // timestamp so the coin is mature (age >= MIN_STAKE_AGE).
    let funding_ts = 1_700_000_001u32;
    let script = chain.address_to_p2pkh_script(&address);
    let funding_block = make_coinbase_to_script(
        genesis_hash,
        0,
        1,
        funding_ts,
        script.clone(),
        100 * crate::consensus::COIN,
    );
    let funding_for_replay = funding_block.clone();
    chain.add_block(funding_block).unwrap();
    assert_eq!(chain.best_height(), 1);

    assert!(!chain.get_utxos_for_address(&address).is_empty());
    let utxos = chain.get_utxo_set().values().cloned().collect::<Vec<_>>();

    // Search for a timestamp whose kernel hash satisfies the target.
    let engine = StakingEngine::with_wif(address.clone(), wif);
    let prev_stake_modifier = chain
        .get_block_at_height(1)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);
    let mut stake_block = None;
    let first_ts = funding_ts + crate::consensus::MIN_STAKE_AGE as u32;
    for ts in (first_ts..).take(10_000) {
        if let Some(block) = engine.build_stake_block(
            chain.best_hash().unwrap(),
            prev_stake_modifier,
            2,
            ts,
            chain.total_staked(),
            utxos.clone(),
            vec![],
        ) {
            stake_block = Some(block);
            break;
        }
    }
    let stake_block = stake_block.expect("should find a valid stake kernel");

    // The coinstake input must be signed (scriptSig is a real P2PKH sig).
    let coinstake = &stake_block.transactions[0];
    assert_eq!(coinstake.tx_type, TxType::Coinstake);
    assert!(
        coinstake.inputs[0].script_sig.len() > 2,
        "coinstake input must carry a signature"
    );

    // The chain must accept the block: kernel check + script verification.
    let stake_for_replay = stake_block.clone();
    let result = chain.add_block(stake_block).unwrap();
    assert!(matches!(
        result,
        BlockAcceptance::MainChain { height: 2, .. }
    ));
    assert_eq!(chain.best_height(), 2);

    // A hash-authenticated replay of the same blocks must rebuild the state
    // and pass the final UTXO commitment check.
    let mut replay = Chain::new().unwrap();
    replay.begin_trusted_replay();
    replay.add_block(funding_for_replay).unwrap();
    replay.add_block(stake_for_replay).unwrap();
    assert!(
        replay.finish_trusted_replay(),
        "the PoS tip header must commit to the replayed UTXO set"
    );
    assert_eq!(replay.get_utxo_set(), chain.get_utxo_set());
    assert_eq!(replay.best_hash(), chain.best_hash());

    let mut broken = Chain::new().unwrap();
    broken.begin_trusted_replay();
    broken
        .add_block(chain.get_block_at_height(1).unwrap().clone())
        .unwrap();
    broken
        .add_block(chain.get_block_at_height(2).unwrap().clone())
        .unwrap();
    broken.utxo_set.clear();
    assert!(
        !broken.finish_trusted_replay(),
        "a PoS tip with a mismatched UTXO set must force full replay"
    );
}

#[test]
fn trusted_replay_accepts_a_non_pos_tip_without_a_utxo_commitment() {
    let mut source = Chain::new_regtest().unwrap();
    source
        .mint_to_address("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k", 1_000_000)
        .unwrap();
    let block = source.get_block_at_height(1).unwrap().clone();
    let mut replay = Chain::new_regtest().unwrap();
    replay.begin_trusted_replay();
    replay.add_block(block).unwrap();
    assert!(
        replay.finish_trusted_replay(),
        "a coinbase tip has no commitment to check"
    );
    assert_eq!(replay.get_utxo_set(), source.get_utxo_set());
}

#[test]
fn test_fast_regtest_chain_accepts_fast_stake_age() {
    use crate::staking::StakingEngine;
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 43;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let wif = key.to_wif(198);
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();

    let mut fast_chain = Chain::new_regtest_fast().unwrap();
    let mut normal_chain = Chain::new_regtest().unwrap();
    let funding_ts = 1_700_000_001u32;
    let funding_block = make_coinbase_to_script(
        fast_chain.best_hash().unwrap(),
        0,
        1,
        funding_ts,
        fast_chain.address_to_p2pkh_script(&address),
        500 * crate::consensus::COIN,
    );
    fast_chain.add_block(funding_block.clone()).unwrap();
    normal_chain.add_block(funding_block).unwrap();

    let engine = StakingEngine::with_wif_fast(address, wif);
    let utxos = fast_chain
        .get_utxo_set()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    let prev_modifier = fast_chain
        .get_block_at_height(1)
        .unwrap()
        .header
        .stake_modifier;
    let stake_block = (funding_ts + crate::consensus::REGTEST_FAST_MIN_STAKE_AGE as u32
        ..funding_ts + crate::consensus::MIN_STAKE_AGE as u32)
        .find_map(|timestamp| {
            engine.build_stake_block(
                fast_chain.best_hash().unwrap(),
                prev_modifier,
                2,
                timestamp,
                fast_chain.total_staked(),
                utxos.clone(),
                vec![],
            )
        })
        .expect("fast regtest should find a kernel before mainnet maturity");

    let error = normal_chain.add_block(stake_block.clone()).unwrap_err();
    assert!(error.to_string().contains("Stake age"));
    assert!(matches!(
        fast_chain.add_block(stake_block).unwrap(),
        BlockAcceptance::MainChain { height: 2, .. }
    ));
}

#[test]
fn test_pos_block_with_bad_kernel_rejected() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 7;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    let mut chain = Chain::new().expect("Chain init failed");
    let genesis_hash = chain.best_hash().unwrap();
    let funding_ts = 1_700_000_001u32;
    let script = chain.address_to_p2pkh_script(&address);
    let funding_block = make_coinbase_to_script(
        genesis_hash,
        0,
        1,
        funding_ts,
        script.clone(),
        100 * crate::consensus::COIN,
    );
    chain.add_block(funding_block).unwrap();
    let utxos = chain.get_utxos_for_address(&address);

    // Build a coinstake whose kernel does NOT satisfy the target by
    // forging it directly (bypassing the engine's kernel search).
    let utxo = utxos[0].clone();
    let prev_stake_modifier = chain
        .get_block_at_height(1)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);
    let mut bad_ts = funding_ts + crate::consensus::MIN_STAKE_AGE as u32;
    while check_stake_kernel(prev_stake_modifier, &utxo, bad_ts) {
        bad_ts += 1;
    }
    let reward = compute_pos_reward(utxo.value, (bad_ts - utxo.timestamp) as u64);
    let coinstake = Transaction {
        version: 1,
        tx_type: TxType::Coinstake,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: vec![0x51], // OP_TRUE — no real signature
            sequence: u32::MAX,
        }],
        outputs: vec![
            TxOutput {
                value: 0,
                script_pubkey: Vec::new(),
            },
            TxOutput {
                value: utxo.value + reward,
                script_pubkey: script.clone(),
            },
        ],
        lock_time: 2,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let parent_hash = chain.best_hash().unwrap();
    let mut block = Block {
        header: BlockHeader {
            version: 2,
            prev_block_hash: parent_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: bad_ts,
            bits: crate::genesis::GENESIS_BITS,
            nonce: 0, // PoS block
            stake_modifier: compute_stake_modifier(prev_stake_modifier, &parent_hash),
        },
        transactions: vec![coinstake],
    };
    block.header.merkle_root = block.compute_merkle_root();

    // The block must be rejected: the kernel check fails.
    let result = chain.add_block(block);
    assert!(result.is_err(), "block with bad kernel must be rejected");
    assert_eq!(chain.best_height(), 1);
}

#[test]
fn test_coinstake_with_non_stakeable_script_rejected() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 9;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);

    let mut p2pk = vtorrent_script::Script::new();
    p2pk.push_data(&pubkey.serialize()).unwrap();
    p2pk.push_opcode(0xac); // OP_CHECKSIG

    let mut chain = Chain::new().expect("Chain init failed");
    let funding_ts = 1_700_000_001u32;
    let funding_block = make_coinbase_to_script(
        chain.best_hash().unwrap(),
        0,
        1,
        funding_ts,
        p2pk.as_bytes().to_vec(),
        100 * crate::consensus::COIN,
    );
    chain.add_block(funding_block).unwrap();
    let utxo = chain
        .get_utxo_set()
        .values()
        .find(|u| u.script_pubkey.as_slice() == p2pk.as_bytes())
        .cloned()
        .expect("P2PK funding UTXO");

    let prev_stake_modifier = chain
        .get_block_at_height(1)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);
    let timestamp = funding_ts + crate::consensus::MIN_STAKE_AGE as u32;
    let mut coinstake = Transaction {
        version: 1,
        tx_type: TxType::Coinstake,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: Vec::new(),
            sequence: u32::MAX,
        }],
        outputs: vec![
            TxOutput {
                value: 0,
                script_pubkey: Vec::new(),
            },
            TxOutput {
                value: utxo.value,
                script_pubkey: p2pk.as_bytes().to_vec(),
            },
        ],
        lock_time: 2,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    // Sign the P2PK input so script verification passes; the stakeability
    // check must still reject the block.
    let sighash = coinstake.sighash(0, &utxo.script_pubkey);
    let message = secp256k1::Message::from_digest(sighash);
    let signature = secp.sign_ecdsa(&message, &secret);
    let mut signature = signature.serialize_der().to_vec();
    signature.push(0x01); // SIGHASH_ALL
    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_data(&signature).unwrap();
    coinstake.inputs[0].script_sig = script_sig.as_bytes().to_vec();
    let parent_hash = chain.best_hash().unwrap();
    let mut block = Block {
        header: BlockHeader {
            version: 2,
            prev_block_hash: parent_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp,
            bits: crate::genesis::GENESIS_BITS,
            nonce: 0,
            stake_modifier: compute_stake_modifier(prev_stake_modifier, &parent_hash),
        },
        transactions: vec![coinstake],
    };
    block.header.merkle_root = block.compute_merkle_root();

    let err = chain
        .add_block(block)
        .expect_err("P2PK coinstake must be rejected");
    assert!(
        err.to_string().contains("not a stakeable output"),
        "unexpected error: {err}"
    );
    assert_eq!(chain.best_height(), 1);
}

#[test]
fn test_legacy_claim_does_not_double_count_supply() {
    // A user legacy claim (claim_address = Some) is funded by the snapshot
    // already counted in genesis, so it must not add to the supply.
    let claim_tx = Transaction {
        version: 1,
        tx_type: TxType::LegacyClaim,
        inputs: vec![],
        outputs: vec![TxOutput {
            value: 500 * crate::consensus::COIN,
            script_pubkey: vec![0x76, 0xa9, 0x14],
        }],
        lock_time: 1,
        claim_address: Some("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string()),
        claim_signature: Some(vec![0u8; 65]),
        auth: Vec::new(),
    };
    assert_eq!(
        compute_supply_delta(&claim_tx, 0, claim_tx.total_output()),
        0
    );

    // The genesis distribution tx (claim_address = None) establishes the
    // initial supply and must still count.
    let genesis_dist = Transaction {
        claim_address: None,
        ..claim_tx.clone()
    };
    assert_eq!(
        compute_supply_delta(&genesis_dist, 0, genesis_dist.total_output()),
        genesis_dist.total_output()
    );

    // A coinbase mints its reward into the supply.
    let coinbase = Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![],
        outputs: vec![TxOutput {
            value: 1_000_000,
            script_pubkey: vec![0x76, 0xa9, 0x14],
        }],
        lock_time: 1,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    assert_eq!(
        compute_supply_delta(&coinbase, 0, coinbase.total_output()),
        1_000_000
    );
}

/// Full end-to-end test: coinbase → P2PKH spend → chain acceptance.
///
/// Exercises the complete pipeline:
///   keypair generation → address derivation → scriptPubKey construction
///   → coinbase minting → manual signing → sighash →
///   script engine verification → UTXO set update.
#[test]
fn test_p2pkh_spend_through_chain() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    // 1. Generate a keypair and derive the vTorrent address.
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[0xAB; 32]).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    // 2. Mint a coinbase UTXO to the address.
    let mut chain = Chain::new().expect("Chain init failed");
    chain
        .mint_to_address(&address, 10 * crate::consensus::COIN)
        .unwrap();
    let funded_hash = chain.best_hash().unwrap();
    assert_eq!(
        chain.best_height(),
        1,
        "mint must advance chain to height 1"
    );
    let utxos = chain.get_utxos_for_address(&address);
    assert_eq!(utxos.len(), 1, "must have exactly one funded UTXO");
    let utxo = &utxos[0];
    let spend_value = 5 * crate::consensus::COIN;

    // 3. Build the recipient address.
    let (_, recipient_addr) = {
        let s = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0xCD; 32]).unwrap();
        let pk = PublicKey::from_secret_key(&s, &sk);
        let a = vtorrent_core::address::Address::from_pubkey(&pk, true, 70);
        (sk, a.to_string())
    };

    let script_pubkey = chain.address_to_p2pkh_script(&address);

    // 4. Build the spending transaction manually.
    //    Height is encoded in the first tx's lock_time (chain is at height 1 after mint).
    let spend_height = 2u32;
    let mut tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: Vec::new(), // filled below
            sequence: 0xffff_fffe,
        }],
        outputs: vec![TxOutput {
            value: spend_value,
            script_pubkey: chain.address_to_p2pkh_script(&recipient_addr),
        }],
        lock_time: spend_height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    // 5. Sign the input over the UTXO's scriptPubKey.
    let sighash = tx.sighash(0, &script_pubkey);
    let msg = secp256k1::Message::from_digest(sighash);
    let sig = secp.sign_ecdsa(&msg, &secret);
    let mut der = sig.serialize_der().to_vec();
    der.push(0x01); // SIGHASH_ALL
    let pubkey_bytes = pubkey.serialize();

    // Build scriptSig: <len><sig><len><pubkey>
    let mut script_sig = Vec::with_capacity(1 + der.len() + 1 + pubkey_bytes.len());
    script_sig.push(der.len() as u8);
    script_sig.extend_from_slice(&der);
    script_sig.push(pubkey_bytes.len() as u8);
    script_sig.extend_from_slice(&pubkey_bytes);
    tx.inputs[0].script_sig = script_sig;

    // 6. Verify the scriptSig through the script engine directly.
    let env = vtorrent_script::ScriptEnv {
        tx_hash: tx.sighash(0, &script_pubkey),
        block_height: 2,
        block_time: 1_700_000_002,
        tx_lock_time: tx.lock_time,
        input_sequence: 0xffff_fffe,
        utxo_height: 0,
        utxo_timestamp: 0,
        ..Default::default()
    };
    let mut engine = vtorrent_script::Engine::new(env);
    let sig_script = vtorrent_script::Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap();
    let pk_script = vtorrent_script::Script::from_bytes(script_pubkey.clone()).unwrap();
    engine.execute(&sig_script, &pk_script).unwrap();

    // 7. Wrap in a block and add to the chain — exercises full validation.
    //    Every block must start with a coinbase transaction.
    let coinbase = Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0u8; 32],
            prev_vout: 0xffffffff,
            script_sig: vec![2u8], // height = 2
            sequence: 0xffffffff,
        }],
        outputs: vec![TxOutput {
            value: crate::consensus::COIN, // block reward
            script_pubkey: vec![
                0x76, 0xa9, 0x14, 0xab, 0xcd, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0x88, 0xac,
            ],
        }],
        lock_time: spend_height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let funded_stake_modifier = chain
        .get_block_at_height(1)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: funded_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: now_timestamp_u32() + 1,
            bits: crate::genesis::GENESIS_BITS,
            nonce: 42,
            stake_modifier: compute_stake_modifier(funded_stake_modifier, &funded_hash),
        },
        transactions: vec![coinbase, tx],
    };
    block.header.merkle_root = block.compute_merkle_root();

    let acceptance = chain.add_block(block).unwrap();
    assert!(
        matches!(acceptance, super::BlockAcceptance::MainChain { .. }),
        "P2PKH spend block must be accepted on main chain"
    );

    // 8. Verify UTXO set: old UTXO consumed, new UTXO created for recipient.
    let sender_utxos = chain.get_utxos_for_address(&address);
    assert_eq!(sender_utxos.len(), 0, "spent UTXO must be consumed");

    let recipient_utxos = chain.get_utxos_for_address(&recipient_addr);
    assert_eq!(recipient_utxos.len(), 1, "recipient must have one UTXO");
    assert_eq!(recipient_utxos[0].value, spend_value);
}

/// Multi-block staking: produce 3 consecutive PoS blocks and verify
/// chain state, UTXO set, and staking reward accumulation.
#[test]
fn test_multi_block_staking() {
    use crate::staking::StakingEngine;
    use secp256k1::{PublicKey, Secp256k1};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 99;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let wif = key.to_wif(198);
    let secret = secp256k1::SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    let mut chain = Chain::new().unwrap();
    let genesis_hash = chain.best_hash().unwrap();

    // Fund the staking address with a coinbase at an old timestamp.
    let funding_ts = 1_700_000_001u32;
    let script = chain.address_to_p2pkh_script(&address);
    let funding_block = make_coinbase_to_script(
        genesis_hash,
        0,
        1,
        funding_ts,
        script,
        100 * crate::consensus::COIN,
    );
    chain.add_block(funding_block).unwrap();

    let engine = StakingEngine::with_wif(address.clone(), wif);
    let mut prev_modifier = chain.get_block_at_height(1).unwrap().header.stake_modifier;

    for expected_height in 2..=4 {
        assert!(
            !chain.get_utxos_for_address(&address).is_empty(),
            "must have UTXOs at height {}",
            expected_height
        );
        let utxos = chain.get_utxo_set().values().cloned().collect::<Vec<_>>();

        let mut stake_block = None;
        let first_ts = chain
            .get_block_at_height(expected_height - 1)
            .unwrap()
            .header
            .timestamp
            + crate::consensus::MIN_STAKE_AGE as u32;
        for ts in (first_ts..).take(100_000) {
            if let Some(block) = engine.build_stake_block(
                chain.best_hash().unwrap(),
                prev_modifier,
                expected_height,
                ts,
                chain.total_staked(),
                utxos.clone(),
                vec![],
            ) {
                stake_block = Some(block);
                break;
            }
        }
        let block = stake_block.expect("should find stake kernel");
        prev_modifier = block.header.stake_modifier;
        let result = chain.add_block(block).unwrap();
        assert!(
            matches!(result, super::BlockAcceptance::MainChain { height, .. } if height == expected_height)
        );
    }

    assert_eq!(chain.best_height(), 4);
    // Staking address should still have UTXOs (stake return + rewards).
    let final_utxos = chain.get_utxos_for_address(&address);
    assert!(!final_utxos.is_empty());
}

/// PoS block with mempool transactions: verify pending txs are included
/// in the block assembled by the staking engine.
#[test]
fn test_pos_block_includes_mempool_txs() {
    use crate::staking::StakingEngine;
    use secp256k1::{PublicKey, Secp256k1};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 55;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let wif = key.to_wif(198);
    let secret = secp256k1::SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
    let address = addr.to_string();

    let mut chain = Chain::new().unwrap();
    let genesis_hash = chain.best_hash().unwrap();

    let funding_ts = 1_700_000_001u32;
    let script = chain.address_to_p2pkh_script(&address);
    let funding_block = make_coinbase_to_script(
        genesis_hash,
        0,
        1,
        funding_ts,
        script,
        100 * crate::consensus::COIN,
    );
    chain.add_block(funding_block).unwrap();
    assert_eq!(chain.best_height(), 1);

    let utxos = chain.get_utxos_for_address(&address);
    let engine = StakingEngine::with_wif(address.clone(), wif);
    let prev_modifier = chain.get_block_at_height(1).unwrap().header.stake_modifier;

    // Create a "mempool" transaction (a dummy tx that the engine should include).
    let dummy_tx = crate::block::Transaction {
        version: 1,
        tx_type: crate::block::TxType::Standard,
        inputs: vec![crate::block::TxInput {
            prev_txid: [0xff; 32],
            prev_vout: 0,
            script_sig: vec![],
            sequence: 0,
        }],
        outputs: vec![crate::block::TxOutput {
            value: 5000,
            script_pubkey: {
                let mut s = vec![0x76, 0xa9, 0x14];
                s.extend([0xaa; 20]);
                s
            },
        }],
        lock_time: 2,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let mut stake_block = None;
    let first_ts = funding_ts + crate::consensus::MIN_STAKE_AGE as u32;
    for ts in (first_ts..).take(100_000) {
        if let Some(block) = engine.build_stake_block(
            chain.best_hash().unwrap(),
            prev_modifier,
            2,
            ts,
            chain.total_staked(),
            utxos.clone(),
            vec![dummy_tx.clone()],
        ) {
            stake_block = Some(block);
            break;
        }
    }
    let block = stake_block.expect("should find stake kernel");
    // Block should have the coinstake + the mempool tx.
    assert!(
        block.transactions.len() >= 2,
        "block should include mempool txs, got {}",
        block.transactions.len()
    );
    // Verify the mempool tx is in the block.
    let has_mempool = block.transactions.iter().any(|tx| {
        tx.tx_type == crate::block::TxType::Standard && tx.outputs.iter().any(|o| o.value == 5000)
    });
    assert!(has_mempool, "mempool tx with 5000 sats must be in block");

    // Verify the coinstake is valid (first tx in block).
    assert_eq!(
        block.transactions[0].tx_type,
        crate::block::TxType::Coinstake
    );
}

/// A transaction with an invalid signature must be rejected by
/// verify_tx_scripts — the mempool admission gate that prevents
/// script-invalid txs from poisoning stakers' block templates.
#[test]
fn test_verify_tx_scripts_rejects_bad_signature() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 11;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);

    let mut chain = Chain::new().expect("Chain init failed");
    let funding_txid = chain
        .mint_to_address(&addr.to_string(), 100_000)
        .expect("mint should succeed");
    let funding_script = chain
        .get_utxo(&funding_txid, 0)
        .unwrap()
        .script_pubkey
        .clone();
    let height = chain.best_height();
    let timestamp = chain
        .get_block_at_height(height)
        .map(|b| b.header.timestamp)
        .unwrap_or(0);

    // Spend with a signature from the WRONG key.
    let mut wrong_key = [0u8; 32];
    wrong_key[31] = 12;
    let wrong_secret = SecretKey::from_slice(&wrong_key).unwrap();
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
            value: 90_000,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let sighash = tx.sighash(0, &funding_script);
    let msg = secp256k1::Message::from_digest(sighash);
    let sig = secp.sign_ecdsa(&msg, &wrong_secret);
    let mut der = sig.serialize_der().to_vec();
    der.push(0x01); // SIGHASH_ALL
    let mut script_sig = Vec::new();
    script_sig.push(der.len() as u8);
    script_sig.extend_from_slice(&der);
    script_sig.push(pubkey.serialize().len() as u8);
    script_sig.extend_from_slice(&pubkey.serialize());
    tx.inputs[0].script_sig = script_sig;

    assert!(
        chain.verify_tx_scripts(&tx, height, timestamp).is_err(),
        "bad signature must fail script verification"
    );
}

/// A valid ML-DSA witness passes verify_tx_scripts through a P2PQH output.
#[test]
fn test_verify_tx_scripts_accepts_pq_witness() {
    use crate::block::AuthWitness;
    use vtorrent_pq::PqKeypair;

    let key = PqKeypair::from_seed([7u8; 32]);
    let public_key = key.public_key_bytes();
    let script =
        vtorrent_script::build_p2pqh(&vtorrent_core::crypto::hash160(&public_key)).unwrap();
    let utxo = Utxo {
        txid: [0x42u8; 32],
        vout: 0,
        value: 100_000,
        script_pubkey: script.as_bytes().to_vec(),
        height: 1,
        timestamp: 1_700_000_000,
    };

    let mut chain = Chain::new_regtest().expect("Chain init failed");
    chain.utxo_set.insert((utxo.txid, utxo.vout), utxo.clone());

    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_int(0);
    let mut tx = Transaction {
        version: 2,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: script_sig.as_bytes().to_vec(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            value: 90_000,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: vec![AuthWitness {
            public_key,
            signature: Vec::new(),
        }],
    };
    let sighash = tx.sighash(0, &utxo.script_pubkey);
    tx.auth[0].signature = key.sign_digest(&sighash);

    crate::consensus::validate_transaction(&tx).expect("version 2 with auth is valid");
    chain
        .verify_tx_scripts(&tx, 1, 1_700_000_001)
        .expect("a valid ML-DSA witness must verify");

    tx.auth[0].signature[0] ^= 0xff;
    assert!(chain.verify_tx_scripts(&tx, 1, 1_700_000_001).is_err());
}

/// A valid P2PKH spend passes verify_tx_scripts.
#[test]
fn test_verify_tx_scripts_accepts_valid_signature() {
    use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = 12;
    let secret = SecretKey::from_slice(&key_bytes).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);

    let mut chain = Chain::new().expect("Chain init failed");
    let funding_txid = chain
        .mint_to_address(&addr.to_string(), 100_000)
        .expect("mint should succeed");
    let funding_script = chain
        .get_utxo(&funding_txid, 0)
        .unwrap()
        .script_pubkey
        .clone();
    let height = chain.best_height();
    let timestamp = chain
        .get_block_at_height(height)
        .map(|b| b.header.timestamp)
        .unwrap_or(0);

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
            value: 90_000,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let sighash = tx.sighash(0, &funding_script);
    let msg = Message::from_digest(sighash);
    let sig = secp.sign_ecdsa(&msg, &secret);
    let mut der = sig.serialize_der().to_vec();
    der.push(0x01);
    let mut script_sig = Vec::new();
    script_sig.push(der.len() as u8);
    script_sig.extend_from_slice(&der);
    script_sig.push(pubkey.serialize().len() as u8);
    script_sig.extend_from_slice(&pubkey.serialize());
    tx.inputs[0].script_sig = script_sig;

    chain
        .verify_tx_scripts(&tx, height, timestamp)
        .expect("valid P2PKH spend must pass script verification");
}

// ─── Reorg deep-coverage tests (chain_reorg.rs paths) ────────────────────────

use secp256k1::{PublicKey, Secp256k1, SecretKey};

fn addr_from_seed(seed: u8) -> String {
    let secp = Secp256k1::new();
    let mut sk_bytes = [0u8; 32];
    sk_bytes[31] = seed;
    let sk = SecretKey::from_slice(&sk_bytes).unwrap();
    let pk = PublicKey::from_secret_key(&secp, &sk);
    vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string()
}

fn chain_addr_script(address: &str) -> Vec<u8> {
    let addr = vtorrent_core::address::validate_p2pkh(address).unwrap();
    vtorrent_core::address::p2pkh_script_pubkey(&addr.hash)
}

fn signed_transfer(
    utxo: &crate::chain::Utxo,
    recipient: &str,
    value: u64,
    secp: &Secp256k1<secp256k1::All>,
    secret: &SecretKey,
    pubkey: &PublicKey,
) -> Transaction {
    let mut tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: Vec::new(),
            sequence: 0xffff_fffe,
        }],
        outputs: vec![TxOutput {
            value,
            script_pubkey: chain_addr_script(recipient),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let sighash = tx.sighash(0, &utxo.script_pubkey);
    let msg = secp256k1::Message::from_digest(sighash);
    let sig = secp.sign_ecdsa(&msg, secret);
    let mut der = sig.serialize_der().to_vec();
    der.push(0x01);
    let pk_bytes = pubkey.serialize();
    let mut script_sig = Vec::with_capacity(2 + der.len() + pk_bytes.len());
    script_sig.push(der.len() as u8);
    script_sig.extend_from_slice(&der);
    script_sig.push(pk_bytes.len() as u8);
    script_sig.extend_from_slice(&pk_bytes);
    tx.inputs[0].script_sig = script_sig;
    tx
}

/// Build a block containing the given transactions on top of `prev_hash`.
/// The coinbase is prepended automatically; the caller may override the nonce
/// afterwards (recomputing merkle root is the caller's job).
fn block_with_txs_on(
    prev_modifier: u64,
    prev_hash: [u8; 32],
    height: u32,
    timestamp: u32,
    mut txs: Vec<Transaction>,
) -> Block {
    let coinbase = Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0u8; 32],
            prev_vout: 0xffffffff,
            script_sig: vec![height as u8],
            sequence: 0xffffffff,
        }],
        outputs: vec![TxOutput {
            value: crate::consensus::COIN,
            script_pubkey: vec![
                0x76, 0xa9, 0x14, 0xab, 0xcd, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0x88, 0xac,
            ],
        }],
        lock_time: height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    txs.insert(0, coinbase);
    let mut block = Block {
        header: BlockHeader {
            version: 1,
            prev_block_hash: prev_hash,
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp,
            bits: crate::genesis::GENESIS_BITS,
            nonce: height,
            stake_modifier: compute_stake_modifier(prev_modifier, &prev_hash),
        },
        transactions: txs,
    };
    block.header.merkle_root = block.compute_merkle_root();
    block
}

/// Two competing forks spending the same UTXO: the longer fork must win the
/// reorg, and the UTXO set must reflect the winning fork's spend.
#[test]
fn test_reorg_conflicting_spends_longer_fork_wins() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[0xAB; 32]).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let sender = {
        let pk = PublicKey::from_secret_key(&secp, &secret);
        vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string()
    };
    let recipient_main = addr_from_seed(0xCD);
    let recipient_fork = addr_from_seed(0xEF);

    let mut chain = Chain::new().unwrap();
    chain
        .mint_to_address(&sender, 10 * crate::consensus::COIN)
        .unwrap();
    let funded_hash = chain.best_hash().unwrap();
    let funded_modifier = chain.get_block_at_height(1).unwrap().header.stake_modifier;
    let funded_ts = chain.get_block_at_height(1).unwrap().header.timestamp;
    let utxo = chain.get_utxos_for_address(&sender)[0].clone();

    // Main chain height 2: spends the minted UTXO to recipient_main.
    let main_spend = signed_transfer(
        &utxo,
        &recipient_main,
        5 * crate::consensus::COIN,
        &secp,
        &secret,
        &pubkey,
    );
    let main_block = block_with_txs_on(
        funded_modifier,
        funded_hash,
        2,
        funded_ts + 1,
        vec![main_spend],
    );
    chain.add_block(main_block).unwrap();
    assert!(chain.get_utxos_for_address(&sender).is_empty());
    assert_eq!(chain.get_utxos_for_address(&recipient_main).len(), 1);

    // Fork height 2 (same parent, different coinbase → different hash):
    // spends the SAME UTXO to recipient_fork. Stored as a fork.
    let fork_spend = signed_transfer(
        &utxo,
        &recipient_fork,
        4 * crate::consensus::COIN,
        &secp,
        &secret,
        &pubkey,
    );
    let mut fork_block = block_with_txs_on(
        funded_modifier,
        funded_hash,
        2,
        funded_ts + 2,
        vec![fork_spend],
    );
    fork_block.header.nonce = 777;
    fork_block.header.merkle_root = fork_block.compute_merkle_root();
    let fork_hash = fork_block.hash();
    let fork_modifier = fork_block.header.stake_modifier;
    let acceptance = chain.add_block(fork_block).unwrap();
    let reorged_early = matches!(acceptance, super::BlockAcceptance::Reorg { .. });
    assert!(
        reorged_early || matches!(acceptance, super::BlockAcceptance::Fork { .. }),
        "same-height competing block must be stored or win the tie-break"
    );
    assert_eq!(chain.best_height(), 2);
    if !reorged_early {
        assert!(chain.get_utxos_for_address(&recipient_fork).is_empty());
    }

    // Fork extension at height 3: the fork is now authoritative, either via
    // the earlier tie-break or by becoming longer.
    let ext_block = block_with_txs_on(fork_modifier, fork_hash, 3, funded_ts + 3, vec![]);
    let ext_acceptance = chain.add_block(ext_block).unwrap();
    assert!(
        matches!(
            ext_acceptance,
            super::BlockAcceptance::Reorg { .. } | super::BlockAcceptance::MainChain { .. }
        ),
        "fork extension must become the main chain"
    );
    assert_eq!(chain.best_height(), 3);

    // The winning fork's spend is now authoritative.
    assert!(
        chain.get_utxos_for_address(&recipient_main).is_empty(),
        "main-chain spend must be rolled back"
    );
    let fork_utxos = chain.get_utxos_for_address(&recipient_fork);
    assert_eq!(fork_utxos.len(), 1, "fork spend must be live after reorg");
    assert_eq!(fork_utxos[0].value, 4 * crate::consensus::COIN);
    // The spent UTXO's replacement reflects the fork's output value.
    assert!(
        chain.get_utxo(&utxo.txid, utxo.vout).is_none(),
        "the disputed UTXO must remain spent after the reorg"
    );
    let _ = fork_hash;
}

/// Rolling back a block restores its spent inputs and removes its outputs —
/// verified through the public UTXO interface.
#[test]
fn test_rollback_restores_spent_input_and_removes_outputs() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[0xAB; 32]).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let sender = {
        let pk = PublicKey::from_secret_key(&secp, &secret);
        vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string()
    };
    let recipient = addr_from_seed(0x11);

    let mut chain = Chain::new().unwrap();
    chain
        .mint_to_address(&sender, 10 * crate::consensus::COIN)
        .unwrap();
    let utxo_before = chain.get_utxos_for_address(&sender)[0].clone();

    let spend = signed_transfer(
        &utxo_before,
        &recipient,
        5 * crate::consensus::COIN,
        &secp,
        &secret,
        &pubkey,
    );
    let spend_txid = spend.txid();
    let funded_ts = chain.get_block_at_height(1).unwrap().header.timestamp;
    let block = block_with_txs_on(
        chain.get_block_at_height(1).unwrap().header.stake_modifier,
        chain.best_hash().unwrap(),
        2,
        funded_ts + 1,
        vec![spend],
    );
    chain.add_block(block).unwrap();
    assert!(chain.get_utxos_for_address(&sender).is_empty());
    assert!(chain.get_transaction(&spend_txid).is_some());

    chain.rollback_one_block().unwrap();

    // The spent input is back, the recipient output is gone, and the tx is
    // no longer indexed.
    let restored = chain.get_utxos_for_address(&sender);
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].txid, utxo_before.txid);
    assert!(chain.get_utxos_for_address(&recipient).is_empty());
    assert!(chain.get_transaction(&spend_txid).is_none());
    assert_eq!(chain.best_height(), 1);
}

#[test]
fn test_utxo_root_deterministic_sorted() {
    use crate::block::compute_utxo_root_sorted;
    use crate::consensus::COIN;
    let u1 = Utxo {
        txid: [1u8; 32],
        vout: 0,
        value: 100 * COIN,
        script_pubkey: vec![0x76, 0xa9, 0x14],
        height: 1,
        timestamp: 1_700_000_000,
    };
    let u2 = Utxo {
        txid: [2u8; 32],
        vout: 0,
        value: 200 * COIN,
        script_pubkey: vec![0x76, 0xa9, 0x14],
        height: 1,
        timestamp: 1_700_000_000,
    };
    let root_a = compute_utxo_root_sorted(&[u1.clone(), u2.clone()]);
    let root_b = compute_utxo_root_sorted(&[u2, u1]);
    assert_eq!(root_a, root_b, "root must be sorted canonical");
    assert_ne!(root_a, [0u8; 32]);
}

#[test]
fn test_genesis_utxo_root_nonzero() {
    let genesis = crate::genesis::create_genesis_block();
    assert_ne!(
        genesis.header.utxo_root, [0u8; 32],
        "genesis utxo_root must be non-zero"
    );
}

/// A double-spend of the same input within one block must be rejected and
/// leave the UTXO set untouched (journal rollback path).
#[test]
fn test_double_spend_within_block_rejected_and_rolled_back() {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};

    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[0xAB; 32]).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let sender = {
        let pk = PublicKey::from_secret_key(&secp, &secret);
        vtorrent_core::address::Address::from_pubkey(&pk, true, 70).to_string()
    };
    let r1 = addr_from_seed(0x21);
    let r2 = addr_from_seed(0x22);

    let mut chain = Chain::new().unwrap();
    let genesis_hash = chain.best_hash().unwrap();
    chain
        .mint_to_address(&sender, 10 * crate::consensus::COIN)
        .unwrap();
    let utxo = chain.get_utxos_for_address(&sender)[0].clone();
    let supply_before = chain.total_supply();

    let tx1 = signed_transfer(
        &utxo,
        &r1,
        5 * crate::consensus::COIN,
        &secp,
        &secret,
        &pubkey,
    );
    let tx2 = signed_transfer(
        &utxo,
        &r2,
        6 * crate::consensus::COIN,
        &secp,
        &secret,
        &pubkey,
    );

    let funded_ts = chain.get_block_at_height(1).unwrap().header.timestamp;
    let block = block_with_txs_on(
        chain.get_block_at_height(1).unwrap().header.stake_modifier,
        genesis_hash,
        2,
        funded_ts + 1,
        vec![tx1, tx2],
    );
    assert!(chain.add_block(block).is_err());

    // Journal rollback must have restored the pre-block state exactly.
    assert_eq!(chain.best_height(), 1);
    assert_eq!(chain.total_supply(), supply_before);
    let sender_utxos = chain.get_utxos_for_address(&sender);
    assert_eq!(sender_utxos.len(), 1, "input UTXO must be restored");
    assert!(chain.get_utxos_for_address(&r1).is_empty());
    assert!(chain.get_utxos_for_address(&r2).is_empty());
}

#[test]
fn test_reorg_preserves_block_hash_identity() {
    let mut chain = Chain::new().unwrap();
    let genesis_hash = chain.best_hash().unwrap();
    let a1 = make_block(genesis_hash, 0, 1);
    chain.add_block(a1).unwrap();
    let mut b1 = make_block(genesis_hash, 0, 1);
    b1.header.nonce = 999;
    b1.header.merkle_root = b1.compute_merkle_root();
    let b1_hash = b1.hash();
    let fork_res = chain.add_block(b1.clone()).unwrap();
    assert!(matches!(fork_res, BlockAcceptance::Fork { .. }));
    let b2 = make_block(b1_hash, b1.header.stake_modifier, 2);
    let b2_hash = b2.hash();
    let reorg_res = chain.add_block(b2).unwrap();
    assert!(matches!(reorg_res, BlockAcceptance::Reorg { .. }));
    assert_eq!(chain.best_hash(), Some(b2_hash));
    assert_eq!(chain.get_block(&b1_hash).unwrap().hash(), b1_hash);
    assert_eq!(chain.get_block(&b2_hash).unwrap().hash(), b2_hash);
}

// ─── T3: genesis bootstrap claim ─────────────────────────────────────────────

/// Build a signed legacy claim for a synthetic snapshot address.
///
/// Registers a test-only balance for the address derived from the deterministic
/// key so the journal's `validate_legacy_claim` (snapshot balance + v2
/// signature) passes without a real legacy key.
fn make_signed_bootstrap_claim(seed: u8, recipient: &str, amount: u64) -> Transaction {
    use secp256k1::{Message, Secp256k1, SecretKey};
    use vtorrent_core::keys::PrivateKey;

    // Deterministic key for the synthetic legacy address.
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = seed;
    let key = PrivateKey::from_bytes(key_bytes, true).unwrap();
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret);

    // The claim address must be the one the signature recovers, so derive it
    // from the key rather than passing an arbitrary string.
    let claim_address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();
    crate::genesis::set_test_legacy_balance(&claim_address, amount);

    let script = vtorrent_core::address::Address::parse(recipient)
        .map(|a| a.p2pkh_script_pubkey())
        .expect("recipient must be a valid address");
    let outputs = vec![TxOutput {
        value: amount,
        script_pubkey: script,
    }];

    let msg = Message::from_digest(crate::consensus::claim_message_hash_v2(
        &claim_address,
        &outputs,
    ));
    let rec_sig = secp.sign_ecdsa_recoverable(&msg, &secret);
    let (rec_id, sig64) = rec_sig.serialize_compact();
    let mut sig_bytes = vec![27 + rec_id.to_i32() as u8 + 4];
    sig_bytes.extend_from_slice(&sig64);

    Transaction {
        version: 1,
        tx_type: TxType::LegacyClaim,
        inputs: vec![],
        outputs,
        lock_time: 1,
        claim_address: Some(claim_address),
        claim_signature: Some(sig_bytes),
        auth: Vec::new(),
    }
}

fn test_address(seed: u8) -> (String, String) {
    use secp256k1::{PublicKey, Secp256k1, SecretKey};
    let secp = Secp256k1::new();
    let mut key_bytes = [0u8; 32];
    key_bytes[31] = seed;
    let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
    let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    let address = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70).to_string();
    (address, key.to_wif(198))
}

#[test]
fn test_bootstrap_claim_unblocks_staking() {
    let (recipient, _) = test_address(42);
    let mut chain = Chain::new().expect("Chain init failed");
    assert_eq!(chain.best_height(), 0);
    assert_eq!(chain.total_staked(), 0);

    let claim = make_signed_bootstrap_claim(77, &recipient, 100 * crate::consensus::COIN);
    let claim_address = claim.claim_address.clone().unwrap();
    let block_hash = chain
        .apply_bootstrap_claim(claim)
        .expect("bootstrap claim should apply");

    assert_eq!(chain.best_height(), 1);
    assert_eq!(chain.block_hash_at_height(1), Some(block_hash));
    assert_eq!(
        chain.total_staked(),
        100 * crate::consensus::COIN,
        "bootstrap output must seed the staking denominator"
    );
    assert!(chain.is_claimed(&claim_address));
}

#[test]
fn test_bootstrap_claim_rejected_when_not_at_genesis() {
    let (recipient, _) = test_address(43);
    let mut chain = Chain::new().expect("Chain init failed");
    let claim = make_signed_bootstrap_claim(77, &recipient, 100 * crate::consensus::COIN);
    chain
        .apply_bootstrap_claim(claim.clone())
        .expect("first bootstrap ok");
    assert!(
        chain.apply_bootstrap_claim(claim).is_err(),
        "bootstrap is one-shot: rejected once height > 0"
    );
}

#[test]
fn test_bootstrap_claim_must_create_stakeable_output() {
    let (recipient, _) = test_address(44);
    let mut chain = Chain::new().expect("Chain init failed");
    // Below MIN_STAKE_AMOUNT: cannot unblock staking, so the journal rejects it.
    let claim = make_signed_bootstrap_claim(78, &recipient, crate::consensus::MIN_STAKE_AMOUNT - 1);
    let err = chain
        .apply_bootstrap_claim(claim)
        .expect_err("sub-minimum bootstrap output must be rejected");
    assert!(
        err.to_string().contains("stakeable"),
        "unexpected error: {}",
        err
    );
    assert_eq!(chain.best_height(), 0, "chain must not advance");
}

#[test]
fn test_bootstrap_utxo_age_exempt_at_height2() {
    use crate::staking::StakingEngine;

    let (recipient, wif) = test_address(45);
    let mut chain = Chain::new().expect("Chain init failed");
    let claim = make_signed_bootstrap_claim(77, &recipient, 100 * crate::consensus::COIN);
    chain.apply_bootstrap_claim(claim).expect("bootstrap ok");
    assert_eq!(chain.best_height(), 1);

    let mut engine = StakingEngine::with_wif(recipient.clone(), wif);
    // Mirror what the staking loop does when the tip is the bootstrap block.
    engine.bootstrap_exempt = true;
    let utxos = chain.get_utxos_for_address(&recipient);
    assert_eq!(utxos.len(), 1);
    let bootstrap_utxo = utxos[0].clone();
    // The producer computes the post-apply UTXO root over the full UTXO set,
    // so pass the whole set (as the staking loop does), not just the staker's.
    let all_utxos: Vec<Utxo> = chain.get_utxo_set().values().cloned().collect();
    let prev_modifier = chain
        .get_block_at_height(1)
        .map(|b| b.header.stake_modifier)
        .unwrap_or(0);

    // The bootstrap UTXO is ~0s old. Without the exemption no kernel would be
    // accepted; with it, a kernel at height 2 must be found and accepted.
    let stake_block = (bootstrap_utxo.timestamp + 1..bootstrap_utxo.timestamp + 10_000)
        .find_map(|ts| {
            engine.build_stake_block(
                chain.best_hash().unwrap(),
                prev_modifier,
                2,
                ts,
                chain.total_staked(),
                all_utxos.clone(),
                vec![],
            )
        })
        .expect("bootstrap UTXO should be stakeable at height 2");

    let result = chain
        .add_block(stake_block)
        .expect("height-2 stake accepted");
    assert!(matches!(
        result,
        BlockAcceptance::MainChain { height: 2, .. }
    ));
    assert_eq!(chain.best_height(), 2);
}

#[test]
fn test_bootstrap_age_exemption_does_not_extend_to_height3() {
    use secp256k1::{Message, Secp256k1, SecretKey};
    let (recipient, wif) = test_address(46);
    let mut chain = Chain::new().unwrap();
    let mut claim = make_signed_bootstrap_claim(79, &recipient, 100 * crate::consensus::COIN);
    claim.outputs[0].value /= 2;
    claim.outputs.push(claim.outputs[0].clone());
    let message = Message::from_digest(crate::consensus::claim_message_hash_v2(
        claim.claim_address.as_ref().unwrap(),
        &claim.outputs,
    ));
    let mut bytes = [0u8; 32];
    bytes[31] = 79;
    let signature =
        Secp256k1::new().sign_ecdsa_recoverable(&message, &SecretKey::from_slice(&bytes).unwrap());
    let (recovery, compact) = signature.serialize_compact();
    let mut signature = vec![27 + recovery.to_i32() as u8 + 4];
    signature.extend_from_slice(&compact);
    claim.claim_signature = Some(signature);
    chain.apply_bootstrap_claim(claim).unwrap();
    let funding_time = chain
        .get_header(&chain.best_hash().unwrap())
        .unwrap()
        .timestamp;
    let mut engine = crate::staking::StakingEngine::with_wif(recipient, wif);
    engine.bootstrap_exempt = true;
    for height in 2..=3 {
        let parent = chain.get_header(&chain.best_hash().unwrap()).unwrap();
        let block = (parent.timestamp + 1..parent.timestamp + 1000)
            .find_map(|timestamp| {
                engine.build_stake_block(
                    chain.best_hash().unwrap(),
                    parent.stake_modifier,
                    height,
                    timestamp,
                    chain.total_staked(),
                    chain.get_utxo_set().values().cloned().collect(),
                    vec![],
                )
            })
            .unwrap();
        assert!(block.header.timestamp - funding_time < crate::consensus::MIN_STAKE_AGE as u32);
        let result = chain.add_block(block);
        if height == 2 {
            result.unwrap();
        } else {
            assert!(
                result.is_err(),
                "validator accepted an immature bootstrap output at height 3"
            );
        }
    }
}

// ── In-memory block-body pruning (docs/block-body-pruning-design.md) ──────────

/// Test `BlockBodySource` backed by a map (stands in for the store).
struct MapBodySource {
    blocks: HashMap<[u8; 32], Block>,
}

impl BlockBodySource for MapBodySource {
    fn block_body(&self, hash: &[u8; 32]) -> Option<Block> {
        self.blocks.get(hash).cloned()
    }
    fn block_body_at_height(&self, _height: u32) -> Option<Block> {
        None
    }
}

/// Build a main chain of `n` coinbase blocks, returning each block's hash
/// (index 0 = genesis) plus the blocks keyed by hash.
fn build_coinbase_chain(chain: &mut Chain, n: u32) -> (Vec<[u8; 32]>, HashMap<[u8; 32], Block>) {
    let mut hashes = vec![chain.best_hash().unwrap()];
    let mut store = HashMap::new();
    for h in 1..=n {
        let prev = *hashes.last().unwrap();
        let prev_mod = chain.get_header(&prev).unwrap().stake_modifier;
        let block = make_block(prev, prev_mod, h);
        let hash = block.hash();
        store.insert(hash, block.clone());
        let acc = chain.add_block(block).unwrap();
        assert!(matches!(acc, BlockAcceptance::MainChain { .. }));
        assert_eq!(chain.best_hash(), Some(hash));
        hashes.push(hash);
    }
    (hashes, store)
}

#[test]
fn test_body_pruning_keeps_headers_and_falls_back() {
    let mut chain = Chain::new().unwrap();
    // Cache must exceed max_reorg_depth, which pins journal-referenced bodies.
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let (hashes, blocks) = build_coinbase_chain(&mut chain, 30);
    assert_eq!(chain.best_height(), 30);

    // Pruning is per-height for the main chain; the window is the last 8.
    // Height 5's body must be gone, but its header retained.
    let old = hashes[5];
    assert!(chain.get_block(&old).is_none(), "old body should be pruned");
    assert!(chain.get_header(&old).is_some(), "header must be retained");
    // Recent body retained.
    let recent = hashes[30];
    assert!(chain.get_block(&recent).is_some(), "tip body retained");
    // Pinned heights 0 and 1 are never pruned.
    assert!(chain.get_block(&hashes[0]).is_some(), "genesis pinned");
    assert!(chain.get_block(&hashes[1]).is_some(), "height 1 pinned");

    // Without a source the owned lookup misses...
    assert!(chain.get_block_owned(&old).is_none());
    // ...and with a source it resolves.
    chain.set_body_source(Arc::new(MapBodySource { blocks }));
    let owned = chain.get_block_owned(&old).expect("fallback body");
    assert_eq!(owned.hash(), old);
    assert!(chain.get_block_at_height_owned(5).is_none()); // source has no by-height
}

#[test]
fn test_get_transaction_owned_falls_back_for_a_pruned_transaction() {
    let mut chain = Chain::new().unwrap();
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let (hashes, blocks) = build_coinbase_chain(&mut chain, 30);
    let txid = blocks.get(&hashes[5]).unwrap().transactions[0].txid();
    assert!(
        chain.get_transaction(&txid).is_none(),
        "a pruned body hides the transaction from the memory-only lookup"
    );
    chain.set_body_source(Arc::new(MapBodySource { blocks }));
    assert!(
        chain.get_transaction_owned(&txid).is_some(),
        "the owned lookup must resolve through the body source"
    );
}

#[test]
fn get_recent_transactions_by_address_scans_once_with_per_address_limits() {
    let mut chain = Chain::new_regtest().unwrap();
    let first = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let second = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    chain.mint_to_address(first, 100).unwrap();
    chain.mint_to_address(second, 200).unwrap();
    chain.mint_to_address(first, 300).unwrap();

    let rows = chain.get_recent_transactions_by_address(
        &[first.to_string(), second.to_string(), first.to_string()],
        2,
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, first);
    assert_eq!(rows[0].4, "receive");
    assert_eq!(rows[0].5, 300);
    assert_eq!(rows[1].0, second);
    assert_eq!(rows[1].5, 200);
    assert_eq!(rows[2].0, first);
    assert_eq!(rows[2].5, 100);

    let limited = chain.get_recent_transactions_by_address(&[second.to_string()], 1);
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].0, second);
    assert_eq!(limited[0].5, 200);
}

#[test]
fn find_addresses_with_outputs_scans_history_once_and_ignores_unused() {
    let mut chain = Chain::new_regtest().unwrap();
    let first = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let second = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    let unused = "VGvDMCxJRh6spAZzZKnBZ4RRf1AANBhaHH";
    chain.mint_to_address(first, 100).unwrap();
    chain.mint_to_address(second, 200).unwrap();
    chain.mint_to_address(first, 300).unwrap();

    let found = chain.find_addresses_with_outputs(&[
        first.to_string(),
        first.to_string(),
        second.to_string(),
        unused.to_string(),
        "not-an-address".to_string(),
    ]);
    assert_eq!(found.len(), 2);
    assert!(found.contains(first));
    assert!(found.contains(second));
    assert!(!found.contains(unused));
}

#[test]
fn find_addresses_with_outputs_survives_pruned_bodies_via_index() {
    let mut chain = Chain::new_regtest().unwrap();
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let first = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let other = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
    chain.mint_to_address(other, 100).unwrap();
    chain.mint_to_address(first, 100).unwrap();
    for _ in 0..20 {
        chain.mint_to_address(other, 100).unwrap();
    }
    assert!(
        chain.get_block_at_height(2).is_none(),
        "history block body should be pruned"
    );
    let found = chain.find_addresses_with_outputs(&[first.to_string()]);
    assert_eq!(found.len(), 1);
    assert!(found.contains(first));
}

#[test]
fn find_addresses_with_outputs_tracks_reorg_script_index() {
    let mut chain = Chain::new_regtest().unwrap();
    let genesis_hash = chain.best_hash().unwrap();
    let genesis_modifier = chain.get_header(&genesis_hash).unwrap().stake_modifier;
    let hash_a = [0x11u8; 20];
    let hash_b = [0x22u8; 20];
    let script_a = vtorrent_script::standard::build_p2pkh(&hash_a)
        .unwrap()
        .as_bytes()
        .to_vec();
    let script_b = vtorrent_script::standard::build_p2pkh(&hash_b)
        .unwrap()
        .as_bytes()
        .to_vec();
    let address_a = vtorrent_core::address::Address::from_hash160(&hash_a, 70)
        .unwrap()
        .to_string();
    let address_b = vtorrent_core::address::Address::from_hash160(&hash_b, 70)
        .unwrap()
        .to_string();

    let main_block = make_block_paying(genesis_hash, genesis_modifier, 1, script_a);
    assert!(matches!(
        chain.add_block(main_block).unwrap(),
        BlockAcceptance::MainChain { .. }
    ));
    let found = chain.find_addresses_with_outputs(&[address_a.clone(), address_b.clone()]);
    assert!(found.contains(&address_a));
    assert!(!found.contains(&address_b));

    let fork_block = make_block_paying(genesis_hash, genesis_modifier, 1, script_b.clone());
    let fork_hash = fork_block.hash();
    let _ = chain.add_block(fork_block).unwrap();
    let fork_modifier = chain.get_header(&fork_hash).unwrap().stake_modifier;
    let fork_tip = make_block_paying(fork_hash, fork_modifier, 2, script_b);
    let _ = chain.add_block(fork_tip).unwrap();
    assert_eq!(chain.best_height(), 2);

    let found = chain.find_addresses_with_outputs(&[address_a.clone(), address_b.clone()]);
    assert!(!found.contains(&address_a));
    assert!(found.contains(&address_b));
}

#[test]
fn test_wallet_statement_rows_and_coinstake_reward_resolve_pruned_bodies() {
    let mut chain = Chain::new().unwrap();
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let (hashes, blocks) = build_coinbase_chain(&mut chain, 30);
    let script = blocks.get(&hashes[1]).unwrap().transactions[0].outputs[0]
        .script_pubkey
        .clone();

    let unavailable = chain.get_wallet_statement_rows(&[], std::slice::from_ref(&script));
    assert!(
        unavailable.missing_block_bodies > 0,
        "pruned bodies must be reported when no body source is attached"
    );

    chain.set_body_source(Arc::new(MapBodySource {
        blocks: blocks.clone(),
    }));
    let scan = chain.get_wallet_statement_rows(&[], std::slice::from_ref(&script));
    assert_eq!(scan.missing_block_bodies, 0);
    assert_eq!(scan.rows.len(), 30);
    assert_eq!(scan.rows.first().unwrap().height, 1);
    assert_eq!(scan.rows.last().unwrap().height, 30);
    assert!(scan.rows.windows(2).all(|pair| {
        (pair[0].height, pair[0].txid.as_str()) < (pair[1].height, pair[1].txid.as_str())
    }));

    let parent = &blocks.get(&hashes[5]).unwrap().transactions[0];
    let staked = parent.outputs[0].value;
    let coinstake = Transaction {
        version: 1,
        tx_type: TxType::Coinstake,
        inputs: vec![TxInput {
            prev_txid: parent.txid(),
            prev_vout: 0,
            script_sig: vec![],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: staked + 123,
            script_pubkey: script,
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    assert_eq!(chain.coinstake_reward(&coinstake), Some(123));
}

#[test]
fn test_duplicate_after_prune_is_still_duplicate() {
    let mut chain = Chain::new().unwrap();
    // Cache must exceed max_reorg_depth (100), which pins journals.
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let (hashes, blocks) = build_coinbase_chain(&mut chain, 30);
    let old = hashes[5];
    assert!(chain.get_block(&old).is_none());
    // Re-receiving the pruned block must be reported Duplicate (index-based),
    // not orphan/rejected.
    let again = blocks.get(&old).unwrap().clone();
    assert_eq!(chain.add_block(again).unwrap(), BlockAcceptance::Duplicate);
}

#[test]
fn test_headers_retained_allow_header_accessors_after_prune() {
    let mut chain = Chain::new().unwrap();
    chain.set_max_reorg_depth(4);
    chain.set_block_body_cache(8);
    let (hashes, _blocks) = build_coinbase_chain(&mut chain, 30);
    // Header-based accessors work for pruned heights without a source.
    for h in 0..=30u32 {
        let hash = hashes[h as usize];
        assert_eq!(chain.block_hash_at_height(h), Some(hash));
        assert!(chain.utxo_root_at_height(h).is_some());
        assert!(chain.get_header_at_height(h).is_some());
    }
}

#[test]
fn test_fork_body_cap_bounds_memory() {
    let mut chain = Chain::new().unwrap();
    // Disable main-chain pruning; exercise only the fork cap.
    chain.set_block_body_cache(usize::MAX);
    let genesis = chain.best_hash().unwrap();
    // Build a main-chain block and many competing forks at height 1.
    let mut main = make_block(genesis, 0, 1);
    main.header.nonce = 1;
    chain.add_block(main).unwrap();
    let bound = chain.body_count() + MAX_FORK_BODIES + 1;
    for i in 0..(MAX_FORK_BODIES as u32 + 100) {
        let mut fork = make_block(genesis, 0, 1);
        fork.header.nonce = 1000 + i;
        fork.transactions[0].inputs[0].script_sig = vec![(i % 251) as u8, (i / 251) as u8];
        fork.header.merkle_root = fork.compute_merkle_root();
        chain.add_block(fork).unwrap();
    }
    assert!(
        chain.body_count() <= bound,
        "fork bodies must be bounded: {} > {}",
        chain.body_count(),
        bound
    );
}

#[test]
fn test_reorg_works_after_pruning() {
    let mut chain = Chain::new().unwrap();
    chain.set_max_reorg_depth(10);
    chain.set_block_body_cache(12);
    let (main_hashes, _) = build_coinbase_chain(&mut chain, 30);
    assert!(
        chain.get_block(&main_hashes[5]).is_none(),
        "old body pruned"
    );

    // Longer fork branching from height 25 (rollback depth 5 <= 10).
    let mut prev = main_hashes[25];
    let mut prev_mod = chain.get_header(&prev).unwrap().stake_modifier;
    let mut reorged = false;
    for i in 0..8u32 {
        let h = 26 + i;
        let mut b = make_block(prev, prev_mod, h);
        b.header.nonce = 50_000 + i;
        b.transactions[0].inputs[0].script_sig = vec![200, i as u8];
        b.header.merkle_root = b.compute_merkle_root();
        prev_mod = b.header.stake_modifier;
        prev = b.hash();
        let acc = chain.add_block(b).unwrap();
        if matches!(acc, BlockAcceptance::Reorg { .. }) {
            reorged = true;
        }
    }
    assert!(reorged, "expected a reorg onto the longer fork");
    assert_eq!(chain.best_height(), 33);
    assert_eq!(chain.best_hash(), Some(prev));
}

#[test]
fn test_pq_coinstake_block_is_accepted() {
    use vtorrent_pq::PqKeypair;
    use vtorrent_script::standard::build_p2pqh;

    let key = PqKeypair::from_seed([7u8; 32]);
    let q_address = key.address().encode();
    let script = build_p2pqh(&key.address().hash)
        .unwrap()
        .as_bytes()
        .to_vec();

    let mut chain = Chain::new_regtest().unwrap();
    let genesis_hash = chain.best_hash().unwrap();
    let genesis_timestamp = chain.get_block_at_height(0).unwrap().header.timestamp;
    let min_age = crate::consensus::MIN_STAKE_AGE as u32;
    let timestamp = genesis_timestamp + 60 + min_age;
    let utxo = Utxo {
        txid: [0x42u8; 32],
        vout: 0,
        value: 1000 * crate::consensus::COIN,
        script_pubkey: script.clone(),
        height: 1,
        timestamp: timestamp - min_age - 1,
    };
    chain.utxo_set.insert((utxo.txid, utxo.vout), utxo.clone());
    let total_staked =
        crate::consensus::eligible_stake_value(chain.utxo_set.values(), &chain.params(), timestamp);

    let engine = crate::staking::StakingEngine::with_keys(
        q_address.clone(),
        None,
        Some(PqKeypair::from_seed([7u8; 32])),
        false,
    );
    let mut built = None;
    for candidate_timestamp in timestamp..timestamp + 1_000 {
        let Some(kernel) =
            engine.find_stake_kernel(0, 1, candidate_timestamp, total_staked, [&utxo])
        else {
            continue;
        };
        if let Some((block, _proof)) = engine.build_from_kernel_with_proof(
            genesis_hash,
            0,
            1,
            candidate_timestamp,
            chain.get_utxo_set(),
            vec![],
            kernel,
        ) {
            built = Some(block);
            break;
        }
    }
    let block = built.expect("PQ kernel should hit within 1000 timestamps");
    let coinstake = &block.transactions[0];
    assert_eq!(coinstake.tx_type, TxType::Coinstake);
    assert_eq!(coinstake.version, 2);
    assert_eq!(coinstake.auth.len(), 1);
    assert_eq!(coinstake.outputs[1].script_pubkey, script);

    assert!(matches!(
        chain.add_block(block).unwrap(),
        BlockAcceptance::MainChain { .. }
    ));
    assert_eq!(chain.best_height(), 1);
    let staked = chain.get_utxos_for_staking_address(&q_address);
    assert_eq!(staked.len(), 1);
    assert_eq!(staked[0].script_pubkey, script);
    assert!(staked[0].value > utxo.value);
}

#[test]
fn test_p2pqcs_cold_spend_accepts_cold_branch_and_rejects_hot_branch() {
    use crate::block::AuthWitness;
    use vtorrent_pq::PqKeypair;
    use vtorrent_script::standard::{build_p2pkh, build_p2pqcs};

    let hot = PqKeypair::from_seed([7u8; 32]);
    let cold = PqKeypair::from_seed([8u8; 32]);
    let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0).unwrap();
    let recipient = build_p2pkh(&[0x11u8; 20]).unwrap();

    let build_spend = |branch: &[u8], signer: &PqKeypair| {
        let utxo = Utxo {
            txid: [0x42u8; 32],
            vout: 0,
            value: 10_000_000,
            script_pubkey: script.as_bytes().to_vec(),
            height: 1,
            timestamp: 1_700_000_000,
        };
        let mut tx = Transaction {
            version: 2,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: utxo.txid,
                prev_vout: utxo.vout,
                script_sig: branch.to_vec(),
                sequence: 0xffff_fffe,
            }],
            outputs: vec![TxOutput {
                value: 9_999_000,
                script_pubkey: recipient.as_bytes().to_vec(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: vec![AuthWitness {
                public_key: signer.public_key_bytes(),
                signature: Vec::new(),
            }],
        };
        let sighash = tx.sighash(0, &utxo.script_pubkey);
        tx.auth[0].signature = signer.sign_digest(&sighash);
        (utxo, tx)
    };

    let mut cold_chain = Chain::new_regtest().unwrap();
    let (cold_utxo, cold_tx) = build_spend(&[0x00, 0x00], &cold);
    cold_chain
        .utxo_set
        .insert((cold_utxo.txid, cold_utxo.vout), cold_utxo.clone());
    assert!(cold_chain
        .get_utxos_for_staking_address(&hot.address().encode())
        .iter()
        .any(|utxo| utxo.script_pubkey == cold_utxo.script_pubkey));
    let mut cold_block = make_block(cold_chain.best_hash().unwrap(), 0, 1);
    cold_block.transactions.push(cold_tx);
    cold_block.header.merkle_root = cold_block.compute_merkle_root();
    assert!(matches!(
        cold_chain.add_block(cold_block).unwrap(),
        BlockAcceptance::MainChain { .. }
    ));
    assert!(cold_chain.get_utxos_for_script(recipient.as_bytes()).len() == 1);

    let mut hot_chain = Chain::new_regtest().unwrap();
    let (hot_utxo, hot_tx) = build_spend(&[0x00, 0x51], &hot);
    hot_chain
        .utxo_set
        .insert((hot_utxo.txid, hot_utxo.vout), hot_utxo.clone());
    let mut hot_block = make_block(hot_chain.best_hash().unwrap(), 0, 1);
    hot_block.transactions.push(hot_tx);
    hot_block.header.merkle_root = hot_block.compute_merkle_root();
    let error = hot_chain
        .add_block(hot_block)
        .expect_err("a non-coinstake P2PQCS spend must not use the hot branch");
    assert!(
        error.to_string().contains("cold spending key"),
        "unexpected error: {error}"
    );
}

#[cfg(test)]
mod state_rent_tests {
    use super::*;

    fn rent_chain(lifetime: u32) -> Chain {
        let mut chain = Chain::new_regtest().unwrap();
        chain.params.state_rent_expiry_blocks = lifetime;
        chain
    }

    fn utxo_at(height: u32) -> Utxo {
        Utxo {
            txid: [7u8; 32],
            vout: 0,
            value: crate::consensus::COIN,
            script_pubkey: vec![0x51],
            height,
            timestamp: 1_700_000_000,
        }
    }

    #[test]
    fn expiry_is_disabled_when_the_parameter_is_zero() {
        let chain = Chain::new_regtest().unwrap();
        assert_eq!(chain.params.state_rent_expiry_blocks, 0);
        assert_eq!(chain.utxo_expiry_height(&utxo_at(10)), None);
    }

    #[test]
    fn expiry_is_creation_height_plus_the_lifetime() {
        let chain = rent_chain(1_000);
        assert_eq!(chain.utxo_expiry_height(&utxo_at(10)), Some(1_010));
        assert_eq!(chain.utxo_expiry_height(&utxo_at(0)), Some(1_000));
    }
}
