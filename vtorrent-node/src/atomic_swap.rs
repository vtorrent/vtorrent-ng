/// Atomic Swap / HTLC Module for vTorrent 2.0
///
/// Implements Hash Time-Locked Contracts (HTLCs) for trustless P2P trading.
///
/// An atomic swap between two parties (Alice and Bob) works as follows:
///
/// 1. Alice generates a random secret `s` and computes `h = SHA256(s)`.
/// 2. Alice creates an HTLC on the VTR chain:
///    - Locks her VTR with: "pay to Bob if he reveals `s`, OR refund to Alice after timeout"
/// 3. Bob sees the HTLC on the VTR chain and creates a matching HTLC on the other chain
///    (e.g., BTC, LTC) using the same hash `h`:
///    - Locks his BTC with: "pay to Alice if she reveals `s`, OR refund to Bob after timeout"
/// 4. Alice claims Bob's BTC by revealing `s` — this also reveals `s` to Bob.
/// 5. Bob uses `s` to claim Alice's VTR.
///
/// If either party fails to act, the timelock ensures funds are returned.
///
/// This module implements the VTR side of the swap.
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use vtorrent_core::time::now_timestamp_u32;

use crate::{
    block::{Transaction, TxInput, TxOutput, TxType},
    error::{NodeError, Result},
};

/// Default HTLC locktime: 48 hours in seconds.
pub const DEFAULT_HTLC_LOCKTIME: u32 = 48 * 3600;

/// Minimum HTLC locktime: 1 hour.
pub const MIN_HTLC_LOCKTIME: u32 = 3600;

/// Maximum HTLC locktime: 7 days.
pub const MAX_HTLC_LOCKTIME: u32 = 7 * 24 * 3600;

/// Largest positive 4-byte script number the engine accepts for CLTV. Values
/// above this would be encoded with the sign bit set and fail the refund path.
pub const MAX_SCRIPT_LOCKTIME: u32 = 0x7FFF_FFFF;

/// Fixed fee for VTR-side HTLC transactions (funding, claim, refund).
///
/// The custom HTLC script is larger than a standard P2PKH input, so this is
/// intentionally conservative. Shared by the RPC and Tauri frontends so both
/// legs of a swap always agree on the fee.
pub const VTR_HTLC_FEE_SATOSHIS: u64 = 10_000;

/// Fixed fee for PQ VTR HTLC funding, claims, and refunds.
///
/// A PQ HTLC input carries a ~5.3 KB auth witness; 100,000 sat covers that at
/// 10 sat/B with margin. Shared by both parties and provisional until the
/// stage-4 fee model lands.
pub const VTR_PQ_HTLC_FEE_SATOSHIS: u64 = 100_000;

/// Fixed fee floor for BTC-side HTLC transactions (funding, claim, refund).
///
/// A single-input BTC HTLC transaction is roughly 140 vbytes, so 5,000 sats
/// covers about 35 sat/vB. The old 1,000-sat value stalled funding and refunds
/// once the network rate rose above ~7 sat/vB. Claims are RBF-signalling and
/// can be bumped; funding and refunds cannot be replaced safely, so their
/// fixed fee must be conservative.
pub const BTC_HTLC_FEE_SATOSHIS: u64 = 5_000;

/// Operator override for the BTC HTLC fee floor.
///
/// A fee spike above the compiled floor can be handled without rebuilding the
/// daemon by setting `VTORRENT_BTC_HTLC_FEE_SATOSHIS` (values below the
/// compiled floor are ignored). This is still a fixed fee, not a live
/// estimator; claims remain RBF-signalling for explicit bumps.
pub fn btc_htlc_fee_satoshis() -> u64 {
    static FEE: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        std::env::var("VTORRENT_BTC_HTLC_FEE_SATOSHIS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|fee| *fee >= BTC_HTLC_FEE_SATOSHIS)
            .unwrap_or(BTC_HTLC_FEE_SATOSHIS)
    });
    *FEE
}

/// An HTLC (Hash Time-Locked Contract) for atomic swaps.
#[derive(Debug, Clone)]
pub struct Htlc {
    /// SHA256 hash of the secret preimage.
    pub hash_lock: [u8; 32],
    /// The recipient address (can claim by revealing the preimage).
    pub recipient: String,
    /// The refund address (can reclaim after timeout).
    pub refund_address: String,
    /// ML-DSA claim key (`Q…`) for a PQ HTLC. `None` keeps the ECDSA HTLC.
    pub claim_pq_address: Option<String>,
    /// ML-DSA refund key (`Q…`) for a PQ HTLC. `None` keeps the ECDSA HTLC.
    pub refund_pq_address: Option<String>,
    /// Unix timestamp after which the refund is valid.
    pub expiry: u32,
    /// The amount locked in satoshis.
    pub amount: u64,
    /// The transaction ID of the HTLC funding transaction (set after broadcast).
    pub funding_txid: Option<[u8; 32]>,
}

impl Htlc {
    /// Create a new HTLC.
    pub fn new(
        hash_lock: [u8; 32],
        recipient: String,
        refund_address: String,
        locktime_seconds: u32,
        amount: u64,
    ) -> Result<Self> {
        if locktime_seconds < MIN_HTLC_LOCKTIME {
            return Err(NodeError::AtomicSwap(format!(
                "Locktime {} is below minimum {}",
                locktime_seconds, MIN_HTLC_LOCKTIME
            )));
        }
        if locktime_seconds > MAX_HTLC_LOCKTIME {
            return Err(NodeError::AtomicSwap(format!(
                "Locktime {} exceeds maximum {}",
                locktime_seconds, MAX_HTLC_LOCKTIME
            )));
        }
        if amount == 0 {
            return Err(NodeError::AtomicSwap("HTLC amount cannot be zero".into()));
        }
        // Reject invalid addresses up front: an unparseable address would
        // otherwise silently lock funds to a zero hash160 (unspendable).
        if vtorrent_core::address::validate_p2pkh(&recipient).is_err() {
            return Err(NodeError::AtomicSwap(format!(
                "Invalid recipient address: {}",
                recipient
            )));
        }
        if vtorrent_core::address::validate_p2pkh(&refund_address).is_err() {
            return Err(NodeError::AtomicSwap(format!(
                "Invalid refund address: {}",
                refund_address
            )));
        }

        let now = now_timestamp_u32();
        let expiry = now.checked_add(locktime_seconds).ok_or_else(|| {
            NodeError::AtomicSwap(
                "HTLC expiry overflow: timestamp + locktime exceeds u32::MAX".into(),
            )
        })?;
        if expiry > MAX_SCRIPT_LOCKTIME {
            return Err(NodeError::AtomicSwap(format!(
                "HTLC expiry {expiry} exceeds the maximum script locktime {MAX_SCRIPT_LOCKTIME}"
            )));
        }

        Ok(Self {
            hash_lock,
            recipient,
            refund_address,
            claim_pq_address: None,
            refund_pq_address: None,
            expiry,
            amount,
            funding_txid: None,
        })
    }

