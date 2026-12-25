/// PoS Staking Engine for vTorrent 2.0
///
/// Implements Proof-of-Stake block production:
/// - Selects eligible UTXOs (age >= MIN_STAKE_AGE, amount >= MIN_STAKE_AMOUNT)
/// - Computes the stake kernel hash (simplified: SHA256d of utxo_txid + timestamp)
/// - Builds a coinstake transaction with the stake reward
/// - Assembles a complete PoS block ready to be added to the chain
///
/// The stake kernel check is a simplified version of the PPCoin protocol.
/// A full implementation would use the stake modifier from the chain.
use crate::{
    block::{
        compute_merkle_root_from_txids, hash_utxo as hash_node_utxo, AuthWitness, Block,
        BlockHeader, Transaction, TxInput, TxOutput, TxType,
    },
    chain::Utxo,
    consensus::{
        add_p2sh_sigops, check_stake_kernel_v2, compute_pos_reward_with, compute_stake_modifier,
        stake_kernel_hash, MAX_BLOCK_SIGOPS, MAX_BLOCK_SIZE, MAX_STAKE_AGE, MIN_STAKE_AGE,
        REGTEST_FAST_MAX_STAKE_AGE, REGTEST_FAST_MIN_STAKE_AGE,
    },
};
use secp256k1::{All, Secp256k1};
use std::{collections::BTreeMap, sync::LazyLock};
use vtorrent_pq::{PqAddress, PqKeypair};
use vtorrent_script::{classify_script, Script, ScriptType};
use vtorrent_spv::merkle::{MerkleScratch, MerkleTree as ProofMerkleTree};
use vtorrent_spv::stake::{
    SpvUtxo, StakeProof, Transaction as SpvTransaction, TxInput as SpvTxInput,
    TxOutput as SpvTxOutput, TxType as SpvTxType, UtxoInclusionProof,
};

/// Runtime staking control command sent from RPC/tauri to the node.
#[derive(Clone)]
pub enum StakingCommand {
    /// Start staking with the given address and optional signing keys.
    Start {
        address: String,
        wif: Option<zeroize::Zeroizing<String>>,
        /// ML-DSA key for a `Q…` P2PQH staking address.
        pq_key: Option<PqKeypair>,
    },
    /// Stop staking.
    Stop,
}

/// The staking engine.
/// Reusable buffers for the per-block UTXO commitment
/// (`docs/utxo-commitment-scratch-design.md`).
#[derive(Default)]
struct CommitScratch {
    pre_leaves: Vec<[u8; 32]>,
    post_leaves: Vec<[u8; 32]>,
    removed: std::collections::HashSet<([u8; 32], u32)>,
    added: BTreeMap<([u8; 32], u32), Utxo>,
    tree: MerkleScratch,
}

/// Maturity classification for a staking UTXO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtxoMaturity {
    /// Below the consensus minimum stake amount; never stakeable regardless
    /// of age.
    BelowMinimum,
    Immature,
    Eligible,
    Expired,
}

/// Classify a coin age against the consensus maturity window.
pub fn classify_utxo_age(age_seconds: u64, min_stake_age: u64, max_stake_age: u64) -> UtxoMaturity {
    if age_seconds < min_stake_age {
        UtxoMaturity::Immature
    } else if age_seconds > max_stake_age {
        UtxoMaturity::Expired
    } else {
        UtxoMaturity::Eligible
    }
}

/// Classify a staking output by amount and age.
///
/// The amount is checked first: an output below `MIN_STAKE_AMOUNT` can never
/// produce a stake kernel, so reporting it as eligible would overstate the
/// stake weight and the expected reward.
pub fn classify_utxo_for_staking(
    value: u64,
    age_seconds: u64,
    min_stake_amount: u64,
    min_stake_age: u64,
    max_stake_age: u64,
) -> UtxoMaturity {
    if value < min_stake_amount {
        UtxoMaturity::BelowMinimum
    } else {
        classify_utxo_age(age_seconds, min_stake_age, max_stake_age)
    }
}

/// Read-only maturity snapshot for the staking readiness UI.
#[derive(Debug, Clone, Default)]
pub struct StakingSnapshot {
    pub total_utxos: usize,
    pub total_satoshis: u64,
    pub eligible_utxos: usize,
    pub eligible_satoshis: u64,
    pub below_minimum_utxos: usize,
    pub below_minimum_satoshis: u64,
    pub immature_utxos: usize,
    pub immature_satoshis: u64,
    pub expired_utxos: usize,
    pub expired_satoshis: u64,
    pub next_maturity_at: Option<u32>,
    pub min_stake_amount: u64,
    pub min_stake_age: u64,
    pub max_stake_age: u64,
}

/// Summarize a staking address's UTXOs by maturity.
pub fn staking_snapshot(chain: &crate::chain::Chain, address: &str, now: u32) -> StakingSnapshot {
    let params = chain.params();
    let utxos = chain.get_utxos_for_staking_address(address);
    staking_snapshot_from_utxos(&params, &utxos, now)
}

/// Summarize already-fetched staking UTXOs by maturity.
pub fn staking_snapshot_from_utxos(
    params: &crate::consensus::ConsensusParams,
    utxos: &[crate::chain::Utxo],
    now: u32,
) -> StakingSnapshot {
    let mut snapshot = StakingSnapshot {
        min_stake_amount: params.min_stake_amount,
        min_stake_age: params.min_stake_age,
        max_stake_age: params.max_stake_age,
        ..StakingSnapshot::default()
    };
    for utxo in utxos {
        snapshot.total_utxos += 1;
        snapshot.total_satoshis = snapshot.total_satoshis.saturating_add(utxo.value);
        let age = now.saturating_sub(utxo.timestamp) as u64;
        match classify_utxo_for_staking(
            utxo.value,
            age,
            params.min_stake_amount,
            params.min_stake_age,
            params.max_stake_age,
        ) {
            UtxoMaturity::BelowMinimum => {
                snapshot.below_minimum_utxos += 1;
                snapshot.below_minimum_satoshis =
                    snapshot.below_minimum_satoshis.saturating_add(utxo.value);
            }
            UtxoMaturity::Eligible => {
                snapshot.eligible_utxos += 1;
                snapshot.eligible_satoshis = snapshot.eligible_satoshis.saturating_add(utxo.value);
            }
            UtxoMaturity::Immature => {
                snapshot.immature_utxos += 1;
                snapshot.immature_satoshis = snapshot.immature_satoshis.saturating_add(utxo.value);
                let mature_at = utxo
                    .timestamp
                    .saturating_add(params.min_stake_age.min(u32::MAX as u64) as u32);
                snapshot.next_maturity_at = Some(
                    snapshot
                        .next_maturity_at
                        .map_or(mature_at, |current| current.min(mature_at)),
                );
            }
            UtxoMaturity::Expired => {
                snapshot.expired_utxos += 1;
                snapshot.expired_satoshis = snapshot.expired_satoshis.saturating_add(utxo.value);
            }
        }
    }
    snapshot
}

