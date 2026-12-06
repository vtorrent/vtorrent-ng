//! Lightweight SPV chain that stores only block headers (80 bytes each).
//!
//! An SPV client downloads only block headers and validates the chain of
//! hashes without executing transactions or maintaining a UTXO set. This
//! reduces storage from ~GB to ~MB even for a long chain.
//!
//! # Validation Rules
//! - Each header's `prev_hash` must match the hash of the previous header
//! - The chain must be monotonically increasing in height
//! - The Merkle root in the header is used to verify transaction inclusion proofs

use crate::error::{Result, SpvError};
use crate::merkle::MerkleProof;
use crate::stake::{
    check_stake_kernel, compute_pos_reward, compute_stake_modifier, hash_utxo, StakeProof,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// A compact block header (120 bytes on the wire, similar to Bitcoin plus UTXO commitment + stake modifier).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpvHeader {
    /// Block version.
    pub version: u32,
    /// Hash of the previous block header.
    pub prev_hash: [u8; 32],
    /// Merkle root of all transactions in the block.
    pub merkle_root: [u8; 32],
    /// UTXO set commitment (Merkle root over sorted UTXO leaves after this block).
    pub utxo_root: [u8; 32],
    /// Block timestamp (Unix seconds).
    pub timestamp: u32,
    /// Compact target / difficulty bits.
    pub bits: u32,
    /// Nonce (PoW) — 0 for PoS blocks.
    pub nonce: u32,
    /// For PoS blocks: the stake modifier.
    pub stake_modifier: u64,
    /// Block height (not part of the wire header but stored for convenience).
    pub height: u32,
}

impl SpvHeader {
    /// Compute the double-SHA256 hash of this header (mirrors BlockHeader::hash via bincode, but explicit).
    pub fn hash(&self) -> [u8; 32] {
        let mut buf = Vec::with_capacity(120);
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.extend_from_slice(&self.prev_hash);
        buf.extend_from_slice(&self.merkle_root);
        buf.extend_from_slice(&self.utxo_root);
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        buf.extend_from_slice(&self.bits.to_le_bytes());
        buf.extend_from_slice(&self.nonce.to_le_bytes());
        buf.extend_from_slice(&self.stake_modifier.to_le_bytes());
        let first = Sha256::digest(&buf);
        Sha256::digest(first).into()
    }

    /// Returns true if this is a PoS block, matching `vtorrent-node`.
    pub fn is_pos(&self) -> bool {
        self.nonce == 0
    }
}

/// Compute the work contributed by a single header from its compact `bits`.
///
/// Work is `2^256 / target`, the standard Bitcoin-style measure. A header with
/// a smaller target (higher difficulty) contributes more work. The result is
/// saturated to `u128::MAX` for absurdly small targets that would otherwise
/// overflow; such headers can only be produced by genuine extreme PoW because
/// [`hash_meets_target`] gates admission.
fn header_work(bits: u32) -> u128 {
    let exponent = bits >> 24;
    let mantissa = (bits & 0x00ff_ffff) as u128;
    if mantissa == 0 {
        return 0;
    }
    // target = mantissa * 2^(8*(exponent-3)), so
    // work = 2^256 / target = 2^(280 - 8*exponent) / mantissa.
    let shift = 280u32.saturating_sub(8 * exponent);
    if shift >= 128 {
        return u128::MAX;
    }
    (1u128 << shift) / mantissa
}

/// Check that a header hash meets the compact-target difficulty in `bits`.
///
/// Both the hash and the target are compared as little-endian 256-bit numbers
/// (Bitcoin convention: byte 0 is the least significant).
pub fn hash_meets_target(hash: &[u8; 32], bits: u32) -> bool {
    let exponent = (bits >> 24) as usize;
    let mantissa = bits & 0x00ff_ffff;
    if exponent == 0 || mantissa == 0 {
        return false;
    }
    // Build the target as a little-endian byte array.
    let mut target = [0u8; 32];
    if exponent <= 3 {
        let val = mantissa >> (8 * (3 - exponent));
        if val == 0 {
            return false;
        }
        target[0] = val as u8;
        target[1] = (val >> 8) as u8;
        target[2] = (val >> 16) as u8;
    } else {
        let shift_bytes = exponent - 3;
        let mb = mantissa.to_le_bytes();
        // Place the 24-bit mantissa at byte offset `shift_bytes`. Any non-zero
        // byte that would land at index >= 32 means the target exceeds 2^256:
        // that is a non-canonical (overflowing) target and must be rejected,
        // not treated as "every hash passes". Returning true here previously
        // let a peer fabricate zero-cost headers that passed the PoW check.
        for (i, b) in mb.iter().take(3).enumerate() {
            if *b == 0 {
                continue;
            }
            let idx = shift_bytes + i;
            if idx >= 32 {
                return false;
            }
            target[idx] = *b;
        }
    }
    // Compare hash ≤ target as little-endian numbers: scan from the most
    // significant byte down.
    for i in (0..32).rev() {
        match hash[i].cmp(&target[i]) {
            std::cmp::Ordering::Less => return true,
            std::cmp::Ordering::Greater => return false,
            std::cmp::Ordering::Equal => continue,
        }
    }
    true
}

fn verify_p2pkh_signature(
    coinstake: &crate::stake::Transaction,
    utxo: &crate::stake::SpvUtxo,
) -> Result<()> {
    use secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1};
    let script_sig = &coinstake.inputs[0].script_sig;
    if script_sig.len() < 2 {
        return Err(SpvError::HeaderValidation("script_sig too short".into()));
    }
    let len_sig = script_sig[0] as usize;
    if script_sig.len() < 1 + len_sig + 1 {
        return Err(SpvError::HeaderValidation(
            "script_sig truncated sig".into(),
        ));
    }
    let sig_bytes = &script_sig[1..1 + len_sig];
    if sig_bytes.is_empty() || sig_bytes[sig_bytes.len() - 1] != 0x01 {
        return Err(SpvError::HeaderValidation("missing SIGHASH_ALL".into()));
    }
    let der = &sig_bytes[..sig_bytes.len() - 1];
    let len_pk = script_sig[1 + len_sig] as usize;
    if script_sig.len() != 1 + len_sig + 1 + len_pk {
        return Err(SpvError::HeaderValidation("script_sig extra bytes".into()));
    }
    let pk_bytes = &script_sig[1 + len_sig + 1..];
    if pk_bytes.len() != len_pk {
        return Err(SpvError::HeaderValidation("pubkey length mismatch".into()));
    }
    let sighash = coinstake.sighash(0, &utxo.script_pubkey);
    let msg = Message::from_digest(sighash);
    let sig = Signature::from_der(der)
        .map_err(|e| SpvError::HeaderValidation(format!("bad DER sig: {}", e)))?;
    let pk = PublicKey::from_slice(pk_bytes)
        .map_err(|e| SpvError::HeaderValidation(format!("bad pubkey: {}", e)))?;
    let secp = Secp256k1::verification_only();
    secp.verify_ecdsa(&msg, &sig, &pk)
        .map_err(|e| SpvError::HeaderValidation(format!("sig verify failed: {}", e)))?;
    // Verify P2PKH scriptPubKey matches pubkey hash160
    if utxo.script_pubkey.len() != 25
        || utxo.script_pubkey[0] != 0x76
        || utxo.script_pubkey[1] != 0xa9
        || utxo.script_pubkey[2] != 0x14
        || utxo.script_pubkey[23] != 0x88
        || utxo.script_pubkey[24] != 0xac
    {
        return Err(SpvError::HeaderValidation("utxo script not P2PKH".into()));
    }
    let expected_hash = vtorrent_core::crypto::hash160(pk_bytes);
    if expected_hash != utxo.script_pubkey[3..23] {
        return Err(SpvError::HeaderValidation("pubkey hash160 mismatch".into()));
    }
    Ok(())
}

