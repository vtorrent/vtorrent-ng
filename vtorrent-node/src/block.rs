/// Block and transaction data structures for the vTorrent 2.0 chain.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A transaction input.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxInput {
    /// The previous output being spent (txid + vout).
    pub prev_txid: [u8; 32],
    pub prev_vout: u32,
    /// The scriptSig (signature + pubkey for P2PKH).
    pub script_sig: Vec<u8>,
    /// Sequence number (0xFFFFFFFF for standard).
    pub sequence: u32,
}

/// A transaction output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxOutput {
    /// Amount in satoshis.
    pub value: u64,
    /// The scriptPubKey.
    pub script_pubkey: Vec<u8>,
}

/// Transaction type flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TxType {
    /// Standard coin transfer.
    Standard = 0,
    /// Coinbase (block reward).
    Coinbase = 1,
    /// Proof-of-Stake coinstake.
    Coinstake = 2,
    /// Legacy VTR claim transaction (special type for migration).
    LegacyClaim = 3,
    /// Atomic swap HTLC (for the built-in DEX).
    AtomicSwap = 4,
    /// Torrent incentive payment.
    TorrentIncentive = 5,
}

/// A post-quantum authorisation witness.
///
/// Defined in `vtorrent-script` so the node and SPV transaction mirrors share
/// one wire layout. ML-DSA-65 public keys and signatures are 1,952 and 3,309
/// bytes, far beyond the 520-byte limit for a script push, so they travel
/// beside the script and `OP_CHECKSIG_PQ <index>` selects the entry that
/// authorises the input.
pub use vtorrent_script::AuthWitness;

/// Oldest transaction version accepted by consensus.
pub const TX_VERSION_MIN: u32 = 1;

/// Transaction version that permits ML-DSA authorisation witnesses.
pub const TX_VERSION_PQ: u32 = 2;

/// Highest transaction version accepted by this build.
pub const TX_VERSION_MAX: u32 = TX_VERSION_PQ;

/// A transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transaction {
    /// Transaction version.
    pub version: u32,
    /// Transaction type.
    pub tx_type: TxType,
    /// Transaction inputs.
    pub inputs: Vec<TxInput>,
    /// Transaction outputs.
    pub outputs: Vec<TxOutput>,
    /// Lock time.
    pub lock_time: u32,
    /// For LegacyClaim: the legacy address being claimed.
    pub claim_address: Option<String>,
    /// For LegacyClaim: the signature proving ownership of the legacy key.
    pub claim_signature: Option<Vec<u8>>,
    /// Post-quantum authorisations, referenced by `OP_CHECKSIG_PQ`.
    ///
    /// Always encoded, including when empty: the bincode length prefix is part
    /// of every transaction. There is no byte-compatible pre-PQ encoding,
    /// because the chain has not launched; `version` marks the semantic change
    /// but does not change the field list.
    #[serde(default)]
    pub auth: Vec<AuthWitness>,
}

