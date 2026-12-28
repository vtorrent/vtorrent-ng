//! Transaction mempool with fee market and Replace-By-Fee (RBF) support.
//!
//! # Fee Market
//! Each transaction pays a fee equal to the sum of its inputs minus the sum of
//! its outputs. Transactions are prioritised by **fee rate** (satoshis per byte
//! of serialised transaction size). When the mempool is full, the lowest-fee-rate
//! transaction is evicted to make room for a higher-paying one.
//!
//! # Replace-By-Fee (RBF)
//! A transaction may replace an existing unconfirmed transaction with the same
//! input(s) if:
//! 1. The replacement signals RBF (the `rbf` flag is set).
//! 2. The replacement fee rate is at least `MIN_RBF_FEE_BUMP` sat/byte higher
//!    than the transaction being replaced.
//! 3. The absolute fee of the replacement is at least as large as the original.
//!
//! This follows the spirit of Bitcoin Core's BIP-125 policy.

use crate::{
    block::Transaction,
    consensus::{validate_transaction, MAX_BLOCK_SIGOPS},
    error::{NodeError, Result},
};
use std::collections::{HashMap, HashSet};

mod history;
mod packages;
pub use history::{Confidence, FeeEstimate, HistorySnapshot};
use packages::Rate;

#[cfg(test)]
mod cpfp_tests;

/// Minimum fee rate increase (sat/byte) required for an RBF replacement.
pub const MIN_RBF_FEE_BUMP: u64 = 1;

/// Minimum absolute fee (satoshis) for any transaction to enter the mempool.
pub const MIN_RELAY_FEE: u64 = 1_000; // 0.00001 VTR

/// A mempool entry wrapping a transaction with its computed fee metadata.
#[derive(Debug, Clone)]
pub struct MempoolEntry {
    /// The transaction.
    pub tx: Transaction,
    /// Absolute fee in satoshis (inputs - outputs).
    /// For transactions without explicit input values (e.g. coinbase-style),
    /// this is estimated from the declared fee field or set to 0.
    pub fee_sats: u64,
    /// Serialised transaction size in bytes (used to compute fee rate).
    pub size_bytes: usize,
    /// Unix timestamp when the transaction entered the mempool.
    pub received_at: u64,
    /// Whether this transaction signals Replace-By-Fee.
    pub rbf: bool,
}

impl MempoolEntry {
    /// Fee rate in satoshis per byte.
    pub fn fee_rate(&self) -> u64 {
        if self.size_bytes == 0 {
            return 0;
        }
        self.fee_sats / self.size_bytes as u64
    }
}

/// The transaction mempool with fee market and RBF support.
#[derive(Clone)]
pub struct Mempool {
    history: history::History,
    /// Transactions indexed by txid.
    entries: HashMap<[u8; 32], MempoolEntry>,
    /// Legacy-claim addresses currently in the mempool, mapped to the claim
    /// txid. Claims have no inputs, so `spent_inputs` cannot detect two claims
    /// for the same address; without this both could sit in the mempool and
    /// only one could ever confirm.
    pending_claims: HashMap<String, [u8; 32]>,
    /// Spent-input index: (prev_txid, prev_vout) → owning txid. Keeps conflict
    /// detection O(1) instead of scanning every entry on each insertion.
    spent_inputs: HashMap<([u8; 32], u32), [u8; 32]>,
    /// Maximum number of transactions in the mempool.
    max_size: usize,
    /// Maximum total serialized size of the mempool in bytes. Bounds memory
    /// independently of the transaction count: without it a peer can hold
    /// `max_size` transactions of up to `MAX_BLOCK_SIZE` each.
    max_bytes: u64,
    /// Minimum fee rate (sat/byte) to enter the mempool.
    /// Dynamically raised when the mempool is full.
    min_fee_rate: u64,
}

/// Default byte budget for the mempool (32 MB). At the 2 MB per-tx relay cap
/// this allows ~16 maximum-size transactions, while typical small txs still
/// fit the 10,000-entry count cap.
pub const DEFAULT_MAX_MEMPOOL_BYTES: u64 = 32 * 1024 * 1024;

impl Mempool {
    pub fn new(max_size: usize) -> Self {
        Self::with_byte_limit(max_size, DEFAULT_MAX_MEMPOOL_BYTES)
    }

    /// Construct a mempool with an explicit byte budget.
    pub fn with_byte_limit(max_size: usize, max_bytes: u64) -> Self {
        Self {
            entries: HashMap::new(),
            history: Default::default(),
            pending_claims: HashMap::new(),
            spent_inputs: HashMap::new(),
            max_size,
            max_bytes,
            min_fee_rate: 1, // 1 sat/byte minimum by default
        }
    }

    /// Add a transaction to the mempool using the generic fee estimator.
    ///
    /// Test-only: `Transaction::fee_sats()` assumes every input is worth
    /// 100,000 sat, so this must never be used on production paths. All
    /// production callers use `admit_with_chain_fee` (P2P, RPC, Tauri) or
    /// `add_transaction_with_fee` with a chain-verified fee.
    #[cfg(test)]
    pub fn add_transaction(&mut self, tx: Transaction) -> Result<()> {
        let estimated_fee = tx.fee_sats();
        self.add_transaction_with_fee(tx, estimated_fee)
    }