/// Verify a P2PQH or P2PQCS coinstake against the ML-DSA witness carried in
/// `Transaction.auth`.
///
/// The scriptSig selects the witness index and, for P2PQCS, the hot (`OP_TRUE`)
/// or cold (`OP_FALSE`) branch. The cold branch additionally requires the
/// P2PQCS timelock. Both P2PQCS branches re-lock all value to the contract.
fn verify_pq_signature(
    coinstake: &crate::stake::Transaction,
    utxo: &crate::stake::SpvUtxo,
    height: u32,
    timestamp: u32,
) -> Result<()> {
    use vtorrent_script::script::ScriptItem;

    fn auth_index(item: &ScriptItem<'_>) -> Option<usize> {
        match item {
            ScriptItem::Opcode(op @ 0x51..=0x60) => Some(usize::from(op - 0x50)),
            ScriptItem::PushData(data) if data.len() <= 5 => {
                if data.is_empty() {
                    return Some(0);
                }
                let mut value: i64 = 0;
                for (index, byte) in data.iter().enumerate() {
                    value |= i64::from(*byte) << (8 * index);
                }
                let bits = 8 * data.len() as u32;
                if data[data.len() - 1] & 0x80 != 0 {
                    value -= 1i64 << bits;
                }
                usize::try_from(value).ok()
            }
            _ => None,
        }
    }

    fn push_is_true(data: &[u8]) -> bool {
        if let Some((last, rest)) = data.split_last() {
            rest.iter().any(|byte| *byte != 0) || last & 0x7f != 0
        } else {
            false
        }
    }

    fn branch(item: &ScriptItem<'_>) -> Option<bool> {
        match item {
            ScriptItem::Opcode(0x00) => Some(false),
            ScriptItem::Opcode(0x51..=0x60) => Some(true),
            ScriptItem::PushData(data) => Some(push_is_true(data)),
            _ => None,
        }
    }

    let script = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
        .map_err(|_| SpvError::HeaderValidation("bad PQ stake script".into()))?;
    let script_sig = vtorrent_script::Script::from_bytes(coinstake.inputs[0].script_sig.clone())
        .map_err(|_| SpvError::HeaderValidation("bad PQ coinstake scriptSig".into()))?;
    let items: Vec<_> = script_sig.iter().collect();
    let script_type = vtorrent_script::classify_script(&script);
    // The node's OP_IF pops the top (last) scriptSig item; OP_CHECKSIG_PQ
    // then pops the expected hash and the next top. Mirror that stack order.
    let index = match &script_type {
        vtorrent_script::ScriptType::P2PQH => items.last().and_then(|item| auth_index(item)),
        vtorrent_script::ScriptType::P2PQCS { .. } => items
            .len()
            .checked_sub(2)
            .and_then(|position| items.get(position))
            .and_then(|item| auth_index(item)),
        _ => None,
    }
    .ok_or_else(|| SpvError::HeaderValidation("PQ coinstake auth index".into()))?;
    let witness = coinstake
        .auth
        .get(index)
        .ok_or_else(|| SpvError::HeaderValidation("PQ coinstake auth index out of range".into()))?;
    if witness.public_key.len() != vtorrent_pq::PUBLIC_KEY_LEN {
        return Err(SpvError::HeaderValidation(
            "PQ coinstake witness is not an ML-DSA public key".into(),
        ));
    }
    let witness_hash = vtorrent_core::crypto::hash160(&witness.public_key);

    let (expected_hash, p2pqcs) = match script_type {
        vtorrent_script::ScriptType::P2PQH => {
            let hash: [u8; 20] = utxo.script_pubkey[1..21]
                .try_into()
                .map_err(|_| SpvError::HeaderValidation("malformed P2PQH script".into()))?;
            (hash, false)
        }
        vtorrent_script::ScriptType::P2PQCS {
            staking_hash,
            spending_hash,
            locktime,
        } => match items.last().and_then(|item| branch(item)) {
            Some(true) => (staking_hash, true),
            Some(false) => {
                if coinstake.lock_time < locktime {
                    return Err(SpvError::HeaderValidation(format!(
                        "P2PQCS cold coinstake lock_time {} below {}",
                        coinstake.lock_time, locktime
                    )));
                }
                let locktime_is_time = locktime >= 500_000_000;
                let tx_is_time = coinstake.lock_time >= 500_000_000;
                if locktime_is_time != tx_is_time {
                    return Err(SpvError::HeaderValidation(
                        "P2PQCS cold timelock type mismatch".into(),
                    ));
                }
                let reached = if locktime_is_time {
                    timestamp >= locktime
                } else {
                    height >= locktime
                };
                if !reached {
                    return Err(SpvError::HeaderValidation(
                        "P2PQCS cold timelock not reached".into(),
                    ));
                }
                if coinstake.inputs[0].sequence == u32::MAX {
                    return Err(SpvError::HeaderValidation(
                        "P2PQCS cold coinstake has a final sequence".into(),
                    ));
                }
                (spending_hash, true)
            }
            None => {
                return Err(SpvError::HeaderValidation(
                    "P2PQCS coinstake branch selector missing".into(),
                ))
            }
        },
        _ => {
            return Err(SpvError::HeaderValidation(
                "utxo script is not a PQ stake script".into(),
            ))
        }
    };
    if witness_hash != expected_hash {
        return Err(SpvError::HeaderValidation(
            "PQ staking pubkey hash160 mismatch".into(),
        ));
    }
    let sighash = coinstake.sighash(0, &utxo.script_pubkey);
    vtorrent_pq::verify_digest(&witness.public_key, &sighash, &witness.signature)
        .map_err(|_| SpvError::HeaderValidation("PQ coinstake signature failed".into()))?;

    if p2pqcs {
        let redirected: u64 = coinstake
            .outputs
            .iter()
            .filter(|o| o.value > 0 && o.script_pubkey != utxo.script_pubkey)
            .map(|o| o.value)
            .fold(0u64, u64::saturating_add);
        if redirected > 0 {
            return Err(SpvError::HeaderValidation(format!(
                "P2PQCS coinstake redirects {redirected} satoshis away from the contract"
            )));
        }
        let relocked: u64 = coinstake
            .outputs
            .iter()
            .filter(|o| o.value > 0 && o.script_pubkey == utxo.script_pubkey)
            .map(|o| o.value)
            .fold(0u64, u64::saturating_add);
        if relocked < utxo.value {
            return Err(SpvError::HeaderValidation(format!(
                "P2PQCS coinstake re-locks {relocked} satoshis below the staked value {}",
                utxo.value
            )));
        }
    }
    Ok(())
}

/// Verify a P2CS coinstake: the staking key (OP_IF branch) signed it.
///
/// scriptSig shape: `<sig> <staking_pubkey> OP_TRUE`. The staking pubkey must
/// hash to the P2CS script's staking hash. (The spend branch is not a valid
/// coinstake path.)
fn verify_p2cs_signature(
    coinstake: &crate::stake::Transaction,
    utxo: &crate::stake::SpvUtxo,
) -> Result<()> {
    use secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1};
    let script_sig = &coinstake.inputs[0].script_sig;
    // <len sig><sig><len pk><pk> OP_TRUE
    if script_sig.len() < 3 {
        return Err(SpvError::HeaderValidation(
            "P2CS script_sig too short".into(),
        ));
    }
    let len_sig = script_sig[0] as usize;
    if script_sig.len() < 1 + len_sig + 1 {
        return Err(SpvError::HeaderValidation(
            "P2CS script_sig truncated sig".into(),
        ));
    }
    let sig_bytes = &script_sig[1..1 + len_sig];
    if sig_bytes.is_empty() || sig_bytes[sig_bytes.len() - 1] != 0x01 {
        return Err(SpvError::HeaderValidation(
            "P2CS missing SIGHASH_ALL".into(),
        ));
    }
    let der = &sig_bytes[..sig_bytes.len() - 1];
    let len_pk = script_sig[1 + len_sig] as usize;
    if script_sig.len() != 1 + len_sig + 1 + len_pk + 1 {
        return Err(SpvError::HeaderValidation("P2CS script_sig shape".into()));
    }
    let pk_bytes = &script_sig[1 + len_sig + 1..1 + len_sig + 1 + len_pk];
    // The final byte must be OP_TRUE (select the OP_IF / staking branch).
    if script_sig[script_sig.len() - 1] != 0x51 {
        return Err(SpvError::HeaderValidation(
            "P2CS coinstake must use the staking (OP_IF) branch".into(),
        ));
    }
    // The staking pubkey must hash to the P2CS script's staking hash.
    let script = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
        .map_err(|_| SpvError::HeaderValidation("bad P2CS script".into()))?;
    let vtorrent_script::ScriptType::P2CS { staking_hash, .. } =
        vtorrent_script::classify_script(&script)
    else {
        return Err(SpvError::HeaderValidation("utxo script not P2CS".into()));
    };
    if vtorrent_core::crypto::hash160(pk_bytes) != staking_hash {
        return Err(SpvError::HeaderValidation(
            "P2CS staking pubkey hash160 mismatch".into(),
        ));
    }
    let sighash = coinstake.sighash(0, &utxo.script_pubkey);
    let msg = Message::from_digest(sighash);
    let sig = Signature::from_der(der)
        .map_err(|e| SpvError::HeaderValidation(format!("bad DER sig: {}", e)))?;
    let pk = PublicKey::from_slice(pk_bytes)
        .map_err(|e| SpvError::HeaderValidation(format!("bad pubkey: {}", e)))?;
    Secp256k1::verification_only()
        .verify_ecdsa(&msg, &sig, &pk)
        .map_err(|e| SpvError::HeaderValidation(format!("P2CS sig verify failed: {}", e)))?;

    // R1 re-lock rule: ALL value in a P2CS coinstake must re-lock to the same
    // P2CS script (empty marker exempt). Without this, a light client would
    // accept a stake-redirecting coinstake that full nodes reject — a
    // consensus divergence. See docs/cold-staking-p2cs-design.md.
    let redirected: u64 = coinstake
        .outputs
        .iter()
        .filter(|o| o.value > 0 && o.script_pubkey != utxo.script_pubkey)
        .map(|o| o.value)
        .fold(0u64, u64::saturating_add);
    if redirected > 0 {
        return Err(SpvError::HeaderValidation(format!(
            "P2CS coinstake redirects {} satoshis away from the cold-stake script",
            redirected
        )));
    }
    // R1 also forbids destroying the principal: a coinstake that returns only
    // a marker to the P2CS script redirects nothing, but burns the delegated
    // funds. Require at least the staked value to be re-locked.
    let relocked: u64 = coinstake
        .outputs
        .iter()
        .filter(|o| o.value > 0 && o.script_pubkey == utxo.script_pubkey)
        .map(|o| o.value)
        .fold(0u64, u64::saturating_add);
    if relocked < utxo.value {
        return Err(SpvError::HeaderValidation(format!(
            "P2CS coinstake re-locks {} satoshis below the staked value {}",
            relocked, utxo.value
        )));
    }
    Ok(())
}