impl Transaction {
    /// Compute the transaction hash (txid).
    pub fn txid(&self) -> [u8; 32] {
        let serialized = bincode::serialize(self).unwrap_or_else(|e| {
            tracing::warn!("txid serialization failed: {}", e);
            Vec::new()
        });
        let first = Sha256::digest(&serialized);
        let second = Sha256::digest(first);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&second);
        hash
    }

    /// Count signature operations in this transaction using the legacy
    /// `GetLegacySigOpCount` rules: scriptSig plus every output scriptPubKey,
    /// with `OP_CHECKMULTISIG` assumed to carry 20 keys unless counted
    /// accurately.
    pub fn legacy_sigop_count(&self) -> usize {
        let mut count = 0usize;
        for input in &self.inputs {
            count = count.saturating_add(vtorrent_script::standard::count_sigops_raw(
                &input.script_sig,
                false,
            ));
        }
        for output in &self.outputs {
            count = count.saturating_add(vtorrent_script::standard::count_sigops_raw(
                &output.script_pubkey,
                false,
            ));
        }
        count
    }

    /// Compute the SIGHASH_ALL signature hash for a single input.
    ///
    /// This is the canonical message that both the wallet (when signing) and
    /// the chain (when verifying via the script engine) must use. It is
    /// `SHA256d(bincode(tx with all scriptSigs cleared except the input's,
    /// which is set to `subscript`) + SIGHASH_ALL(1u32 LE))`.
    ///
    /// **Optimized**: hashes incrementally from the transaction fields instead
    /// of cloning the entire `Transaction` and serializing via bincode.  This
    /// avoids one heap allocation and O(n) memcpy per input verification.
    /// The output is bit-identical to the original bincode-based implementation.
    pub fn sighash(&self, input_index: usize, subscript: &[u8]) -> [u8; 32] {
        use sha2::Digest;
        // An out-of-range index silently commits to an empty subscript for
        // every input, masking caller bugs with a "valid" hash. Fail loudly
        // in debug builds; in release the behavior is unchanged.
        debug_assert!(
            input_index < self.inputs.len(),
            "sighash input_index {} out of range ({} inputs)",
            input_index,
            self.inputs.len()
        );
        let mut h = Sha256::new();

        // bincode 1.x default: little-endian integers, u64 length prefix for Vec.
        // Enum variants are serialized as u32 LE.
        h.update(self.version.to_le_bytes());
        h.update((self.tx_type as u32).to_le_bytes());
        h.update((self.inputs.len() as u64).to_le_bytes());
        for (i, inp) in self.inputs.iter().enumerate() {
            h.update(inp.prev_txid);
            h.update(inp.prev_vout.to_le_bytes());
            let sig = if i == input_index {
                subscript
            } else {
                &[] as &[u8]
            };
            h.update((sig.len() as u64).to_le_bytes());
            h.update(sig);
            h.update(inp.sequence.to_le_bytes());
        }
        h.update((self.outputs.len() as u64).to_le_bytes());
        for out in &self.outputs {
            h.update(out.value.to_le_bytes());
            h.update((out.script_pubkey.len() as u64).to_le_bytes());
            h.update(&out.script_pubkey);
        }
        h.update(self.lock_time.to_le_bytes());
        match &self.claim_address {
            None => h.update([0u8]),
            Some(addr) => {
                h.update([1u8]);
                let bytes = addr.as_bytes();
                h.update((bytes.len() as u64).to_le_bytes());
                h.update(bytes);
            }
        }
        match &self.claim_signature {
            None => h.update([0u8]),
            Some(sig) => {
                h.update([1u8]);
                h.update((sig.len() as u64).to_le_bytes());
                h.update(sig);
            }
        }

        // Commit to the authorisation witness set exactly as bincode encodes
        // it, with one deliberate exception: every signature is replaced by an
        // empty vector. A signature cannot cover itself, and hashing the real
        // signatures would make signing circular. Public keys, their order and
        // the witness count are signed; the signatures are committed by the
        // txid instead.
        h.update((self.auth.len() as u64).to_le_bytes());
        for witness in &self.auth {
            h.update((witness.public_key.len() as u64).to_le_bytes());
            h.update(&witness.public_key);
            h.update(0u64.to_le_bytes());
        }
        // SIGHASH_ALL suffix
        h.update(1u32.to_le_bytes());

        let h1 = h.finalize();
        let h2 = Sha256::digest(h1);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&h2);
        hash
    }

    /// Check if this is a coinbase transaction.
    pub fn is_coinbase(&self) -> bool {
        self.tx_type == TxType::Coinbase
    }

    /// Check if this is a coinstake transaction.
    pub fn is_coinstake(&self) -> bool {
        self.tx_type == TxType::Coinstake
    }

    /// Check if this is a legacy claim transaction.
    pub fn is_legacy_claim(&self) -> bool {
        self.tx_type == TxType::LegacyClaim
    }

    /// Get the total output value, saturating on overflow.
    pub fn total_output(&self) -> u64 {
        self.outputs
            .iter()
            .fold(0u64, |acc, o| acc.saturating_add(o.value))
    }

    /// Compute the fee paid by this transaction.
    ///
    /// For standard transactions, fee = total_input - total_output.
    /// Since input values require UTXO lookup, we approximate using a
    /// fixed 100_000 sat assumed input per input for mempool purposes.
    /// Callers with UTXO access should compute the real fee themselves.
    ///
    /// For coinbase/coinstake/claim transactions, fee is always 0.
    pub fn fee_sats(&self) -> u64 {
        if self.is_coinbase() || self.is_coinstake() || self.is_legacy_claim() {
            return 0;
        }
        let assumed_input: u64 = self.inputs.len() as u64 * 100_000;
        let total_out = self.total_output();
        assumed_input.saturating_sub(total_out)
    }

    /// Returns the approximate serialized size of this transaction in bytes.
    pub fn serialized_size(&self) -> usize {
        bincode::serialized_size(self).unwrap_or(0) as usize
    }

    /// Returns true if this transaction signals Replace-By-Fee (BIP-125).
    ///
    /// A transaction signals RBF if any input has a sequence number < 0xFFFFFFFE.
    pub fn signals_rbf(&self) -> bool {
        self.inputs.iter().any(|i| i.sequence < 0xFFFFFFFE)
    }

    /// Returns the transaction type as a string.
    pub fn type_str(&self) -> &'static str {
        match self.tx_type {
            TxType::Standard => "transfer",
            TxType::Coinbase => "coinbase",
            TxType::Coinstake => "coinstake",
            TxType::LegacyClaim => "legacy_claim",
            TxType::AtomicSwap => "atomic_swap",
            TxType::TorrentIncentive => "torrent_incentive",
        }
    }
}