    /// Add a transaction using a caller-supplied fee verified from the spent UTXOs.
    ///
    /// This is used by local transaction builders that have authoritative input
    /// values, avoiding the generic transaction fee estimator for custom scripts.
    pub fn add_transaction_with_fee(&mut self, tx: Transaction, fee_sats: u64) -> Result<()> {
        validate_transaction(&tx)?;

        // Relay policy: reject dust outputs. They cost more to spend than they
        // are worth and permanently bloat the UTXO set. Standardness rule
        // (not consensus) so existing chain history stays valid. Claims are
        // exempt: they spend snapshot outputs whose value is fixed by the
        // genesis snapshot, and some legacy balances may be below the
        // threshold — rejecting them would make those funds unclaimable.
        // Data carriers (OP_RETURN) are exempt too: they never enter the UTXO
        // set (see `block::is_utxo_eligible`), so the bloat rationale does not
        // apply, and governance votes carry their payload in a carrier output.
        // The exemption uses the same classification as `is_utxo_eligible`, so
        // an exempt output can never become a dust UTXO.
        const DUST_SATOSHIS: u64 = 546;
        if !tx.is_legacy_claim() {
            for output in &tx.outputs {
                let is_data_carrier = matches!(
                    vtorrent_script::Script::from_bytes(output.script_pubkey.clone())
                        .map(|s| vtorrent_script::classify_script(&s)),
                    Ok(vtorrent_script::ScriptType::OpReturn)
                );
                if output.value < DUST_SATOSHIS && !is_data_carrier {
                    return Err(NodeError::PolicyRejected(format!(
                        "Output value {} sat is below the dust threshold {} sat",
                        output.value, DUST_SATOSHIS
                    )));
                }
            }
        }

        let txid = tx.txid();

        // A legacy claim has no inputs, so `find_conflicts` cannot see a
        // competing claim for the same address. Reject a second pending claim
        // for an address that already has one: only one can ever confirm, and
        // admitting both wastes mempool capacity and confuses fee accounting.
        if tx.is_legacy_claim() {
            if let Some(addr) = &tx.claim_address {
                if let Some(existing) = self.pending_claims.get(addr) {
                    if *existing != txid {
                        return Err(NodeError::PolicyRejected(format!(
                            "A claim for {} is already pending ({})",
                            addr,
                            hex::encode(existing)
                        )));
                    }
                }
            }
        }

        // Compute size and fee rate.
        let size_bytes = tx.serialized_size();
        let fee_rate = if size_bytes > 0 {
            fee_sats / size_bytes as u64
        } else {
            0
        };
        let rbf = tx.signals_rbf();

        // Legacy claims spend snapshot outputs (no inputs) and carry no fee;
        // exempt them from the relay fee floor so holders can still claim.
        let fee_exempt = tx.is_legacy_claim();

        // Enforce minimum absolute fee
        if !fee_exempt && fee_sats < MIN_RELAY_FEE {
            return Err(NodeError::PolicyRejected(format!(
                "Fee too low: {} sat < {} sat minimum",
                fee_sats, MIN_RELAY_FEE
            )));
        }

        // Enforce dynamic minimum fee rate
        if !fee_exempt && fee_rate < self.min_fee_rate {
            return Err(NodeError::PolicyRejected(format!(
                "Fee rate too low: {} sat/byte < {} sat/byte minimum",
                fee_rate, self.min_fee_rate
            )));
        }

        // Check for duplicate
        if self.entries.contains_key(&txid) {
            return Ok(());
        }

        // Check for RBF replacement: does this tx spend the same inputs as any
        // existing tx? A replacement may conflict with multiple entries (e.g.
        // spending inputs from two different mempool txs), so collect all of
        // them and evict each one.
        let conflicts = self.find_conflicts(&tx);
        if !conflicts.is_empty() {
            if !rbf {
                return Err(NodeError::Chain(
                    "Transaction conflicts with mempool entry; signal RBF to replace".into(),
                ));
            }

            // RBF rules must hold against every conflicting entry: the new fee
            // rate must exceed each conflict's rate by MIN_RBF_FEE_BUMP, and the
            // absolute fee must be at least as large as each conflict's.
            for conflict_txid in &conflicts {
                let conflict = self
                    .entries
                    .get(conflict_txid)
                    .ok_or_else(|| NodeError::Chain("Conflict entry missing".into()))?;
                if fee_rate < conflict.fee_rate().saturating_add(MIN_RBF_FEE_BUMP) {
                    return Err(NodeError::Chain(format!(
                        "RBF replacement fee rate {} sat/byte must exceed {} + {} sat/byte",
                        fee_rate,
                        conflict.fee_rate(),
                        MIN_RBF_FEE_BUMP
                    )));
                }
                if fee_sats < conflict.fee_sats {
                    return Err(NodeError::Chain(format!(
                        "RBF replacement absolute fee {} sat must be >= {} sat",
                        fee_sats, conflict.fee_sats
                    )));
                }
            }
        }

        // A single transaction larger than the whole byte budget can never be
        // admitted; reject it before the eviction loop (which would otherwise
        // drain the entire mempool trying to make room).
        if size_bytes as u64 > self.max_bytes {
            return Err(NodeError::PolicyRejected(format!(
                "Transaction size {} bytes exceeds the mempool byte budget {} bytes",
                size_bytes, self.max_bytes
            )));
        }

        self.make_room(&tx, Rate::new(fee_sats, size_bytes), conflicts)?;
        if self.entries.len() < self.max_size / 2 && self.min_fee_rate > 1 {
            // Decay the dynamic minimum fee rate back toward the base once the
            // mempool has drained below half capacity. Without this, a burst
            // of congestion would permanently raise the relay fee floor.
            self.min_fee_rate -= 1;
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        self.entries.insert(
            txid,
            MempoolEntry {
                tx,
                fee_sats,
                size_bytes,
                received_at: now,
                rbf,
            },
        );
        // Index the spent inputs for O(1) conflict detection.
        let entry = &self.entries[&txid];
        for input in &entry.tx.inputs {
            self.spent_inputs
                .insert((input.prev_txid, input.prev_vout), txid);
        }
        // Track the claim address so a competing claim can be rejected.
        if entry.tx.is_legacy_claim() {
            if let Some(addr) = &entry.tx.claim_address {
                self.pending_claims.insert(addr.clone(), txid);
            }
        }

        tracing::debug!(
            "Mempool: added {} ({} sat, {} sat/byte)",
            hex::encode(txid),
            fee_sats,
            fee_rate
        );
        Ok(())
    }

    /// Drop an unconfirmed transaction and its dependents. Use
    /// `handle_confirmed_block` when the transaction confirms.
    pub fn remove_transaction(&mut self, txid: &[u8; 32]) {
        for id in self.with_descendants(vec![*txid]) {
            self.remove_entry(&id);
        }
    }

    /// Update the mempool after a block was confirmed on the main chain.
    ///
    /// Removes the block's transactions and evicts any entries that spend
    /// outputs the block consumed (they are now double-spends against
    /// confirmed history and would make any block including them invalid).
    pub fn handle_confirmed_block(
        &mut self,
        confirmed_txids: &[[u8; 32]],
        spent_outpoints: &[([u8; 32], u32)],
    ) {
        for txid in confirmed_txids {
            self.remove_entry(txid);
        }
        if spent_outpoints.is_empty() {
            return;
        }
        let doomed: Vec<[u8; 32]> = self
            .spent_inputs
            .iter()
            .filter(|((prev_txid, prev_vout), _)| {
                spent_outpoints
                    .iter()
                    .any(|(t, v)| t == prev_txid && v == prev_vout)
            })
            .map(|(_, owner)| *owner)
            .collect();
        for txid in self.with_descendants(doomed) {
            tracing::debug!(
                "Evicting mempool tx {} (inputs confirmed in block)",
                hex::encode(txid)
            );
            self.remove_entry(&txid);
        }
    }

    pub(crate) fn handle_reorg(
        &mut self,
        chain: &crate::chain::Chain,
        rolled_back_txs: &[Transaction],
    ) {
        self.history = Default::default();
        // Revalidate without applying today's admission floor to survivors.
        // A newly confirmed parent can disappear while its child stays valid.
        let invalid: HashSet<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| self.verified_fee(chain, &entry.tx).ok() != Some(entry.fee_sats))
            .map(|(id, _)| *id)
            .collect();
        let mut retry: Vec<_> = self
            .entries
            .iter()
            .filter(|(id, entry)| {
                invalid.contains(*id)
                    || entry.tx.inputs.iter().any(|input| {
                        invalid.contains(&input.prev_txid)
                            && chain.get_utxo(&input.prev_txid, input.prev_vout).is_none()
                    })
            })
            .map(|(txid, entry)| (*txid, entry.tx.clone(), entry.received_at))
            .collect();
        retry.sort_unstable_by_key(|(id, _, _)| *id);
        for (txid, _, _) in &retry {
            self.remove_entry(txid);
        }
        // At most one pending ancestor is allowed. Reconsider chain-funded
        // payments first, including parents disconnected after their children.
        let (roots, dependents): (Vec<_>, Vec<_>) = rolled_back_txs
            .iter()
            .filter(|tx| !tx.is_coinbase() && !tx.is_coinstake())
            .partition(|tx| chain.compute_tx_fee(tx).is_some());
        for tx in roots {
            let _ = self.readmit(chain, tx.clone());
        }
        for (id, tx, received_at) in retry {
            if self.pending_output(&tx).is_some() && self.readmit(chain, tx).is_ok() {
                if let Some(entry) = self.entries.get_mut(&id) {
                    entry.received_at = received_at;
                }
            }
        }
        for tx in dependents {
            let _ = self.readmit(chain, tx.clone());
        }
    }