pub struct StakingEngine {
    /// The address whose UTXOs are used for staking.
    pub address: String,
    /// The WIF-encoded private key used to sign the coinstake input.
    pub wif: Option<zeroize::Zeroizing<String>>,
    /// The ML-DSA key used to sign a P2PQH coinstake input.
    pq_key: Option<PqKeypair>,
    /// Minimum coin age in seconds for UTXO eligibility.
    pub min_stake_age: u64,
    /// Maximum coin age in seconds for UTXO eligibility.
    pub max_stake_age: u64,
    /// When true, a height-1 UTXO is exempt from `min_stake_age`. Set by the
    /// node when the tip is the height-1 bootstrap claim block, so its
    /// brand-new UTXO can be staked at height 2 (T3). The validator applies the
    /// same exemption.
    pub bootstrap_exempt: bool,
    params: crate::consensus::ConsensusParams,
    /// Reused UTXO-commitment buffers. `Mutex` (not `RefCell`) keeps
    /// `StakingEngine: Send + Sync`; locked once per stake build, not per tick.
    commit_scratch: std::sync::Mutex<CommitScratch>,
}

/// Fill `out` with the UTXO commitment leaves *after* applying `transactions`
/// to `utxos`.
///
/// `utxo_leaves` must be the pre-apply leaf hashes aligned with `utxos`
/// (same order/length); unchanged entries reuse them instead of re-hashing the
/// whole set. `out`, `removed` and `added` are caller-owned scratch so the
/// stake path allocates nothing per block
/// (`docs/utxo-commitment-scratch-design.md`).
#[allow(clippy::too_many_arguments)]
fn build_post_apply_leaves(
    utxos: &BTreeMap<([u8; 32], u32), Utxo>,
    utxo_leaves: &[[u8; 32]],
    transactions: &[Transaction],
    height: u32,
    timestamp: u32,
    out: &mut Vec<[u8; 32]>,
    removed: &mut std::collections::HashSet<([u8; 32], u32)>,
    added: &mut BTreeMap<([u8; 32], u32), Utxo>,
) {
    removed.clear();
    added.clear();

    for tx in transactions {
        for input in &tx.inputs {
            let key = (input.prev_txid, input.prev_vout);
            if added.remove(&key).is_none() {
                removed.insert(key);
            }
        }
        let txid = tx.txid();
        for (vout, output) in tx.outputs.iter().enumerate() {
            // Match the chain's UTXO-set predicate exactly (R1): an excluded
            // output must not appear in the producer's post-apply root either.
            if !crate::block::is_utxo_eligible(output, tx, height) {
                continue;
            }
            let key = (txid, vout as u32);
            added.insert(
                key,
                Utxo {
                    txid,
                    vout: vout as u32,
                    value: output.value,
                    script_pubkey: output.script_pubkey.clone(),
                    height,
                    timestamp,
                },
            );
        }
    }

    out.clear();
    out.reserve(
        utxos
            .len()
            .saturating_sub(removed.len())
            .saturating_add(added.len()),
    );
    let mut added_iter = added.iter().peekable();
    for ((key, _utxo), leaf) in utxos.iter().zip(utxo_leaves.iter()) {
        while let Some((added_key, added_utxo)) = added_iter.peek() {
            if *added_key >= key {
                break;
            }
            out.push(hash_node_utxo(added_utxo));
            added_iter.next();
        }
        if let Some((added_key, added_utxo)) = added_iter.peek() {
            if *added_key == key {
                out.push(hash_node_utxo(added_utxo));
                added_iter.next();
                continue;
            }
        }
        if !removed.contains(key) {
            out.push(*leaf);
        }
    }
    for (_, utxo) in added_iter {
        out.push(hash_node_utxo(utxo));
    }
}

impl StakingEngine {
    /// Create a new staking engine for the given address.
    pub fn new(address: String) -> Self {
        Self {
            address,
            wif: None,
            pq_key: None,
            min_stake_age: MIN_STAKE_AGE,
            max_stake_age: MAX_STAKE_AGE,
            bootstrap_exempt: false,
            params: crate::consensus::ConsensusParams::default(),
            commit_scratch: std::sync::Mutex::new(CommitScratch::default()),
        }
    }

    /// Create a new staking engine with a signing key.
    pub fn with_wif(address: String, wif: impl Into<zeroize::Zeroizing<String>>) -> Self {
        Self {
            address,
            wif: Some(wif.into()),
            pq_key: None,
            min_stake_age: MIN_STAKE_AGE,
            max_stake_age: MAX_STAKE_AGE,
            bootstrap_exempt: false,
            params: crate::consensus::ConsensusParams::default(),
            commit_scratch: std::sync::Mutex::new(CommitScratch::default()),
        }
    }

    /// Create a fast staking engine for regtest soak testing.
    ///
    /// Lowers min stake age to 60s so blocks are produced rapidly with few UTXOs.
    pub fn new_fast(address: String) -> Self {
        Self {
            address,
            wif: None,
            pq_key: None,
            min_stake_age: REGTEST_FAST_MIN_STAKE_AGE,
            max_stake_age: REGTEST_FAST_MAX_STAKE_AGE,
            bootstrap_exempt: false,
            params: crate::consensus::ConsensusParams::default(),
            commit_scratch: std::sync::Mutex::new(CommitScratch::default()),
        }
    }

    /// Create a fast staking engine with a signing key for regtest.
    pub fn with_wif_fast(address: String, wif: impl Into<zeroize::Zeroizing<String>>) -> Self {
        Self {
            address,
            wif: Some(wif.into()),
            pq_key: None,
            min_stake_age: REGTEST_FAST_MIN_STAKE_AGE,
            max_stake_age: REGTEST_FAST_MAX_STAKE_AGE,
            bootstrap_exempt: false,
            params: crate::consensus::ConsensusParams::default(),
            commit_scratch: std::sync::Mutex::new(CommitScratch::default()),
        }
    }

    /// Create a staking engine with any combination of signing keys.
    ///
    /// `address` may be a V… P2PKH/P2CS staking address (use `wif`) or a Q…
    /// P2PQH address (use `pq_key`). Both keys may be supplied when the same
    /// engine is asked to work across both script types.
    pub fn with_keys(
        address: String,
        wif: Option<zeroize::Zeroizing<String>>,
        pq_key: Option<PqKeypair>,
        fast: bool,
    ) -> Self {
        let mut engine = if fast {
            Self::new_fast(address)
        } else {
            Self::new(address)
        };
        engine.wif = wif;
        engine.pq_key = pq_key;
        engine
    }