/// Serialized block framing: 120-byte header plus the transaction-vector
/// length prefix. Block templates must budget for this in addition to the
/// transaction payload.
pub const BLOCK_FRAMING_BYTES: usize = 128;

/// A block header.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockHeader {
    /// Block version.
    pub version: u32,
    /// Hash of the previous block.
    pub prev_block_hash: [u8; 32],
    /// Merkle root of all transactions.
    pub merkle_root: [u8; 32],
    /// UTXO set commitment (Merkle root over sorted UTXO leaves after this block).
    pub utxo_root: [u8; 32],
    /// Unix timestamp.
    pub timestamp: u32,
    /// Difficulty target (nBits).
    pub bits: u32,
    /// Nonce (for PoW blocks; 0 for PoS blocks).
    pub nonce: u32,
    /// For PoS blocks: the stake modifier.
    pub stake_modifier: u64,
}

impl BlockHeader {
    /// Compute the block hash (SHA256d of the serialized header).
    pub fn hash(&self) -> [u8; 32] {
        let serialized = bincode::serialize(self).unwrap_or_else(|e| {
            tracing::warn!("block header serialization failed: {}", e);
            Vec::new()
        });
        let first = Sha256::digest(&serialized);
        let second = Sha256::digest(first);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&second);
        hash
    }

    /// Check if this is a Proof-of-Stake block (nonce == 0 and has coinstake tx).
    pub fn is_pos(&self) -> bool {
        self.nonce == 0
    }
}

/// A full block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    /// The block header.
    pub header: BlockHeader,
    /// The transactions in this block.
    pub transactions: Vec<Transaction>,
}