    /// Create an HTLC with an explicit expiry timestamp (for reconstructing a
    /// previously-funded HTLC so its script matches exactly).
    pub fn with_expiry(
        hash_lock: [u8; 32],
        recipient: String,
        refund_address: String,
        expiry: u32,
        amount: u64,
    ) -> Result<Self> {
        if amount == 0 {
            return Err(NodeError::AtomicSwap("HTLC amount cannot be zero".into()));
        }
        if expiry > MAX_SCRIPT_LOCKTIME {
            return Err(NodeError::AtomicSwap(format!(
                "HTLC expiry {expiry} exceeds the maximum script locktime {MAX_SCRIPT_LOCKTIME}"
            )));
        }
        if vtorrent_core::address::validate_p2pkh(&recipient).is_err() {
            return Err(NodeError::AtomicSwap(format!(
                "Invalid recipient address: {}",
                recipient
            )));
        }
        if vtorrent_core::address::validate_p2pkh(&refund_address).is_err() {
            return Err(NodeError::AtomicSwap(format!(
                "Invalid refund address: {}",
                refund_address
            )));
        }
        Ok(Self {
            hash_lock,
            recipient,
            refund_address,
            claim_pq_address: None,
            refund_pq_address: None,
            expiry,
            amount,
            funding_txid: None,
        })
    }

    /// Create a PQ VTR HTLC with explicit V payout addresses and Q
    /// claim/refund authorisation keys.
    pub fn with_expiry_pq(
        hash_lock: [u8; 32],
        recipient: String,
        refund_address: String,
        claim_pq_address: String,
        refund_pq_address: String,
        expiry: u32,
        amount: u64,
    ) -> Result<Self> {
        let mut htlc = Self::with_expiry(hash_lock, recipient, refund_address, expiry, amount)?;
        vtorrent_pq::PqAddress::parse(&claim_pq_address).map_err(|_| {
            NodeError::AtomicSwap(format!("invalid claim PQ address: {claim_pq_address}"))
        })?;
        vtorrent_pq::PqAddress::parse(&refund_pq_address).map_err(|_| {
            NodeError::AtomicSwap(format!("invalid refund PQ address: {refund_pq_address}"))
        })?;
        htlc.claim_pq_address = Some(claim_pq_address);
        htlc.refund_pq_address = Some(refund_pq_address);
        Ok(htlc)
    }

    /// Whether this is a PQ HTLC rather than the legacy ECDSA shape.
    pub fn is_pq(&self) -> bool {
        self.claim_pq_address.is_some() && self.refund_pq_address.is_some()
    }

    /// Build the HTLC script (locking script / scriptPubKey).
    ///
    /// Script logic:
    /// ```text
    /// OP_IF
    ///   OP_SHA256 <hash_lock> OP_EQUALVERIFY
    ///   OP_DUP OP_HASH160 <recipient_hash160> OP_EQUALVERIFY OP_CHECKSIG
    /// OP_ELSE
    ///   <expiry> OP_CHECKLOCKTIMEVERIFY OP_DROP
    ///   OP_DUP OP_HASH160 <refund_hash160> OP_EQUALVERIFY OP_CHECKSIG
    /// OP_ENDIF
    /// ```
    pub fn build_script(&self) -> Result<Vec<u8>> {
        if self.expiry > MAX_SCRIPT_LOCKTIME {
            return Err(NodeError::AtomicSwap(format!(
                "HTLC expiry {} exceeds the maximum script locktime {MAX_SCRIPT_LOCKTIME}",
                self.expiry
            )));
        }
        if let (Some(claim), Some(refund)) = (&self.claim_pq_address, &self.refund_pq_address) {
            let claim = vtorrent_pq::PqAddress::parse(claim)
                .map_err(|_| NodeError::AtomicSwap("invalid claim PQ address".into()))?;
            let refund = vtorrent_pq::PqAddress::parse(refund)
                .map_err(|_| NodeError::AtomicSwap("invalid refund PQ address".into()))?;
            return vtorrent_script::build_pq_htlc(
                &self.hash_lock,
                &claim.hash,
                &refund.hash,
                self.expiry,
            )
            .map(|script| script.as_bytes().to_vec())
            .map_err(|error| NodeError::AtomicSwap(format!("unable to build PQ HTLC: {error}")));
        }
        let recipient_hash = address_to_hash160(&self.recipient).ok_or_else(|| {
            NodeError::AtomicSwap(format!("invalid recipient address: {}", self.recipient))
        })?;
        let refund_hash = address_to_hash160(&self.refund_address).ok_or_else(|| {
            NodeError::AtomicSwap(format!("invalid refund address: {}", self.refund_address))
        })?;
        let expiry_bytes = self.expiry.to_le_bytes();

        // OP_IF branch (claim with preimage). OP_SIZE 32 pins the preimage
        // length to match the BTC-side HTLC so a revealing party cannot
        // satisfy one chain's hash-lock with an encoding the other rejects.
        let mut script = vec![
            0x63, // OP_IF
            0x82, // OP_SIZE
            0x01, // push 1 byte
            0x20, // 32
            0x88, // OP_EQUALVERIFY
            0xa8, // OP_SHA256
        ];
        script.push(0x20); // push 32 bytes
        script.extend_from_slice(&self.hash_lock);
        script.push(0x88); // OP_EQUALVERIFY
        script.push(0x76); // OP_DUP
        script.push(0xa9); // OP_HASH160
        script.push(0x14); // push 20 bytes
        script.extend_from_slice(&recipient_hash);
        script.push(0x88); // OP_EQUALVERIFY
        script.push(0xac); // OP_CHECKSIG

        // OP_ELSE branch (refund after timeout)
        script.push(0x67); // OP_ELSE
        script.push(0x04); // push 4 bytes (expiry timestamp)
        script.extend_from_slice(&expiry_bytes);
        script.push(0xb1); // OP_CHECKLOCKTIMEVERIFY
        script.push(0x75); // OP_DROP
        script.push(0x76); // OP_DUP
        script.push(0xa9); // OP_HASH160
        script.push(0x14); // push 20 bytes
        script.extend_from_slice(&refund_hash);
        script.push(0x88); // OP_EQUALVERIFY
        script.push(0xac); // OP_CHECKSIG

        script.push(0x68); // OP_ENDIF

        Ok(script)
    }