    /// Try to build a valid PoS block from available UTXOs.
    ///
    /// Returns `Some(block)` if a valid stake kernel was found, `None` otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn build_stake_block(
        &self,
        prev_hash: [u8; 32],
        prev_stake_modifier: u64,
        height: u32,
        timestamp: u32,
        total_staked: u64,
        utxos: Vec<Utxo>,
        pending_txs: Vec<Transaction>,
    ) -> Option<Block> {
        self.build_stake_block_with_proof(
            prev_hash,
            prev_stake_modifier,
            height,
            timestamp,
            total_staked,
            utxos,
            pending_txs,
        )
        .map(|(block, _)| block)
    }

    /// Try to build a valid PoS block and emit a self-contained [`StakeProof`].
    ///
    /// The proof commits to the staked UTXO's inclusion in the pre-block UTXO
    /// set (`prev_header.utxo_root`) and the coinstake's inclusion in the block
    /// (`header.merkle_root`), letting SPV light clients verify PoS blocks
    /// without a full UTXO set.
    ///
    /// Returns `Some((block, proof))` if a valid stake kernel was found.
    #[allow(clippy::too_many_arguments)]
    pub fn build_stake_block_with_proof(
        &self,
        prev_hash: [u8; 32],
        prev_stake_modifier: u64,
        height: u32,
        timestamp: u32,
        total_staked: u64,
        utxos: Vec<Utxo>,
        pending_txs: Vec<Transaction>,
    ) -> Option<(Block, StakeProof)> {
        let kernel = self.find_stake_kernel(
            prev_stake_modifier,
            height,
            timestamp,
            total_staked,
            utxos.iter(),
        )?;
        let ordered_utxos = utxos
            .into_iter()
            .map(|utxo| ((utxo.txid, utxo.vout), utxo))
            .collect();
        self.build_from_kernel_with_proof(
            prev_hash,
            prev_stake_modifier,
            height,
            timestamp,
            &ordered_utxos,
            pending_txs,
            kernel,
        )
    }

    pub(crate) fn find_stake_kernel<'a>(
        &self,
        prev_stake_modifier: u64,
        height: u32,
        timestamp: u32,
        total_staked: u64,
        utxos: impl IntoIterator<Item = &'a Utxo>,
    ) -> Option<(Utxo, Transaction)> {
        let staking_script = self.address_to_script(&self.address)?;
        let mut any_eligible = false;
        let kernel = utxos.into_iter().find_map(|candidate| {
            // A candidate is ours if it pays our staking script (P2PKH or
            // P2PQH), is a P2CS (cold-staking) output, or is a P2PQCS output
            // whose hot staking key is ours. A P2PQH input additionally needs
            // an ML-DSA key; without one the coinstake would have no valid
            // auth witness.
            let is_ours = (candidate.script_pubkey == staking_script
                && (!is_p2pqh_script(candidate) || self.pq_key.is_some()))
                || is_p2cs_script(candidate)
                || p2pqcs_parts(candidate).is_some_and(|(staking_hash, _, _)| {
                    self.pq_key
                        .as_ref()
                        .is_some_and(|key| key.address().hash == staking_hash)
                });
            if is_ours && self.is_eligible(candidate, timestamp) && is_spendable(candidate) {
                any_eligible = true;
                self.try_stake_kernel(
                    prev_stake_modifier,
                    candidate,
                    timestamp,
                    height,
                    total_staked,
                )
                .map(|coinstake| (candidate.clone(), coinstake))
            } else {
                None
            }
        });
        if !any_eligible {
            tracing::trace!("No eligible UTXOs for staking at height {}", height);
        }
        kernel
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_from_kernel_with_proof(
        &self,
        prev_hash: [u8; 32],
        prev_stake_modifier: u64,
        height: u32,
        timestamp: u32,
        ordered_utxos: &BTreeMap<([u8; 32], u32), Utxo>,
        pending_txs: Vec<Transaction>,
        kernel: (Utxo, Transaction),
    ) -> Option<(Block, StakeProof)> {
        let (utxo, coinstake) = kernel;
        let staked_key = (utxo.txid, utxo.vout);
        if ordered_utxos.get(&staked_key) != Some(&utxo) {
            return None;
        }

        // Per-block UTXO commitment, reusing buffers so a stake build does not
        // churn the allocator (docs/utxo-commitment-scratch-design.md).
        let mut scratch = self
            .commit_scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let CommitScratch {
            pre_leaves,
            post_leaves,
            removed,
            added,
            tree,
        } = &mut *scratch;

        // Pre-apply tree over the current UTXO set (also the inclusion proof).
        pre_leaves.clear();
        pre_leaves.reserve(ordered_utxos.len());
        let mut leaf_index = None;
        for (index, (key, current)) in ordered_utxos.iter().enumerate() {
            if *key == staked_key {
                leaf_index = Some(index);
            }
            pre_leaves.push(hash_node_utxo(current));
        }
        tree.build(pre_leaves);
        let leaf_index = leaf_index?;
        let utxo_proof_mp = tree.proof(leaf_index)?;
        let pre_root = tree.root();

        let stake_outpoint = staked_key;
        let mut seen: std::collections::HashSet<([u8; 32], u32)> = std::collections::HashSet::new();
        seen.insert(stake_outpoint);
        let non_conflicting: Vec<Transaction> = pending_txs
            .into_iter()
            .filter(|tx| {
                let conflict = tx
                    .inputs
                    .iter()
                    .any(|i| !seen.insert((i.prev_txid, i.prev_vout)));
                if conflict {
                    tracing::debug!(
                        "Excluding mempool tx {} from block template: input conflicts with coinstake or earlier tx",
                        hex::encode(tx.txid())
                    );
                }
                !conflict
            })
            .collect();
        let mut block = self.assemble_block(
            prev_hash,
            prev_stake_modifier,
            timestamp,
            coinstake.clone(),
            ordered_utxos,
            non_conflicting,
        );
        // Post-apply root into the same reused tree (proof already extracted).
        build_post_apply_leaves(
            ordered_utxos,
            pre_leaves,
            &block.transactions,
            height,
            timestamp,
            post_leaves,
            removed,
            added,
        );
        block.header.utxo_root = tree.build(post_leaves);

        let utxo_proof = UtxoInclusionProof {
            leaf_index,
            siblings: utxo_proof_mp.siblings,
            root: pre_root,
        };

        let txids: Vec<[u8; 32]> = block.transactions.iter().map(|tx| tx.txid()).collect();
        let tx_tree = ProofMerkleTree::build(&txids);
        let tx_merkle_proof = tx_tree.proof(0)?;

        let proof = StakeProof {
            coinstake: spv_transaction_mirror(&coinstake),
            tx_merkle_proof,
            utxo: SpvUtxo {
                txid: utxo.txid,
                vout: utxo.vout,
                value: utxo.value,
                script_pubkey: utxo.script_pubkey.clone(),
                height: utxo.height,
                timestamp: utxo.timestamp,
            },
            utxo_proof,
            prev_stake_modifier,
        };

        let block_hash = block.hash();
        if crate::consensus::check_block_size(&block).is_err()
            || crate::consensus::check_block_sigops(&block, |txid, vout| {
                ordered_utxos
                    .get(&(*txid, vout))
                    .map(|utxo| utxo.script_pubkey.clone())
            })
            .is_err()
        {
            return None;
        }
        tracing::debug!(
            height = %height,
            stake_utxo = %format!("{}:{}", hex::encode(utxo.txid), utxo.vout),
            stake_value = %utxo.value,
            timestamp = %timestamp,
            block_hash = %hex::encode(block_hash),
            tx_count = %block.transactions.len(),
            "Built valid staking candidate"
        );
        Some((block, proof))
    }

    /// Update production rules from the chain's next-block consensus state.
    pub fn set_consensus_params(&mut self, params: crate::consensus::ConsensusParams) {
        self.min_stake_age = params.min_stake_age;
        self.max_stake_age = params.max_stake_age;
        self.params = params;
    }

    /// Check if a UTXO is eligible for staking.
    fn is_eligible(&self, utxo: &Utxo, current_timestamp: u32) -> bool {
        // Must meet minimum amount
        if utxo.value < self.params.min_stake_amount {
            return false;
        }

        // Must have minimum coin age. The height-1 bootstrap UTXO is exempt
        // for the single block that follows it (T3); the validator applies the
        // same exemption in `chain_reorg.rs`.
        let coin_age_seconds = current_timestamp.saturating_sub(utxo.timestamp);
        let min_age_ok = (self.bootstrap_exempt && utxo.height == 1)
            || (coin_age_seconds as u64) >= self.min_stake_age;
        if !min_age_ok {
            return false;
        }

        // Must not exceed maximum coin age (prevents very old coins from
        // dominating the staking weight indefinitely).
        if (coin_age_seconds as u64) > self.max_stake_age {
            return false;
        }

        true
    }

    /// Try to find a valid stake kernel for a UTXO.
    ///
    /// The stake kernel hash must be below the target (proportional to stake
    /// amount), using the tip's stake modifier.
    fn try_stake_kernel(
        &self,
        stake_modifier: u64,
        utxo: &Utxo,
        timestamp: u32,
        height: u32,
        total_staked: u64,
    ) -> Option<Transaction> {
        // The kernel check is shared with the chain's block validation so a
        // block that passes validation provably met the difficulty requirement.
        if !check_stake_kernel_v2(stake_modifier, utxo, timestamp, total_staked) {
            let kernel_hash = stake_kernel_hash(stake_modifier, utxo, timestamp);
            let kv = u32::from_le_bytes([
                kernel_hash[0],
                kernel_hash[1],
                kernel_hash[2],
                kernel_hash[3],
            ]);
            tracing::trace!(
                "Kernel miss: value={} total_staked={} kernel_val={} modifier={}",
                utxo.value,
                total_staked,
                kv,
                stake_modifier
            );
            return None;
        }

        // Compute coin age and stake reward
        let coin_age_seconds = timestamp.saturating_sub(utxo.timestamp);
        let reward = compute_pos_reward_with(&self.params, utxo.value, coin_age_seconds as u64);

        // Build coinstake transaction
        // Input: the staked UTXO
        let stake_input = TxInput {
            prev_txid: utxo.txid,
            prev_vout: utxo.vout,
            script_sig: Vec::new(), // filled in below after signing
            sequence: u32::MAX,
        };

        // Output 0: empty marker (PPCoin protocol: first output of coinstake is empty)
        let marker_output = TxOutput {
            value: 0,
            script_pubkey: Vec::new(),
        };

        // Output 1: stake return + reward. For a P2CS (cold-staking) input the
        // stake MUST re-lock to the same P2CS script (the R1 rule); otherwise
        // pay the engine's own P2PKH address.
        let is_p2cs = is_p2cs_script(utxo);
        let is_p2pqh = is_p2pqh_script(utxo);
        let is_p2pqcs = p2pqcs_parts(utxo).is_some();
        let stake_script = if is_p2cs || is_p2pqh || is_p2pqcs {
            utxo.script_pubkey.clone()
        } else {
            self.address_to_script(&self.address)?
        };
        let stake_output = TxOutput {
            value: utxo.value.saturating_add(reward),
            script_pubkey: stake_script,
        };

        let mut coinstake = Transaction {
            version: 1,
            tx_type: TxType::Coinstake,
            inputs: vec![stake_input],
            outputs: vec![marker_output, stake_output],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };

        // Sign the coinstake input over the same sighash the chain verifies.
        // Without a valid signature the block would be rejected by the chain's
        // script verification.
        if is_p2pqh {
            let key = self.pq_key.as_ref()?;
            coinstake.version = 2;
            coinstake.auth.push(AuthWitness {
                public_key: key.public_key_bytes(),
                signature: Vec::new(),
            });
            let mut script_sig = Script::new();
            script_sig.push_int(0);
            coinstake.inputs[0].script_sig = script_sig.as_bytes().to_vec();
            let sighash = coinstake.sighash(0, &utxo.script_pubkey);
            coinstake.auth[0].signature = key.sign_digest(&sighash);
        } else if is_p2pqcs {
            let key = self.pq_key.as_ref()?;
            coinstake.version = 2;
            coinstake.auth.push(AuthWitness {
                public_key: key.public_key_bytes(),
                signature: Vec::new(),
            });
            let mut script_sig = Script::new();
            script_sig.push_int(0);
            script_sig.push_opcode(0x51); // OP_TRUE: hot staking branch
            coinstake.inputs[0].script_sig = script_sig.as_bytes().to_vec();
            let sighash = coinstake.sighash(0, &utxo.script_pubkey);
            coinstake.auth[0].signature = key.sign_digest(&sighash);
        } else if let Some(wif) = &self.wif {
            let script_sig = self.sign_coinstake_input(&coinstake, utxo, wif)?;
            coinstake.inputs[0].script_sig = script_sig;
        } else {
            tracing::warn!(
                "Staking engine has no signing key; coinstake would be rejected by the chain"
            );
        }

        Some(coinstake)
    }

    /// Sign the coinstake input with the staking key over the P2PKH sighash.
    fn sign_coinstake_input(
        &self,
        coinstake: &Transaction,
        utxo: &Utxo,
        wif: &str,
    ) -> Option<Vec<u8>> {
        use secp256k1::{Message, PublicKey, SecretKey};

        let key = vtorrent_core::keys::PrivateKey::from_wif(wif).ok()?;
        let secret_key = SecretKey::from_slice(key.as_bytes()).ok()?;
        let secp = &*SECP_CTX;
        let pubkey = PublicKey::from_secret_key(secp, &secret_key);

        // The subscript is the previous output's scriptPubKey.
        let sighash = coinstake.sighash(0, &utxo.script_pubkey);
        let message = Message::from_digest(sighash);
        let sig = secp.sign_ecdsa(&message, &secret_key);
        let mut der = sig.serialize_der().to_vec();
        der.push(0x01); // SIGHASH_ALL

        let pubkey_bytes = pubkey.serialize();
        if der.len() > 255 || pubkey_bytes.len() > 255 {
            return None;
        }

        // Cold staking: a P2CS input is signed by the staking key on the OP_IF
        // branch. The scriptSig pushes OP_TRUE (select the staking branch),
        // then `<sig> <staking_pubkey>`. The chain's coinstake rule forces the
        // stake to re-lock to the same P2CS script, so the hot key cannot
        // redirect funds. See docs/cold-staking-p2cs-design.md.
        let is_p2cs = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
            .ok()
            .map(|s| {
                matches!(
                    vtorrent_script::classify_script(&s),
                    vtorrent_script::ScriptType::P2CS { .. }
                )
            })
            .unwrap_or(false);
        if is_p2cs {
            // `<sig> <staking_pubkey> OP_TRUE` — the selector is pushed LAST so
            // OP_IF pops it.
            let mut script = Vec::with_capacity(1 + der.len() + 1 + pubkey_bytes.len() + 1);
            script.push(der.len() as u8);
            script.extend_from_slice(&der);
            script.push(pubkey_bytes.len() as u8);
            script.extend_from_slice(&pubkey_bytes);
            script.push(0x51); // OP_TRUE → take the OP_IF (staking) branch
            return Some(script);
        }

        // Build P2PKH scriptSig: <sig> <pubkey>
        let mut script = Vec::with_capacity(1 + der.len() + 1 + pubkey_bytes.len());
        script.push(der.len() as u8);
        script.extend_from_slice(&der);
        script.push(pubkey_bytes.len() as u8);
        script.extend_from_slice(&pubkey_bytes);
        Some(script)
    }

    /// Assemble a complete PoS block.
    fn assemble_block(
        &self,
        prev_hash: [u8; 32],
        prev_stake_modifier: u64,
        timestamp: u32,
        coinstake: Transaction,
        ordered_utxos: &BTreeMap<([u8; 32], u32), Utxo>,
        pending_txs: Vec<Transaction>,
    ) -> Block {
        // PoS blocks have nonce = 0 (identified by BlockHeader::is_pos())
        let mut transactions = vec![coinstake];
        let prefix = transactions[0].clone();
        let selected = self.select_pending_transactions(&prefix, pending_txs, ordered_utxos);
        transactions.extend(selected);

        let merkle_root = {
            let mut txids: Vec<[u8; 32]> = transactions.iter().map(|tx| tx.txid()).collect();
            compute_merkle_root_from_txids(&mut txids)
        };

        let header = BlockHeader {
            version: 2,
            prev_block_hash: prev_hash,
            merkle_root,
            utxo_root: [0u8; 32],
            timestamp,
            // The chain uses a fixed, non-retargeting difficulty, and
            // validation requires `bits == prev_bits` (consensus.rs). Reference
            // the genesis constant explicitly rather than a bare literal so the
            // two cannot drift.
            bits: crate::genesis::GENESIS_BITS,
            nonce: 0,
            stake_modifier: compute_stake_modifier(prev_stake_modifier, &prev_hash),
        };

        Block {
            header,
            transactions,
        }
    }

    /// Select pending transactions that fit both the block byte and sigop
    /// budgets. Uses the same sigop accounting as validation, including P2SH
    /// redeem-script sigops resolved from the UTXO set.
    fn select_pending_transactions(
        &self,
        prefix: &Transaction,
        pending: Vec<Transaction>,
        utxos: &BTreeMap<([u8; 32], u32), Utxo>,
    ) -> Vec<Transaction> {
        let mut size = prefix.serialized_size() + crate::block::BLOCK_FRAMING_BYTES;
        let mut sigops = prefix.legacy_sigop_count();
        if size > MAX_BLOCK_SIZE || sigops > MAX_BLOCK_SIGOPS {
            return Vec::new();
        }
        let mut kept = Vec::new();
        for tx in pending {
            let tx_size = tx.serialized_size();
            if tx_size > MAX_BLOCK_SIZE.saturating_sub(size) {
                continue;
            }
            let mut candidate_sigops = sigops.saturating_add(tx.legacy_sigop_count());
            if candidate_sigops > MAX_BLOCK_SIGOPS {
                continue;
            }
            let mut fits = true;
            for input in &tx.inputs {
                let Some(utxo) = utxos.get(&(input.prev_txid, input.prev_vout)) else {
                    continue;
                };
                if add_p2sh_sigops(
                    &mut candidate_sigops,
                    &utxo.script_pubkey,
                    &input.script_sig,
                )
                .is_err()
                {
                    fits = false;
                    break;
                }
            }
            if !fits {
                continue;
            }
            size += tx_size;
            sigops = candidate_sigops;
            kept.push(tx);
        }
        kept
    }

    /// Convert a vTorrent address to its staking scriptPubKey.
    ///
    /// P2PKH addresses become the 25-byte OP_CHECKSIG script; `Q…` addresses
    /// become the 22-byte P2PQH script checked by `OP_CHECKSIG_PQ`.
    /// Returns `None` if the address is invalid (avoids silent fund burn).
    fn address_to_script(&self, address: &str) -> Option<Vec<u8>> {
        if let Ok(pq) = PqAddress::parse(address) {
            return vtorrent_script::build_p2pqh(&pq.hash)
                .ok()
                .map(|script| script.as_bytes().to_vec());
        }
        let addr = vtorrent_core::address::validate_p2pkh(address).ok()?;
        Some(vtorrent_core::address::p2pkh_script_pubkey(&addr.hash))
    }
}