/// Compute a Merkle root from pre-computed transaction IDs.
///
/// Uses in-place reduction: the result is written back into `txids[0]` and
/// returned.  `txids` is treated as scratch space and is **not** preserved.
/// For an odd count the last hash is duplicated to reach an even count.
pub fn compute_merkle_root_from_txids(txids: &mut [[u8; 32]]) -> [u8; 32] {
    let mut len = txids.len();
    if len == 0 {
        return [0u8; 32];
    }
    // Ensure capacity for odd-length duplication.  If the caller provided
    // exactly `len` slots and `len` is odd, we need one extra slot to
    // duplicate the last hash.  We reallocate in this rare case rather
    // than requiring callers to always over-allocate.
    let mut buf: Vec<[u8; 32]> = Vec::with_capacity(len + 1);
    buf.extend_from_slice(txids);
    let mut combined = [0u8; 64];
    while len > 1 {
        if len & 1 == 1 {
            let duplicate = buf[len - 1];
            if buf.len() == len {
                buf.push(duplicate);
            } else {
                buf[len] = duplicate;
            }
            len += 1;
        }
        let half = len / 2;
        for i in 0..half {
            combined[..32].copy_from_slice(&buf[i * 2]);
            combined[32..].copy_from_slice(&buf[i * 2 + 1]);
            let first = Sha256::digest(combined);
            let second = Sha256::digest(first);
            buf[i].copy_from_slice(&second);
        }
        len = half;
    }
    buf[0]
}

/// Compute the leaf hash for a UTXO commitment.
///
/// Leaf preimage: SHA256d(txid || vout LE || value LE || varint(script.len) || script || height LE || timestamp LE)
/// Whether an output belongs in the UTXO set (and thus the commitment).
///
/// Data-carrier `OP_RETURN` outputs are excluded — they can never be spent or
/// staked, so including them only bloats the set and the commitment. **The
/// genesis legacy-distribution outputs are also `OP_RETURN`** (claim markers,
/// `genesis.rs:88-93`) and are part of the genesis commitment, so they are
/// **retained** (height 0, `LegacyClaim` tx); excluding them would fork.
///
/// **Both** the chain apply path and the staking producer must use this same
/// predicate, or the producer's `utxo_root` will not match the chain's.
/// See `docs/op-return-utxo-exclusion-design.md`.
pub fn is_utxo_eligible(output: &crate::block::TxOutput, tx: &Transaction, height: u32) -> bool {
    let is_op_return = matches!(
        vtorrent_script::Script::from_bytes(output.script_pubkey.clone())
            .map(|s| vtorrent_script::classify_script(&s)),
        Ok(vtorrent_script::ScriptType::OpReturn)
    );
    if !is_op_return {
        return true;
    }
    // Retain the genesis legacy-distribution OP_RETURN claim markers; exclude
    // every other (data-carrier) OP_RETURN.
    height == 0 && tx.is_legacy_claim()
}

/// Cold-staking security rule (R1): a coinstake spending a P2CS input must
/// re-lock **all value** to the same P2CS script.
///
/// Returns the amount redirected away from the P2CS script (0 = valid). The
/// empty marker output (value 0) is exempt. If the staked script is not P2CS,
/// returns 0 (the rule does not apply). See
/// `docs/cold-staking-p2cs-design.md`.
pub fn p2cs_redirected_value(staked_script: &[u8], outputs: &[TxOutput]) -> u64 {
    p2cs_redirected_value_with_redeem(staked_script, staked_script, outputs)
}

/// Like [`p2cs_redirected_value`], but classifies `p2cs_script` (the redeem
/// script for a P2SH-wrapped P2CS UTXO) while comparing outputs against
/// `staked_script` (the UTXO's actual scriptPubKey).
pub fn p2cs_redirected_value_with_redeem(
    staked_script: &[u8],
    p2cs_script: &[u8],
    outputs: &[TxOutput],
) -> u64 {
    let Ok(script) = vtorrent_script::Script::from_bytes(p2cs_script.to_vec()) else {
        return 0;
    };
    if !matches!(
        vtorrent_script::classify_script(&script),
        vtorrent_script::ScriptType::P2CS { .. } | vtorrent_script::ScriptType::P2PQCS { .. }
    ) {
        return 0;
    }
    outputs
        .iter()
        .filter(|o| o.value > 0 && o.script_pubkey != staked_script)
        .map(|o| o.value)
        .fold(0u64, u64::saturating_add)
}