    /// Get a specific transaction by txid.
    pub fn get_transaction(&self, txid: &[u8; 32]) -> Option<&Transaction> {
        self.entries.get(txid).map(|e| &e.tx)
    }

    /// The mempool transaction that spends `txid:vout`, if any.
    ///
    /// A caller must check this before trusting an outpoint: the chain has no
    /// record of a mempool spend yet, so an unspent check against the UTXO set
    /// alone would pass.
    pub fn spender_of(&self, txid: &[u8; 32], vout: u32) -> Option<[u8; 32]> {
        self.spent_inputs.get(&(*txid, vout)).copied()
    }

    /// Get all transactions sorted by fee rate (highest first) — used by staker.
    ///
    /// Transactions are returned in dependency order: a parent always precedes
    /// any child that spends its outputs. Without this a child paying a higher
    /// fee rate would be placed before its parent, and the assembled block
    /// would be invalid (the child's input is not in the pre-state), wedging
    /// staking on every tick.
    pub fn get_transactions(&self) -> Vec<Transaction> {
        // Build the parent→children graph over mempool-internal edges only.
        // A tx's parent is the tx that created an output it consumes.
        let mut in_degree: HashMap<[u8; 32], usize> = HashMap::with_capacity(self.entries.len());
        let mut children: HashMap<[u8; 32], Vec<[u8; 32]>> = HashMap::new();
        for entry in self.entries.values() {
            let txid = entry.tx.txid();
            in_degree.entry(txid).or_insert(0);
            for input in &entry.tx.inputs {
                if self.entries.contains_key(&input.prev_txid) {
                    children.entry(input.prev_txid).or_default().push(txid);
                    *in_degree.entry(txid).or_insert(0) += 1;
                }
            }
        }

        // Ready set ordered by fee rate (descending), then txid for determinism
        // across nodes with identical mempools.
        let mut ready = std::collections::BTreeSet::new();
        for (txid, degree) in &in_degree {
            if *degree == 0 {
                if let Some(entry) = self.entries.get(txid) {
                    let own = Rate::from(entry);
                    let priority = children
                        .get(txid)
                        .and_then(|ids| ids.first())
                        .map(|child| own.combine(&self.entries[child]).max(own))
                        .unwrap_or(own);
                    ready.insert((std::cmp::Reverse(priority), *txid));
                }
            }
        }

        let mut out: Vec<Transaction> = Vec::with_capacity(self.entries.len());
        while let Some((_, txid)) = ready.pop_first() {
            if let Some(entry) = self.entries.get(&txid) {
                out.push(entry.tx.clone());
            }
            if let Some(kids) = children.get(&txid) {
                for kid in kids {
                    if let Some(degree) = in_degree.get_mut(kid) {
                        *degree = degree.saturating_sub(1);
                        if *degree == 0 {
                            if let Some(entry) = self.entries.get(kid) {
                                ready.insert((std::cmp::Reverse(Rate::from(entry)), *kid));
                            }
                        }
                    }
                }
            }
        }

        // Any tx left unemitted is part of a dependency cycle (impossible in
        // practice: it would require a tx to spend its own descendant). Emit
        // them in fee order rather than dropping them.
        if out.len() < self.entries.len() {
            let emitted: std::collections::HashSet<[u8; 32]> =
                out.iter().map(|tx| tx.txid()).collect();
            let mut leftovers: Vec<&MempoolEntry> = self
                .entries
                .values()
                .filter(|e| !emitted.contains(&e.tx.txid()))
                .collect();
            leftovers.sort_by_key(|entry| std::cmp::Reverse(entry.fee_rate()));
            out.extend(leftovers.into_iter().map(|e| e.tx.clone()));
        }
        out
    }