    /// Build the funding transaction that locks VTR into the HTLC.
    pub fn build_funding_tx(
        &self,
        input_txid: [u8; 32],
        input_vout: u32,
        input_value: u64,
        fee: u64,
    ) -> Result<Transaction> {
        // Use checked arithmetic so a huge amount/fee cannot overflow and mint
        // a bogus change output.
        let required = self
            .amount
            .checked_add(fee)
            .ok_or_else(|| NodeError::AtomicSwap("amount + fee overflow".into()))?;
        if input_value < required {
            return Err(NodeError::AtomicSwap(format!(
                "Insufficient input: {} < {} + {} (fee)",
                input_value, self.amount, fee
            )));
        }

        let mut outputs = vec![TxOutput {
            value: self.amount,
            script_pubkey: self.build_script()?,
        }];

        // Change output
        let change = input_value - required;
        if change > 0 {
            outputs.push(TxOutput {
                value: change,
                script_pubkey: p2pkh_script(&self.refund_address).ok_or_else(|| {
                    NodeError::AtomicSwap(format!(
                        "invalid refund address: {}",
                        self.refund_address
                    ))
                })?,
            });
        }

        Ok(Transaction {
            version: 1,
            tx_type: TxType::AtomicSwap,
            inputs: vec![TxInput {
                prev_txid: input_txid,
                prev_vout: input_vout,
                script_sig: Vec::new(), // filled in by wallet when signing
                sequence: u32::MAX - 1, // enable CLTV
            }],
            outputs,
            lock_time: 0,
            claim_address: Some(self.recipient.clone()),
            claim_signature: None,
            auth: Vec::new(),
        })
    }

    /// Build the claim transaction (recipient reveals the preimage).
    pub fn build_claim_tx(
        &self,
        funding_txid: [u8; 32],
        preimage: &[u8; 32],
        recipient_pubkey: &[u8],
        recipient_sig: &[u8],
        fee: u64,
    ) -> Result<Transaction> {
        if self.is_pq() {
            return Err(NodeError::AtomicSwap(
                "PQ HTLC transactions must be signed with the wallet-service PQ builder".into(),
            ));
        }
        let mut tx = self.build_claim_tx_unsigned(funding_txid, preimage, fee)?;

        // Build the scriptSig for claiming:
        // <sig> <pubkey> <preimage> OP_TRUE (OP_1)
        let mut script_sig = Vec::new();
        script_sig.push(recipient_sig.len() as u8);
        script_sig.extend_from_slice(recipient_sig);
        script_sig.push(recipient_pubkey.len() as u8);
        script_sig.extend_from_slice(recipient_pubkey);
        script_sig.push(0x20); // push 32 bytes
        script_sig.extend_from_slice(preimage);
        script_sig.push(0x51); // OP_1 (true branch)
        tx.inputs[0].script_sig = script_sig;

        Ok(tx)
    }

    /// Build an unsigned claim transaction (empty scriptSig) for signing.
    pub fn build_claim_tx_unsigned(
        &self,
        funding_txid: [u8; 32],
        preimage: &[u8; 32],
        fee: u64,
    ) -> Result<Transaction> {
        // Verify the preimage matches the hash lock
        let hash = sha256(preimage);
        if hash != self.hash_lock {
            return Err(NodeError::AtomicSwap(
                "Preimage does not match hash lock".into(),
            ));
        }

        Ok(Transaction {
            version: if self.is_pq() { 2 } else { 1 },
            tx_type: TxType::AtomicSwap,
            inputs: vec![TxInput {
                prev_txid: funding_txid,
                prev_vout: 0,
                script_sig: Vec::new(),
                // Signal replaceability: a claim may need a higher fee to
                // replace a competing maker refund, and the HTLC script uses
                // CLTV on the refund branch only.
                sequence: u32::MAX - 2,
            }],
            outputs: vec![TxOutput {
                value: self.amount.saturating_sub(fee),
                script_pubkey: p2pkh_script(&self.recipient).ok_or_else(|| {
                    NodeError::AtomicSwap(format!("invalid recipient address: {}", self.recipient))
                })?,
            }],
            lock_time: 0,
            claim_address: Some(self.recipient.clone()),
            claim_signature: None,
            auth: Vec::new(),
        })
    }