pub fn hash_utxo(utxo: &crate::chain::Utxo) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(utxo.txid);
    h.update(utxo.vout.to_le_bytes());
    h.update(utxo.value.to_le_bytes());
    let len = utxo.script_pubkey.len() as u64;
    if len < 0xfd {
        h.update([len as u8]);
    } else if len <= 0xffff {
        h.update([0xfd]);
        h.update((len as u16).to_le_bytes());
    } else if len <= 0xffff_ffff {
        h.update([0xfe]);
        h.update((len as u32).to_le_bytes());
    } else {
        h.update([0xff]);
        h.update(len.to_le_bytes());
    }
    h.update(&utxo.script_pubkey);
    h.update(utxo.height.to_le_bytes());
    h.update(utxo.timestamp.to_le_bytes());
    let first = h.finalize();
    let second = Sha256::digest(first);
    let mut out = [0u8; 32];
    out.copy_from_slice(&second);
    out
}

/// Compute the UTXO commitment root over a sorted UTXO set.
///
/// Leaves are `hash_utxo` of each UTXO sorted by (txid, vout).
/// Empty set yields [0;32].
pub fn compute_utxo_root_sorted(utxos: &[crate::chain::Utxo]) -> [u8; 32] {
    if utxos.is_empty() {
        return [0u8; 32];
    }
    let mut sorted = utxos.to_vec();
    sorted.sort_by(|a, b| a.txid.cmp(&b.txid).then(a.vout.cmp(&b.vout)));
    let mut leaves: Vec<[u8; 32]> = sorted.iter().map(hash_utxo).collect();
    compute_merkle_root_from_txids(&mut leaves)
}

pub fn compute_utxo_root_ordered<'a>(
    utxos: impl IntoIterator<Item = &'a crate::chain::Utxo>,
) -> [u8; 32] {
    let mut leaves: Vec<[u8; 32]> = utxos.into_iter().map(hash_utxo).collect();
    compute_merkle_root_from_txids(&mut leaves)
}

/// Alias for `compute_utxo_root_sorted` (canonical).
pub fn compute_utxo_root(utxos: &[crate::chain::Utxo]) -> [u8; 32] {
    compute_utxo_root_sorted(utxos)
}

impl Block {
    /// Compute the block hash.
    pub fn hash(&self) -> [u8; 32] {
        self.header.hash()
    }

    /// Compute the Merkle root of all transactions.
    pub fn compute_merkle_root(&self) -> [u8; 32] {
        let mut txids: Vec<[u8; 32]> = self.transactions.iter().map(|tx| tx.txid()).collect();
        compute_merkle_root_from_txids(&mut txids)
    }