/// Shared signing context — `Secp256k1::new()` re-seeds the global RNG on
/// every construction, so the coinstake hot path reuses a single instance.
static SECP_CTX: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

/// A UTXO is a staking candidate only if its script can actually be spent.
///
/// Unspendable outputs (genesis OP_RETURN legacy-distribution leaves) hold
/// enormous value and would dominate the kernel race, but a coinstake
/// spending one is rejected by script verification.
/// Whether a UTXO's script is a P2CS (cold-staking) output.
fn is_p2cs_script(utxo: &Utxo) -> bool {
    vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
        .ok()
        .map(|s| {
            matches!(
                vtorrent_script::classify_script(&s),
                vtorrent_script::ScriptType::P2CS { .. }
            )
        })
        .unwrap_or(false)
}

/// Whether a UTXO's script is a P2PQH (ML-DSA) output.
fn is_p2pqh_script(utxo: &Utxo) -> bool {
    utxo.script_pubkey.len() == 22
        && utxo.script_pubkey[0] == 0x14
        && utxo.script_pubkey[21] == 0xb3
}

/// The staking/spending hashes and locktime of a P2PQCS output.
fn p2pqcs_parts(utxo: &Utxo) -> Option<([u8; 20], [u8; 20], u32)> {
    let script = Script::from_bytes(utxo.script_pubkey.clone()).ok()?;
    match classify_script(&script) {
        ScriptType::P2PQCS {
            staking_hash,
            spending_hash,
            locktime,
        } => Some((staking_hash, spending_hash, locktime)),
        _ => None,
    }
}