    /// Build the refund transaction (initiator reclaims after timeout).
    pub fn build_refund_tx(
        &self,
        funding_txid: [u8; 32],
        refund_pubkey: &[u8],
        refund_sig: &[u8],
        fee: u64,
    ) -> Result<Transaction> {
        if self.is_pq() {
            return Err(NodeError::AtomicSwap(
                "PQ HTLC transactions must be signed with the wallet-service PQ builder".into(),
            ));
        }
        let now = now_timestamp_u32();
        if now < self.expiry {
            return Err(NodeError::AtomicSwap(format!(
                "HTLC has not expired yet. Expires at {}, current time {}",
                self.expiry, now
            )));
        }

        let mut tx = self.build_refund_tx_unsigned(funding_txid, fee)?;

        // Build the scriptSig for refunding:
        // <sig> <pubkey> OP_FALSE (OP_0)
        let mut script_sig = Vec::new();
        script_sig.push(refund_sig.len() as u8);
        script_sig.extend_from_slice(refund_sig);
        script_sig.push(refund_pubkey.len() as u8);
        script_sig.extend_from_slice(refund_pubkey);
        script_sig.push(0x00); // OP_0 (false branch)
        tx.inputs[0].script_sig = script_sig;

        Ok(tx)
    }

    /// Build an unsigned refund transaction (empty scriptSig) for signing.
    ///
    /// The expiry check is performed by the caller (which may use a mock clock
    /// in regtest), so this builder does not consult the wall clock.
    pub fn build_refund_tx_unsigned(
        &self,
        funding_txid: [u8; 32],
        fee: u64,
    ) -> Result<Transaction> {
        Ok(Transaction {
            version: if self.is_pq() { 2 } else { 1 },
            tx_type: TxType::AtomicSwap,
            inputs: vec![TxInput {
                prev_txid: funding_txid,
                prev_vout: 0,
                script_sig: Vec::new(),
                sequence: u32::MAX - 1,
            }],
            outputs: vec![TxOutput {
                value: self.amount.saturating_sub(fee),
                script_pubkey: p2pkh_script(&self.refund_address).ok_or_else(|| {
                    NodeError::AtomicSwap(format!(
                        "invalid refund address: {}",
                        self.refund_address
                    ))
                })?,
            }],
            lock_time: self.expiry,
            claim_address: Some(self.refund_address.clone()),
            claim_signature: None,
            auth: Vec::new(),
        })
    }

    /// Check if the HTLC has expired.
    pub fn is_expired(&self) -> bool {
        let now = now_timestamp_u32();
        now >= self.expiry
    }

    /// Seconds remaining until expiry (0 if already expired).
    pub fn seconds_until_expiry(&self) -> u32 {
        let now = now_timestamp_u32();
        self.expiry.saturating_sub(now)
    }
}

/// A swap order posted to the P2P DEX order book.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SwapOrder {
    /// Unique order ID (SHA256 of the order data).
    pub order_id: [u8; 32],
    /// The maker's VTR address.
    pub maker_address: String,
    /// The maker's ML-DSA refund key (`Q…`) for a PQ VTR HTLC.
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    /// The maker's BTC address (where they receive BTC when claiming).
    pub maker_btc_address: Option<String>,
    /// Amount of VTR the maker is offering.
    pub vtr_amount: u64,
    /// The target asset (e.g., "BTC", "LTC").
    pub target_asset: String,
    /// Amount of the target asset requested.
    pub target_amount: u64,
    /// The HTLC hash lock (set when the maker creates the HTLC after matching).
    pub hash_lock: Option<[u8; 32]>,
    /// The funding transaction ID once the maker's VTR HTLC is in the mempool.
    pub funding_txid: Option<[u8; 32]>,
    /// The taker's VTR address (the HTLC recipient), set once matched.
    pub taker_address: Option<String>,
    /// The taker's ML-DSA claim key (`Q…`), set once matched.
    #[serde(default)]
    pub taker_pq_address: Option<String>,
    /// Secret preimage retained locally until the swap claim is executed.
    pub preimage: Option<[u8; 32]>,
    /// Order expiry timestamp.
    pub expiry: u32,
    /// Unix timestamp when the order was created.
    pub created_at: u64,
    /// Order status.
    pub status: OrderStatus,
}

/// A public, serializable view of a swap order for P2P gossip.
///
/// Excludes the secret preimage and the private funding txid, which must never
/// leave the maker's node.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrderAnnouncement {
    pub order_id: [u8; 32],
    /// Recoverable signature by the maker over the announcement terms, so a
    /// peer cannot place or mutate an order for another address.
    #[serde(default)]
    pub signature: Option<String>,
    pub maker_address: String,
    /// The maker's ML-DSA refund key (`Q…`) for a PQ VTR HTLC.
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    pub maker_btc_address: Option<String>,
    pub vtr_amount: u64,
    pub target_asset: String,
    pub target_amount: u64,
    pub hash_lock: Option<[u8; 32]>,
    pub expiry: u32,
}

impl OrderAnnouncement {
    /// Build a public announcement from a full order.
    pub fn from_order(order: &SwapOrder) -> Self {
        Self {
            order_id: order.order_id,
            signature: None,
            maker_address: order.maker_address.clone(),
            maker_pq_address: order.maker_pq_address.clone(),
            maker_btc_address: order.maker_btc_address.clone(),
            vtr_amount: order.vtr_amount,
            target_asset: order.target_asset.clone(),
            target_amount: order.target_amount,
            hash_lock: order.hash_lock,
            expiry: order.expiry,
        }
    }

    /// Canonical message signed by the maker. Every economically relevant field
    /// is included, so changing any of them invalidates the signature.
    pub fn signing_message(&self) -> String {
        format!(
            "vTorrent DEX order\nid={}\nmaker={}\nmaker_pq={}\nbtc={}\noffer={}\nasset={}\nrequest={}\nhash_lock={}\nexpiry={}",
            hex::encode(self.order_id),
            self.maker_address,
            self.maker_pq_address.as_deref().unwrap_or(""),
            self.maker_btc_address.as_deref().unwrap_or(""),
            self.vtr_amount,
            self.target_asset,
            self.target_amount,
            self.hash_lock.map(hex::encode).unwrap_or_default(),
            self.expiry,
        )
    }

    /// Attach the maker's signature.
    pub fn sign(&mut self, key: &vtorrent_core::keys::PrivateKey) -> Result<()> {
        let signed = vtorrent_core::message::sign_message(key, &self.signing_message()).map_err(
            |error| NodeError::InvalidTransaction(format!("order signing failed: {error}")),
        )?;
        self.signature = Some(signed.signature);
        Ok(())
    }