    /// Get all mempool entries with their fee metadata.
    pub fn get_entries(&self) -> Vec<&MempoolEntry> {
        let mut entries: Vec<&MempoolEntry> = self.entries.values().collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.fee_rate()));
        entries
    }

    fn pending_output(&self, tx: &Transaction) -> Option<(usize, &crate::block::TxOutput)> {
        use crate::block::TxType;
        if tx.inputs.len() > 2 {
            return None;
        }
        let mut pending = tx
            .inputs
            .iter()
            .enumerate()
            .filter(|(_, i)| self.entries.contains_key(&i.prev_txid));
        let (position, input) = pending.next()?;
        if pending.next().is_some() {
            return None;
        };
        let parent = self.entries.get(&input.prev_txid)?;
        if tx.tx_type != TxType::Standard
            || parent.tx.tx_type != TxType::Standard
            || parent.fee_sats < MIN_RELAY_FEE
            || parent
                .tx
                .inputs
                .iter()
                .any(|i| self.entries.contains_key(&i.prev_txid))
            || (0..parent.tx.outputs.len() as u32).any(|index| {
                index != input.prev_vout && self.is_outpoint_spent(&input.prev_txid, index)
            })
        {
            return None;
        }
        let output = parent.tx.outputs.get(input.prev_vout as usize)?;
        let script = vtorrent_script::Script::from_bytes(output.script_pubkey.clone()).ok()?;
        (vtorrent_script::classify_script(&script) == vtorrent_script::ScriptType::P2PKH)
            .then_some((position, output))
    }

    /// Verify a transaction against the chain UTXO set and admit it with the
    /// chain-verified fee. Every mempool admission path must use this (or
    /// `add_transaction_with_fee` with an independently verified fee) so
    /// self-reported fees can never buy priority.
    ///
    /// Lock order: callers hold the chain guard before the mempool guard.
    pub fn admit_with_chain_fee(
        &mut self,
        chain: &crate::chain::Chain,
        tx: Transaction,
    ) -> Result<u64> {
        self.admit(chain, tx, true)
    }

    /// Revalidate a restored transaction without fabricating a new arrival.
    pub fn readmit(&mut self, chain: &crate::chain::Chain, tx: Transaction) -> Result<u64> {
        self.admit(chain, tx, false)
    }

    fn admit(&mut self, chain: &crate::chain::Chain, tx: Transaction, live: bool) -> Result<u64> {
        let txid = tx.txid();
        let fee = self.verified_fee(chain, &tx)?;
        let fresh = live && !self.entries.contains_key(&txid);
        match self.add_transaction_with_fee(tx, fee) {
            Ok(()) => {
                if fresh {
                    self.track_admission(chain, txid);
                }
                tracing::info!(
                    txid = %hex::encode(txid),
                    fee_sats = %fee,
                    mempool_size = %self.entries.len(),
                    "Admitted transaction to mempool"
                );
                Ok(fee)
            }
            Err(e) => {
                tracing::warn!(
                    txid = %hex::encode(txid),
                    reason = %e,
                    mempool_size = %self.entries.len(),
                    "Rejected transaction"
                );
                Err(e)
            }
        }
    }

    pub fn supplemental_coin_eligible(
        chain: &crate::chain::Chain,
        coin: &crate::chain::Utxo,
    ) -> bool {
        let height = chain.best_height().saturating_add(1);
        !chain.is_vote_locked(&coin.txid, coin.vout, height)
            && chain
                .utxo_expiry_height(coin)
                .is_none_or(|expiry| height < expiry)
    }

    fn verified_fee(&self, chain: &crate::chain::Chain, tx: &Transaction) -> Result<u64> {
        let mut pending = None;
        let fee = match chain.compute_tx_fee(tx) {
            Some(f) => f,
            None => {
                let (position, output) = self.pending_output(tx).ok_or_else(|| {
                    NodeError::Chain("Transaction inputs not found in UTXO set".into())
                })?;
                let input = &tx.inputs[position];
                let parent = &self.entries[&input.prev_txid];
                if chain.compute_tx_fee(&parent.tx) != Some(parent.fee_sats) {
                    return Err(NodeError::PolicyRejected("Parent no longer funded".into()));
                }
                pending = Some(crate::chain::Utxo {
                    txid: input.prev_txid,
                    vout: input.prev_vout,
                    value: output.value,
                    script_pubkey: output.script_pubkey.clone(),
                    height: chain.best_height(),
                    timestamp: chain
                        .get_header_at_height(chain.best_height())
                        .map_or(0, |h| h.timestamp),
                });
                let mut total = output.value;
                if let Some(extra) = tx.inputs.get(1 - position) {
                    let coin = chain
                        .get_utxo(&extra.prev_txid, extra.prev_vout)
                        .ok_or_else(|| NodeError::Chain("Missing supplemental input".into()))?;
                    let spender = self.spender_of(&extra.prev_txid, extra.prev_vout);
                    if coin.script_pubkey != output.script_pubkey
                        || !Self::supplemental_coin_eligible(chain, coin)
                        || (spender.is_some()
                            && spender != self.spender_of(&input.prev_txid, input.prev_vout))
                        || parent.tx.inputs.iter().any(|i| {
                            i.prev_txid == extra.prev_txid && i.prev_vout == extra.prev_vout
                        })
                    {
                        return Err(NodeError::PolicyRejected(
                            "Ineligible supplemental input".into(),
                        ));
                    }
                    total = total.checked_add(coin.value).ok_or_else(|| {
                        NodeError::InvalidTransaction("Child input overflow".into())
                    })?;
                }
                tx.outputs
                    .iter()
                    .try_fold(total, |left, out| left.checked_sub(out.value))
                    .ok_or_else(|| {
                        NodeError::InvalidTransaction("Child spends more than its inputs".into())
                    })?
            }
        };
        // A transaction that alone exceeds the block sigop limit can never be
        // mined. Check it before running any scripts so it cannot burn CPU.
        let mut sigops = tx.legacy_sigop_count();
        for input in &tx.inputs {
            let Some(utxo) = chain.get_utxo(&input.prev_txid, input.prev_vout) else {
                continue;
            };
            let Ok(script_pubkey) = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
            else {
                continue;
            };
            if vtorrent_script::classify_script(&script_pubkey) != vtorrent_script::ScriptType::P2SH
            {
                continue;
            }
            if let Ok(script_sig) = vtorrent_script::Script::from_bytes(input.script_sig.clone()) {
                sigops = sigops.saturating_add(vtorrent_script::standard::p2sh_sigops(
                    &script_pubkey,
                    &script_sig,
                ));
            }
        }
        if sigops > MAX_BLOCK_SIGOPS {
            return Err(NodeError::PolicyRejected(format!(
                "Transaction exceeds the sigop limit of {MAX_BLOCK_SIGOPS}"
            )));
        }
        // Script verification against the current chain state: without this a
        // script-invalid tx (bad signature, unsatisfied timelock) is relayed
        // network-wide and poisons stakers' block templates until the TTL
        // evicts it.
        let (height, timestamp) = (
            chain.best_height(),
            chain
                .get_block_at_height(chain.best_height())
                .map(|b| b.header.timestamp)
                .unwrap_or(0),
        );
        chain.verify_scripts_with_prevout(tx, height, timestamp, pending.as_ref())?;
        // Block validation requires the cold spending key for ordinary P2CS
        // spends. The script's hot branch is valid for any transaction, so a
        // delegate could otherwise reserve the owner's outpoint with a
        // hot-signed spend that can never confirm.
        if !tx.is_coinstake() {
            for (input_index, input) in tx.inputs.iter().enumerate() {
                let Some(utxo) = chain.get_utxo(&input.prev_txid, input.prev_vout) else {
                    continue;
                };
                if crate::chain::chain_reorg::p2cs_redeem_script(
                    &utxo.script_pubkey,
                    &input.script_sig,
                )
                .is_some()
                    && !crate::chain::chain_reorg::p2cs_cold_spend_authorized(tx, input_index, utxo)
                {
                    return Err(NodeError::PolicyRejected(
                        "P2CS spend must be authorized by the cold spending key".into(),
                    ));
                }
            }
        }
        Ok(fee)
    }

    /// Persist all entries to `path` as JSON. Best-effort durability for
    /// restarts: entries are re-verified against the UTXO set on reload.
    pub fn save_to(&self, path: &std::path::Path) -> Result<()> {
        let entries: Vec<(&Transaction, u64)> =
            self.entries.values().map(|e| (&e.tx, e.fee_sats)).collect();
        let tmp = path.with_extension("json.tmp");
        let blob = serde_json::to_vec(&entries)
            .map_err(|e| NodeError::Chain(format!("mempool serialize failed: {}", e)))?;
        std::fs::write(&tmp, &blob)
            .map_err(|e| NodeError::Chain(format!("mempool write failed: {}", e)))?;
        std::fs::rename(&tmp, path)
            .map_err(|e| NodeError::Chain(format!("mempool rename failed: {}", e)))?;
        Ok(())
    }

    /// Load previously persisted entries. The caller MUST re-verify each
    /// transaction against the current UTXO set before admitting it.
    pub fn load_saved(path: &std::path::Path) -> Vec<(Transaction, u64)> {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let mut parsed: Vec<(Transaction, u64)> = match serde_json::from_slice(&data) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Mempool file unreadable, ignoring: {}", e);
                return Vec::new();
            }
        };
        let ids: HashSet<_> = parsed.iter().map(|(tx, _)| tx.txid()).collect();
        parsed.sort_by_cached_key(|(tx, _)| tx.inputs.iter().any(|i| ids.contains(&i.prev_txid)));
        parsed
    }

    /// Returns the number of transactions in the mempool.
    pub fn size(&self) -> usize {
        self.entries.len()
    }

    /// Returns the total serialized size of all mempool transactions in bytes.
    pub fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.size_bytes as u64).sum()
    }

    /// Maximum age for mempool transactions before they are evicted as stale.
    pub const STALE_TX_TTL_SECS: u64 = 48 * 60 * 60; // 48 hours

    /// Evict transactions older than [`STALE_TX_TTL_SECS`].
    ///
    /// Stale transactions are unlikely to be mined and waste mempool space.
    /// Returns the number of evicted transactions.
    pub fn evict_stale(&mut self, now_secs: u64) -> usize {
        let stale: Vec<[u8; 32]> = self
            .entries
            .iter()
            .filter(|(_, e)| now_secs.saturating_sub(e.received_at) > Self::STALE_TX_TTL_SECS)
            .map(|(txid, _)| *txid)
            .collect();
        let stale = self.with_descendants(stale);
        let count = stale.len();
        for txid in &stale {
            self.remove_entry(txid);
        }
        if count > 0 {
            tracing::info!(evicted = count, "Mempool: evicted stale transactions");
        }
        count
    }

    /// Returns the current dynamic minimum fee rate (sat/byte).
    pub fn min_fee_rate(&self) -> u64 {
        self.min_fee_rate
    }

    /// Returns the total fees waiting in the mempool (sat).
    pub fn total_fees(&self) -> u64 {
        self.entries.values().map(|e| e.fee_sats).sum()
    }

    /// Returns the median fee rate of all mempool transactions (sat/byte).
    pub fn median_fee_rate(&self) -> u64 {
        let mut rates: Vec<u64> = self.entries.values().map(|e| e.fee_rate()).collect();
        if rates.is_empty() {
            return self.min_fee_rate;
        }
        rates.sort_unstable();
        rates[rates.len() / 2]
    }

    /// Returns the recommended fee rate for next-block inclusion (sat/byte).
    ///
    /// Uses the 75th-percentile fee rate of current mempool entries, or the
    /// minimum fee rate if the mempool is less than 50% full.
    pub fn recommended_fee_rate(&self) -> u64 {
        if self.entries.len() < self.max_size / 2 {
            return self.min_fee_rate;
        }
        let mut rates: Vec<u64> = self.entries.values().map(|e| e.fee_rate()).collect();
        rates.sort_unstable();
        let p75 = rates.len() * 3 / 4;
        rates.get(p75).copied().unwrap_or(self.min_fee_rate)
    }

    /// Target-based fee estimates (sat/byte) for 1/2/3/6-block confirmation.
    ///
    /// Derived from the current mempool's fee-rate distribution: a faster target
    /// maps to a higher percentile. The result is **monotonic** (target 1 ≥
    /// target 2 ≥ …) and **bounded** below by `min_fee_rate`, so a wallet can
    /// pick a target without ever underpaying the relay floor. A quiet mempool
    /// returns the minimum for every target.
    ///
    /// Note: this is mempool-derived, not block-history-derived; a full
    /// estimator is available through `advisory_fees`.
    pub fn fee_estimates(&self) -> Vec<(u32, u64)> {
        let mut rates: Vec<u64> = self.entries.values().map(|e| e.fee_rate()).collect();
        rates.sort_unstable();
        let at = |pct: usize| -> u64 {
            if rates.is_empty() {
                return self.min_fee_rate;
            }
            let idx = (rates.len() * pct / 100).min(rates.len() - 1);
            rates[idx].max(self.min_fee_rate)
        };
        // Faster target → higher percentile.
        let mut out = vec![(1u32, at(90)), (2, at(75)), (3, at(50)), (6, at(25))];
        // Enforce monotonicity (a faster target must not be cheaper).
        for i in 1..out.len() {
            if out[i].1 > out[i - 1].1 {
                out[i].1 = out[i - 1].1;
            }
        }
        out
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    /// Remove an entry from both the tx map and the spent-input index.
    fn remove_entry(&mut self, txid: &[u8; 32]) {
        self.history.removed(txid);
        if let Some(entry) = self.entries.remove(txid) {
            for input in &entry.tx.inputs {
                self.spent_inputs
                    .remove(&(input.prev_txid, input.prev_vout));
            }
            if entry.tx.is_legacy_claim() {
                if let Some(addr) = &entry.tx.claim_address {
                    // Only clear the mapping if it still points at this txid.
                    if self.pending_claims.get(addr) == Some(txid) {
                        self.pending_claims.remove(addr);
                    }
                }
            }
        }
    }

    /// Find all mempool transactions that spend the same input as `tx`.
    fn find_conflicts(&self, tx: &Transaction) -> Vec<[u8; 32]> {
        let mut conflicts = Vec::new();
        for input in &tx.inputs {
            if let Some(txid) = self.spent_inputs.get(&(input.prev_txid, input.prev_vout)) {
                if !conflicts.contains(txid) {
                    conflicts.push(*txid);
                }
            }
        }
        conflicts
    }

    /// Whether a confirmed outpoint is already spent by a mempool transaction.
    pub fn is_outpoint_spent(&self, txid: &[u8; 32], vout: u32) -> bool {
        self.spent_inputs.contains_key(&(*txid, vout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::{Transaction, TxInput, TxOutput, TxType};

    fn make_tx(fee: u64, size_hint: usize, rbf: bool) -> Transaction {
        // Build a simple transaction with a declared fee via output values
        // Input: 100_000 sat, Output: 100_000 - fee sat
        let output_value = 100_000u64.saturating_sub(fee);
        Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: [size_hint as u8; 32], // unique per test
                prev_vout: 0,
                script_sig: vec![],
                sequence: if rbf { 0xFFFFFFFD } else { 0xFFFFFFFF },
            }],
            outputs: vec![TxOutput {
                value: output_value,
                script_pubkey: vec![0x76, 0xa9, 0x14, 0x00, 0x88, 0xac],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    #[test]
    fn test_add_transaction_basic() {
        let mut mp = Mempool::new(100);
        let tx = make_tx(MIN_RELAY_FEE, 1, false);
        assert!(mp.add_transaction(tx).is_ok());
        assert_eq!(mp.size(), 1);
    }

    #[test]
    fn test_dust_rule_exempts_data_carriers() {
        // A normal output below the dust threshold is rejected.
        let mut mp = Mempool::new(100);
        let mut dust = make_tx(MIN_RELAY_FEE, 9, false);
        dust.outputs[0].value = 1;
        assert!(matches!(
            mp.add_transaction(dust),
            Err(NodeError::PolicyRejected(_))
        ));

        // A data-carrier (OP_RETURN) output below the dust threshold is accepted:
        // it never enters the UTXO set, so the dust-bloat rationale does not
        // apply. Governance votes carry their payload in such an output.
        let opret = vtorrent_script::build_op_return(b"VTRV2 governance vote").unwrap();
        let mut carrier = make_tx(MIN_RELAY_FEE, 10, false);
        carrier.outputs = vec![
            TxOutput {
                value: 1,
                script_pubkey: opret.as_bytes().to_vec(),
            },
            TxOutput {
                value: 100_000 - MIN_RELAY_FEE - 1,
                script_pubkey: vec![0x76, 0xa9, 0x14, 0x00, 0x88, 0xac],
            },
        ];
        assert!(mp.add_transaction(carrier).is_ok());
    }

    #[test]
    fn test_total_bytes_tracks_serialized_size() {
        let mut mp = Mempool::new(100);
        assert_eq!(mp.total_bytes(), 0);
        let tx = make_tx(MIN_RELAY_FEE, 1, false);
        let expected = tx.serialized_size() as u64;
        mp.add_transaction(tx).unwrap();
        assert_eq!(mp.total_bytes(), expected);
        let tx2 = make_tx(MIN_RELAY_FEE, 2, false);
        let expected2 = tx2.serialized_size() as u64;
        mp.add_transaction(tx2).unwrap();
        assert_eq!(mp.total_bytes(), expected + expected2);
    }

    #[test]
    fn test_fee_too_low_rejected() {
        let mut mp = Mempool::new(100);
        let tx = make_tx(MIN_RELAY_FEE - 1, 2, false);
        assert!(mp.add_transaction(tx).is_err());
    }

    #[test]
    fn test_duplicate_ignored() {
        let mut mp = Mempool::new(100);
        let tx = make_tx(MIN_RELAY_FEE, 3, false);
        mp.add_transaction(tx.clone()).unwrap();
        mp.add_transaction(tx).unwrap(); // should not error
        assert_eq!(mp.size(), 1);
    }

    #[test]
    fn test_rbf_replaces_all_conflicting_entries() {
        let mut mp = Mempool::new(100);

        // Two mempool txs, each spending a distinct input.
        let mut tx_a = make_tx(MIN_RELAY_FEE * 10, 100, false);
        tx_a.inputs[0].prev_txid = [0xAA; 32];
        let mut tx_b = make_tx(MIN_RELAY_FEE * 10, 101, false);
        tx_b.inputs[0].prev_txid = [0xBB; 32];
        mp.add_transaction(tx_a).unwrap();
        mp.add_transaction(tx_b).unwrap();
        assert_eq!(mp.size(), 2);

        // A replacement spending BOTH inputs must evict both entries, not just
        // the first one found.
        let mut replacement = make_tx(MIN_RELAY_FEE * 20, 102, true);
        replacement.inputs = vec![
            TxInput {
                prev_txid: [0xAA; 32],
                prev_vout: 0,
                script_sig: vec![],
                sequence: 0xFFFFFFFD,
            },
            TxInput {
                prev_txid: [0xBB; 32],
                prev_vout: 0,
                script_sig: vec![],
                sequence: 0xFFFFFFFD,
            },
        ];
        mp.add_transaction(replacement).unwrap();

        // Only the replacement remains; both conflicts were evicted.
        assert_eq!(mp.size(), 1);
    }

    #[test]
    fn test_get_transactions_sorted_by_fee_rate() {
        let mut mp = Mempool::new(100);
        mp.add_transaction(make_tx(MIN_RELAY_FEE, 10, false))
            .unwrap();
        mp.add_transaction(make_tx(MIN_RELAY_FEE * 5, 11, false))
            .unwrap();
        mp.add_transaction(make_tx(MIN_RELAY_FEE * 2, 12, false))
            .unwrap();
        let txs = mp.get_transactions();
        // Highest fee rate first
        let fees: Vec<u64> = txs.iter().map(|t| t.fee_sats()).collect();
        assert!(fees[0] >= fees[1]);
        assert!(fees[1] >= fees[2]);
    }

    #[test]
    fn test_rbf_replacement() {
        let mut mp = Mempool::new(100);
        // Original tx with low fee
        let original = make_tx(MIN_RELAY_FEE, 20, true);
        mp.add_transaction(original.clone()).unwrap();
        assert_eq!(mp.size(), 1);

        // Replacement with same input, higher fee, signals RBF
        let mut replacement = make_tx(MIN_RELAY_FEE * 10, 20, true);
        replacement.inputs[0].prev_txid = original.inputs[0].prev_txid; // same input
        mp.add_transaction(replacement).unwrap();
        assert_eq!(mp.size(), 1); // replaced, not added
    }

    #[test]
    fn test_rbf_without_signal_rejected() {
        let mut mp = Mempool::new(100);
        let original = make_tx(MIN_RELAY_FEE, 30, false);
        mp.add_transaction(original.clone()).unwrap();

        let mut replacement = make_tx(MIN_RELAY_FEE * 10, 30, false);
        replacement.inputs[0].prev_txid = original.inputs[0].prev_txid;
        // Should fail: conflicts but doesn't signal RBF
        assert!(mp.add_transaction(replacement).is_err());
    }

    #[test]
    fn test_mempool_eviction_when_full() {
        let mut mp = Mempool::new(3);
        // Use a small fee so output value stays well above zero (100_000 - 1_000 = 99_000)
        mp.add_transaction(make_tx(MIN_RELAY_FEE, 40, false))
            .unwrap();
        mp.add_transaction(make_tx(MIN_RELAY_FEE, 41, false))
            .unwrap();
        mp.add_transaction(make_tx(MIN_RELAY_FEE, 42, false))
            .unwrap();
        assert_eq!(mp.size(), 3);

        // High-fee tx: fee = 50_000, output = 50_000 (still > 0)
        let high_fee = make_tx(50_000, 43, false);
        mp.add_transaction(high_fee).unwrap();
        assert_eq!(mp.size(), 3);
    }

    #[test]
    fn test_recommended_fee_rate_empty() {
        let mp = Mempool::new(100);
        assert_eq!(mp.recommended_fee_rate(), mp.min_fee_rate());
    }

    #[test]
    fn test_total_fees() {
        let mut mp = Mempool::new(100);
        mp.add_transaction(make_tx(MIN_RELAY_FEE, 50, false))
            .unwrap();
        mp.add_transaction(make_tx(MIN_RELAY_FEE * 2, 51, false))
            .unwrap();
        assert_eq!(mp.total_fees(), MIN_RELAY_FEE * 3);
    }

    #[test]
    fn test_remove_transaction() {
        let mut mp = Mempool::new(100);
        let tx = make_tx(MIN_RELAY_FEE, 60, false);
        let txid = tx.txid();
        mp.add_transaction(tx).unwrap();
        mp.remove_transaction(&txid);
        assert_eq!(mp.size(), 0);
    }

    #[test]
    fn test_conflict_detection_scales_without_full_rescan() {
        let mut mp = Mempool::new(10_000);
        // Fill the mempool with distinct transactions.
        for i in 0..5_000u64 {
            let mut tx = make_tx(MIN_RELAY_FEE, 100, false);
            let mut prev = [0u8; 32];
            prev[..8].copy_from_slice(&i.to_le_bytes());
            tx.inputs[0].prev_txid = prev;
            mp.add_transaction(tx).unwrap();
        }
        assert_eq!(mp.size(), 5_000);

        // A transaction spending one of those inputs must be detected as a
        // conflict. This is O(1) with the spent-input index.
        let mut conflicting = make_tx(MIN_RELAY_FEE * 10, 100, false);
        let mut prev = [0u8; 32];
        prev[..8].copy_from_slice(&42u64.to_le_bytes());
        conflicting.inputs[0].prev_txid = prev;
        let conflict = mp.find_conflicts(&conflicting);
        assert!(!conflict.is_empty(), "conflicting input must be detected");

        // After removing the owner, the same input is no longer conflicted.
        let owner_txid = conflict[0];
        mp.remove_transaction(&owner_txid);
        assert!(mp.find_conflicts(&conflicting).is_empty());
    }

    #[test]
    fn test_handle_confirmed_block_removes_and_evicts() {
        let mut mp = Mempool::new(100);

        // T1 spends outpoint A=([1u8;32],0).
        let t1 = make_tx(2000, 1, false);
        let t1_txid = t1.txid();
        let outpoint_a = ([1u8; 32], 0);
        mp.add_transaction_with_fee(t1, 2000).unwrap();

        // T3 spends outpoint B=([7u8;32],5) — unrelated to T1.
        let mut t3 = make_tx(3000, 3, false);
        t3.inputs[0].prev_txid = [7u8; 32];
        t3.inputs[0].prev_vout = 5;
        let t3_txid = t3.txid();
        mp.add_transaction_with_fee(t3, 3000).unwrap();

        assert!(mp.get_transaction(&t1_txid).is_some());
        assert!(mp.get_transaction(&t3_txid).is_some());

        // A block confirms T1 and also consumes outpoint B (via another tx).
        mp.handle_confirmed_block(&[t1_txid], &[outpoint_a, ([7u8; 32], 5)]);

        assert!(
            mp.get_transaction(&t1_txid).is_none(),
            "confirmed tx must leave mempool"
        );
        assert!(
            mp.get_transaction(&t3_txid).is_none(),
            "entry spending a confirmed output must be evicted"
        );
        assert!(!mp.spent_inputs.contains_key(&outpoint_a));
        assert!(!mp.spent_inputs.contains_key(&([7u8; 32], 5)));
    }

    fn make_claim_tx(address: &str) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: 1_000_000,
                script_pubkey: vec![0x76, 0xa9, 0x14, 0x00, 0x88, 0xac],
            }],
            lock_time: 0,
            claim_address: Some(address.to_string()),
            claim_signature: Some(vec![0x1B; 65]),
            auth: Vec::new(),
        }
    }

    #[test]
    fn test_legacy_claim_admitted_without_fee() {
        let mut mp = Mempool::new(100);
        let tx = make_claim_tx("VTestClaimAddr1");
        // Claims spend snapshot outputs (no inputs) so fee is 0 — must not
        // be rejected by the relay fee floor.
        mp.add_transaction(tx).unwrap();
        assert_eq!(mp.size(), 1);
    }

    #[test]
    fn test_evict_stale_removes_only_old_entries() {
        let mut mp = Mempool::new(100);
        let now = 1_000_000u64;

        let fresh = make_tx(MIN_RELAY_FEE, 1, false);
        let fresh_txid = fresh.txid();
        mp.add_transaction_with_fee(fresh, MIN_RELAY_FEE).unwrap();
        // Backdate the received_at of the fresh entry to simulate age.
        mp.entries.get_mut(&fresh_txid).unwrap().received_at = now - 49 * 60 * 60;

        let claim = make_claim_tx("VTestClaimAddr2");
        let claim_txid = claim.txid();
        mp.add_transaction(claim).unwrap();
        mp.entries.get_mut(&claim_txid).unwrap().received_at = now - 47 * 60 * 60;

        let evicted = mp.evict_stale(now);
        assert_eq!(evicted, 1);
        assert!(
            mp.get_transaction(&fresh_txid).is_none(),
            "stale tx evicted"
        );
        assert!(
            mp.get_transaction(&claim_txid).is_some(),
            "fresh tx retained"
        );
        // spent_inputs cleaned up for the evicted entry
        assert!(
            !mp.spent_inputs.contains_key(&([1u8; 32], 0)),
            "evicted entry must release its spent-input reservation"
        );
    }
    /// Capacity eviction must also remove descendants of the evicted entry:
    /// orphans spend a non-existent parent's outputs, can never confirm, and
    /// would occupy capacity until the TTL (attacker: pair a low-fee tx with
    /// a child to permanently consume slots).
    #[test]
    fn test_capacity_eviction_removes_descendants() {
        let mut mp = Mempool::new(2);

        // Parent (low fee) at capacity.
        let parent = make_tx(MIN_RELAY_FEE, 70, false);
        let parent_txid = parent.txid();
        mp.add_transaction(parent).unwrap();

        // Child spends the parent's output at a strictly higher fee rate so
        // the parent is deterministically the lowest-fee-rate entry (ties in
        // min_by_key are resolved by HashMap order, which is random).
        let mut child = make_tx(MIN_RELAY_FEE * 2, 71, false);
        child.inputs[0].prev_txid = parent_txid;
        child.inputs[0].prev_vout = 0;
        let child_txid = child.txid();
        mp.add_transaction(child).unwrap();
        assert_eq!(mp.size(), 2);

        // A higher-fee tx arrives; the parent is the lowest-fee-rate entry
        // and gets evicted. The child must go with it.
        let high_fee = make_tx(50_000, 72, false);
        mp.add_transaction(high_fee).unwrap();

        assert!(
            mp.get_transaction(&parent_txid).is_none(),
            "parent must be evicted"
        );
        assert!(
            mp.get_transaction(&child_txid).is_none(),
            "child must be evicted with its parent (orphan prevention)"
        );
        assert_eq!(mp.size(), 1);
    }

    #[test]
    fn test_byte_budget_bounds_memory() {
        // Count cap is generous; the byte budget must be the binding limit.
        let mut mp = Mempool::with_byte_limit(10_000, 300);
        // Each tx serializes to well under 300 bytes; admit a few.
        let mut admitted = 0;
        for i in 0..20u8 {
            let tx = make_tx(MIN_RELAY_FEE * (i as u64 + 1), i as usize + 1, false);
            if mp.add_transaction(tx).is_ok() {
                admitted += 1;
            }
        }
        assert!(admitted > 0, "at least one tx must fit");
        assert!(
            mp.total_bytes() <= 300,
            "mempool bytes {} must stay within the 300-byte budget",
            mp.total_bytes()
        );
        assert!(mp.size() < 20, "byte budget must have rejected some txs");
    }

    #[test]
    fn test_oversized_tx_rejected() {
        let mut mp = Mempool::with_byte_limit(10_000, 100);
        // A tx whose serialized size exceeds the whole budget.
        let mut tx = make_tx(MIN_RELAY_FEE, 1, false);
        tx.outputs[0].script_pubkey = vec![0u8; 500];
        assert!(mp.add_transaction(tx).is_err());
        assert_eq!(mp.size(), 0);
    }

    #[test]
    fn test_get_transactions_orders_parent_before_child() {
        let mut mp = Mempool::new(100);
        // Parent at a LOW fee rate, child at a HIGH fee rate: fee ordering
        // alone would put the child first.
        let parent = make_tx(MIN_RELAY_FEE, 200, false);
        let parent_txid = parent.txid();
        mp.add_transaction(parent).unwrap();

        let mut child = make_tx(MIN_RELAY_FEE * 10, 201, false);
        child.inputs[0].prev_txid = parent_txid;
        child.inputs[0].prev_vout = 0;
        let child_txid = child.txid();
        mp.add_transaction(child).unwrap();

        let ordered = mp.get_transactions();
        let parent_pos = ordered.iter().position(|t| t.txid() == parent_txid);
        let child_pos = ordered.iter().position(|t| t.txid() == child_txid);
        assert!(
            parent_pos < child_pos,
            "parent must precede child despite the child's higher fee rate"
        );
    }

    #[test]
    fn test_conflicting_legacy_claims_rejected() {
        // Claims have no inputs, so spent-input conflict detection cannot see
        // them. Two claims for the same address must not both be admitted:
        // only one can ever confirm.
        let mut mp = Mempool::new(100);
        // `sig` varies the txid so the two claims are genuinely distinct
        // (identical bytes would be the same txid, i.e. a retry).
        let claim = |addr: &str, value: u64, sig: u8| Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: vec![TxOutput {
                value,
                script_pubkey: vec![0x76, 0xa9, 0x14, 0x00, 0x88, 0xac],
            }],
            lock_time: 0,
            claim_address: Some(addr.to_string()),
            claim_signature: Some(vec![sig; 65]),
            auth: Vec::new(),
        };

        mp.add_transaction(claim("VAddrOne", 1_000, 1)).unwrap();
        // A competing claim for the same address is rejected.
        let err = mp.add_transaction(claim("VAddrOne", 1_000, 2)).unwrap_err();
        assert!(err.to_string().contains("already pending"), "got: {err}");
        // A claim for a different address is fine.
        mp.add_transaction(claim("VAddrTwo", 1_000, 3)).unwrap();
        assert_eq!(mp.size(), 2);

        // Once the first claim leaves the mempool, the address is free again.
        let first = claim("VAddrOne", 1_000, 1).txid();
        mp.remove_transaction(&first);
        mp.add_transaction(claim("VAddrOne", 1_000, 4)).unwrap();
    }

    #[test]
    fn test_duplicate_inputs_rejected() {
        let mut tx = make_tx(MIN_RELAY_FEE, 1, false);
        tx.inputs.push(tx.inputs[0].clone());
        assert!(
            crate::consensus::validate_transaction(&tx).is_err(),
            "a tx spending the same outpoint twice must be rejected"
        );
    }
    #[test]
    fn fee_estimates_are_monotonic_and_bounded() {
        let mp = Mempool::new(10_000);
        let est = mp.fee_estimates();
        assert_eq!(est.len(), 4);
        // Targets present and ordered.
        assert_eq!(est[0].0, 1);
        assert_eq!(est[3].0, 6);
        // Monotonic: a faster target is never cheaper.
        for w in est.windows(2) {
            assert!(w[0].1 >= w[1].1, "non-monotonic: {est:?}");
        }
        // Bounded below by the minimum fee rate.
        let min = mp.min_fee_rate();
        for (_, rate) in &est {
            assert!(*rate >= min, "below min fee rate: {est:?}");
        }
    }
}