/// A lightweight chain of block headers for SPV verification.
#[derive(Debug, Default)]
pub struct SpvChain {
    /// Headers indexed by their hash.
    headers: HashMap<[u8; 32], SpvHeader>,
    /// Cumulative chain work (sum of per-header work) indexed by header hash.
    ///
    /// The best tip is selected by accumulated work rather than raw height so
    /// a peer cannot steer the client onto a high-height but low-work fork.
    work: HashMap<[u8; 32], u128>,
    /// Best (highest-work) chain tip hash.
    best_hash: Option<[u8; 32]>,
    /// Best chain height.
    best_height: u32,
    /// Hash of the accepted height-0 header, if one was seen.
    genesis_hash: Option<[u8; 32]>,
    /// Expected genesis hash and fixed difficulty, when pinned by the caller.
    /// `None` keeps the first-header behaviour used by unit tests.
    pinned_genesis: Option<([u8; 32], u32)>,
}

impl SpvChain {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a chain that pins the chain's genesis hash and fixed difficulty.
    pub fn with_genesis(hash: [u8; 32], bits: u32) -> Self {
        Self {
            pinned_genesis: Some((hash, bits)),
            ..Self::default()
        }
    }

    /// Pin the genesis hash and fixed difficulty before any header is added.
    pub fn set_genesis(&mut self, hash: [u8; 32], bits: u32) -> Result<()> {
        if !self.headers.is_empty() {
            return Err(SpvError::HeaderValidation(
                "cannot change the SPV genesis after headers are loaded".into(),
            ));
        }
        self.pinned_genesis = Some((hash, bits));
        Ok(())
    }

    /// Drop every header and tip while keeping the pinned genesis.
    ///
    /// Used to rebuild the view from the full node's canonical chain after a
    /// missed event, a failed insertion, or a reorg that moved the tip to a
    /// different branch.
    pub fn reset_headers(&mut self) -> Result<()> {
        if self.pinned_genesis.is_none() {
            return Err(SpvError::HeaderValidation(
                "cannot reset an unpinned SPV chain".into(),
            ));
        }
        self.headers.clear();
        self.work.clear();
        self.best_hash = None;
        self.best_height = 0;
        self.genesis_hash = None;
        Ok(())
    }

    /// The pinned genesis hash and fixed difficulty, if the chain is pinned.
    pub fn pinned_genesis(&self) -> Option<([u8; 32], u32)> {
        self.pinned_genesis
    }

    /// Drop headers that are not ancestors of the current best tip.
    ///
    /// SPV keeps only the best chain for proofs; side-branch headers are
    /// rebuilt from the full node if a later reorg selects them.
    pub fn prune_side_headers(&mut self) {
        let Some(best) = self.best_hash else {
            return;
        };
        let mut keep = std::collections::HashSet::new();
        let mut cursor = Some(best);
        while let Some(hash) = cursor {
            if !keep.insert(hash) {
                break;
            }
            cursor = self.headers.get(&hash).map(|header| header.prev_hash);
        }
        self.headers.retain(|hash, _| keep.contains(hash));
        self.work.retain(|hash, _| keep.contains(hash));
    }

    /// Add a block header to the chain.
    ///
    /// Validates that the header connects to the existing chain.
    pub fn add_header(&mut self, header: SpvHeader) -> Result<()> {
        if header.is_pos() {
            return Err(SpvError::HeaderValidation(
                "PoS headers require full-block stake validation".into(),
            ));
        }
        self.add_header_inner(header, false)
    }

    /// Add a header already validated by the local full node.
    ///
    /// Only pass headers the local full node has accepted. Trusted headers
    /// skip the wall-clock future-time check, so peer-supplied headers must use
    /// [`Self::add_header`] instead.
    pub fn add_trusted_header(&mut self, header: SpvHeader) -> Result<()> {
        self.add_header_inner(header, true)
    }