    /// Verify the maker's signature and that the order id matches the terms.
    pub fn verify(&self) -> bool {
        let Some(signature) = self.signature.as_deref() else {
            return false;
        };
        if self.order_id != self.compute_order_id() {
            return false;
        }
        vtorrent_core::message::verify_message(
            &self.maker_address,
            &self.signing_message(),
            signature,
        )
        .unwrap_or(false)
    }

    /// Deterministic order id over the signed terms (excludes the signature).
    pub fn compute_order_id(&self) -> [u8; 32] {
        let mut data = Vec::new();
        data.extend_from_slice(self.maker_address.as_bytes());
        if let Some(pq) = &self.maker_pq_address {
            data.extend_from_slice(pq.as_bytes());
        }
        data.extend_from_slice(&self.vtr_amount.to_le_bytes());
        data.extend_from_slice(self.target_asset.as_bytes());
        data.extend_from_slice(&self.target_amount.to_le_bytes());
        if let Some(btc) = &self.maker_btc_address {
            data.extend_from_slice(btc.as_bytes());
        }
        if let Some(hash_lock) = self.hash_lock {
            data.extend_from_slice(&hash_lock);
        }
        data.extend_from_slice(&self.expiry.to_le_bytes());
        sha256_bytes(&data)
    }

    /// Reconstruct a `SwapOrder` from an announcement (no preimage/funding).
    pub fn to_order(&self) -> SwapOrder {
        SwapOrder {
            order_id: self.order_id,
            maker_address: self.maker_address.clone(),
            maker_pq_address: self.maker_pq_address.clone(),
            maker_btc_address: self.maker_btc_address.clone(),
            vtr_amount: self.vtr_amount,
            target_asset: self.target_asset.clone(),
            target_amount: self.target_amount,
            hash_lock: self.hash_lock,
            funding_txid: None,
            taker_address: None,
            taker_pq_address: None,
            preimage: None,
            expiry: self.expiry,
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            status: OrderStatus::Open,
        }
    }
}

/// Status of a swap order.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum OrderStatus {
    /// Order is open and waiting for a taker.
    Open,
    /// Maker funding transaction is being built and admitted to the mempool.
    Funding,
    /// A taker has been found and the maker HTLC is funded.
    Matched,
    /// The swap is in progress (HTLCs are funded).
    InProgress,
    /// The swap completed successfully.
    Completed,
    /// The swap was cancelled or timed out.
    Cancelled,
}

/// Status of a cross-chain swap across both chains.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SwapStatus {
    /// The maker's VTR HTLC is being funded.
    Funding,
    /// The maker's VTR HTLC is funded.
    VtrFunded,
    /// BTC funding was prepared; broadcast acceptance may still be unknown.
    BtcFunding,
    /// The taker's BTC HTLC is funded.
    BtcFunded,
    /// One chain has a submitted claim or refund; the other is still unsettled.
    Settling,
    /// Claim transactions have been submitted for both chains.
    Claimed,
    /// Refund transactions have been prepared for all funded chains.
    Refunded,
}

/// Tracks a swap's lifecycle across the VTR and BTC chains.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SwapState {
    /// The order this swap belongs to.
    pub order_id: [u8; 32],
    /// The hash lock shared by both HTLCs.
    pub hash_lock: [u8; 32],
    /// The maker's ML-DSA refund key recorded in the order terms.
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    /// The taker's ML-DSA claim key recorded at match.
    #[serde(default)]
    pub taker_pq_address: Option<String>,
    /// The secret preimage, revealed by the maker's BTC claim.
    pub preimage: Option<[u8; 32]>,
    /// The maker's VTR HTLC funding txid.
    pub vtr_funding_txid: Option<[u8; 32]>,
    /// The taker's BTC HTLC funding txid.
    pub btc_funding_txid: Option<[u8; 32]>,
    /// The maker's BTC address (recipient of the BTC claim).
    pub maker_btc_address: Option<String>,
    /// The taker's BTC refund address.
    pub taker_btc_refund_address: Option<String>,
    /// The BTC amount locked in the HTLC (satoshis).
    pub btc_amount: u64,
    /// The BTC HTLC expiry (unix timestamp).
    pub btc_expiry: u32,
    pub vtr_claim_txid: Option<[u8; 32]>,
    pub btc_claim_txid: Option<[u8; 32]>,
    pub vtr_refund_txid: Option<[u8; 32]>,
    /// A refund or replacement was admitted and relayed at least once. Such a
    /// refund may still confirm from a peer's mempool, so it must never be
    /// cleared automatically.
    #[serde(default)]
    pub vtr_refund_broadcast: bool,
    pub btc_refund_txid: Option<[u8; 32]>,
    pub btc_refund_raw: Option<Vec<u8>>,
    pub btc_funding_raw: Option<Vec<u8>>,
    /// The signed BTC claim transaction, persisted so a stalled claim can be
    /// rebuilt with a higher fee and replaced (the claim is RBF-signalling).
    #[serde(default)]
    pub btc_claim_raw: Option<Vec<u8>>,
    /// Fee-approved BTC claim replacements, oldest first.
    #[serde(default)]
    pub btc_claim_replacements: Vec<BtcClaimReplacement>,
    #[serde(default)]
    pub vtr_funding_tx: Option<Transaction>,
    #[serde(default)]
    pub vtr_claim_tx: Option<Transaction>,
    /// The recorded VTR claim was broadcast but conflicted with a local
    /// transaction, so the next retry may build a higher-fee replacement.
    #[serde(default)]
    pub vtr_claim_conflicted: bool,
    /// Number of fee-bumped VTR claim replacements already built.
    #[serde(default)]
    pub vtr_claim_bumps: u8,
    #[serde(default)]
    pub vtr_refund_tx: Option<Transaction>,
    #[serde(default)]
    pub vtr_observation: Option<VtrSwapObservation>,
    #[serde(default)]
    pub btc_observation: Option<BtcSwapObservation>,
    #[serde(default)]
    pub vtr_refund_replacements: Vec<VtrRefundReplacement>,
    /// Current status.
    pub status: SwapStatus,
}