fn is_spendable(utxo: &Utxo) -> bool {
    match Script::from_bytes(utxo.script_pubkey.clone()) {
        Ok(script) => classify_script(&script) != ScriptType::OpReturn,
        Err(_) => false,
    }
}

/// Mirror a node `Transaction` into the bit-identical SPV `Transaction`.
pub(crate) fn spv_transaction_mirror(tx: &Transaction) -> SpvTransaction {
    SpvTransaction {
        version: tx.version,
        tx_type: match tx.tx_type {
            TxType::Standard => SpvTxType::Standard,
            TxType::Coinbase => SpvTxType::Coinbase,
            TxType::Coinstake => SpvTxType::Coinstake,
            TxType::LegacyClaim => SpvTxType::LegacyClaim,
            TxType::AtomicSwap => SpvTxType::AtomicSwap,
            TxType::TorrentIncentive => SpvTxType::TorrentIncentive,
        },
        inputs: tx
            .inputs
            .iter()
            .map(|i| SpvTxInput {
                prev_txid: i.prev_txid,
                prev_vout: i.prev_vout,
                script_sig: i.script_sig.clone(),
                sequence: i.sequence,
            })
            .collect(),
        outputs: tx
            .outputs
            .iter()
            .map(|o| SpvTxOutput {
                value: o.value,
                script_pubkey: o.script_pubkey.clone(),
            })
            .collect(),
        lock_time: tx.lock_time,
        claim_address: tx.claim_address.clone(),
        claim_signature: tx.claim_signature.clone(),
        auth: tx.auth.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::MIN_STAKE_AMOUNT;
    use crate::{chain::Utxo, consensus::COIN};

    fn make_utxo(value: u64, age_seconds: u32) -> Utxo {
        let now = 1_700_000_000u32;
        Utxo {
            txid: [1u8; 32],
            vout: 0,
            value,
            script_pubkey: vec![0x76, 0xa9, 0x14],
            height: 100,
            timestamp: now - age_seconds,
        }
    }

    #[test]
    fn test_eligible_utxo() {
        let engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        assert!(engine.is_eligible(&utxo, 1_700_000_000));
    }

    #[test]
    fn test_ineligible_utxo_too_young() {
        let engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE / 2) as u32);
        assert!(!engine.is_eligible(&utxo, 1_700_000_000));
    }

    #[test]
    fn test_ineligible_utxo_too_small() {
        let engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let utxo = make_utxo(
            MIN_STAKE_AMOUNT / 2,
            (MIN_STAKE_AGE as u32).saturating_add(3600),
        );
        assert!(!engine.is_eligible(&utxo, 1_700_000_000));
    }

    #[test]
    fn test_bootstrap_exempt_only_height1() {
        // A brand-new height-1 UTXO is eligible only when the engine is told
        // the tip is the bootstrap claim block (T3).
        let mut engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let mut utxo = make_utxo(100 * COIN, 0);
        utxo.height = 1;
        // Fresh (age 0): ineligible by default.
        assert!(!engine.is_eligible(&utxo, 1_700_000_000));
        // Exempt: eligible despite age 0.
        engine.bootstrap_exempt = true;
        assert!(engine.is_eligible(&utxo, 1_700_000_000));

        // The exemption is height-1 only: a fresh height-2 UTXO stays
        // ineligible even with the flag set.
        utxo.height = 2;
        assert!(!engine.is_eligible(&utxo, 1_700_000_000));
    }

    #[test]
    fn test_address_to_script_length() {
        let engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        // A valid P2PKH script is always 25 bytes
        let script = engine
            .address_to_script("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT")
            .expect("valid address");
        assert_eq!(script.len(), 25);
    }

    #[test]
    fn test_address_to_script_p2pkh() {
        let engine = StakingEngine::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let script = engine
            .address_to_script("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT")
            .expect("valid address");
        // Standard P2PKH: OP_DUP OP_HASH160 <20-byte-hash> OP_EQUALVERIFY OP_CHECKSIG
        assert_eq!(script.len(), 25);
        assert_eq!(&script[..3], &[0x76, 0xa9, 0x14]);
        assert_eq!(&script[23..], &[0x88, 0xac]);
    }

    #[test]
    fn test_pq_staking_signs_a_p2pqh_coinstake() {
        use std::sync::Arc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let key = PqKeypair::from_seed([7u8; 32]);
        let q_address = key.address().encode();
        let script = vtorrent_script::build_p2pqh(&key.address().hash).unwrap();

        let mut utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        utxo.script_pubkey = script.as_bytes().to_vec();

        let engine = StakingEngine::with_keys(q_address, None, Some(key.clone()), false);
        let prev_modifier = 0xdead_beef_u64;
        let mut built = None;
        for timestamp in 1_700_000_000..1_700_100_000 {
            built = engine.build_stake_block(
                [2u8; 32],
                prev_modifier,
                2,
                timestamp,
                utxo.value,
                vec![utxo.clone()],
                vec![],
            );
            if built.is_some() {
                break;
            }
        }
        let block = built.expect("a PQ kernel should hit within 100k timestamps");
        let coinstake = &block.transactions[0];

        assert_eq!(coinstake.version, 2);
        assert_eq!(coinstake.auth.len(), 1);
        assert_eq!(coinstake.auth[0].public_key, key.public_key_bytes());
        assert!(!coinstake.auth[0].signature.is_empty());
        assert_eq!(coinstake.inputs[0].script_sig, vec![0x00]);
        assert_eq!(coinstake.outputs[1].script_pubkey, utxo.script_pubkey);

        let env = ScriptEnv {
            tx_hash: coinstake.sighash(0, &utxo.script_pubkey),
            auth: Arc::new(coinstake.auth.clone()),
            ..Default::default()
        };
        let script_sig = Script::from_bytes(coinstake.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(utxo.script_pubkey.clone()).unwrap();
        Engine::new(env)
            .execute(&script_sig, &script_pubkey)
            .expect("the PQ coinstake input must verify");
    }

    #[test]
    fn test_p2pqh_without_a_pq_key_is_not_selected() {
        let key = PqKeypair::from_seed([7u8; 32]);
        let script = vtorrent_script::build_p2pqh(&key.address().hash).unwrap();
        let mut utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        utxo.script_pubkey = script.as_bytes().to_vec();

        let engine = StakingEngine::with_keys(key.address().encode(), None, None, false);
        assert!(engine
            .find_stake_kernel(0xdead_beef, 2, 1_700_000_000, utxo.value, [&utxo])
            .is_none());
    }

    #[test]
    fn test_pq_cold_stake_signs_a_p2pqcs_coinstake() {
        use std::sync::Arc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script =
            vtorrent_script::build_p2pqcs(&hot.address().hash, &cold.address().hash, 0).unwrap();
        let mut utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        utxo.script_pubkey = script.as_bytes().to_vec();

        let engine = StakingEngine::with_keys(
            hot.address().encode(),
            None,
            Some(PqKeypair::from_seed([7u8; 32])),
            false,
        );
        let mut built = None;
        for timestamp in 1_700_000_000..1_700_100_000 {
            built = engine.build_stake_block(
                [2u8; 32],
                0xdead_beef,
                2,
                timestamp,
                utxo.value,
                vec![utxo.clone()],
                vec![],
            );
            if built.is_some() {
                break;
            }
        }
        let block = built.expect("a P2PQCS kernel should hit within 100k timestamps");
        let coinstake = &block.transactions[0];

        assert_eq!(coinstake.version, 2);
        assert_eq!(coinstake.auth.len(), 1);
        assert_eq!(coinstake.auth[0].public_key, hot.public_key_bytes());
        assert!(!coinstake.auth[0].signature.is_empty());
        assert_eq!(coinstake.inputs[0].script_sig, vec![0x00, 0x51]);
        assert_eq!(coinstake.outputs[1].script_pubkey, utxo.script_pubkey);

        let env = ScriptEnv {
            tx_hash: coinstake.sighash(0, &utxo.script_pubkey),
            auth: Arc::new(coinstake.auth.clone()),
            ..Default::default()
        };
        let script_sig = Script::from_bytes(coinstake.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(utxo.script_pubkey.clone()).unwrap();
        Engine::new(env)
            .execute(&script_sig, &script_pubkey)
            .expect("the P2PQCS hot branch must verify");
    }

    #[test]
    fn test_p2pqcs_without_the_hot_key_is_not_selected() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script =
            vtorrent_script::build_p2pqcs(&hot.address().hash, &cold.address().hash, 0).unwrap();
        let mut utxo = make_utxo(100 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        utxo.script_pubkey = script.as_bytes().to_vec();

        let engine = StakingEngine::with_keys(hot.address().encode(), None, None, false);
        assert!(engine
            .find_stake_kernel(0xdead_beef, 2, 1_700_000_000, utxo.value, [&utxo])
            .is_none());
    }

    #[test]
    fn producer_skips_a_transaction_that_would_cross_the_sigop_limit() {
        use crate::block::{Transaction, TxInput, TxOutput, TxType};

        fn coinstake() -> Transaction {
            Transaction {
                version: 2,
                tx_type: TxType::Coinstake,
                inputs: vec![TxInput {
                    prev_txid: [1u8; 32],
                    prev_vout: 0,
                    script_sig: Vec::new(),
                    sequence: u32::MAX - 1,
                }],
                outputs: vec![TxOutput {
                    value: 1,
                    script_pubkey: vec![0x51],
                }],
                lock_time: 0,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }
        }

        fn p2pqh_outputs(count: usize) -> Transaction {
            let script = vtorrent_script::standard::build_p2pqh(&[0x44; 20]).unwrap();
            Transaction {
                version: 1,
                tx_type: TxType::Standard,
                inputs: Vec::new(),
                outputs: (0..count)
                    .map(|_| TxOutput {
                        value: 1,
                        script_pubkey: script.as_bytes().to_vec(),
                    })
                    .collect(),
                lock_time: 0,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }
        }

        let engine = StakingEngine::new("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into());
        let prefix = coinstake();
        let over = p2pqh_outputs(20_001);
        let kept = engine.select_pending_transactions(
            &prefix,
            vec![over],
            &std::collections::BTreeMap::new(),
        );
        assert!(kept.is_empty());
    }
}

#[cfg(test)]
mod proof_tests {
    use super::*;
    use crate::block::compute_utxo_root_sorted;
    use crate::chain::Utxo;
    use crate::consensus::{COIN, MIN_STAKE_AGE};
    use vtorrent_spv::stake::{hash_utxo, StakeProof};

    fn make_utxo(value: u64, age_seconds: u32) -> Utxo {
        let now = 1_700_000_000u32;
        Utxo {
            txid: [1u8; 32],
            vout: 0,
            value,
            script_pubkey: vec![0x76, 0xa9, 0x14],
            height: 100,
            timestamp: now - age_seconds,
        }
    }

    /// build_stake_block_with_proof must emit a StakeProof whose tx Merkle
    /// proof verifies against the block header, whose UTXO inclusion proof
    /// verifies against the pre-block UTXO root, and which carries the
    /// staked UTXO and previous stake modifier.
    #[test]
    fn test_build_stake_block_produces_verifiable_proof() {
        let engine = StakingEngine::with_wif_fast(
            "VMLVUkkn4hJ6Pex3w9RdmdU4BRUarszhHH".to_string(),
            "WHqoPmvQULJ4ePseyRWP8XdzuwC67p49gSPuWTxJ5tyYPugbYLn4".to_string(),
        );
        let mut utxo = make_utxo(1000 * COIN, MIN_STAKE_AGE as u32 + 100);
        utxo.script_pubkey = engine.address_to_script(&engine.address).unwrap();
        let prev_modifier = 0xdead_beef_u64;

        let mut result: Option<(Block, StakeProof)> = None;
        for ts in 1_700_000_000..1_700_000_000 + 3600 {
            result = engine.build_stake_block_with_proof(
                [2u8; 32],
                prev_modifier,
                101,
                ts,
                utxo.value,
                vec![utxo.clone()],
                vec![],
            );
            if result.is_some() {
                break;
            }
        }
        let (block, proof) = result.expect("kernel should hit within an hour of timestamps");

        // tx inclusion: coinstake at index 0 proven against header merkle root
        assert!(proof
            .tx_merkle_proof
            .verify(&block.header.merkle_root)
            .is_ok());

        // utxo inclusion: staked UTXO proven against pre-block utxo root
        let utxos = vec![utxo.clone()];
        let prev_root = compute_utxo_root_sorted(&utxos);
        assert!(proof
            .utxo_proof
            .verify(&prev_root, &hash_utxo(&proof.utxo))
            .is_ok());

        // proof carries the staked UTXO and previous modifier
        assert_eq!(proof.utxo.value, utxo.value);
        assert_eq!(proof.prev_stake_modifier, prev_modifier);

        // coinstake spends the staked outpoint
        assert_eq!(proof.coinstake.inputs[0].prev_txid, utxo.txid);
        assert_eq!(proof.coinstake.inputs[0].prev_vout, utxo.vout);
    }

    /// The producer's post-apply utxo_root must match what the chain journals
    /// on add_block — otherwise stored headers and block hashes diverge.
    #[test]
    fn test_producer_utxo_root_matches_chain_journal() {
        use crate::chain::Chain;
        use secp256k1::{PublicKey, Secp256k1, SecretKey};

        let secp_ctx = Secp256k1::new();
        let mut key_bytes = [0u8; 32];
        key_bytes[31] = 42;
        let key = vtorrent_core::keys::PrivateKey::from_bytes(key_bytes, true).unwrap();
        let wif = key.to_wif(198);
        let secret = SecretKey::from_slice(key.as_bytes()).unwrap();
        let pubkey = PublicKey::from_secret_key(&secp_ctx, &secret);
        let addr = vtorrent_core::address::Address::from_pubkey(&pubkey, true, 70);
        let address = addr.to_string();

        let mut chain = Chain::new().expect("Chain init failed");
        let genesis_hash = chain.best_hash().unwrap();

        let funding_ts = 1_700_000_001u32;
        let script = vtorrent_core::address::validate_p2pkh(&address)
            .map(|a| vtorrent_core::address::p2pkh_script_pubkey(&a.hash))
            .expect("valid address");
        let funding_block = {
            use crate::block::{TxInput, TxOutput, TxType};
            let transactions = vec![Transaction {
                version: 1,
                tx_type: TxType::Coinbase,
                inputs: vec![TxInput {
                    prev_txid: [0u8; 32],
                    prev_vout: 0xffffffff,
                    script_sig: vec![1],
                    sequence: 0xffffffff,
                }],
                outputs: vec![TxOutput {
                    value: 100 * COIN,
                    script_pubkey: script,
                }],
                lock_time: 1,
                claim_address: None,
                claim_signature: None,
                auth: Vec::new(),
            }];
            let mut block = Block {
                header: BlockHeader {
                    version: 1,
                    prev_block_hash: genesis_hash,
                    merkle_root: [0u8; 32],
                    utxo_root: [0u8; 32],
                    timestamp: funding_ts,
                    bits: crate::genesis::GENESIS_BITS,
                    nonce: 1,
                    stake_modifier: compute_stake_modifier(0, &genesis_hash),
                },
                transactions,
            };
            block.header.merkle_root = block.compute_merkle_root();
            block
        };
        chain.add_block(funding_block).unwrap();

        let owned_utxos = chain.get_utxos_for_address(&address);
        assert!(!owned_utxos.is_empty());
        let utxos: Vec<Utxo> = chain.get_utxo_set().values().cloned().collect();
        let prev_modifier = chain.get_block_at_height(1).unwrap().header.stake_modifier;

        let engine = StakingEngine::with_wif(address, wif);
        let mut found: Option<(Block, StakeProof)> = None;
        let first_ts = funding_ts + crate::consensus::MIN_STAKE_AGE as u32;
        for ts in (first_ts..).take(100_000) {
            if let Some(r) = engine.build_stake_block_with_proof(
                chain.best_hash().unwrap(),
                prev_modifier,
                2,
                ts,
                chain.total_staked(),
                utxos.clone(),
                vec![],
            ) {
                found = Some(r);
                break;
            }
        }
        let (block, proof) = found.expect("should find stake kernel");

        // Producer's header commitment must equal the pre-block UTXO root.
        let prev_root = compute_utxo_root_sorted(&utxos);
        assert_eq!(proof.utxo_proof.root, prev_root);
        assert!(
            proof
                .utxo_proof
                .verify(&prev_root, &hash_utxo(&proof.utxo))
                .is_ok(),
            "utxo proof must verify against pre-block root"
        );

        let acceptance = chain.add_block(block).unwrap();
        assert!(matches!(
            acceptance,
            crate::chain::BlockAcceptance::MainChain { height: 2, .. }
        ));

        // The stored tip header must carry the producer's post-apply root —
        // chain overwrites with journal root, and both must already agree.
        let stored = chain.get_block_at_height(2).unwrap();
        assert_eq!(stored.header.utxo_root, {
            let all: Vec<Utxo> = chain.get_utxo_set().values().cloned().collect();
            compute_utxo_root_sorted(&all)
        });
    }
}

#[cfg(test)]
mod cold_stake_tests;

#[cfg(test)]
mod root_parity_tests;

#[cfg(test)]
mod conflict_tests {
    use super::*;
    use crate::block::{Transaction, TxInput, TxOutput, TxType};
    use crate::chain::Utxo;
    use crate::consensus::COIN;

    fn make_utxo(value: u64, age_seconds: u32) -> Utxo {
        let now = 1_700_000_000u32;
        Utxo {
            txid: [1u8; 32],
            vout: 0,
            value,
            script_pubkey: vec![0x76, 0xa9, 0x14],
            height: 100,
            timestamp: now - age_seconds,
        }
    }

    fn transfer_spending(txid: [u8; 32], vout: u32) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: txid,
                prev_vout: vout,
                script_sig: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: 1000,
                script_pubkey: vec![],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    /// A pending mempool tx spending the same outpoint the coinstake spends
    /// must be excluded from the block template — otherwise the block fails
    /// UTXO validation and staking wedges forever.
    #[test]
    fn test_build_stake_block_excludes_conflicting_mempool_tx() {
        let engine = StakingEngine::new_fast("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let mut utxo = make_utxo(1000 * COIN, (MIN_STAKE_AGE as u32).saturating_add(3600));
        utxo.script_pubkey = engine.address_to_script(&engine.address).unwrap();
        // A stale mempool tx spending the exact outpoint the coinstake will spend.
        let conflicting = transfer_spending([1u8; 32], 0);
        // An unrelated pending tx that must be kept.
        let unrelated = transfer_spending([9u8; 32], 3);

        // Scan timestamps until a kernel hits so the block actually builds.
        let prev_modifier = 0xdead_beef_u64;
        let mut block = None;
        for ts in 1_700_000_000..1_700_000_000 + 3600 {
            block = engine.build_stake_block(
                [2u8; 32],
                prev_modifier,
                101,
                ts,
                utxo.value,
                vec![utxo.clone()],
                vec![conflicting.clone(), unrelated.clone()],
            );
            if block.is_some() {
                break;
            }
        }
        let block = block.expect("kernel should hit within an hour of timestamps");
        assert_eq!(block.transactions[0].tx_type, TxType::Coinstake);
        let txids: Vec<[u8; 32]> = block.transactions[1..].iter().map(|t| t.txid()).collect();
        assert!(
            !txids.contains(&conflicting.txid()),
            "conflicting mempool tx must be excluded from the block"
        );
        assert!(
            txids.contains(&unrelated.txid()),
            "unrelated mempool tx must be included"
        );
    }

    #[test]
    fn test_build_stake_block_ignores_foreign_utxo() {
        let engine = StakingEngine::new_fast("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string());
        let mut foreign = make_utxo(1000 * COIN, MIN_STAKE_AGE as u32 + 3600);
        foreign.script_pubkey = engine.address_to_script(&engine.address).unwrap();
        foreign.script_pubkey[3] ^= 1;
        let modifier = 0xdead_beef_u64;
        let timestamp = (1_700_000_000..1_700_100_000)
            .find(|timestamp| check_stake_kernel_v2(modifier, &foreign, *timestamp, foreign.value))
            .expect("foreign kernel should hit");

        assert!(engine
            .build_stake_block(
                [2u8; 32],
                modifier,
                101,
                timestamp,
                foreign.value,
                vec![foreign],
                vec![],
            )
            .is_none());
    }
}

#[cfg(test)]
mod maturity_tests {
    use super::{classify_utxo_age, classify_utxo_for_staking, UtxoMaturity};

    #[test]
    fn below_minimum_outputs_are_never_eligible() {
        let min = crate::consensus::MIN_STAKE_AMOUNT;
        assert_eq!(
            classify_utxo_for_staking(min - 1, 10_000, min, 60, 100),
            UtxoMaturity::BelowMinimum,
            "age must not make a sub-minimum output stakeable"
        );
        assert_eq!(
            classify_utxo_for_staking(min, 10_000, min, 60, 100),
            UtxoMaturity::Expired
        );
        assert_eq!(
            classify_utxo_for_staking(min, 60, min, 60, 100),
            UtxoMaturity::Eligible
        );
    }

    #[test]
    fn classify_utxo_age_boundaries() {
        assert_eq!(classify_utxo_age(59, 60, 100), UtxoMaturity::Immature);
        assert_eq!(classify_utxo_age(60, 60, 100), UtxoMaturity::Eligible);
        assert_eq!(classify_utxo_age(100, 60, 100), UtxoMaturity::Eligible);
        assert_eq!(classify_utxo_age(101, 60, 100), UtxoMaturity::Expired);
    }
}