    /// Validate the legacy stake-proof fields, then fail closed because this
    /// proof format cannot authenticate the header's post-state commitment.
    pub fn add_pos_header(&mut self, header: SpvHeader, proof: StakeProof) -> Result<()> {
        if !header.is_pos() {
            return Err(SpvError::HeaderValidation(
                "expected PoS header (nonce 0)".into(),
            ));
        }
        if header.height == 0 {
            return Err(SpvError::HeaderValidation("PoS genesis not allowed".into()));
        }
        let parent = self
            .headers
            .get(&header.prev_hash)
            .ok_or_else(|| SpvError::UnknownParent(hex::encode(header.prev_hash)))?;

        if header.height != parent.height + 1 {
            return Err(SpvError::HeightMismatch {
                expected: parent.height + 1,
                got: header.height,
            });
        }
        if header.bits != parent.bits {
            return Err(SpvError::HeaderValidation(format!(
                "header difficulty {} does not match parent difficulty {}",
                header.bits, parent.bits
            )));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        if header.timestamp > now + 7200 {
            return Err(SpvError::HeaderValidation(format!(
                "header timestamp {} too far in the future",
                header.timestamp
            )));
        }
        if header.timestamp <= parent.timestamp {
            return Err(SpvError::HeaderValidation(
                "header timestamp must exceed parent timestamp".into(),
            ));
        }

        let expected_modifier =
            compute_stake_modifier(proof.prev_stake_modifier, &header.prev_hash);
        if header.stake_modifier != expected_modifier {
            return Err(SpvError::HeaderValidation(format!(
                "stake modifier {} != expected {}",
                header.stake_modifier, expected_modifier
            )));
        }
        if proof.prev_stake_modifier != parent.stake_modifier {
            return Err(SpvError::HeaderValidation(format!(
                "prev_stake_modifier {} != parent {}",
                proof.prev_stake_modifier, parent.stake_modifier
            )));
        }

        if !proof.coinstake.is_coinstake() {
            return Err(SpvError::HeaderValidation(
                "coinstake must be Coinstake".into(),
            ));
        }
        if proof.coinstake.inputs.len() != 1 {
            return Err(SpvError::HeaderValidation(
                "coinstake must have 1 input".into(),
            ));
        }
        if proof.coinstake.outputs.is_empty()
            || proof.coinstake.outputs[0].value != 0
            || !proof.coinstake.outputs[0].script_pubkey.is_empty()
        {
            return Err(SpvError::HeaderValidation(
                "coinstake first output must be empty marker".into(),
            ));
        }
        if proof.coinstake.lock_time != header.height {
            return Err(SpvError::HeaderValidation(format!(
                "coinstake lock_time {} != height {}",
                proof.coinstake.lock_time, header.height
            )));
        }

        proof
            .tx_merkle_proof
            .verify(&header.merkle_root)
            .map_err(|e| SpvError::HeaderValidation(format!("tx merkle proof: {}", e)))?;
        if proof.tx_merkle_proof.txid != proof.coinstake.txid() {
            return Err(SpvError::HeaderValidation(
                "tx merkle proof txid mismatch".into(),
            ));
        }
        if proof.tx_merkle_proof.index != 0 {
            return Err(SpvError::HeaderValidation(
                "coinstake must be index 0".into(),
            ));
        }

        let leaf = hash_utxo(&proof.utxo);
        proof
            .utxo_proof
            .verify(&parent.utxo_root, &leaf)
            .map_err(|e| SpvError::HeaderValidation(format!("utxo proof: {}", e)))?;
        let inp = &proof.coinstake.inputs[0];
        if inp.prev_txid != proof.utxo.txid || inp.prev_vout != proof.utxo.vout {
            return Err(SpvError::HeaderValidation(
                "coinstake outpoint != utxo".into(),
            ));
        }

        const COIN: u64 = 100_000_000;
        const MIN_STAKE_AMOUNT: u64 = COIN;
        const MIN_STAKE_AGE: u64 = 6 * 60 * 60;
        const MAX_STAKE_AGE: u64 = 6 * 24 * 60 * 60;
        if proof.utxo.value < MIN_STAKE_AMOUNT {
            return Err(SpvError::HeaderValidation(format!(
                "stake value {} below minimum {}",
                proof.utxo.value, MIN_STAKE_AMOUNT
            )));
        }
        let age = header.timestamp.saturating_sub(proof.utxo.timestamp);
        if (age as u64) < MIN_STAKE_AGE || (age as u64) > MAX_STAKE_AGE {
            return Err(SpvError::HeaderValidation(format!(
                "stake age {} outside {}..={}",
                age, MIN_STAKE_AGE, MAX_STAKE_AGE
            )));
        }

        // CAVEAT: This uses the v1 stake kernel (saturating target based on
        // UTXO value). The full node uses v2 (proportional share based on
        // total_staked). The v1 kernel saturates at u32::MAX for UTXOs worth
        // ≥ ~42,949 VTR, making the check unconditional. This is acceptable
        // only because add_pos_header always fails closed below (the entire
        // path is dead code). If this function is ever made live, the kernel
        // check MUST be updated to v2 (requires total_staked, which SPV does
        // not have — see consensus.rs:229). See docs/cold-staking-p2cs-design.md.
        if !check_stake_kernel(
            proof.prev_stake_modifier,
            proof.utxo.value,
            &proof.utxo.txid,
            proof.utxo.vout,
            header.timestamp,
        ) {
            return Err(SpvError::HeaderValidation(
                "kernel hash does not meet stake target".into(),
            ));
        }

        // Dispatch on the staked UTXO's script: P2PKH (own key), P2CS (cold
        // staking — the coinstake is signed by the staking key on the OP_IF
        // branch), or a PQ stake (P2PQH/P2PQCS with the witness in auth).
        let script_type = vtorrent_script::Script::from_bytes(proof.utxo.script_pubkey.clone())
            .ok()
            .map(|script| vtorrent_script::classify_script(&script));
        match script_type {
            Some(vtorrent_script::ScriptType::P2PQH)
            | Some(vtorrent_script::ScriptType::P2PQCS { .. }) => {
                verify_pq_signature(
                    &proof.coinstake,
                    &proof.utxo,
                    header.height,
                    header.timestamp,
                )?;
            }
            Some(vtorrent_script::ScriptType::P2CS { .. }) => {
                verify_p2cs_signature(&proof.coinstake, &proof.utxo)?;
            }
            _ => verify_p2pkh_signature(&proof.coinstake, &proof.utxo)?,
        }

        let minted = proof
            .coinstake
            .total_output()
            .saturating_sub(proof.utxo.value);
        let max_reward = compute_pos_reward(proof.utxo.value, age as u64);
        if minted > max_reward {
            return Err(SpvError::HeaderValidation(format!(
                "minted {} exceeds max reward {}",
                minted, max_reward
            )));
        }

        Err(SpvError::HeaderValidation(
            "stake proof authenticates the parent UTXO but not the committed post-state; use add_trusted_header until state-transition proofs are implemented".into(),
        ))
    }

    fn add_header_inner(&mut self, header: SpvHeader, trusted: bool) -> Result<()> {
        let hash = header.hash();

        if let Some((genesis_hash, genesis_bits)) = self.pinned_genesis {
            if header.height == 0 {
                if hash != genesis_hash || header.bits != genesis_bits {
                    return Err(SpvError::HeaderValidation(
                        "height-0 header is not the pinned genesis".into(),
                    ));
                }
            } else if header.bits != genesis_bits {
                return Err(SpvError::HeaderValidation(
                    "header difficulty does not match the pinned fixed difficulty".into(),
                ));
            } else if self.headers.is_empty() {
                return Err(SpvError::HeaderValidation(
                    "first header must be the pinned genesis".into(),
                ));
            }
        }

        if header.height == 0 {
            match self.genesis_hash {
                Some(expected) if expected != hash => {
                    return Err(SpvError::HeaderValidation(
                        "height-0 header does not match the accepted genesis".into(),
                    ))
                }
                None if !self.headers.is_empty() => {
                    return Err(SpvError::HeaderValidation(
                        "genesis header must be the first header".into(),
                    ))
                }
                None => self.genesis_hash = Some(hash),
                _ => {}
            }
        }

        // Check for duplicate
        if self.headers.contains_key(&hash) {
            return Ok(());
        }

        // Validate chain linkage (skip for genesis block at height 0)
        if header.height > 0
            && !self.headers.contains_key(&header.prev_hash)
            && !(trusted && self.headers.is_empty() && self.pinned_genesis.is_none())
        {
            return Err(SpvError::UnknownParent(hex::encode(header.prev_hash)));
        }

        // Proof-of-work validation for non-PoS headers: the hash must meet
        // the target encoded in `bits`. Without this a malicious peer could
        // fabricate a high-work fork out of thin air (each header claiming
        // an easy target yet contributing huge claimed work).
        if !trusted && !hash_meets_target(&hash, header.bits) {
            return Err(SpvError::HeaderValidation(format!(
                "hash {} does not meet target {:08x}",
                hex::encode(hash),
                header.bits
            )));
        }

        // Timestamp sanity: reject headers far in the future and enforce
        // monotonicity against the parent. Without this, timestamp games can
        // influence difficulty-independent tip selection.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        if !trusted && header.timestamp > now.saturating_add(7200) {
            return Err(SpvError::HeaderValidation(format!(
                "header timestamp {} too far in the future",
                header.timestamp
            )));
        }
        if header.height > 0 && self.headers.contains_key(&header.prev_hash) {
            let parent = &self.headers[&header.prev_hash];
            if header.timestamp <= parent.timestamp {
                return Err(SpvError::HeaderValidation(
                    "header timestamp must exceed parent timestamp".into(),
                ));
            }
        }

        // The height must be exactly one more than the parent's height.
        if header.height > 0 && self.headers.contains_key(&header.prev_hash) {
            let parent = &self.headers[&header.prev_hash];
            if header.height != parent.height + 1 {
                return Err(SpvError::HeightMismatch {
                    expected: parent.height + 1,
                    got: header.height,
                });
            }
        }

        let height = header.height;
        // Cumulative work = parent's cumulative work + this header's work.
        let parent_work = if height == 0 || !self.headers.contains_key(&header.prev_hash) {
            0
        } else {
            self.work[&header.prev_hash]
        };
        let cumulative = parent_work.saturating_add(header_work(header.bits));
        self.headers.insert(hash, header);
        self.work.insert(hash, cumulative);

        if self.best_hash.is_none_or(|best| {
            cumulative > self.work[&best] || (cumulative == self.work[&best] && hash < best)
        }) {
            self.best_height = height;
            self.best_hash = Some(hash);
        }

        Ok(())
    }

    /// Add multiple headers in sequence (e.g., from a `headers` P2P message).
    /// Add multiple headers in sequence (e.g., from a `headers` P2P message).
    ///
    /// Stops at the first invalid header and returns how many were accepted —
    /// the prefix that validated stays committed, so a peer sending a valid
    /// prefix followed by garbage still contributes the valid part (and the
    /// caller can re-request from the new tip instead of restarting sync).
    pub fn add_headers(&mut self, headers: Vec<SpvHeader>) -> Result<usize> {
        let mut added = 0;
        for h in headers {
            match self.add_header(h) {
                Ok(()) => added += 1,
                Err(e) => {
                    if added == 0 {
                        return Err(e);
                    }
                    tracing::debug!("SPV: stopped after {} valid headers: {}", added, e);
                    break;
                }
            }
        }
        Ok(added)
    }