impl SwapState {
    pub fn new(order_id: [u8; 32], hash_lock: [u8; 32]) -> Self {
        Self {
            order_id,
            hash_lock,
            maker_pq_address: None,
            taker_pq_address: None,
            preimage: None,
            vtr_funding_txid: None,
            btc_funding_txid: None,
            maker_btc_address: None,
            taker_btc_refund_address: None,
            btc_amount: 0,
            btc_expiry: 0,
            vtr_claim_txid: None,
            btc_claim_txid: None,
            vtr_refund_txid: None,
            vtr_refund_broadcast: false,
            btc_refund_txid: None,
            btc_refund_raw: None,
            btc_funding_raw: None,
            btc_claim_raw: None,
            btc_claim_replacements: Vec::new(),
            vtr_funding_tx: None,
            vtr_claim_tx: None,
            vtr_claim_conflicted: false,
            vtr_claim_bumps: 0,
            vtr_refund_tx: None,
            vtr_observation: None,
            btc_observation: None,
            vtr_refund_replacements: Vec::new(),
            status: SwapStatus::Funding,
        }
    }

    pub fn refresh_status(&mut self) {
        self.status = if self.vtr_claim_txid.is_some() && self.btc_claim_txid.is_some() {
            SwapStatus::Claimed
        } else if (self.vtr_refund_txid.is_some() || self.vtr_funding_txid.is_none())
            && (self.btc_refund_txid.is_some() || self.btc_funding_txid.is_none())
            && (self.vtr_refund_txid.is_some() || self.btc_refund_txid.is_some())
        {
            SwapStatus::Refunded
        } else if self.vtr_claim_txid.is_some()
            || self.btc_claim_txid.is_some()
            || self.vtr_refund_txid.is_some()
            || self.btc_refund_txid.is_some()
        {
            SwapStatus::Settling
        } else if self.btc_funding_txid.is_some() {
            SwapStatus::BtcFunded
        } else if self.vtr_funding_txid.is_some() {
            SwapStatus::VtrFunded
        } else {
            SwapStatus::Funding
        };
    }

    pub fn latest_vtr_refund(&self) -> Option<&Transaction> {
        self.vtr_refund_replacements
            .last()
            .map(|replacement| &replacement.transaction)
            .or(self.vtr_refund_tx.as_ref())
    }

    pub fn is_vtr_refund(&self, txid: &[u8; 32]) -> bool {
        self.vtr_refund_txid.as_ref() == Some(txid)
            || self
                .vtr_refund_replacements
                .iter()
                .any(|replacement| replacement.transaction.txid() == *txid)
    }
}

/// An append-only, explicitly fee-approved replacement of a saved VTR refund.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VtrRefundReplacement {
    pub replaces_txid: [u8; 32],
    pub total_fee_satoshis: u64,
    pub approved_at: u64,
    pub transaction: Transaction,
}

/// A fee-approved BTC claim replacement.
///
/// The claim is RBF-signalling, so a stalled claim can be rebuilt with a
/// higher fee. The raw transaction is stored (not just the txid) so it can be
/// re-broadcast after a restart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BtcClaimReplacement {
    /// The claim transaction this replacement supersedes.
    pub replaces_txid: [u8; 32],
    /// The replacement transaction's own txid.
    #[serde(default)]
    pub txid: [u8; 32],
    /// Total fee paid by the replacement (satoshis).
    pub total_fee_satoshis: u64,
    /// When the operator approved this fee.
    pub approved_at: u64,
    /// Serialized signed replacement transaction.
    pub raw: Vec<u8>,
}

impl SwapState {
    /// The most recent BTC claim transaction, replacement or original.
    pub fn latest_btc_claim(&self) -> Option<&BtcClaimReplacement> {
        self.btc_claim_replacements.last()
    }
}

/// A main-chain confirmation anchor, rechecked before reporting settlement.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SwapConfirmation {
    pub txid: String,
    pub block_hash: String,
    pub height: u32,
    pub confirmations: u32,
}

/// Observed VTR state, separate from the local signed-transaction journal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VtrSwapObservation {
    pub tip_hash: String,
    pub tip_height: u32,
    pub state: VtrSettlementState,
    pub funding: Option<SwapConfirmation>,
    pub spend: Option<SwapConfirmation>,
    pub pending_spend_txid: Option<String>,
    pub reorg_count: u32,
}