    /// Get the height of this block (stored in the coinbase tx's lock_time for PoW,
    /// or in the coinstake for PoS — simplified here).
    pub fn height(&self) -> u32 {
        self.transactions
            .first()
            .map(|tx| tx.lock_time)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merkle_root_single_tx() {
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: 100,
                script_pubkey: vec![],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: [0u8; 32],
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 0,
                bits: 0,
                nonce: 0,
                stake_modifier: 0,
            },
            transactions: vec![tx.clone()],
        };
        let root = block.compute_merkle_root();
        assert_eq!(root, tx.txid()); // Single tx: merkle root = txid
    }

    #[test]
    fn test_merkle_root_odd_levels_matches_spv_tree() {
        let hashes: Vec<[u8; 32]> = (0..7).map(|n| [n; 32]).collect();
        let expected = vtorrent_spv::MerkleTree::build(&hashes).root();
        let mut scratch = hashes;
        assert_eq!(compute_merkle_root_from_txids(&mut scratch), expected);
    }

    #[test]
    fn test_block_hash_deterministic() {
        let header = BlockHeader {
            version: 1,
            prev_block_hash: [0u8; 32],
            merkle_root: [0u8; 32],
            utxo_root: [0u8; 32],
            timestamp: 1700000000,
            bits: 0x1d00ffff,
            nonce: 42,
            stake_modifier: 0,
        };
        let h1 = header.hash();
        let h2 = header.hash();
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_sighash_matches_bincode_reference() {
        use sha2::Digest;

        let subscript = vec![
            0x76, 0xa9, 0x14, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
            0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0x88, 0xac,
        ];

        let tx = Transaction {
            version: 2,
            tx_type: TxType::Standard,
            inputs: vec![
                TxInput {
                    prev_txid: [0xAA; 32],
                    prev_vout: 0,
                    script_sig: vec![0x51, 0x52],
                    sequence: 0xFFFFFFFF,
                },
                TxInput {
                    prev_txid: [0xBB; 32],
                    prev_vout: 1,
                    script_sig: vec![0x53],
                    sequence: 0xFFFFFFFE,
                },
            ],
            outputs: vec![
                TxOutput {
                    value: 500_000_000,
                    script_pubkey: vec![
                        0x76, 0xa9, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x88, 0xac,
                    ],
                },
                TxOutput {
                    value: 100_000_000,
                    script_pubkey: vec![
                        0x76, 0xa9, 0x14, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x88, 0xac,
                    ],
                },
            ],
            lock_time: 1700000000,
            claim_address: Some("VTestAddr123".into()),
            claim_signature: Some(vec![0xDE, 0xAD]),
            auth: Vec::new(),
        };

        // Dump bincode format to understand the encoding
        let mut tx_copy = tx.clone();
        for (i, inp) in tx_copy.inputs.iter_mut().enumerate() {
            if i == 0 {
                inp.script_sig = subscript.clone();
            } else {
                inp.script_sig = Vec::new();
            }
        }

        // Reference: the original bincode-based implementation
        fn sighash_reference(tx: &Transaction, input_index: usize, subscript: &[u8]) -> [u8; 32] {
            let mut tx_copy = tx.clone();
            for (i, inp) in tx_copy.inputs.iter_mut().enumerate() {
                if i == input_index {
                    inp.script_sig = subscript.to_vec();
                } else {
                    inp.script_sig = Vec::new();
                }
            }
            let mut data = bincode::serialize(&tx_copy).unwrap_or_default();
            data.extend_from_slice(&1u32.to_le_bytes());
            let h1 = Sha256::digest(&data);
            let h2 = Sha256::digest(h1);
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&h2);
            hash
        }

        // Compare for both inputs and with None fields
        for idx in 0..tx.inputs.len() {
            let old = sighash_reference(&tx, idx, &subscript);
            let new = tx.sighash(idx, &subscript);
            if old != new {
                eprintln!("MISMATCH at input {}", idx);
                eprintln!("  old: {:02x?}", old);
                eprintln!("  new: {:02x?}", new);
            }
            assert_eq!(old, new, "sighash mismatch for input {}", idx);
        }

        // Also test with None claim fields
        let tx_no_claim = Transaction {
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
            ..tx
        };
        let old = sighash_reference(&tx_no_claim, 0, &subscript);
        let new = tx_no_claim.sighash(0, &subscript);
        assert_eq!(old, new, "sighash mismatch for None claim fields");
    }

    #[test]
    fn test_serialized_size_includes_claim_fields() {
        let base = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: 1_000,
                script_pubkey: vec![0x76, 0xa9, 0x14, 0x00, 0x88, 0xac],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let base_size = base.serialized_size();

        let claim = Transaction {
            tx_type: TxType::LegacyClaim,
            claim_address: Some("VTestAddr123".into()),
            claim_signature: Some(vec![0xDE; 65]),
            auth: Vec::new(),
            ..base
        };
        let claim_size = claim.serialized_size();

        assert!(claim_size > base_size, "claim fields must affect wire size");
        assert_eq!(
            claim_size,
            bincode::serialized_size(&claim).unwrap() as usize,
            "serialized_size must match the wire encoding"
        );
    }

    #[test]
    fn block_framing_bytes_matches_the_wire_encoding() {
        let block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: [0; 32],
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp: 0,
                bits: 0,
                nonce: 0,
                stake_modifier: 0,
            },
            transactions: Vec::new(),
        };
        assert_eq!(
            bincode::serialized_size(&block).unwrap() as usize,
            BLOCK_FRAMING_BYTES
        );
    }

    #[test]
    fn test_block_header_hash_includes_utxo_root() {
        let h1 = BlockHeader {
            version: 2,
            prev_block_hash: [1u8; 32],
            merkle_root: [2u8; 32],
            utxo_root: [3u8; 32],
            timestamp: 1_700_000_001,
            bits: 0x1e0fffff,
            nonce: 0,
            stake_modifier: 99,
        };
        let mut h2 = h1.clone();
        h2.utxo_root = [4u8; 32];
        assert_ne!(h1.hash(), h2.hash(), "utxo_root must affect header hash");
    }
    #[test]
    fn is_utxo_eligible_excludes_data_carriers_but_keeps_genesis_distribution() {
        use crate::block::{Transaction, TxOutput, TxType};

        let opret = vtorrent_script::build_op_return(b"hello").unwrap();
        let out = TxOutput {
            value: 0,
            script_pubkey: opret.as_bytes().to_vec(),
        };

        // A data-carrier OP_RETURN in a normal tx is excluded.
        let normal = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![],
            outputs: vec![out.clone()],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert!(
            !is_utxo_eligible(&out, &normal, 5),
            "data-carrier OP_RETURN excluded"
        );

        // The genesis legacy-distribution OP_RETURN claim marker is retained.
        let claim = Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: vec![out.clone()],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert!(
            is_utxo_eligible(&out, &claim, 0),
            "genesis distribution retained"
        );

        // A normal P2PKH output is always eligible.
        let p2pkh = vtorrent_script::standard::build_p2pkh(&[0u8; 20]).unwrap();
        let ok = TxOutput {
            value: 1_000,
            script_pubkey: p2pkh.as_bytes().to_vec(),
        };
        assert!(is_utxo_eligible(&ok, &normal, 5));
    }
    #[test]
    fn p2cs_redirect_rule_blocks_stake_theft() {
        use crate::block::TxOutput;
        let staking = [0x11u8; 20];
        let spending = [0x22u8; 20];
        let p2cs = vtorrent_script::standard::build_p2cs(&staking, &spending, 0).unwrap();
        let p2cs_bytes = p2cs.as_bytes().to_vec();
        let attacker = vtorrent_script::standard::build_p2pkh(&[0xAAu8; 20]).unwrap();

        // Valid: marker (0) + full re-lock to P2CS.
        let ok = vec![
            TxOutput {
                value: 0,
                script_pubkey: Vec::new(),
            },
            TxOutput {
                value: 1000,
                script_pubkey: p2cs_bytes.clone(),
            },
        ];
        assert_eq!(p2cs_redirected_value(&p2cs_bytes, &ok), 0);

        // Attack: 1 sat to P2CS, the rest to the attacker -> redirected > 0.
        let attack = vec![
            TxOutput {
                value: 0,
                script_pubkey: Vec::new(),
            },
            TxOutput {
                value: 1,
                script_pubkey: p2cs_bytes.clone(),
            },
            TxOutput {
                value: 999,
                script_pubkey: attacker.as_bytes().to_vec(),
            },
        ];
        assert_eq!(p2cs_redirected_value(&p2cs_bytes, &attack), 999);

        // Non-P2CS staked script: rule does not apply.
        let p2pkh = vtorrent_script::standard::build_p2pkh(&[0x11u8; 20]).unwrap();
        assert_eq!(p2cs_redirected_value(p2pkh.as_bytes(), &attack), 0);
    }
}