    /// Returns the best chain height.
    pub fn best_height(&self) -> u32 {
        self.best_height
    }

    /// Returns the best chain tip hash.
    pub fn best_hash(&self) -> Option<[u8; 32]> {
        self.best_hash
    }

    /// Look up a header by its hash.
    pub fn get_header(&self, hash: &[u8; 32]) -> Option<&SpvHeader> {
        self.headers.get(hash)
    }

    /// Returns the number of headers stored.
    pub fn len(&self) -> usize {
        self.headers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    /// Verify a Merkle inclusion proof against the header at the given block hash.
    ///
    /// Returns `Ok(())` if the transaction is proven to be in the block.
    pub fn verify_tx_inclusion(&self, block_hash: &[u8; 32], proof: &MerkleProof) -> Result<()> {
        let header = self
            .headers
            .get(block_hash)
            .ok_or_else(|| SpvError::UnknownParent(hex::encode(block_hash)))?;
        if !self.is_on_best_chain(block_hash) {
            return Err(SpvError::HeaderValidation(
                "inclusion proof header is not on the best chain".into(),
            ));
        }

        proof.verify(&header.merkle_root)
    }

    fn is_on_best_chain(&self, target: &[u8; 32]) -> bool {
        let mut current = self.best_hash;
        let mut visited = 0usize;
        while let Some(hash) = current {
            if &hash == target {
                return true;
            }
            visited += 1;
            if visited > self.headers.len() {
                return false;
            }
            current = self
                .headers
                .get(&hash)
                .filter(|header| header.height > 0)
                .map(|header| header.prev_hash);
        }
        false
    }

    /// Build a `getheaders` locator from the current chain tip.
    ///
    /// Returns a list of block hashes from the tip backwards (exponentially
    /// spaced) for use in a P2P `getheaders` message.
    pub fn get_locator(&self) -> Vec<[u8; 32]> {
        let mut locator = Vec::new();
        let mut current = self.best_hash;
        let mut step = 1usize;
        let mut count = 0usize;

        while let Some(hash) = current {
            locator.push(hash);
            count += 1;

            if count > 10 {
                step *= 2;
            }

            // Walk back `step` headers
            let header = self.headers.get(&hash);
            current = header.map(|h| h.prev_hash).filter(|h| h != &[0u8; 32]);

            // Skip `step - 1` headers
            for _ in 1..step {
                current = current
                    .and_then(|h| self.headers.get(&h).map(|hdr| hdr.prev_hash))
                    .filter(|h| h != &[0u8; 32]);
            }
        }

        locator
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_overflowing_target_is_rejected() {
        // exponent 33 (0x21) with mantissa 1: the real target is 2^240, so an
        // all-ones hash must NOT meet it. Previously the out-of-range branch
        // returned true, letting a peer fabricate zero-cost headers.
        assert!(!hash_meets_target(&[0xff; 32], 0x2100_0001));
        // exponent 32 (0x20), mantissa 1 -> target 2^232; still must reject.
        assert!(!hash_meets_target(&[0xff; 32], 0x2000_0001));
        // A genuinely easy target still accepts an all-zero hash.
        assert!(hash_meets_target(&[0u8; 32], 0x207f_ffff));
    }

    fn make_header(height: u32, prev: [u8; 32], merkle: [u8; 32]) -> SpvHeader {
        // Maximum (easiest) target; mine a nonce that satisfies PoW (~2 tries
        // on average). Production sync validates real difficulty.
        let bits = 0x207f_ffff;
        let mut nonce: u32 = 1;
        loop {
            let h = SpvHeader {
                version: 1,
                prev_hash: prev,
                merkle_root: merkle,
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000 + height,
                bits,
                nonce,
                stake_modifier: 0,
                height,
            };
            if hash_meets_target(&h.hash(), bits) {
                return h;
            }
            nonce += 1;
        }
    }

    #[test]
    fn test_pow_invalid_header_rejected() {
        let mut chain = SpvChain::new();
        // A non-PoS header whose hash cannot meet a hard target is rejected.
        let mut h = make_header(0, [0u8; 32], [1u8; 32]);
        h.bits = 0x1b_00_00_01;
        assert!(chain.add_header(h).is_err());
    }

    #[test]
    fn test_add_genesis() {
        let mut chain = SpvChain::new();
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        chain.add_header(genesis).unwrap();
        assert_eq!(chain.best_height(), 0);
        assert!(chain.best_hash().is_some());
    }

    #[test]
    fn test_conflicting_genesis_rejected() {
        let mut chain = SpvChain::new();
        let first = make_header(0, [0u8; 32], [1u8; 32]);
        chain.add_header(first).unwrap();
        let second = make_header(0, [0u8; 32], [2u8; 32]);
        assert!(chain.add_header(second).is_err());
    }

    #[test]
    fn test_pinned_genesis_and_fixed_difficulty() {
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let genesis_hash = genesis.hash();
        let bits = genesis.bits;
        let mut chain = SpvChain::with_genesis(genesis_hash, bits);
        chain.add_header(genesis).unwrap();

        let child = make_header(1, genesis_hash, [2u8; 32]);
        chain.add_header(child.clone()).unwrap();

        let mut wrong_bits = make_header(1, genesis_hash, [3u8; 32]);
        wrong_bits.bits = 0x207f_fffe;
        assert!(chain.add_header(wrong_bits).is_err());

        let other_genesis = make_header(0, [0u8; 32], [4u8; 32]);
        assert!(chain.add_header(other_genesis).is_err());
    }

    #[test]
    fn pinned_chain_rejects_a_trusted_first_header_at_height_one() {
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let genesis_hash = genesis.hash();
        let mut chain = SpvChain::with_genesis(genesis_hash, genesis.bits);
        // Trusted headers skip PoW but must never establish an arbitrary root.
        let child = make_header(1, genesis_hash, [2u8; 32]);
        assert!(chain.add_trusted_header(child).is_err());
        assert!(chain.is_empty());
    }

    #[test]
    fn trusted_historical_header_survives_clock_rollback() {
        let genesis = make_header(0, [0; 32], [1; 32]);
        let mut child = make_header(1, genesis.hash(), [2; 32]);
        child.timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
            + 7_201;
        let mut chain = SpvChain::with_genesis(genesis.hash(), genesis.bits);
        chain.add_trusted_header(genesis).unwrap();
        chain.add_trusted_header(child.clone()).unwrap();
        assert_eq!(chain.best_hash(), Some(child.hash()));
    }

    #[test]
    fn untrusted_header_still_rejects_future_timestamp() {
        let genesis = make_header(0, [0; 32], [1; 32]);
        let mut child = make_header(1, genesis.hash(), [2; 32]);
        child.timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
            + 7_201;
        while !hash_meets_target(&child.hash(), child.bits) {
            child.nonce += 1;
        }
        let mut chain = SpvChain::with_genesis(genesis.hash(), genesis.bits);
        chain.add_trusted_header(genesis).unwrap();
        let error = chain.add_header(child).unwrap_err();
        assert!(error.to_string().contains("too far in the future"));
    }

    #[test]
    fn test_chain_of_headers() {
        let mut chain = SpvChain::new();
        let h0 = make_header(0, [0u8; 32], [1u8; 32]);
        let h0_hash = h0.hash();
        chain.add_header(h0).unwrap();

        let h1 = make_header(1, h0_hash, [2u8; 32]);
        let h1_hash = h1.hash();
        chain.add_header(h1).unwrap();

        let h2 = make_header(2, h1_hash, [3u8; 32]);
        chain.add_header(h2).unwrap();

        assert_eq!(chain.best_height(), 2);
        assert_eq!(chain.len(), 3);
    }

    #[test]
    fn equal_work_trusted_fork_selects_lower_hash() {
        use crate::merkle::MerkleTree;
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let txids = vec![[2u8; 32], [3u8; 32]];
        let tree = MerkleTree::build(&txids);
        let proof = tree.proof(0).unwrap();
        let first = make_header(1, genesis.hash(), tree.root());
        let mut second = make_header(1, genesis.hash(), tree.root());
        second.nonce = second.nonce.wrapping_add(1);
        let (winner, loser) = if first.hash() < second.hash() {
            (first, second)
        } else {
            (second, first)
        };
        let mut chain = SpvChain::new();
        chain.add_trusted_header(genesis).unwrap();
        chain.add_trusted_header(loser.clone()).unwrap();
        chain.add_trusted_header(winner.clone()).unwrap();
        assert_eq!(chain.best_hash(), Some(winner.hash()));
        assert!(chain.is_on_best_chain(&winner.hash()));
        assert!(!chain.is_on_best_chain(&loser.hash()));
        assert!(chain.verify_tx_inclusion(&winner.hash(), &proof).is_ok());
        assert!(chain.verify_tx_inclusion(&loser.hash(), &proof).is_err());
    }

    #[test]
    fn equal_work_tie_break_is_independent_of_insertion_order() {
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let first = make_header(1, genesis.hash(), [2u8; 32]);
        let mut second = make_header(1, genesis.hash(), [3u8; 32]);
        second.nonce = second.nonce.wrapping_add(1);
        let (winner, loser) = if first.hash() < second.hash() {
            (first, second)
        } else {
            (second, first)
        };
        let mut chain = SpvChain::new();
        chain.add_trusted_header(genesis).unwrap();
        chain.add_trusted_header(winner.clone()).unwrap();
        chain.add_trusted_header(loser).unwrap();
        assert_eq!(chain.best_hash(), Some(winner.hash()));
    }

    #[test]
    fn reset_requires_a_pinned_genesis() {
        let mut unpinned = SpvChain::new();
        assert!(unpinned.reset_headers().is_err());
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let genesis_hash = genesis.hash();
        let bits = genesis.bits;
        let mut pinned = SpvChain::with_genesis(genesis_hash, bits);
        pinned.add_trusted_header(genesis).unwrap();
        pinned.reset_headers().unwrap();
        assert!(pinned.is_empty());
        assert_eq!(pinned.pinned_genesis(), Some((genesis_hash, bits)));
    }

    #[test]
    fn prune_side_headers_keeps_only_the_best_chain() {
        let genesis = make_header(0, [0u8; 32], [1u8; 32]);
        let first = make_header(1, genesis.hash(), [2u8; 32]);
        let mut second = make_header(1, genesis.hash(), [3u8; 32]);
        second.nonce = second.nonce.wrapping_add(1);
        let (winner, loser) = if first.hash() < second.hash() {
            (first, second)
        } else {
            (second, first)
        };
        let mut chain = SpvChain::new();
        chain.add_trusted_header(genesis).unwrap();
        chain.add_trusted_header(loser.clone()).unwrap();
        chain.add_trusted_header(winner.clone()).unwrap();
        chain.prune_side_headers();
        assert_eq!(chain.best_hash(), Some(winner.hash()));
        assert!(chain.get_header(&winner.hash()).is_some());
        assert!(chain.get_header(&loser.hash()).is_none());
        assert_eq!(chain.len(), 2);
    }

    #[test]
    fn test_unknown_parent_rejected() {
        let mut chain = SpvChain::new();
        let orphan = make_header(1, [0xffu8; 32], [0u8; 32]);
        assert!(chain.add_header(orphan).is_err());
    }

    #[test]
    fn test_duplicate_header_ignored() {
        let mut chain = SpvChain::new();
        let h = make_header(0, [0u8; 32], [1u8; 32]);
        chain.add_header(h.clone()).unwrap();
        chain.add_header(h).unwrap(); // should not error
        assert_eq!(chain.len(), 1);
    }

    #[test]
    fn test_verify_tx_inclusion() {
        use crate::merkle::MerkleTree;

        let txids: Vec<[u8; 32]> = (0..4u8)
            .map(|i| {
                let mut h = [0u8; 32];
                h[0] = i;
                h
            })
            .collect();
        let tree = MerkleTree::build(&txids);
        let merkle_root = tree.root();

        let mut chain = SpvChain::new();
        let header = make_header(0, [0u8; 32], merkle_root);
        let block_hash = header.hash();
        chain.add_header(header).unwrap();

        let proof = tree.proof(2).unwrap();
        chain.verify_tx_inclusion(&block_hash, &proof).unwrap();
    }

    #[test]
    fn test_inclusion_rejects_a_side_fork() {
        use crate::merkle::MerkleTree;

        let txids: Vec<[u8; 32]> = (0..2u8)
            .map(|i| {
                let mut h = [0u8; 32];
                h[0] = i;
                h
            })
            .collect();
        let tree = MerkleTree::build(&txids);
        let proof = tree.proof(0).unwrap();

        let mut chain = SpvChain::new();
        let genesis = make_header(0, [0u8; 32], [9u8; 32]);
        let genesis_hash = genesis.hash();
        chain.add_header(genesis).unwrap();
        let main = make_header(1, genesis_hash, [7u8; 32]);
        chain.add_header(main).unwrap();
        let side = make_header(1, genesis_hash, tree.root());
        let side_hash = side.hash();
        chain.add_header(side).unwrap();

        assert!(
            chain.verify_tx_inclusion(&side_hash, &proof).is_err(),
            "a side-fork proof must not verify"
        );
    }

    #[test]
    fn test_locator_single_header() {
        let mut chain = SpvChain::new();
        let h = make_header(0, [0u8; 32], [0u8; 32]);
        chain.add_header(h).unwrap();
        let locator = chain.get_locator();
        assert_eq!(locator.len(), 1);
    }

    #[test]
    fn test_header_hash_deterministic() {
        let h = make_header(5, [0xabu8; 32], [0xcdu8; 32]);
        assert_eq!(h.hash(), h.hash());
    }

    #[test]
    fn test_spv_header_hash_includes_utxo_root() {
        let h1 = SpvHeader {
            version: 2,
            prev_hash: [1u8; 32],
            merkle_root: [2u8; 32],
            utxo_root: [3u8; 32],
            timestamp: 1_700_000_001,
            bits: 0x1e0fffff,
            nonce: 0,
            stake_modifier: 0,
            height: 1,
        };
        let mut h2 = h1.clone();
        h2.utxo_root = [4u8; 32];
        assert_ne!(h1.hash(), h2.hash());
    }
}

#[cfg(test)]
mod pos_tests {
    use super::*;
    use crate::merkle::MerkleTree;
    use crate::stake::{
        check_stake_kernel, compute_stake_modifier, hash_utxo, SpvUtxo, StakeProof, Transaction,
        TxInput, TxOutput, TxType, UtxoInclusionProof,
    };
    use secp256k1::{Message, Secp256k1};
    use vtorrent_core::crypto::hash160;

    const COIN: u64 = 100_000_000;

    struct TestKey {
        secret: secp256k1::SecretKey,
        pubkey: secp256k1::PublicKey,
        script_pubkey: Vec<u8>,
    }

    fn make_key(seed: u8) -> TestKey {
        let mut sk = [0u8; 32];
        sk[30] = 0xab;
        sk[31] = seed;
        let secret = secp256k1::SecretKey::from_slice(&sk).unwrap();
        let secp = Secp256k1::new();
        let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret);
        let h = hash160(&pubkey.serialize());
        let mut script_pubkey = vec![0x76, 0xa9, 0x14];
        script_pubkey.extend_from_slice(&h);
        script_pubkey.extend_from_slice(&[0x88, 0xac]);
        TestKey {
            secret,
            pubkey,
            script_pubkey,
        }
    }

    /// Sign the coinstake input exactly like `StakingEngine::sign_coinstake_input`:
    /// `script_sig = <len> <der_sig + 0x01> <len> <compressed_pubkey>`.
    fn sign_coinstake(tx: &Transaction, utxo: &SpvUtxo, key: &TestKey) -> Vec<u8> {
        let sighash = tx.sighash(0, &utxo.script_pubkey);
        let secp = Secp256k1::new();
        let sig = secp.sign_ecdsa(&Message::from_digest(sighash), &key.secret);
        let mut der = sig.serialize_der().to_vec();
        der.push(0x01);
        let pk = key.pubkey.serialize();
        let mut script = Vec::with_capacity(1 + der.len() + 1 + pk.len());
        script.push(der.len() as u8);
        script.extend_from_slice(&der);
        script.push(pk.len() as u8);
        script.extend_from_slice(&pk);
        script
    }

    fn now_ts() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
    }