/// A timestamped BTC scan snapshot, not a live view or authorization to spend.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BtcSwapObservation {
    pub network: String,
    pub observed_at: u64,
    pub tip_hash: String,
    pub tip_height: u32,
    pub scan_start: u32,
    pub state: BtcSettlementState,
    pub funding: Option<SwapConfirmation>,
    pub spend: Option<SwapConfirmation>,
    pub reorg_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtcSettlementState {
    FundingNotObserved,
    InvalidFunding,
    FundingImmature,
    FundingConfirming,
    Funded,
    ClaimConfirming,
    Claimed,
    RefundConfirming,
    Refunded,
    SpentElsewhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VtrSettlementState {
    NotFunded,
    FundingMissing,
    FundingPrepared,
    FundingPending,
    FundingConfirming,
    Funded,
    InvalidFunding,
    ClaimPrepared,
    ClaimPending,
    ClaimConfirming,
    Claimed,
    RefundPrepared,
    RefundPending,
    RefundConfirming,
    Refunded,
    CompetingSpendPending,
    SpentElsewhere,
    SpendUnknown,
}

impl SwapOrder {
    /// Create a new swap order.
    pub fn new(
        maker_address: String,
        vtr_amount: u64,
        target_asset: String,
        target_amount: u64,
        locktime_seconds: u32,
    ) -> Self {
        let now = now_timestamp_u32();

        // Compute order ID as SHA256 of the order's identifying fields.
        let mut data = Vec::new();
        data.extend_from_slice(maker_address.as_bytes());
        data.extend_from_slice(&vtr_amount.to_le_bytes());
        data.extend_from_slice(target_asset.as_bytes());
        data.extend_from_slice(&target_amount.to_le_bytes());
        data.extend_from_slice(&now.to_le_bytes());
        let order_id = sha256_bytes(&data);

        Self {
            order_id,
            maker_address,
            maker_pq_address: None,
            maker_btc_address: None,
            vtr_amount,
            target_asset,
            target_amount,
            hash_lock: None,
            funding_txid: None,
            taker_address: None,
            taker_pq_address: None,
            preimage: None,
            expiry: now.saturating_add(locktime_seconds),
            created_at: now as u64,
            status: OrderStatus::Open,
        }
    }

    /// Exchange rate: target_amount / vtr_amount.
    pub fn rate(&self) -> f64 {
        if self.vtr_amount == 0 {
            return 0.0;
        }
        self.target_amount as f64 / self.vtr_amount as f64
    }
}

// ─── Order Book ─────────────────────────────────────────────────────────────

/// Maximum number of orders the book will hold. Oldest cancelled/expired
/// orders are evicted first when this limit is reached.
const MAX_ORDERS: usize = 10_000;

/// An in-memory order book for the P2P DEX.
#[derive(Debug, Default)]

pub struct SwapOrderBook {
    orders: Vec<SwapOrder>,
}

impl SwapOrderBook {
    pub fn new() -> Self {
        SwapOrderBook { orders: Vec::new() }
    }

    /// Add a new order to the book. Evicts expired/cancelled orders if the
    /// book exceeds `MAX_ORDERS`.
    pub fn add_order(&mut self, order: SwapOrder) {
        if self.orders.iter().any(|o| o.order_id == order.order_id) {
            return;
        }
        if self.orders.len() >= MAX_ORDERS {
            self.evict();
        }
        self.orders.push(order);
    }

    /// Evict expired and cancelled orders, then trim open orders only.
    ///
    /// Funded and in-progress swaps must survive until their claim or refund
    /// deadline, so they are never evicted by gossip pressure.
    fn evict(&mut self) {
        let now = now_timestamp_u32();
        self.orders.retain(|o| {
            o.status != OrderStatus::Cancelled && (now < o.expiry || o.status != OrderStatus::Open)
        });
        if self.orders.len() < MAX_ORDERS {
            return;
        }
        let target = MAX_ORDERS * 3 / 4;
        let excess = self.orders.len().saturating_sub(target);
        if excess == 0 {
            return;
        }
        let open: Vec<usize> = self
            .orders
            .iter()
            .enumerate()
            .filter(|(_, o)| o.status == OrderStatus::Open)
            .map(|(i, _)| i)
            .collect();
        // Local orders carry the preimage that their announcement withholds.
        // Evict remote open orders first so gossip pressure cannot push out a
        // user's own order; fall back to local orders only to keep the book
        // bounded when it is entirely local.
        let (mut remote, mut local): (Vec<usize>, Vec<usize>) = open
            .into_iter()
            .partition(|&i| self.orders[i].preimage.is_none());
        remote.sort_by_key(|&i| self.orders[i].expiry);
        local.sort_by_key(|&i| self.orders[i].expiry);
        let mut remove: std::collections::HashSet<usize> =
            remote.into_iter().take(excess).collect();
        if remove.len() < excess {
            remove.extend(local.into_iter().take(excess - remove.len()));
        }
        let mut index = 0;
        self.orders.retain(|_| {
            let keep = !remove.contains(&index);
            index += 1;
            keep
        });
    }

    /// List all open orders.
    pub fn list_open_orders(&self) -> Vec<&SwapOrder> {
        self.orders
            .iter()
            .filter(|o| o.status == OrderStatus::Open)
            .collect()
    }

    /// List order metadata for local recovery views as well as the open book.
    pub fn list_orders(&self) -> Vec<&SwapOrder> {
        self.orders.iter().collect()
    }

    /// Cancel an open order by hex-encoded order_id. Funded or in-progress
    /// swaps must be settled through their HTLC path rather than cancelled.
    pub fn cancel_order(&mut self, id: &str) -> bool {
        for order in self.orders.iter_mut() {
            if hex::encode(order.order_id) == id && order.status == OrderStatus::Open {
                order.status = OrderStatus::Cancelled;
                return true;
            }
        }
        false
    }

    /// Get an order by hex-encoded order_id.
    pub fn get_order(&self, id: &str) -> Option<&SwapOrder> {
        self.orders.iter().find(|o| hex::encode(o.order_id) == id)
    }

    /// Restore local recovery metadata in preference to an unfunded public announcement.
    pub fn restore_order(&mut self, order: SwapOrder) {
        if let Some(existing) = self
            .orders
            .iter_mut()
            .find(|o| o.order_id == order.order_id)
        {
            if existing.preimage.is_none() && existing.funding_txid.is_none() {
                *existing = order;
            }
        } else {
            self.add_order(order);
        }
    }

    /// Replace an existing local order after preparing its recovery record.
    pub fn replace_order(&mut self, order: SwapOrder) {
        if let Some(existing) = self
            .orders
            .iter_mut()
            .find(|o| o.order_id == order.order_id)
        {
            *existing = order;
        } else {
            self.add_order(order);
        }
    }

    /// Update the status of an order by hex-encoded order_id.
    pub fn update_order_status(&mut self, id: &str, status: OrderStatus) -> bool {
        for order in self.orders.iter_mut() {
            if hex::encode(order.order_id) == id {
                order.status = status;
                return true;
            }
        }
        false
    }

    /// Set the hash_lock on a matched order (called after the maker creates the HTLC).
    pub fn set_hash_lock(&mut self, id: &str, hash_lock: [u8; 32]) -> bool {
        for order in self.orders.iter_mut() {
            if hex::encode(order.order_id) == id {
                order.hash_lock = Some(hash_lock);
                return true;
            }
        }
        false
    }

    /// Set the maker's BTC address on an order (where they receive BTC on claim).
    pub fn set_maker_btc_address(&mut self, id: &str, btc_address: String) -> bool {
        for order in self.orders.iter_mut() {
            if hex::encode(order.order_id) == id {
                order.maker_btc_address = Some(btc_address);
                return true;
            }
        }
        false
    }

    /// Expire all orders whose expiry timestamp has passed.
    /// Returns the number of orders expired.
    pub fn expire_orders(&mut self) -> usize {
        let now = now_timestamp_u32();
        let mut count = 0;
        for order in self.orders.iter_mut() {
            if order.status == OrderStatus::Open && now >= order.expiry {
                order.status = OrderStatus::Cancelled;
                count += 1;
            }
        }
        count
    }

    /// Reserve an open order while the maker's HTLC funding transaction is built.
    pub fn begin_funding(&mut self, order_id: &str) -> Option<SwapOrder> {
        let order = self
            .orders
            .iter_mut()
            .find(|o| hex::encode(o.order_id) == order_id && o.status == OrderStatus::Open)?;
        order.status = OrderStatus::Funding;
        Some(order.clone())
    }

    /// Return a funding reservation to the open order book after a local failure.
    pub fn release_funding(&mut self, order_id: &str) -> bool {
        let Some(order) = self
            .orders
            .iter_mut()
            .find(|o| hex::encode(o.order_id) == order_id)
        else {
            return false;
        };
        if order.status != OrderStatus::Funding {
            return false;
        }
        order.status = OrderStatus::Open;
        true
    }

    /// Revert a matched order when funding admission fails, so it can be
    /// matched again instead of remaining stuck in `Matched`.
    pub fn revert_match(&mut self, order_id: &str) -> bool {
        let Some(order) = self
            .orders
            .iter_mut()
            .find(|order| hex::encode(order.order_id) == order_id)
        else {
            return false;
        };
        if order.status != OrderStatus::Matched {
            return false;
        }
        order.status = OrderStatus::Open;
        order.taker_address = None;
        order.funding_txid = None;
        order.hash_lock = None;
        order.preimage = None;
        true
    }

    /// Mark a reserved order as funded and matched after its HTLC funding
    /// transaction has been accepted into the local mempool.
    pub fn fund_and_match_order(
        &mut self,
        order_id: &str,
        taker_address: String,
        preimage: [u8; 32],
        hash_lock: [u8; 32],
        funding_txid: [u8; 32],
    ) -> Option<MatchResult> {
        let order = self
            .orders
            .iter_mut()
            .find(|o| hex::encode(o.order_id) == order_id && o.status == OrderStatus::Funding)?;
        // An expired order must not be matched: the maker posted a deadline
        // and may have repriced or withdrawn. The taker's funding HTLC is
        // still refundable after its own expiry, so refusing here only
        // prevents an unwanted trade.
        if now_timestamp_u32() >= order.expiry {
            order.status = OrderStatus::Cancelled;
            return None;
        }

        order.status = OrderStatus::Matched;
        order.hash_lock = Some(hash_lock);
        order.preimage = Some(preimage);
        order.funding_txid = Some(funding_txid);
        order.taker_address = Some(taker_address.clone());
        let matched_order = order.clone();

        Some(MatchResult {
            order: matched_order,
            preimage,
            hash_lock,
            taker_address,
        })
    }

    /// Legacy in-memory matcher retained for callers without a funding wallet.
    /// Production RPC flow uses `fund_and_match_order` after on-chain funding.
    pub fn match_order(&mut self, order_id: &str, taker_address: String) -> Option<MatchResult> {
        let swap = AtomicSwap::new();
        self.begin_funding(order_id)?;
        self.fund_and_match_order(
            order_id,
            taker_address,
            swap.preimage,
            swap.hash_lock,
            [0u8; 32],
        )
    }

    /// List all orders for a specific maker address.
    pub fn orders_by_maker(&self, maker_address: &str) -> Vec<&SwapOrder> {
        self.orders
            .iter()
            .filter(|o| o.maker_address == maker_address)
            .collect()
    }

    /// Count open orders.
    pub fn open_order_count(&self) -> usize {
        self.orders
            .iter()
            .filter(|o| o.status == OrderStatus::Open)
            .count()
    }
}

/// Result of a successful order match.
#[derive(Debug, Clone)]
pub struct MatchResult {
    /// The matched order (clone with status updated to Matched).
    pub order: SwapOrder,
    /// The maker's secret preimage.
    pub preimage: [u8; 32],
    /// The hash lock the maker will use in the HTLC script.
    pub hash_lock: [u8; 32],
    /// The taker's address (for the maker to send to).
    pub taker_address: String,
}

/// Convenience wrapper for creating a new atomic swap (generates a random preimage).
pub struct AtomicSwap {
    pub preimage: [u8; 32],
    pub hash_lock: [u8; 32],
}

impl Default for AtomicSwap {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicSwap {
    pub fn new() -> Self {
        use rand::RngCore;
        let mut preimage = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut preimage);
        let hash_lock = {
            let mut hasher = Sha256::new();
            hasher.update(preimage);
            let result = hasher.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&result);
            out
        };
        AtomicSwap {
            preimage,
            hash_lock,
        }
    }
}

// ─── Helper functions ────────────────────────────────────────────────────────

/// SHA256 of a 32-byte input.
fn sha256(data: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// SHA256 of an arbitrary-length input.
fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// Decode a Base58Check address to its 20-byte hash160 payload.
/// Returns `None` if the address is malformed.
fn address_to_hash160(address: &str) -> Option<[u8; 20]> {
    vtorrent_core::address::Address::parse(address)
        .ok()
        .map(|addr| addr.hash)
}

/// Build a standard P2PKH scriptPubKey from an address.
/// Returns `None` if the address is invalid.
fn p2pkh_script(address: &str) -> Option<Vec<u8>> {
    Some(vtorrent_core::address::p2pkh_script_pubkey(
        &address_to_hash160(address)?,
    ))
}

#[cfg(test)]
mod swap_tests;