#[cfg(test)]
fn fixture_v1() -> Transaction {
    Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: [0x11; 32],
            prev_vout: 7,
            script_sig: vec![0xaa, 0xbb],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: 123_456_789,
            script_pubkey: vec![0x76, 0xa9, 0x14, 0x22, 0x88, 0xac],
        }],
        lock_time: 42,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    }
}

#[test]
fn wire_format_carries_the_auth_field() {
    // An empty auth list still costs its 8-byte length prefix, so adding the
    // field moves every txid by construction: no encoding adds a field for
    // free and stays readable. That is acceptable *only* because the chain has
    // not launched — genesis is rebuilt from this format, so no holder data is
    // rehashed. Had this shipped after launch it would have been a hard fork.
    let encoded = bincode::serialize(&fixture_v1()).unwrap();
    assert_eq!(encoded.len(), 110, "the pinned length at this revision");
    let decoded: Transaction = bincode::deserialize(&encoded).unwrap();
    assert!(decoded.auth.is_empty());
}

#[test]
fn stage_one_sighash_is_pinned() {
    // Captured from the stage-one format: the empty auth length prefix is
    // committed even though there are no witnesses. The pre-PQ value was
    // f4d68e29b5d91c51c95011b074deecb971f20f6eec2bfdc8d194a5c2497eb421.
    assert_eq!(
        hex::encode(fixture_v1().sighash(0, &[0x76, 0xa9])),
        "0170068158ec23ee101550f1cc462fc50ee9f798e104cbcad6c29dabf1224375"
    );
}