    struct PosFixture {
        genesis: SpvHeader,
        header: SpvHeader,
        proof: StakeProof,
    }

    /// Build a genesis header committing to a single-UTXO set plus a PoS child
    /// header with a fully valid `StakeProof` (real secp256k1 signature,
    /// kernel-searched timestamp). `young` makes the staked UTXO younger than
    /// MIN_STAKE_AGE for the age-violation test.
    fn make_fixture(staked_value: u64, reward: u64, young: bool) -> PosFixture {
        let key = make_key(7);
        let now = now_ts();
        let utxo_timestamp = if young { now - 100_000 } else { now - 200_000 };
        let utxo = SpvUtxo {
            txid: [0x42u8; 32],
            vout: 0,
            value: staked_value,
            script_pubkey: key.script_pubkey.clone(),
            height: 0,
            timestamp: utxo_timestamp,
        };

        // Genesis header commits to the pre-apply UTXO set (single leaf:
        // tree root == hash_utxo).
        let utxo_root = hash_utxo(&utxo);
        let genesis = SpvHeader {
            version: 1,
            prev_hash: [0u8; 32],
            merkle_root: [1u8; 32],
            utxo_root,
            timestamp: utxo_timestamp,
            bits: 0x207f_ffff,
            nonce: 1,
            stake_modifier: 0,
            height: 0,
        };
        let genesis_hash = genesis.hash();

        // Search for a kernel-passing timestamp (target = value / 1000).
        // Kernel uses prev_stake_modifier (0 for genesis child), not the new header's modifier.
        let prev_modifier = 0u64;
        let modifier = compute_stake_modifier(prev_modifier, &genesis_hash);
        let search_start = if young {
            utxo_timestamp + 3600
        } else {
            now - 100_000
        };
        let mut header_timestamp = search_start;
        while !check_stake_kernel(
            prev_modifier,
            staked_value,
            &utxo.txid,
            utxo.vout,
            header_timestamp,
        ) {
            header_timestamp += 1;
            // safety bound: if we scan far, eventually kernel hits (value large)
            if header_timestamp > search_start + 1_000_000 {
                panic!("kernel search exhausted");
            }
        }

        // Coinstake spending the UTXO, minting `reward` on top.
        let mut coinstake = Transaction {
            version: 1,
            tx_type: TxType::Coinstake,
            inputs: vec![TxInput {
                prev_txid: utxo.txid,
                prev_vout: utxo.vout,
                script_sig: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    value: 0,
                    script_pubkey: Vec::new(),
                },
                TxOutput {
                    value: staked_value + reward,
                    script_pubkey: key.script_pubkey.clone(),
                },
            ],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        coinstake.inputs[0].script_sig = sign_coinstake(&coinstake, &utxo, &key);

        // Tx merkle proof: coinstake at index 0 plus a dummy second tx.
        let txids = vec![coinstake.txid(), [0x99u8; 32]];
        let tx_tree = MerkleTree::build(&txids);
        let tx_merkle_proof = tx_tree.proof(0).unwrap();

        let utxo_proof = UtxoInclusionProof {
            leaf_index: 0,
            siblings: Vec::new(),
            root: utxo_root,
        };

        let header = SpvHeader {
            version: 2,
            prev_hash: genesis_hash,
            merkle_root: tx_tree.root(),
            utxo_root: [7u8; 32],
            timestamp: header_timestamp,
            bits: genesis.bits,
            nonce: 0,
            stake_modifier: modifier,
            height: 1,
        };

        let proof = StakeProof {
            coinstake,
            tx_merkle_proof,
            utxo,
            utxo_proof,
            prev_stake_modifier: 0,
        };

        PosFixture {
            genesis,
            header,
            proof,
        }
    }

    fn seeded_chain(genesis: &SpvHeader) -> SpvChain {
        let mut chain = SpvChain::new();
        chain.add_trusted_header(genesis.clone()).unwrap();
        chain
    }

    #[test]
    fn test_legacy_stake_proof_fails_closed_without_transition_proof() {
        let f = make_fixture(500 * COIN, 1_000, false);
        let mut chain = seeded_chain(&f.genesis);
        let error = chain.add_pos_header(f.header, f.proof).unwrap_err();
        assert!(error.to_string().contains("post-state"));
        assert_eq!(chain.best_height(), 0);
        assert_eq!(chain.len(), 1);
    }

    #[test]
    fn test_add_pos_header_bad_kernel_rejected() {
        let mut f = make_fixture(500 * COIN, 1_000, false);
        f.proof.prev_stake_modifier ^= 1;
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_add_pos_header_bad_utxo_proof_rejected() {
        let mut f = make_fixture(500 * COIN, 1_000, false);
        f.proof.utxo_proof.root = [0xffu8; 32];
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_add_pos_header_bad_signature_rejected() {
        let mut f = make_fixture(500 * COIN, 1_000, false);
        // Corrupt a byte inside the DER signature (after the 0x30 tag).
        f.proof.coinstake.inputs[0].script_sig[5] ^= 0xff;
        // Rebuild the tx merkle proof so inclusion passes and the failure
        // isolates the signature check.
        let txids = vec![f.proof.coinstake.txid(), [0x99u8; 32]];
        let tree = MerkleTree::build(&txids);
        f.proof.tx_merkle_proof = tree.proof(0).unwrap();
        f.header.merkle_root = tree.root();
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_add_pos_header_reward_excess_rejected() {
        let f = make_fixture(500 * COIN, 50 * COIN, false);
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_add_pos_header_age_violation_rejected() {
        let f = make_fixture(1000 * COIN, 1_000, true);
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_forged_utxo_value_tampered_rejected() {
        let mut f = make_fixture(500 * COIN, 1_000, false);
        // inflate UTXO value: leaf hash will no longer match proof
        f.proof.utxo.value += 100 * COIN;
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
    }

    #[test]
    fn test_utxo_root_forgery_fails_closed_immediately() {
        let mut f = make_fixture(500 * COIN, 1_000, false);
        f.header.utxo_root = [0xaa; 32];
        let mut chain = seeded_chain(&f.genesis);
        assert!(chain.add_pos_header(f.header, f.proof).is_err());
        assert_eq!(chain.best_height(), 0);
        assert_eq!(chain.len(), 1);
    }
    #[test]
    fn test_p2cs_signature_verification() {
        use crate::stake::{SpvUtxo, Transaction, TxInput, TxType};
        use secp256k1::{Message, Secp256k1, SecretKey};

        let secp = Secp256k1::new();
        let staking_sk = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let staking_pk = secp256k1::PublicKey::from_secret_key(&secp, &staking_sk);
        let spending_sk = SecretKey::from_slice(&[9u8; 32]).unwrap();
        let spending_pk = secp256k1::PublicKey::from_secret_key(&secp, &spending_sk);

        let sh = vtorrent_core::crypto::hash160(&staking_pk.serialize());
        let ph = vtorrent_core::crypto::hash160(&spending_pk.serialize());
        let script = vtorrent_script::standard::build_p2cs(&sh, &ph, 1_700_000_000).unwrap();

        let utxo = SpvUtxo {
            txid: [1u8; 32],
            vout: 0,
            value: 100_000_000,
            script_pubkey: script.as_bytes().to_vec(),
            height: 1,
            timestamp: 0,
        };

        // Build a coinstake signed by the staking key on the OP_IF branch.
        let mut coinstake = Transaction {
            version: 1,
            tx_type: TxType::Coinstake,
            inputs: vec![TxInput {
                prev_txid: utxo.txid,
                prev_vout: utxo.vout,
                script_sig: Vec::new(),
                sequence: 0xffffffff,
            }],
            outputs: vec![crate::stake::TxOutput {
                value: 100_000_000,
                script_pubkey: script.as_bytes().to_vec(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let sign = |tx: &mut Transaction, sk: &SecretKey, pk: &secp256k1::PublicKey| {
            let sighash = tx.sighash(0, &utxo.script_pubkey);
            let mut sig = secp
                .sign_ecdsa(&Message::from_digest(sighash), sk)
                .serialize_der()
                .to_vec();
            sig.push(0x01);
            let pk = pk.serialize();
            let mut ss = Vec::new();
            ss.push(sig.len() as u8);
            ss.extend_from_slice(&sig);
            ss.push(pk.len() as u8);
            ss.extend_from_slice(&pk);
            ss.push(0x51); // OP_TRUE
            tx.inputs[0].script_sig = ss;
        };

        sign(&mut coinstake, &staking_sk, &staking_pk);
        verify_p2cs_signature(&coinstake, &utxo).expect("valid P2CS coinstake");

        // Wrong key (spending key) must fail.
        let mut bad = coinstake.clone();
        sign(&mut bad, &spending_sk, &spending_pk);
        assert!(
            verify_p2cs_signature(&bad, &utxo).is_err(),
            "spending key must not sign a coinstake"
        );

        // R1: a coinstake that redirects value away from the P2CS script must
        // be rejected even with a valid staking-key signature.
        let mut redirect = coinstake.clone();
        redirect.outputs.push(crate::stake::TxOutput {
            value: 1,
            script_pubkey: vec![
                0x76, 0xa9, 0x14, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
                0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0x88, 0xac,
            ],
        });
        sign(&mut redirect, &staking_sk, &staking_pk);
        assert!(
            verify_p2cs_signature(&redirect, &utxo).is_err(),
            "redirecting value must be rejected"
        );

        // R1: a coinstake that re-locks only a marker burns the principal and
        // must be rejected even with a valid staking-key signature.
        let mut burn = coinstake.clone();
        burn.outputs[0].value = 1;
        sign(&mut burn, &staking_sk, &staking_pk);
        assert!(
            verify_p2cs_signature(&burn, &utxo).is_err(),
            "burning the P2CS principal must be rejected"
        );
    }
}

#[cfg(test)]
mod pq_spv_tests {
    use super::*;
    use crate::stake::{SpvUtxo, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_pq::PqKeypair;
    use vtorrent_script::standard::{build_p2pqcs, build_p2pqh};
    use vtorrent_script::AuthWitness;

    const COIN: u64 = 100_000_000;
    const HEIGHT: u32 = 1_000;
    const TIMESTAMP: u32 = 1_700_000_000;

    fn utxo(script: Vec<u8>, value: u64) -> SpvUtxo {
        SpvUtxo {
            txid: [0x42u8; 32],
            vout: 0,
            value,
            script_pubkey: script,
            height: 1,
            timestamp: TIMESTAMP - 100_000,
        }
    }

    fn pq_tx(
        script: &[u8],
        script_sig: Vec<u8>,
        signers: &[PqKeypair],
        signed_index: usize,
        value: u64,
        lock_time: u32,
    ) -> Transaction {
        let mut tx = Transaction {
            version: 2,
            tx_type: TxType::Coinstake,
            inputs: vec![TxInput {
                prev_txid: [0x42u8; 32],
                prev_vout: 0,
                script_sig,
                sequence: 0xffff_fffe,
            }],
            outputs: vec![
                TxOutput {
                    value: 0,
                    script_pubkey: Vec::new(),
                },
                TxOutput {
                    value,
                    script_pubkey: script.to_vec(),
                },
            ],
            lock_time,
            claim_address: None,
            claim_signature: None,
            auth: signers
                .iter()
                .map(|key| AuthWitness {
                    public_key: key.public_key_bytes(),
                    signature: Vec::new(),
                })
                .collect(),
        };
        let sighash = tx.sighash(0, script);
        tx.auth[signed_index].signature = signers[signed_index].sign_digest(&sighash);
        tx
    }

    fn resign(tx: &mut Transaction, script: &[u8], signed_index: usize, signer: &PqKeypair) {
        let sighash = tx.sighash(0, script);
        tx.auth[signed_index].signature = signer.sign_digest(&sighash);
    }

    #[test]
    fn verifies_a_p2pqh_coinstake() {
        let key = PqKeypair::from_seed([7u8; 32]);
        let script = build_p2pqh(&key.address().hash)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let tx = pq_tx(&script, vec![0x00], &[key], 0, 1_001 * COIN, HEIGHT);
        verify_pq_signature(&tx, &utxo, HEIGHT, TIMESTAMP).unwrap();
    }

    #[test]
    fn verifies_a_p2pqcs_hot_branch_coinstake() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let tx = pq_tx(&script, vec![0x00, 0x51], &[hot], 0, 1_001 * COIN, HEIGHT);
        verify_pq_signature(&tx, &utxo, HEIGHT, TIMESTAMP).unwrap();
    }

    #[test]
    fn verifies_a_p2pqcs_cold_branch_with_a_satisfied_timelock() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, HEIGHT - 1)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let tx = pq_tx(&script, vec![0x00, 0x00], &[cold], 0, 1_001 * COIN, HEIGHT);
        verify_pq_signature(&tx, &utxo, HEIGHT, TIMESTAMP).unwrap();
    }

    #[test]
    fn reads_the_witness_index_from_the_scriptsig() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let dummy = PqKeypair::from_seed([9u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let tx = pq_tx(
            &script,
            vec![0x51, 0x51],
            &[dummy, hot],
            1,
            1_001 * COIN,
            HEIGHT,
        );
        verify_pq_signature(&tx, &utxo, HEIGHT, TIMESTAMP).unwrap();
    }

    #[test]
    fn rejects_a_tampered_pq_signature_and_wrong_hash() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let wrong = PqKeypair::from_seed([9u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let mut tampered = pq_tx(
            &script,
            vec![0x00, 0x51],
            std::slice::from_ref(&hot),
            0,
            1_001 * COIN,
            HEIGHT,
        );
        tampered.auth[0].signature[0] ^= 0xff;
        assert!(verify_pq_signature(&tampered, &utxo, HEIGHT, TIMESTAMP).is_err());
        let wrong_hash = pq_tx(&script, vec![0x00, 0x51], &[wrong], 0, 1_001 * COIN, HEIGHT);
        assert!(verify_pq_signature(&wrong_hash, &utxo, HEIGHT, TIMESTAMP).is_err());
    }

    #[test]
    fn rejects_an_unsatisfied_cold_timelock() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, HEIGHT + 10)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let tx = pq_tx(&script, vec![0x00, 0x00], &[cold], 0, 1_001 * COIN, HEIGHT);
        assert!(verify_pq_signature(&tx, &utxo, HEIGHT, TIMESTAMP).is_err());
    }

    #[test]
    fn rejects_a_positive_redirect_but_allows_a_zero_value_marker() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);

        let mut redirect = pq_tx(
            &script,
            vec![0x00, 0x51],
            std::slice::from_ref(&hot),
            0,
            1_001 * COIN,
            HEIGHT,
        );
        redirect.outputs.push(TxOutput {
            value: 1,
            script_pubkey: vec![0x51],
        });
        resign(&mut redirect, &script, 0, &hot);
        assert!(verify_pq_signature(&redirect, &utxo, HEIGHT, TIMESTAMP).is_err());

        let mut marker = pq_tx(
            &script,
            vec![0x00, 0x51],
            std::slice::from_ref(&hot),
            0,
            1_001 * COIN,
            HEIGHT,
        );
        marker.outputs.push(TxOutput {
            value: 0,
            script_pubkey: vec![0x51],
        });
        resign(&mut marker, &script, 0, &hot);
        verify_pq_signature(&marker, &utxo, HEIGHT, TIMESTAMP).unwrap();
    }

    #[test]
    fn rejects_a_coinstake_that_relocks_less_than_the_stake() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);
        let mut burn = pq_tx(
            &script,
            vec![0x00, 0x51],
            std::slice::from_ref(&hot),
            0,
            1_000 * COIN - 1,
            HEIGHT,
        );
        resign(&mut burn, &script, 0, &hot);
        assert!(verify_pq_signature(&burn, &utxo, HEIGHT, TIMESTAMP).is_err());
    }

    #[test]
    fn reads_branch_and_index_from_the_stack_top() {
        let hot = PqKeypair::from_seed([7u8; 32]);
        let cold = PqKeypair::from_seed([8u8; 32]);
        let dummy = PqKeypair::from_seed([9u8; 32]);
        let script = build_p2pqcs(&hot.address().hash, &cold.address().hash, 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let utxo = utxo(script.clone(), 1_000 * COIN);

        // <0> OP_FALSE OP_TRUE: the top is true, so the node takes the hot
        // branch and uses the second-from-top item as the witness index.
        let hot_tx = pq_tx(
            &script,
            vec![0x00, 0x00, 0x51],
            std::slice::from_ref(&hot),
            0,
            1_001 * COIN,
            HEIGHT,
        );
        verify_pq_signature(&hot_tx, &utxo, HEIGHT, TIMESTAMP).unwrap();

        // <0> OP_TRUE OP_FALSE: the top is false, so the node takes the cold
        // branch and uses the second-from-top OP_1 as auth[1].
        let cold_tx = pq_tx(
            &script,
            vec![0x00, 0x51, 0x00],
            &[dummy.clone(), cold],
            1,
            1_001 * COIN,
            HEIGHT,
        );
        verify_pq_signature(&cold_tx, &utxo, HEIGHT, TIMESTAMP).unwrap();

        // Same cold branch shape with the hot key at auth[1] must fail.
        let wrong = pq_tx(
            &script,
            vec![0x00, 0x51, 0x00],
            &[dummy, hot],
            1,
            1_001 * COIN,
            HEIGHT,
        );
        assert!(verify_pq_signature(&wrong, &utxo, HEIGHT, TIMESTAMP).is_err());
    }
}