#[cfg(test)]
fn fixture_v2() -> Transaction {
    let mut tx = fixture_v1();
    tx.version = 2;
    tx.auth = vec![AuthWitness {
        public_key: vec![0xAA; 8],
        signature: vec![0xBB; 16],
    }];
    tx
}

#[test]
fn version_two_round_trips_with_auth() {
    let tx = fixture_v2();
    let bytes = bincode::serialize(&tx).unwrap();
    let decoded: Transaction = bincode::deserialize(&bytes).unwrap();
    assert_eq!(decoded.auth, tx.auth);
    assert_eq!(decoded.txid(), tx.txid());
}

#[test]
fn version_two_txid_commits_to_auth() {
    let tx = fixture_v2();
    let mut other = tx.clone();
    other.auth[0].signature[0] ^= 0xff;
    assert_ne!(tx.txid(), other.txid());
}

#[test]
fn version_two_sighash_commits_to_auth() {
    let tx = fixture_v2();
    let mut other = tx.clone();
    other.auth[0].public_key[0] ^= 0xff;
    assert_ne!(
        tx.sighash(0, &[0x76, 0xa9]),
        other.sighash(0, &[0x76, 0xa9])
    );
}

#[test]
fn auth_signatures_do_not_change_the_sighash() {
    let tx = fixture_v2();
    let mut other = tx.clone();
    other.auth[0].signature[0] ^= 0xff;
    assert_ne!(tx.txid(), other.txid());
    assert_eq!(
        tx.sighash(0, &[0x76, 0xa9]),
        other.sighash(0, &[0x76, 0xa9])
    );
}

#[test]
fn auth_sighash_matches_the_cleared_signature_reference() {
    use sha2::Digest;

    let tx = fixture_v2();
    let subscript = [0x76u8, 0xa9];
    let mut copy = tx.clone();
    for input in &mut copy.inputs {
        input.script_sig.clear();
    }
    copy.inputs[0].script_sig = subscript.to_vec();
    for witness in &mut copy.auth {
        witness.signature.clear();
    }
    let mut data = bincode::serialize(&copy).unwrap();
    data.extend_from_slice(&1u32.to_le_bytes());
    let expected = Sha256::digest(Sha256::digest(&data));
    let mut expected_arr = [0u8; 32];
    expected_arr.copy_from_slice(&expected);
    assert_eq!(tx.sighash(0, &subscript), expected_arr);
}

#[test]
fn auth_changes_txid_and_sighash() {
    let with_auth = fixture_v2();
    let mut without_auth = with_auth.clone();
    without_auth.auth.clear();
    assert_ne!(with_auth.txid(), without_auth.txid());
    assert_ne!(
        with_auth.sighash(0, &[0x76, 0xa9]),
        without_auth.sighash(0, &[0x76, 0xa9])
    );
}

#[test]
fn version_one_and_two_do_not_share_an_encoding() {
    let v1 = fixture_v1();
    let v2 = fixture_v2();
    assert_ne!(
        bincode::serialize(&v1).unwrap(),
        bincode::serialize(&v2).unwrap()
    );
    assert_ne!(v1.txid(), v2.txid());
}
