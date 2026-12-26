//! Transaction builder with coin selection and secp256k1 UTXO signing.
//!
//! # Overview
//!
//! `TxBuilder` constructs a signed `Transaction` from wallet keys and a set of
//! available UTXOs. It handles:
//!
//! - **Coin selection** — greedy largest-first algorithm with dust filtering
//! - **Change output** — automatically added when selected inputs exceed target
//! - **P2PKH script signing** — DER-encoded ECDSA signature + compressed pubkey
//! - **Fee estimation** — based on serialized transaction size × fee rate
//! - **RBF signalling** — opt-in Replace-By-Fee via sequence numbers
//!
//! # Example
//!
//! ```no_run
//! use vtorrent_wallet::tx_builder::TxBuilder;
//! use vtorrent_node::chain::Utxo;
//!
//! let utxos: Vec<Utxo> = vec![]; // from chain.get_utxos_for_address(...)
//! let tx = TxBuilder::new()
//!     .recipient("VRecipientAddress123", 1_000_000)
//!     .fee_rate(10) // satoshis per byte
//!     .sign_with_wif("7YourPrivateKeyWIF")
//!     .build(&utxos)
//!     .unwrap();
//! ```

use crate::error::{Result, WalletError};
use secp256k1::{Message, Secp256k1, SecretKey};
use vtorrent_pq::{PqAddress, PqKeypair, PUBLIC_KEY_LEN, SIGNATURE_LEN};

use vtorrent_node::block::{AuthWitness, Transaction, TxInput, TxOutput, TxType};
use vtorrent_node::chain::Utxo;

/// Dust threshold: outputs below this value are not economical to spend.
pub const DUST_SATOSHIS: u64 = 546;

/// Default fee rate in satoshis per byte.
pub const DEFAULT_FEE_RATE: u64 = 10;

/// Absolute minimum transaction fee accepted by the node's relay policy.
/// Must stay in sync with `vtorrent_node::mempool::MIN_RELAY_FEE` (a unit
/// test in the node crate asserts equality).
pub const MIN_ABSOLUTE_FEE_SATS: u64 = 1_000;

/// Maximum serialized P2PKH input size: txid (32) + vout (4) + bincode Vec
/// length (8) + scriptSig (140 for an uncompressed 65-byte pubkey) +
/// sequence (4). Uncompressed legacy imports cost 32 bytes more than
/// compressed ones; the estimate must cover the larger case or those sends
/// fall below the requested fee rate.
pub const P2PKH_INPUT_SIZE: usize = 188;

/// Serialized size of one P2PQH input: txid + vout + scriptSig + sequence,
/// plus the auth witness (encoded public key and signature).
pub const P2PQH_INPUT_SIZE: usize = 32 + 4 + 8 + 3 + 4 + 8 + PUBLIC_KEY_LEN + 8 + SIGNATURE_LEN;

/// Maximum serialized P2PKH output: value (8) + bincode Vec length (8) +
/// scriptpubkey (25).
pub const P2PKH_OUTPUT_SIZE: usize = 41;

/// Fixed transaction overhead: version, tx_type, input/output counts,
/// locktime, the two optional claim fields, and the always-encoded auth vector
/// length prefix.
const TX_OVERHEAD: usize = 40;

// ─── Coin selection ───────────────────────────────────────────────────────────

/// Select UTXOs to cover `target_sats` + estimated fee using a greedy
/// largest-first algorithm. Returns the selected UTXOs and the total fee.
///
/// This algorithm is simple and predictable. It prefers large UTXOs to
/// minimize the number of inputs and therefore the transaction size.
pub fn select_coins(
    utxos: &[Utxo],
    target_sats: u64,
    fee_rate: u64,
    min_absolute_fee: u64,
    n_outputs: usize,
) -> Result<(Vec<Utxo>, u64)> {
    select_coins_with_output_size(
        utxos,
        target_sats,
        fee_rate,
        min_absolute_fee,
        n_outputs * P2PKH_OUTPUT_SIZE,
    )
}

/// Like [`select_coins`], but takes the exact serialized output bytes so a
/// large script (for example a 60-byte P2CS output) is not charged as a
/// 33-byte P2PKH output.
pub fn select_coins_with_output_size(
    utxos: &[Utxo],
    target_sats: u64,
    fee_rate: u64,
    min_absolute_fee: u64,
    output_bytes: usize,
) -> Result<(Vec<Utxo>, u64)> {
    select_coins_with_input_size(
        utxos,
        target_sats,
        fee_rate,
        min_absolute_fee,
        output_bytes,
        |_| P2PKH_INPUT_SIZE,
    )
}

/// Maximum inputs accepted in one consolidation transaction.
pub const MAX_CONSOLIDATION_INPUTS: usize = 256;

/// Deterministic consolidation plan for spending a fixed set of inputs into a
/// single destination output. The fee is calculated from the exact input
/// witness sizes and removes any change output.
#[derive(Debug, Clone)]
pub struct ConsolidationPlan {
    pub inputs: Vec<Utxo>,
    pub input_sats: u64,
    pub fee_sats: u64,
    pub output_sats: u64,
    pub destination_script: Vec<u8>,
}

/// Build the fee/output plan for a consolidation self-send. UTXOs below the
/// dust threshold or at/above `max_input_value` are ignored; input order is
/// deterministic by outpoint.
pub fn plan_consolidation(
    utxos: &[Utxo],
    destination: &str,
    fee_rate: u64,
    min_absolute_fee: u64,
    max_input_value: Option<u64>,
) -> Result<ConsolidationPlan> {
    let destination_script = output_script_for_address(destination)?;
    let mut inputs: Vec<Utxo> = utxos
        .iter()
        .filter(|utxo| {
            utxo.value >= DUST_SATOSHIS
                && max_input_value.is_none_or(|maximum| utxo.value < maximum)
        })
        .cloned()
        .collect();
    if inputs.len() > MAX_CONSOLIDATION_INPUTS {
        return Err(WalletError::BuildError(format!(
            "Consolidation accepts at most {MAX_CONSOLIDATION_INPUTS} inputs"
        )));
    }
    inputs.sort_by_key(|utxo| (utxo.txid, utxo.vout));
    if inputs.is_empty() {
        return Err(WalletError::BuildError(
            "No spendable UTXOs available for consolidation".into(),
        ));
    }
    let input_bytes: usize = inputs
        .iter()
        .map(|utxo| {
            if p2pqh_hash(&utxo.script_pubkey).is_some() {
                P2PQH_INPUT_SIZE
            } else {
                P2PKH_INPUT_SIZE
            }
        })
        .sum();
    let output_bytes = 8 + 8 + destination_script.len();
    let tx_size = TX_OVERHEAD + input_bytes + output_bytes;
    let fee_sats = ((tx_size as u64).saturating_mul(fee_rate)).max(min_absolute_fee);
    let input_sats: u64 = inputs.iter().try_fold(0u64, |acc, utxo| {
        acc.checked_add(utxo.value)
            .ok_or_else(|| WalletError::BuildError("Total input amount overflow".into()))
    })?;
    let output_sats = input_sats
        .checked_sub(fee_sats)
        .ok_or(WalletError::InsufficientFunds {
            available: input_sats,
            required: fee_sats,
        })?;
    if output_sats < DUST_SATOSHIS {
        return Err(WalletError::BuildError(format!(
            "Consolidated output {output_sats} sat is below the dust threshold {DUST_SATOSHIS} sat"
        )));
    }
    Ok(ConsolidationPlan {
        inputs,
        input_sats,
        fee_sats,
        output_sats,
        destination_script,
    })
}

/// Like [`select_coins_with_output_size`], but the caller supplies the
/// serialized input size for each UTXO. A P2PQH input is ~5.3 KB because the
/// public key and signature travel in `Transaction.auth`.
pub fn select_coins_with_input_size<F>(
    utxos: &[Utxo],
    target_sats: u64,
    fee_rate: u64,
    min_absolute_fee: u64,
    output_bytes: usize,
    input_size: F,
) -> Result<(Vec<Utxo>, u64)>
where
    F: Fn(&Utxo) -> usize,
{
    // Filter out dust UTXOs.
    let mut candidates: Vec<&Utxo> = utxos.iter().filter(|u| u.value >= DUST_SATOSHIS).collect();

    // Sort by value descending (largest first).
    candidates.sort_by_key(|utxo| std::cmp::Reverse(utxo.value));

    let mut selected: Vec<Utxo> = Vec::new();
    let mut selected_value: u64 = 0;

    for utxo in candidates {
        selected.push(utxo.clone());
        selected_value = selected_value
            .checked_add(utxo.value)
            .ok_or_else(|| WalletError::BuildError("UTXO value overflow".into()))?;

        // Estimate fee for the current selection.
        let inputs_bytes: usize = selected.iter().map(&input_size).sum();
        let tx_size = TX_OVERHEAD + inputs_bytes + output_bytes;
        let fee = ((tx_size as u64).saturating_mul(fee_rate)).max(min_absolute_fee);

        let required = target_sats.saturating_add(fee);
        if selected_value >= required {
            return Ok((selected, fee));
        }
    }

    Err(WalletError::InsufficientFunds {
        available: selected_value,
        required: target_sats,
    })
}

// ─── Script builders ──────────────────────────────────────────────────────────

/// Build a P2PKH scriptPubKey for the given address.
///
/// Format: OP_DUP OP_HASH160 <20-byte hash160> OP_EQUALVERIFY OP_CHECKSIG
pub fn p2pkh_script_pubkey(address: &str) -> Result<Vec<u8>> {
    let hash160 = address_to_hash160(address)?;
    Ok(vtorrent_core::address::p2pkh_script_pubkey(&hash160))
}

/// Build the output script for either a `V…` P2PKH or a `Q…` P2PQH address.
pub fn output_script_for_address(address: &str) -> Result<Vec<u8>> {
    if address.starts_with('Q') {
        let pq = PqAddress::parse(address)
            .map_err(|e| WalletError::InvalidAddress(format!("{}: {}", address, e)))?;
        let script = vtorrent_script::build_p2pqh(&pq.hash)
            .map_err(|e| WalletError::BuildError(e.to_string()))?;
        Ok(script.as_bytes().to_vec())
    } else {
        p2pkh_script_pubkey(address)
    }
}

/// Whether `script` is a P2PQH (post-quantum) output script.
pub fn is_p2pqh_script(script: &[u8]) -> bool {
    p2pqh_hash(script).is_some()
}

/// Extract the hash160 from a P2PQH scriptPubKey, or `None`.
fn p2pqh_hash(script: &[u8]) -> Option<[u8; 20]> {
    if script.len() == 22 && script[0] == 0x14 && script[21] == 0xb3 {
        script[1..21].try_into().ok()
    } else {
        None
    }
}

/// Decode a vTorrent/Bitcoin Base58Check address to its 20-byte Hash160.
///
/// Rejects foreign-network addresses: the P2PKH script is version-agnostic,
/// so a Bitcoin mainnet address would otherwise be silently accepted as a VTR
/// recipient.
fn address_to_hash160(address: &str) -> Result<[u8; 20]> {
    let addr = vtorrent_core::address::validate_p2pkh(address)
        .map_err(|e| WalletError::InvalidAddress(format!("{}: {}", address, e)))?;
    Ok(addr.hash)
}

// ─── Signing ──────────────────────────────────────────────────────────────────

/// Compute the sighash for a P2PKH input.
///
/// Delegates to `Transaction::sighash` in `vtorrent-node` so the signer and the
/// chain's verifier use the identical message.
/// Build a DER-encoded ECDSA signature + SIGHASH_ALL byte.
fn sign_input(secret_key_bytes: &[u8; 32], sighash: &[u8; 32]) -> Result<Vec<u8>> {
    let secp = Secp256k1::new();
    let secret_key =
        SecretKey::from_slice(secret_key_bytes).map_err(|e| WalletError::Signing(e.to_string()))?;
    let message = Message::from_digest(*sighash);
    let sig = secp.sign_ecdsa(&message, &secret_key);
    let mut der = sig.serialize_der().to_vec();
    der.push(0x01); // SIGHASH_ALL
    Ok(der)
}

/// Build a P2PKH scriptSig: <sig> <pubkey>.
fn build_script_sig(sig: &[u8], pubkey: &[u8]) -> Vec<u8> {
    // DER-encoded ECDSA signatures are typically 70-72 bytes; compressed
    // pubkeys are exactly 33.  Reject pathological inputs to avoid
    // silent length-byte truncation.
    assert!(sig.len() <= 255, "signature too large: {} bytes", sig.len());
    assert!(
        pubkey.len() <= 255,
        "pubkey too large: {} bytes",
        pubkey.len()
    );
    let mut script = Vec::with_capacity(1 + sig.len() + 1 + pubkey.len());
    script.push(sig.len() as u8);
    script.extend_from_slice(sig);
    script.push(pubkey.len() as u8);
    script.extend_from_slice(pubkey);
    script
}

// ─── TxBuilder ────────────────────────────────────────────────────────────────

/// Fluent transaction builder.
pub struct TxBuilder {
    recipients: Vec<(String, u64)>,
    recipient_scripts: Vec<(Vec<u8>, u64)>,
    fee_rate: u64,
    min_absolute_fee: u64,
    wif_keys: Vec<zeroize::Zeroizing<String>>,
    pq_keys: Vec<PqKeypair>,
    /// Authorisations not tied to a spending input, appended before input
    /// witnesses so their indices are deterministic.
    extra_auth: Vec<AuthWitness>,
    change_address: Option<String>,
    signal_rbf: bool,
    lock_time: u32,
    consolidate: bool,
    consolidation_max_value: Option<u64>,
}

impl TxBuilder {
    /// Create a new builder with default settings.
    pub fn new() -> Self {
        Self {
            recipients: Vec::new(),
            recipient_scripts: Vec::new(),
            fee_rate: DEFAULT_FEE_RATE,
            min_absolute_fee: 0,
            wif_keys: Vec::new(),
            pq_keys: Vec::new(),
            extra_auth: Vec::new(),
            change_address: None,
            signal_rbf: false,
            lock_time: 0,
            consolidate: false,
            consolidation_max_value: None,
        }
    }

    /// Build a consolidation self-send that spends every supplied UTXO into
    /// one output at `address` with no change. The output value is derived from
    /// the exact fee for the selected inputs.
    pub fn consolidate_to(mut self, address: &str) -> Self {
        self.consolidate = true;
        self.recipients = vec![(address.to_string(), 0)];
        self.consolidation_max_value = None;
        self
    }

    /// Build a dust-sweep self-send that only spends outputs below
    /// `min_stake_amount` into one output at `address`.
    pub fn consolidate_dust_below(mut self, address: &str, min_stake_amount: u64) -> Self {
        self.consolidate = true;
        self.recipients = vec![(address.to_string(), 0)];
        self.consolidation_max_value = Some(min_stake_amount);
        self
    }

    /// Add a recipient (address, amount in satoshis).
    pub fn recipient(mut self, address: &str, amount_sats: u64) -> Self {
        self.recipients.push((address.to_string(), amount_sats));
        self
    }

    /// Add a recipient that is paid to a raw scriptPubKey (e.g. a P2CS
    /// cold-stake script). The script is used verbatim; callers must validate
    /// it before funding.
    pub fn recipient_script(mut self, script: Vec<u8>, amount_sats: u64) -> Self {
        self.recipient_scripts.push((script, amount_sats));
        self
    }

    /// Set the fee rate in satoshis per byte (default: 10).
    pub fn fee_rate(mut self, sats_per_byte: u64) -> Self {
        self.fee_rate = sats_per_byte;
        self
    }

    /// Enforce an absolute minimum fee regardless of the size estimate.
    /// Set this to the node's relay floor so small transfers are not rejected.
    pub fn min_absolute_fee(mut self, sats: u64) -> Self {
        self.min_absolute_fee = sats;
        self
    }

    /// Add a WIF-encoded private key for signing inputs.
    ///
    /// Multiple keys can be added for multi-input transactions.
    pub fn sign_with_wif(mut self, wif: &str) -> Self {
        self.wif_keys.push(zeroize::Zeroizing::new(wif.to_string()));
        self
    }

    /// Add an ML-DSA key for P2PQH inputs and `Q…` change.
    pub fn sign_with_pq_key(mut self, key: PqKeypair) -> Self {
        self.pq_keys.push(key);
        self
    }

    /// Attach an authorisation witness that is not tied to a spending input.
    ///
    /// Governance votes use this for the ML-DSA signature over the vote digest.
    /// Extra witnesses are placed before input witnesses, so an auth index of
    /// zero is stable even when PQ inputs are selected.
    pub fn auth_witness(mut self, witness: AuthWitness) -> Self {
        self.extra_auth.push(witness);
        self
    }

    /// Set the change address. If not set, change goes to the first signing key's address.
    pub fn change_address(mut self, address: &str) -> Self {
        self.change_address = Some(address.to_string());
        self
    }

    /// Enable opt-in Replace-By-Fee (BIP-125) signalling.
    pub fn signal_rbf(mut self) -> Self {
        self.signal_rbf = true;
        self
    }

    /// Set the transaction lock time.
    pub fn lock_time(mut self, lock_time: u32) -> Self {
        self.lock_time = lock_time;
        self
    }

    /// Build and sign the transaction using the provided UTXOs.
    ///
    /// Returns a fully signed `Transaction` ready to be submitted to the mempool.
    pub fn build(self, available_utxos: &[Utxo]) -> Result<Transaction> {
        if self.recipients.is_empty() && self.recipient_scripts.is_empty() {
            return Err(WalletError::BuildError("No recipients specified".into()));
        }
        if self.wif_keys.is_empty() && self.pq_keys.is_empty() {
            return Err(WalletError::BuildError("No signing keys specified".into()));
        }

        // Decode all ECDSA signing keys. Secrets are held in Zeroizing buffers
        // so they are not left in freed heap memory after signing.
        let secp = Secp256k1::new();
        let mut key_pairs: Vec<(zeroize::Zeroizing<[u8; 32]>, Vec<u8>)> = Vec::new();
        for wif in &self.wif_keys {
            let key = vtorrent_core::keys::PrivateKey::from_wif(wif)
                .map_err(|e| WalletError::Signing(e.to_string()))?;
            let secret_key = SecretKey::from_slice(key.as_bytes())
                .map_err(|e| WalletError::Signing(e.to_string()))?;
            let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret_key);
            let pubkey_bytes = if key.is_compressed() {
                pubkey.serialize().to_vec()
            } else {
                pubkey.serialize_uncompressed().to_vec()
            };
            key_pairs.push((zeroize::Zeroizing::new(*key.as_bytes()), pubkey_bytes));
        }

        let (selected_utxos, outputs) = if self.consolidate {
            if self.change_address.is_some()
                || !self.recipient_scripts.is_empty()
                || self.recipients.len() != 1
                || !self.extra_auth.is_empty()
            {
                return Err(WalletError::BuildError(
                    "Consolidation requires exactly one destination and no change output or extra auth"
                        .into(),
                ));
            }
            let plan = plan_consolidation(
                available_utxos,
                &self.recipients[0].0,
                self.fee_rate,
                self.min_absolute_fee,
                self.consolidation_max_value,
            )?;
            let outputs = vec![TxOutput {
                value: plan.output_sats,
                script_pubkey: plan.destination_script,
            }];
            (plan.inputs, outputs)
        } else {
            // Resolve every recipient to its real script before fee selection, so
            // a Q… output is charged its 22-byte script and not a P2PKH output.
            let mut requested_outputs: Vec<(Vec<u8>, u64)> = Vec::new();
            for (address, amount) in &self.recipients {
                if *amount < DUST_SATOSHIS {
                    return Err(WalletError::BuildError(format!(
                        "Recipient amount {} sat is below the dust threshold {} sat",
                        amount, DUST_SATOSHIS
                    )));
                }
                requested_outputs.push((output_script_for_address(address)?, *amount));
            }
            for (script, amount) in &self.recipient_scripts {
                // Explicit script recipients may be data carriers (for example a
                // governance OP_RETURN) whose 1-sat value is intentional. Other
                // raw scripts still obey the dust floor.
                if *amount < DUST_SATOSHIS && script.first() != Some(&0x6a) {
                    return Err(WalletError::BuildError(format!(
                        "Recipient amount {} sat is below the dust threshold {} sat",
                        amount, DUST_SATOSHIS
                    )));
                }
                requested_outputs.push((script.clone(), *amount));
            }

            // Change returns to a Q… address when only PQ keys sign, or when the
            // payment itself is PQ and the wallet has a PQ key. An explicit change
            // address always wins.
            let any_pq_recipient = requested_outputs
                .iter()
                .any(|(script, _)| p2pqh_hash(script).is_some());
            let change_script = if let Some(ref address) = self.change_address {
                output_script_for_address(address)?
            } else if !self.pq_keys.is_empty() && (self.wif_keys.is_empty() || any_pq_recipient) {
                output_script_for_address(&self.pq_keys[0].address().encode())?
            } else {
                let (_, ref pubkey_bytes) = key_pairs[0];
                let address = pubkey_to_vtorrent_address(pubkey_bytes)?;
                p2pkh_script_pubkey(&address)?
            };

            let total_send: u64 = requested_outputs.iter().try_fold(0u64, |acc, (_, value)| {
                acc.checked_add(*value)
                    .ok_or_else(|| WalletError::BuildError("Total send amount overflow".into()))
            })?;
            let extra_auth_bytes: usize = self
                .extra_auth
                .iter()
                .map(|witness| 8 + witness.public_key.len() + 8 + witness.signature.len())
                .sum();
            let output_bytes = requested_outputs
                .iter()
                .map(|(script, _)| 8 + 8 + script.len())
                .sum::<usize>()
                + 8
                + 8
                + change_script.len()
                + extra_auth_bytes;

            // Coin selection, charging each input its actual witness size.
            let (selected_utxos, fee) = select_coins_with_input_size(
                available_utxos,
                total_send,
                self.fee_rate,
                self.min_absolute_fee,
                output_bytes,
                |utxo| {
                    if p2pqh_hash(&utxo.script_pubkey).is_some() {
                        P2PQH_INPUT_SIZE
                    } else {
                        P2PKH_INPUT_SIZE
                    }
                },
            )?;

            let total_input: u64 = selected_utxos.iter().try_fold(0u64, |acc, u| {
                acc.checked_add(u.value)
                    .ok_or_else(|| WalletError::BuildError("Total input amount overflow".into()))
            })?;
            let change = total_input.saturating_sub(total_send.saturating_add(fee));
            let mut outputs: Vec<TxOutput> = requested_outputs
                .into_iter()
                .map(|(script_pubkey, value)| TxOutput {
                    value,
                    script_pubkey,
                })
                .collect();
            if change >= DUST_SATOSHIS {
                outputs.push(TxOutput {
                    value: change,
                    script_pubkey: change_script,
                });
            }
            (selected_utxos, outputs)
        };

        // Build unsigned inputs.
        let sequence = if self.signal_rbf {
            0xFFFFFFFD
        } else {
            0xFFFFFFFF
        };
        let inputs: Vec<TxInput> = selected_utxos
            .iter()
            .map(|u| TxInput {
                prev_txid: u.txid,
                prev_vout: u.vout,
                script_sig: Vec::new(), // filled in during signing
                sequence,
            })
            .collect();

        // Assemble unsigned transaction.
        let mut tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs,
            outputs,
            lock_time: self.lock_time,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };

        // Extra authorisations (for example a governance vote) are appended
        // first so their index is deterministic even when PQ inputs follow.
        for witness in &self.extra_auth {
            tx.auth.push(witness.clone());
        }

        // Attach an auth entry for every P2PQH input. The scriptSig carries
        // only the witness index, so the ML-DSA key never enters the stack.
        let mut pq_inputs: Vec<(usize, usize, usize)> = Vec::new();
        for (input_index, utxo) in selected_utxos.iter().enumerate() {
            let Some(hash) = p2pqh_hash(&utxo.script_pubkey) else {
                continue;
            };
            let key_index = self
                .pq_keys
                .iter()
                .position(|key| key.address().hash == hash)
                .ok_or_else(|| {
                    WalletError::BuildError(format!(
                        "No PQ signing key matches UTXO {}",
                        hex::encode(utxo.txid)
                    ))
                })?;
            let auth_index = tx.auth.len();
            tx.auth.push(AuthWitness {
                public_key: self.pq_keys[key_index].public_key_bytes(),
                signature: Vec::new(),
            });
            let mut script_sig = vtorrent_script::Script::new();
            script_sig.push_int(u8::try_from(auth_index).map_err(|_| {
                WalletError::BuildError("Too many PQ inputs for one transaction".into())
            })?);
            tx.inputs[input_index].script_sig = script_sig.as_bytes().to_vec();
            pq_inputs.push((input_index, auth_index, key_index));
        }
        if !tx.auth.is_empty() {
            tx.version = 2;
        }

        // Sign each input, matching each UTXO to the key that owns it. The
        // sighash clears auth signatures, so signing order is irrelevant.
        for (input_index, utxo) in selected_utxos.iter().enumerate() {
            let subscript = utxo.script_pubkey.as_slice();
            let sighash = tx.sighash(input_index, subscript);

            if let Some((_, auth_index, key_index)) =
                pq_inputs.iter().find(|(index, _, _)| *index == input_index)
            {
                tx.auth[*auth_index].signature = self.pq_keys[*key_index].sign_digest(&sighash);
                continue;
            }

            // Never fall back to a lone key: signing a foreign UTXO produces an
            // invalid transaction instead of a clear error.
            let (secret_bytes, pubkey_bytes) = match find_key_for_script(&key_pairs, subscript) {
                Some(kp) => kp,
                None => {
                    return Err(WalletError::BuildError(format!(
                        "No signing key matches UTXO {}",
                        hex::encode(utxo.txid)
                    )))
                }
            };

            let sig = sign_input(secret_bytes, &sighash)?;
            tx.inputs[input_index].script_sig = build_script_sig(&sig, pubkey_bytes);
        }

        Ok(tx)
    }
}

/// Sign a pre-built transaction whose inputs spend the supplied P2PKH UTXOs.
///
/// This preserves custom outputs and transaction types (such as `AtomicSwap`)
/// while applying the same SIGHASH_ALL and scriptSig format as `TxBuilder`.
pub fn sign_custom_transaction(
    mut tx: Transaction,
    input_utxos: &[Utxo],
    wif: &str,
) -> Result<Transaction> {
    if tx.inputs.len() != input_utxos.len() {
        return Err(WalletError::BuildError(
            "Transaction input count does not match provided UTXOs".into(),
        ));
    }

    let key = vtorrent_core::keys::PrivateKey::from_wif(wif)
        .map_err(|e| WalletError::Signing(e.to_string()))?;
    let secret_key =
        SecretKey::from_slice(key.as_bytes()).map_err(|e| WalletError::Signing(e.to_string()))?;
    let secp = Secp256k1::new();
    let pubkey = if key.is_compressed() {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize()
            .to_vec()
    } else {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize_uncompressed()
            .to_vec()
    };

    for (input_index, utxo) in input_utxos.iter().enumerate() {
        let (prev_txid, prev_vout) = {
            let input = &tx.inputs[input_index];
            (input.prev_txid, input.prev_vout)
        };
        if prev_txid != utxo.txid || prev_vout != utxo.vout {
            return Err(WalletError::BuildError(
                "Transaction input does not match its signing UTXO".into(),
            ));
        }
        let sighash = tx.sighash(input_index, &utxo.script_pubkey);
        let signature = sign_input(key.as_bytes(), &sighash)?;
        tx.inputs[input_index].script_sig = build_script_sig(&signature, &pubkey);
    }

    Ok(tx)
}

/// Sign a single input of a pre-built transaction over an explicit subscript.
///
/// Returns the DER signature (with SIGHASH_ALL) and the compressed pubkey.
/// Used for HTLC claim/refund, where the subscript is the HTLC script rather
/// than a P2PKH scriptPubKey.
pub fn sign_input_over_subscript(
    tx: &Transaction,
    input_index: usize,
    subscript: &[u8],
    wif: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let key = vtorrent_core::keys::PrivateKey::from_wif(wif)
        .map_err(|e| WalletError::Signing(e.to_string()))?;
    let secret_key =
        SecretKey::from_slice(key.as_bytes()).map_err(|e| WalletError::Signing(e.to_string()))?;
    let secp = Secp256k1::new();
    let pubkey = if key.is_compressed() {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize()
            .to_vec()
    } else {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize_uncompressed()
            .to_vec()
    };

    let sighash = tx.sighash(input_index, subscript);
    let signature = sign_input(key.as_bytes(), &sighash)?;
    Ok((signature, pubkey))
}

/// A P2CS output being spent by the cold key.
pub struct P2csSpendInput {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value_satoshis: u64,
    /// The raw P2CS scriptPubKey being spent.
    pub script_pubkey: Vec<u8>,
}

/// A P2PQCS output being spent by the cold ML-DSA key.
pub struct P2pqcsSpendInput {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value_satoshis: u64,
    /// The scriptPubKey being spent: raw P2PQCS or P2SH.
    pub script_pubkey: Vec<u8>,
    /// The P2PQCS redeem script when `script_pubkey` is P2SH.
    pub redeem_script: Option<Vec<u8>>,
}

/// Build and sign a P2CS spend with the spending key.
///
/// The staking key cannot spend; only the key committed in the script's
/// spending branch can. When `change_address` is omitted, `amount_satoshis +
/// fee_satoshis` must equal the input value exactly.
pub fn build_p2cs_spend(
    input: &P2csSpendInput,
    spending_wif: &str,
    recipient: &str,
    amount_satoshis: u64,
    fee_satoshis: u64,
    change_address: Option<&str>,
    tx_lock_time: u32,
) -> Result<Transaction> {
    let script = vtorrent_script::Script::from_bytes(input.script_pubkey.clone())
        .map_err(|e| WalletError::BuildError(format!("invalid P2CS script: {e}")))?;
    let spending_hash = match vtorrent_script::standard::classify_script(&script) {
        vtorrent_script::ScriptType::P2CS {
            spending_hash,
            locktime,
            ..
        } => {
            if locktime != 0 && tx_lock_time < locktime {
                return Err(WalletError::BuildError(format!(
                    "transaction locktime {tx_lock_time} is below the P2CS script locktime {locktime}"
                )));
            }
            spending_hash
        }
        _ => {
            return Err(WalletError::BuildError(
                "input script is not a P2CS cold-stake script".into(),
            ))
        }
    };

    let key = vtorrent_core::keys::PrivateKey::from_wif(spending_wif)
        .map_err(|e| WalletError::Signing(e.to_string()))?;
    let secret_key =
        SecretKey::from_slice(key.as_bytes()).map_err(|e| WalletError::Signing(e.to_string()))?;
    let secp = Secp256k1::new();
    let pubkey = if key.is_compressed() {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize()
            .to_vec()
    } else {
        secp256k1::PublicKey::from_secret_key(&secp, &secret_key)
            .serialize_uncompressed()
            .to_vec()
    };
    if vtorrent_core::crypto::hash160(&pubkey) != spending_hash {
        return Err(WalletError::BuildError(
            "the supplied spending key does not match the P2CS script".into(),
        ));
    }

    if amount_satoshis < DUST_SATOSHIS {
        return Err(WalletError::BuildError(format!(
            "Recipient amount {amount_satoshis} sat is below the dust threshold {DUST_SATOSHIS} sat"
        )));
    }
    if fee_satoshis < MIN_ABSOLUTE_FEE_SATS {
        return Err(WalletError::BuildError(format!(
            "Fee {fee_satoshis} sat is below the minimum {MIN_ABSOLUTE_FEE_SATS} sat"
        )));
    }

    let mut outputs = vec![TxOutput {
        value: amount_satoshis,
        script_pubkey: p2pkh_script_pubkey(recipient)?,
    }];
    match change_address {
        Some(address) => {
            let spent = amount_satoshis
                .checked_add(fee_satoshis)
                .ok_or_else(|| WalletError::BuildError("amount plus fee overflows".into()))?;
            let change = input.value_satoshis.checked_sub(spent).ok_or_else(|| {
                WalletError::BuildError(format!(
                    "Input value {} sat cannot cover amount {} plus fee {}",
                    input.value_satoshis, amount_satoshis, fee_satoshis
                ))
            })?;
            if change >= DUST_SATOSHIS {
                outputs.push(TxOutput {
                    value: change,
                    script_pubkey: p2pkh_script_pubkey(address)?,
                });
            } else if change > 0 {
                return Err(WalletError::BuildError(format!(
                    "Change {change} sat is below the dust threshold; adjust amount or fee"
                )));
            }
        }
        None => {
            if amount_satoshis.checked_add(fee_satoshis) != Some(input.value_satoshis) {
                return Err(WalletError::BuildError(
                    "Without a change address, amount plus fee must equal the input value exactly"
                        .into(),
                ));
            }
        }
    }

    let mut tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: input.txid,
            prev_vout: input.vout,
            script_sig: Vec::new(),
            // CLTV requires a non-final sequence even when the script's
            // locktime is zero.
            sequence: 0xffff_fffe,
        }],
        outputs,
        lock_time: tx_lock_time,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };

    let (signature, pubkey) =
        sign_input_over_subscript(&tx, 0, &input.script_pubkey, spending_wif)?;
    if signature.len() > 0xfc || pubkey.len() > 0xfc {
        return Err(WalletError::BuildError(
            "signature or public key is too large for a push".into(),
        ));
    }
    let mut script_sig = Vec::with_capacity(2 + signature.len() + pubkey.len());
    script_sig.push(signature.len() as u8);
    script_sig.extend_from_slice(&signature);
    script_sig.push(pubkey.len() as u8);
    script_sig.extend_from_slice(&pubkey);
    script_sig.push(0x00); // OP_FALSE selects the spending branch.
    tx.inputs[0].script_sig = script_sig;

    Ok(tx)
}

fn p2pqcs_spend_parts(input: &P2pqcsSpendInput) -> Result<([u8; 20], u32)> {
    let script = vtorrent_script::Script::from_bytes(input.script_pubkey.clone())
        .map_err(|error| WalletError::BuildError(format!("invalid P2PQCS script: {error}")))?;
    match vtorrent_script::classify_script(&script) {
        vtorrent_script::ScriptType::P2PQCS {
            spending_hash,
            locktime,
            ..
        } => {
            if input.redeem_script.is_some() {
                return Err(WalletError::BuildError(
                    "a raw P2PQCS output does not take a redeem script".into(),
                ));
            }
            Ok((spending_hash, locktime))
        }
        vtorrent_script::ScriptType::P2SH => {
            let redeem = input.redeem_script.as_ref().ok_or_else(|| {
                WalletError::BuildError(
                    "a P2SH-wrapped P2PQCS output requires its redeem script".into(),
                )
            })?;
            let expected = vtorrent_script::build_p2sh(&vtorrent_core::crypto::hash160(redeem))
                .map_err(|error| WalletError::BuildError(format!("P2SH build failed: {error}")))?;
            if expected.as_bytes() != input.script_pubkey.as_slice() {
                return Err(WalletError::BuildError(
                    "redeem script does not match the P2SH output".into(),
                ));
            }
            let redeem_script =
                vtorrent_script::Script::from_bytes(redeem.clone()).map_err(|error| {
                    WalletError::BuildError(format!("invalid redeem script: {error}"))
                })?;
            match vtorrent_script::classify_script(&redeem_script) {
                vtorrent_script::ScriptType::P2PQCS {
                    spending_hash,
                    locktime,
                    ..
                } => Ok((spending_hash, locktime)),
                _ => Err(WalletError::BuildError(
                    "redeem script is not a P2PQCS script".into(),
                )),
            }
        }
        _ => Err(WalletError::BuildError(
            "input script is not a P2PQCS cold-stake script".into(),
        )),
    }
}

/// Wrap a P2PQCS redeem script in a P2SH scriptPubKey.
///
/// The redeem script must classify as P2PQCS; this prevents a caller from
/// wrapping an arbitrary script and calling the result a cold-stake output.
pub fn p2sh_p2pqcs_script_pubkey(redeem_script: &[u8]) -> Result<Vec<u8>> {
    let script = vtorrent_script::Script::from_bytes(redeem_script.to_vec())
        .map_err(|error| WalletError::BuildError(format!("invalid P2PQCS script: {error}")))?;
    if !matches!(
        vtorrent_script::classify_script(&script),
        vtorrent_script::ScriptType::P2PQCS { .. }
    ) {
        return Err(WalletError::BuildError(
            "redeem script is not a P2PQCS script".into(),
        ));
    }
    let hash = vtorrent_core::crypto::hash160(redeem_script);
    vtorrent_script::build_p2sh(&hash)
        .map(|p2sh| p2sh.as_bytes().to_vec())
        .map_err(|error| WalletError::BuildError(format!("P2SH build failed: {error}")))
}

/// Build and sign a P2PQCS spend with the cold ML-DSA spending key.
///
/// The hot staking key cannot spend; only the key committed in the script's
/// spending branch can. When `change_address` is omitted, `amount_satoshis +
/// fee_satoshis` must equal the input value exactly.
pub fn build_p2pqcs_spend(
    input: &P2pqcsSpendInput,
    spending_key: &PqKeypair,
    recipient: &str,
    amount_satoshis: u64,
    fee_satoshis: u64,
    change_address: Option<&str>,
    tx_lock_time: u32,
) -> Result<Transaction> {
    let (spending_hash, locktime) = p2pqcs_spend_parts(input)?;
    if vtorrent_core::crypto::hash160(&spending_key.public_key_bytes()) != spending_hash {
        return Err(WalletError::BuildError(
            "the supplied spending key does not match the P2PQCS script".into(),
        ));
    }
    if locktime != 0 && tx_lock_time < locktime {
        return Err(WalletError::BuildError(format!(
            "transaction locktime {tx_lock_time} is below the P2PQCS script locktime {locktime}"
        )));
    }
    if amount_satoshis < DUST_SATOSHIS {
        return Err(WalletError::BuildError(format!(
            "Recipient amount {amount_satoshis} sat is below the dust threshold {DUST_SATOSHIS} sat"
        )));
    }
    if fee_satoshis < MIN_ABSOLUTE_FEE_SATS {
        return Err(WalletError::BuildError(format!(
            "Fee {fee_satoshis} sat is below the minimum {MIN_ABSOLUTE_FEE_SATS} sat"
        )));
    }

    let mut outputs = vec![TxOutput {
        value: amount_satoshis,
        script_pubkey: output_script_for_address(recipient)?,
    }];
    match change_address {
        Some(address) => {
            let spent = amount_satoshis
                .checked_add(fee_satoshis)
                .ok_or_else(|| WalletError::BuildError("amount plus fee overflows".into()))?;
            let change = input.value_satoshis.checked_sub(spent).ok_or_else(|| {
                WalletError::BuildError(format!(
                    "Input value {} sat cannot cover amount {} plus fee {}",
                    input.value_satoshis, amount_satoshis, fee_satoshis
                ))
            })?;
            if change >= DUST_SATOSHIS {
                outputs.push(TxOutput {
                    value: change,
                    script_pubkey: output_script_for_address(address)?,
                });
            } else if change > 0 {
                return Err(WalletError::BuildError(format!(
                    "Change {change} sat is below the dust threshold; adjust amount or fee"
                )));
            }
        }
        None => {
            if amount_satoshis.checked_add(fee_satoshis) != Some(input.value_satoshis) {
                return Err(WalletError::BuildError(
                    "Without a change address, amount plus fee must equal the input value exactly"
                        .into(),
                ));
            }
        }
    }

    let mut tx = Transaction {
        version: 2,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: input.txid,
            prev_vout: input.vout,
            script_sig: Vec::new(),
            sequence: 0xffff_fffe,
        }],
        outputs,
        lock_time: tx_lock_time,
        claim_address: None,
        claim_signature: None,
        auth: vec![AuthWitness {
            public_key: spending_key.public_key_bytes(),
            signature: Vec::new(),
        }],
    };

    let sighash = tx.sighash(0, &input.script_pubkey);
    tx.auth[0].signature = spending_key.sign_digest(&sighash);

    let mut script_sig = vtorrent_script::Script::new();
    script_sig.push_int(0);
    script_sig.push_opcode(0x00);
    if let Some(redeem) = &input.redeem_script {
        script_sig.push_data(redeem).map_err(|error| {
            WalletError::BuildError(format!("could not push the redeem script: {error}"))
        })?;
    }
    tx.inputs[0].script_sig = script_sig.as_bytes().to_vec();

    Ok(tx)
}

impl Default for TxBuilder {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Address derivation ───────────────────────────────────────────────────────

/// Derive a vTorrent address (version byte 70 → starts with 'V') from a
/// compressed public key.
pub fn pubkey_to_vtorrent_address(compressed_pubkey: &[u8]) -> Result<String> {
    let hash160 = vtorrent_core::crypto::hash160(compressed_pubkey);
    // Version byte 70 gives addresses starting with 'V'.
    Ok(vtorrent_core::address::Address::from_hash160(&hash160, 70)?.to_string())
}

/// Build the standard P2PKH scriptPubKey for a compressed public key.
fn pubkey_to_p2pkh_script(compressed_pubkey: &[u8]) -> Vec<u8> {
    vtorrent_core::address::p2pkh_script_pubkey(&vtorrent_core::crypto::hash160(compressed_pubkey))
}

/// Find the signing key whose P2PKH script matches the given scriptPubKey.
fn find_key_for_script<'a>(
    key_pairs: &'a [(zeroize::Zeroizing<[u8; 32]>, Vec<u8>)],
    script_pubkey: &[u8],
) -> Option<&'a (zeroize::Zeroizing<[u8; 32]>, Vec<u8>)> {
    key_pairs
        .iter()
        .find(|(_, pubkey_bytes)| pubkey_to_p2pkh_script(pubkey_bytes) == script_pubkey)
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_node::chain::Utxo;
    use vtorrent_script::{Engine, Script, ScriptEnv};

    fn make_utxo(txid_byte: u8, vout: u32, value: u64, script: Vec<u8>) -> Utxo {
        Utxo {
            txid: [txid_byte; 32],
            vout,
            value,
            script_pubkey: script,
            height: 1,
            timestamp: 1_700_000_000,
        }
    }

    fn random_wif() -> (String, String) {
        use rand::RngCore;
        let mut bytes = [0u8; 32];
        loop {
            rand::thread_rng().fill_bytes(&mut bytes);
            if let Ok(key) = PrivateKey::from_bytes(bytes, true) {
                let wif = key.to_wif(198); // vTorrent WIF prefix
                let secp = Secp256k1::new();
                let sk = SecretKey::from_slice(key.as_bytes()).unwrap();
                let pk = secp256k1::PublicKey::from_secret_key(&secp, &sk);
                let addr = pubkey_to_vtorrent_address(&pk.serialize()).unwrap();
                return (wif, addr);
            }
        }
    }

    fn pq_utxo(txid_byte: u8, key: &PqKeypair, value: u64) -> Utxo {
        let script = vtorrent_script::build_p2pqh(&key.address().hash).unwrap();
        make_utxo(txid_byte, 0, value, script.as_bytes().to_vec())
    }

    fn verify_input(tx: &Transaction, index: usize, utxo: &Utxo) {
        let env = ScriptEnv {
            tx_hash: tx.sighash(index, &utxo.script_pubkey),
            auth: Arc::new(tx.auth.clone()),
            ..Default::default()
        };
        let script_sig = Script::from_bytes(tx.inputs[index].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(utxo.script_pubkey.clone()).unwrap();
        Engine::new(env)
            .execute(&script_sig, &script_pubkey)
            .expect("built input must verify");
    }

    #[test]
    fn test_address_from_pubkey_starts_with_v() {
        let (_, addr) = random_wif();
        assert!(addr.starts_with('V'), "Expected 'V' prefix, got: {}", addr);
    }

    #[test]
    fn test_dust_recipient_rejected() {
        let (wif, change_addr) = random_wif();
        let script = p2pkh_script_pubkey(&change_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 50_000_000_000, script)];
        let result = TxBuilder::new()
            .recipient(&change_addr, DUST_SATOSHIS - 1)
            .change_address(&change_addr)
            .sign_with_wif(&wif)
            .build(&utxos);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("below the dust threshold"),
            "dust recipient must be rejected"
        );
    }

    #[test]
    fn test_recipient_exactly_dust_accepted() {
        let (wif, change_addr) = random_wif();
        let script = p2pkh_script_pubkey(&change_addr).unwrap();
        let utxos = vec![make_utxo(2, 0, 50_000_000_000, script)];
        let tx = TxBuilder::new()
            .recipient(&change_addr, DUST_SATOSHIS)
            .change_address(&change_addr)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();
        assert!(tx.outputs.iter().any(|o| o.value == DUST_SATOSHIS));
    }

    #[test]
    fn test_p2pkh_script_pubkey_length() {
        let (_, addr) = random_wif();
        let script = p2pkh_script_pubkey(&addr).unwrap();
        assert_eq!(script.len(), 25);
        assert_eq!(script[0], 0x76); // OP_DUP
        assert_eq!(script[1], 0xa9); // OP_HASH160
        assert_eq!(script[2], 0x14); // push 20 bytes
        assert_eq!(script[23], 0x88); // OP_EQUALVERIFY
        assert_eq!(script[24], 0xac); // OP_CHECKSIG
    }

    #[test]
    fn test_coin_selection_sufficient_funds() {
        let (wif, addr) = random_wif();
        let script = p2pkh_script_pubkey(&addr).unwrap();
        let utxos = vec![
            make_utxo(1, 0, 5_000_000, script.clone()),
            make_utxo(2, 0, 3_000_000, script.clone()),
        ];
        let (selected, fee) = select_coins(&utxos, 4_000_000, 10, 0, 2).unwrap();
        let total: u64 = selected.iter().map(|u| u.value).sum();
        assert!(total >= 4_000_000 + fee);
        let _ = wif; // suppress unused warning
    }

    #[test]
    fn test_coin_selection_insufficient_funds() {
        let script = vec![0x76, 0xa9];
        let utxos = vec![make_utxo(1, 0, 100_000, script)];
        let result = select_coins(&utxos, 5_000_000, 10, 0, 2);
        assert!(matches!(result, Err(WalletError::InsufficientFunds { .. })));
    }

    #[test]
    fn test_build_and_sign_transaction() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();

        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 10_000_000, script.clone())];

        let tx = TxBuilder::new()
            .recipient(&recipient_addr, 5_000_000)
            .fee_rate(10)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        // Transaction should have 1 input and 2 outputs (recipient + change).
        assert_eq!(tx.inputs.len(), 1);
        assert_eq!(tx.outputs.len(), 2);

        // All inputs should have non-empty scriptSigs.
        for input in &tx.inputs {
            assert!(
                !input.script_sig.is_empty(),
                "Input scriptSig should not be empty"
            );
        }

        // Total output should be less than total input (fee consumed).
        let total_out: u64 = tx.outputs.iter().map(|o| o.value).sum();
        assert!(total_out < 10_000_000);
        assert!(total_out > 9_000_000); // fee should be < 1_000_000 for a small tx
    }

    #[test]
    fn fee_covers_the_actual_serialized_size() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();
        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(7, 0, 1_000_000, script)];

        let tx = TxBuilder::new()
            .recipient(&recipient_addr, 500_000)
            .fee_rate(10)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();
        let fee = 1_000_000 - tx.outputs.iter().map(|output| output.value).sum::<u64>();
        let required = 10 * tx.serialized_size() as u64;
        assert!(fee >= required, "fee {fee} is below {required}");
    }

    #[test]
    fn a_single_key_does_not_sign_a_foreign_utxo() {
        let (wif, _) = random_wif();
        let (_, foreign_addr) = random_wif();
        let script = p2pkh_script_pubkey(&foreign_addr).unwrap();
        let utxos = vec![make_utxo(8, 0, 1_000_000, script)];

        let error = TxBuilder::new()
            .recipient(&foreign_addr, 500_000)
            .fee_rate(10)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap_err();
        assert!(matches!(error, WalletError::BuildError(_)), "{error}");
    }

    #[test]
    fn uncompressed_keys_can_spend_their_own_address() {
        let key = PrivateKey::from_bytes([0x42; 32], false).unwrap();
        let wif = key.to_wif(198);
        let pubkey = key.public_key().unwrap();
        let address = vtorrent_core::address::Address::from_pubkey(&pubkey, false, 70).to_string();
        let script = p2pkh_script_pubkey(&address).unwrap();
        let utxos = vec![make_utxo(10, 0, 1_000_000, script)];
        let (_, recipient) = random_wif();

        let tx = TxBuilder::new()
            .recipient(&recipient, 500_000)
            .fee_rate(10)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();
        let script_sig = &tx.inputs[0].script_sig;
        assert!(script_sig.len() >= 65);
        assert_eq!(script_sig[script_sig.len() - 65], 0x04);
    }

    #[test]
    fn test_recipient_script_pays_raw_p2cs_script() {
        let (wif, sender_addr) = random_wif();
        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 10_000_000, script)];
        let p2cs = vtorrent_script::standard::build_p2cs(&[1; 20], &[2; 20], 0).unwrap();
        let tx = TxBuilder::new()
            .recipient_script(p2cs.as_bytes().to_vec(), 5_000_000)
            .change_address(&sender_addr)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();
        assert!(tx
            .outputs
            .iter()
            .any(|o| o.value == 5_000_000 && o.script_pubkey == p2cs.as_bytes()));
    }

    fn p2cs_script_for(wif: &str, locktime: u32) -> Vec<u8> {
        let key = PrivateKey::from_wif(wif).unwrap();
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(key.as_bytes()).unwrap();
        let pk = secp256k1::PublicKey::from_secret_key(&secp, &sk);
        let spending = vtorrent_core::crypto::hash160(&pk.serialize());
        vtorrent_script::standard::build_p2cs(&[3u8; 20], &spending, locktime)
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn p2cs_spend_signs_with_the_cold_key_and_verifies() {
        let (spending_wif, _) = random_wif();
        let (_, recipient) = random_wif();
        let (_, change) = random_wif();
        let locktime = 1_700_000_000u32;
        let script = p2cs_script_for(&spending_wif, locktime);
        let input = P2csSpendInput {
            txid: [0x11; 32],
            vout: 2,
            value_satoshis: 10_000_000,
            script_pubkey: script.clone(),
        };
        let tx = build_p2cs_spend(
            &input,
            &spending_wif,
            &recipient,
            4_000_000,
            10_000,
            Some(&change),
            locktime,
        )
        .unwrap();

        assert_eq!(tx.lock_time, locktime);
        assert_eq!(tx.inputs[0].sequence, 0xffff_fffe);
        assert_eq!(tx.outputs[0].value, 4_000_000);
        assert_eq!(tx.outputs[1].value, 10_000_000 - 4_000_000 - 10_000);
        assert_eq!(tx.inputs[0].script_sig.last(), Some(&0x00));

        let env = vtorrent_script::ScriptEnv {
            tx_hash: tx.sighash(0, &script),
            tx_lock_time: tx.lock_time,
            input_sequence: tx.inputs[0].sequence,
            block_time: locktime,
            ..Default::default()
        };
        vtorrent_script::Engine::new(env)
            .execute(
                &vtorrent_script::Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap(),
                &vtorrent_script::Script::from_bytes(script.clone()).unwrap(),
            )
            .expect("the cold-key spend must satisfy the P2CS script");
    }

    #[test]
    fn p2cs_spend_rejects_a_key_that_does_not_match_the_script() {
        let (spending_wif, _) = random_wif();
        let (other_wif, _) = random_wif();
        let (_, recipient) = random_wif();
        let script = p2cs_script_for(&spending_wif, 0);
        let input = P2csSpendInput {
            txid: [0x22; 32],
            vout: 0,
            value_satoshis: 2_000_000,
            script_pubkey: script,
        };
        let error = build_p2cs_spend(&input, &other_wif, &recipient, 1_000_000, 10_000, None, 0)
            .unwrap_err();
        assert!(error.to_string().contains("spending key"), "{error}");
    }

    #[test]
    fn p2cs_spend_without_change_requires_an_exact_sum() {
        let (spending_wif, _) = random_wif();
        let (_, recipient) = random_wif();
        let script = p2cs_script_for(&spending_wif, 0);
        let input = P2csSpendInput {
            txid: [0x33; 32],
            vout: 1,
            value_satoshis: 1_000_000,
            script_pubkey: script.clone(),
        };
        let exact =
            build_p2cs_spend(&input, &spending_wif, &recipient, 990_000, 10_000, None, 0).unwrap();
        assert_eq!(exact.outputs.len(), 1);

        let error = build_p2cs_spend(&input, &spending_wif, &recipient, 980_000, 10_000, None, 0)
            .unwrap_err();
        assert!(error.to_string().contains("exact"), "{error}");
    }

    #[test]
    fn p2cs_spend_rejects_a_transaction_locktime_below_the_script() {
        let (spending_wif, _) = random_wif();
        let (_, recipient) = random_wif();
        let script = p2cs_script_for(&spending_wif, 1_700_000_000);
        let input = P2csSpendInput {
            txid: [0x44; 32],
            vout: 0,
            value_satoshis: 2_000_000,
            script_pubkey: script,
        };
        let error = build_p2cs_spend(
            &input,
            &spending_wif,
            &recipient,
            1_000_000,
            10_000,
            None,
            1_600_000_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("locktime"), "{error}");
    }

    #[test]
    fn test_build_no_change_when_exact() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();

        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        // Provide exactly the right amount (fee will be deducted from change).
        let utxos = vec![make_utxo(1, 0, 1_000_000, script)];

        // Send 990_000 — fee ~1470 sat for 1-in-2-out tx at 10 sat/byte.
        let tx = TxBuilder::new()
            .recipient(&recipient_addr, 990_000)
            .fee_rate(10)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        // Should have at least 1 output (recipient).
        assert!(!tx.outputs.is_empty());
        let total_out: u64 = tx.outputs.iter().map(|o| o.value).sum();
        assert!(total_out <= 1_000_000);
    }

    #[test]
    fn test_rbf_signalling() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();
        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 10_000_000, script)];

        let tx = TxBuilder::new()
            .recipient(&recipient_addr, 5_000_000)
            .signal_rbf()
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        assert!(tx.signals_rbf(), "Transaction should signal RBF");
    }

    #[test]
    fn test_multiple_recipients() {
        let (wif, sender_addr) = random_wif();
        let (_, r1) = random_wif();
        let (_, r2) = random_wif();

        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 20_000_000, script)];

        let tx = TxBuilder::new()
            .recipient(&r1, 5_000_000)
            .recipient(&r2, 5_000_000)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        // 2 recipients + 1 change = 3 outputs.
        assert_eq!(tx.outputs.len(), 3);
    }

    #[test]
    fn test_sign_custom_transaction_preserves_atomic_swap_type() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();
        let utxo = make_utxo(9, 1, 2_000_000, p2pkh_script_pubkey(&sender_addr).unwrap());
        let custom = Transaction {
            version: 1,
            tx_type: TxType::AtomicSwap,
            inputs: vec![TxInput {
                prev_txid: utxo.txid,
                prev_vout: utxo.vout,
                script_sig: Vec::new(),
                sequence: u32::MAX - 1,
            }],
            outputs: vec![TxOutput {
                value: 1_990_000,
                script_pubkey: p2pkh_script_pubkey(&recipient_addr).unwrap(),
            }],
            lock_time: 0,
            claim_address: Some(recipient_addr),
            claim_signature: None,
            auth: Vec::new(),
        };

        let signed = sign_custom_transaction(custom, &[utxo], &wif).unwrap();
        assert_eq!(signed.tx_type, TxType::AtomicSwap);
        assert!(!signed.inputs[0].script_sig.is_empty());
    }

    #[test]
    fn test_txid_is_deterministic() {
        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();
        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 10_000_000, script)];

        let tx1 = TxBuilder::new()
            .recipient(&recipient_addr, 5_000_000)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        let tx2 = TxBuilder::new()
            .recipient(&recipient_addr, 5_000_000)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        assert_eq!(
            tx1.txid(),
            tx2.txid(),
            "Same inputs/outputs should produce same txid"
        );
    }

    #[test]
    fn test_signed_tx_verifies_against_chain_sighash() {
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let (wif, sender_addr) = random_wif();
        let (_, recipient_addr) = random_wif();
        let script = p2pkh_script_pubkey(&sender_addr).unwrap();
        let utxos = vec![make_utxo(1, 0, 10_000_000, script.clone())];

        let tx = TxBuilder::new()
            .recipient(&recipient_addr, 5_000_000)
            .sign_with_wif(&wif)
            .build(&utxos)
            .unwrap();

        // The chain verifies each input over tx.sighash(i, subscript); the
        // wallet must have signed over the identical message.
        let input = &tx.inputs[0];
        let tx_hash = tx.sighash(0, &script);
        let env = ScriptEnv {
            tx_hash,
            block_height: 1,
            block_time: 1_700_000_000,
            tx_lock_time: tx.lock_time,
            input_sequence: 0xffff_fffe,
            utxo_height: 0,
            utxo_timestamp: 0,
            ..Default::default()
        };
        let mut engine = Engine::new(env);
        let script_sig = Script::from_bytes(input.script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(script).unwrap();
        engine.execute(&script_sig, &script_pubkey).unwrap();
    }

    #[test]
    fn test_htlc_claim_verifies_against_script_engine() {
        use vtorrent_node::atomic_swap::Htlc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let (taker_wif, taker_addr) = random_wif();
        let (_, maker_addr) = random_wif();

        let preimage = [42u8; 32];
        let hash_lock = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(preimage);
            let d = h.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&d);
            out
        };

        let htlc = Htlc::new(
            hash_lock,
            taker_addr.clone(),
            maker_addr.clone(),
            vtorrent_node::atomic_swap::DEFAULT_HTLC_LOCKTIME,
            100_000_000,
        )
        .unwrap();
        let htlc_script = htlc.build_script().unwrap();

        // Build the unsigned claim and sign over the HTLC script.
        let unsigned = htlc
            .build_claim_tx_unsigned([1u8; 32], &preimage, 10_000)
            .unwrap();
        let (sig, pubkey) =
            sign_input_over_subscript(&unsigned, 0, &htlc_script, &taker_wif).unwrap();

        // Assemble the scriptSig: <sig> <pubkey> <preimage> OP_1.
        let mut script_sig = Vec::new();
        script_sig.push(sig.len() as u8);
        script_sig.extend_from_slice(&sig);
        script_sig.push(pubkey.len() as u8);
        script_sig.extend_from_slice(&pubkey);
        script_sig.push(0x20);
        script_sig.extend_from_slice(&preimage);
        script_sig.push(0x51);

        let mut claim_tx = unsigned;
        claim_tx.inputs[0].script_sig = script_sig;

        // The chain verifies over tx.sighash(0, htlc_script).
        let tx_hash = claim_tx.sighash(0, &htlc_script);
        let env = ScriptEnv {
            tx_hash,
            block_height: 1,
            block_time: 1_700_000_000,
            tx_lock_time: claim_tx.lock_time,
            input_sequence: 0xffff_ffff,
            utxo_height: 0,
            utxo_timestamp: 0,
            ..Default::default()
        };
        let mut engine = Engine::new(env);
        let script_sig = Script::from_bytes(claim_tx.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(htlc_script).unwrap();
        engine.execute(&script_sig, &script_pubkey).unwrap();
    }

    /// The VTR HTLC claim branch requires an exactly-32-byte preimage
    /// (OP_SIZE guard, matching the BTC-side script). A hand-crafted scriptSig
    /// with a different-length preimage must fail script execution.
    #[test]
    fn test_htlc_claim_rejects_non_32_byte_preimage() {
        use vtorrent_node::atomic_swap::Htlc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let (taker_wif, taker_addr) = random_wif();
        let (_, maker_addr) = random_wif();

        // 20-byte preimage (wrong length) whose SHA256 is the hash lock.
        let preimage = [7u8; 20];
        let hash_lock = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(preimage);
            let d = h.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&d);
            out
        };

        let htlc = Htlc::new(
            hash_lock,
            taker_addr.clone(),
            maker_addr.clone(),
            vtorrent_node::atomic_swap::DEFAULT_HTLC_LOCKTIME,
            100_000_000,
        )
        .unwrap();
        let htlc_script = htlc.build_script().unwrap();

        // Build a minimal claim tx manually (the sighash covers the HTLC
        // script but not the scriptSig, so the preimage length is free here —
        // exactly the case the OP_SIZE guard defends against).
        let unsigned = Transaction {
            version: 1,
            tx_type: vtorrent_node::block::TxType::AtomicSwap,
            inputs: vec![vtorrent_node::block::TxInput {
                prev_txid: [1u8; 32],
                prev_vout: 0,
                script_sig: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![vtorrent_node::block::TxOutput {
                value: 100_000_000 - 10_000,
                script_pubkey: p2pkh_script_pubkey(&taker_addr).unwrap(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let (sig, pubkey) =
            sign_input_over_subscript(&unsigned, 0, &htlc_script, &taker_wif).unwrap();

        let mut script_sig = Vec::new();
        script_sig.push(sig.len() as u8);
        script_sig.extend_from_slice(&sig);
        script_sig.push(pubkey.len() as u8);
        script_sig.extend_from_slice(&pubkey);
        script_sig.push(preimage.len() as u8);
        script_sig.extend_from_slice(&preimage);
        script_sig.push(0x51);

        let mut claim_tx = unsigned;
        claim_tx.inputs[0].script_sig = script_sig;

        let tx_hash = claim_tx.sighash(0, &htlc_script);
        let env = ScriptEnv {
            tx_hash,
            block_height: 1,
            block_time: 1_700_000_000,
            tx_lock_time: claim_tx.lock_time,
            input_sequence: 0xffff_ffff,
            utxo_height: 0,
            utxo_timestamp: 0,
            ..Default::default()
        };
        let mut engine = Engine::new(env);
        let script_sig = Script::from_bytes(claim_tx.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(htlc_script).unwrap();
        assert!(
            engine.execute(&script_sig, &script_pubkey).is_err(),
            "non-32-byte preimage must fail the OP_SIZE guard"
        );
    }

    #[test]
    fn test_htlc_refund_verifies_against_script_engine() {
        use vtorrent_node::atomic_swap::Htlc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let (maker_wif, maker_addr) = random_wif();
        let (_, taker_addr) = random_wif();

        let preimage = [42u8; 32];
        let hash_lock = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(preimage);
            let d = h.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&d);
            out
        };

        // Use a short locktime so the refund is valid at the test's block time.
        let htlc = Htlc::new(
            hash_lock,
            taker_addr.clone(),
            maker_addr.clone(),
            vtorrent_node::atomic_swap::MIN_HTLC_LOCKTIME,
            100_000_000,
        )
        .unwrap();
        let htlc_script = htlc.build_script().unwrap();

        // Build the unsigned refund and sign over the HTLC script.
        let unsigned = htlc.build_refund_tx_unsigned([1u8; 32], 10_000).unwrap();
        let (sig, pubkey) =
            sign_input_over_subscript(&unsigned, 0, &htlc_script, &maker_wif).unwrap();

        // Assemble the scriptSig: <sig> <pubkey> OP_0.
        let mut script_sig = Vec::new();
        script_sig.push(sig.len() as u8);
        script_sig.extend_from_slice(&sig);
        script_sig.push(pubkey.len() as u8);
        script_sig.extend_from_slice(&pubkey);
        script_sig.push(0x00);

        let mut refund_tx = unsigned;
        refund_tx.inputs[0].script_sig = script_sig;

        // The chain verifies over tx.sighash(0, htlc_script) with a block time
        // past the HTLC expiry (so OP_CLTV passes).
        let tx_hash = refund_tx.sighash(0, &htlc_script);
        let env = ScriptEnv {
            tx_hash,
            block_height: 1,
            block_time: htlc.expiry + 1,
            tx_lock_time: refund_tx.lock_time,
            input_sequence: 0xffff_fffe,
            utxo_height: 0,
            utxo_timestamp: 0,
            ..Default::default()
        };
        let mut engine = Engine::new(env);
        let script_sig = Script::from_bytes(refund_tx.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(htlc_script).unwrap();
        engine.execute(&script_sig, &script_pubkey).unwrap();
    }

    /// CLTV must consult the chain state, not just the spender's self-declared
    /// tx.lock_time: a refund attempted before the HTLC expiry (block_time <
    /// expiry) must fail even when tx.lock_time is set >= expiry.
    #[test]
    fn test_htlc_refund_before_expiry_rejected_by_chain_state() {
        use vtorrent_node::atomic_swap::Htlc;
        use vtorrent_script::{Engine, Script, ScriptEnv};

        let (maker_wif, maker_addr) = random_wif();
        let (_, taker_addr) = random_wif();

        let preimage = [42u8; 32];
        let hash_lock = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(preimage);
            let d = h.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&d);
            out
        };

        let htlc = Htlc::new(
            hash_lock,
            taker_addr.clone(),
            maker_addr.clone(),
            vtorrent_node::atomic_swap::MIN_HTLC_LOCKTIME,
            100_000_000,
        )
        .unwrap();
        let htlc_script = htlc.build_script().unwrap();

        let unsigned = htlc.build_refund_tx_unsigned([1u8; 32], 10_000).unwrap();
        let (sig, pubkey) =
            sign_input_over_subscript(&unsigned, 0, &htlc_script, &maker_wif).unwrap();

        let mut script_sig = Vec::new();
        script_sig.push(sig.len() as u8);
        script_sig.extend_from_slice(&sig);
        script_sig.push(pubkey.len() as u8);
        script_sig.extend_from_slice(&pubkey);
        script_sig.push(0x00);

        let mut refund_tx = unsigned;
        refund_tx.inputs[0].script_sig = script_sig;
        // Self-declare a lock_time that satisfies the script's CLTV value.
        refund_tx.lock_time = htlc.expiry;

        let tx_hash = refund_tx.sighash(0, &htlc_script);
        let env = ScriptEnv {
            tx_hash,
            block_height: 1,
            // Chain state is BEFORE the expiry — the decisive check.
            block_time: htlc.expiry.saturating_sub(1),
            tx_lock_time: refund_tx.lock_time,
            input_sequence: 0xffff_fffe,
            utxo_height: 0,
            utxo_timestamp: 0,
            ..Default::default()
        };
        let mut engine = Engine::new(env);
        let script_sig = Script::from_bytes(refund_tx.inputs[0].script_sig.clone()).unwrap();
        let script_pubkey = Script::from_bytes(htlc_script).unwrap();
        assert!(
            engine.execute(&script_sig, &script_pubkey).is_err(),
            "refund before expiry must fail via chain-state CLTV check"
        );
    }

    #[test]
    fn q_recipient_creates_a_p2pqh_output() {
        let (wif, change_address) = random_wif();
        let recipient = PqKeypair::from_seed([9u8; 32]).address().encode();
        let utxo = make_utxo(
            9,
            0,
            10_000_000,
            p2pkh_script_pubkey(&change_address).unwrap(),
        );

        let tx = TxBuilder::new()
            .recipient(&recipient, 1_000_000)
            .change_address(&change_address)
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .build(&[utxo])
            .unwrap();

        let output = tx
            .outputs
            .iter()
            .find(|output| output.value == 1_000_000)
            .expect("recipient output");
        assert_eq!(output.script_pubkey.len(), 22);
        assert_eq!(output.script_pubkey[0], 0x14);
        assert_eq!(output.script_pubkey[21], 0xb3);
    }

    #[test]
    fn pq_input_builds_and_verifies() {
        let key = PqKeypair::from_seed([7u8; 32]);
        let utxo = pq_utxo(7, &key, 10_000_000);
        let (_, recipient) = random_wif();

        let tx = TxBuilder::new()
            .recipient(&recipient, 1_000_000)
            .change_address(&key.address().encode())
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_pq_key(PqKeypair::from_seed([7u8; 32]))
            .build(std::slice::from_ref(&utxo))
            .unwrap();

        assert_eq!(tx.version, 2);
        assert_eq!(tx.auth.len(), 1);
        assert_eq!(tx.inputs[0].script_sig, vec![0x00]);
        assert_eq!(tx.auth[0].public_key, key.public_key_bytes());
        assert!(!tx.auth[0].signature.is_empty());
        verify_input(&tx, 0, &utxo);

        let fee = utxo.value - tx.outputs.iter().map(|o| o.value).sum::<u64>();
        assert!(
            fee >= (tx.serialized_size() as u64) * 10,
            "fee {fee} below the actual serialized size {}",
            tx.serialized_size()
        );
    }

    #[test]
    fn pq_input_without_a_matching_key_is_rejected() {
        let key = PqKeypair::from_seed([7u8; 32]);
        let utxo = pq_utxo(7, &key, 10_000_000);
        let (wif, recipient) = random_wif();

        let error = TxBuilder::new()
            .recipient(&recipient, 1_000_000)
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .build(&[utxo])
            .unwrap_err();
        assert!(error.to_string().contains("No PQ signing key matches"));
    }

    #[test]
    fn mixed_ecdsa_and_pq_inputs_verify() {
        let pq_key = PqKeypair::from_seed([7u8; 32]);
        let (wif, v_address) = random_wif();
        let pq_utxo = pq_utxo(7, &pq_key, 20_000_000);
        let v_utxo = make_utxo(8, 0, 15_000_000, p2pkh_script_pubkey(&v_address).unwrap());

        let tx = TxBuilder::new()
            .recipient(&v_address, 30_000_000)
            .change_address(&pq_key.address().encode())
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .sign_with_pq_key(PqKeypair::from_seed([7u8; 32]))
            .build(&[pq_utxo.clone(), v_utxo.clone()])
            .unwrap();

        assert_eq!(tx.auth.len(), 1);
        for index in 0..tx.inputs.len() {
            let utxo = [&pq_utxo, &v_utxo]
                .into_iter()
                .find(|utxo| utxo.txid == tx.inputs[index].prev_txid)
                .expect("input utxo");
            verify_input(&tx, index, utxo);
        }
    }

    #[test]
    fn extra_auth_is_placed_first_and_sets_version_two() {
        let (wif, change_address) = random_wif();
        let utxo = make_utxo(
            11,
            0,
            5_000_000,
            p2pkh_script_pubkey(&change_address).unwrap(),
        );
        let witness = AuthWitness {
            public_key: vec![0xAA; 8],
            signature: vec![0xBB; 16],
        };
        let tx = TxBuilder::new()
            .recipient(&change_address, 1_000_000)
            .change_address(&change_address)
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .auth_witness(witness.clone())
            .build(std::slice::from_ref(&utxo))
            .unwrap();

        assert_eq!(tx.version, 2);
        assert_eq!(tx.auth.len(), 1);
        assert_eq!(tx.auth[0], witness);
        verify_input(&tx, 0, &utxo);
    }

    #[test]
    fn extra_auth_fee_covers_the_real_serialized_size() {
        let (wif, change_address) = random_wif();
        let utxo = make_utxo(
            12,
            0,
            20_000_000,
            p2pkh_script_pubkey(&change_address).unwrap(),
        );
        let witness = AuthWitness {
            public_key: vec![0xAA; PUBLIC_KEY_LEN],
            signature: vec![0xBB; SIGNATURE_LEN],
        };
        let tx = TxBuilder::new()
            .recipient(&change_address, 1_000_000)
            .change_address(&change_address)
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .auth_witness(witness)
            .build(std::slice::from_ref(&utxo))
            .unwrap();

        let fee = utxo.value - tx.outputs.iter().map(|output| output.value).sum::<u64>();
        assert!(
            fee >= (tx.serialized_size() as u64) * 10,
            "fee {fee} below the actual serialized size {}",
            tx.serialized_size()
        );
    }

    #[test]
    fn op_return_script_recipient_can_carry_one_satoshi() {
        let (wif, change_address) = random_wif();
        let utxo = make_utxo(
            13,
            0,
            5_000_000,
            p2pkh_script_pubkey(&change_address).unwrap(),
        );
        let tx = TxBuilder::new()
            .recipient_script(vec![0x6a, 0x01, 0x00], 1)
            .change_address(&change_address)
            .fee_rate(10)
            .min_absolute_fee(1_000)
            .sign_with_wif(&wif)
            .build(&[utxo])
            .unwrap();
        assert!(tx
            .outputs
            .iter()
            .any(|output| output.value == 1 && output.script_pubkey[0] == 0x6a));
    }

    fn pqcs_script_for(staking: &PqKeypair, spending: &PqKeypair, locktime: u32) -> Vec<u8> {
        vtorrent_script::standard::build_p2pqcs(
            &staking.address().hash,
            &spending.address().hash,
            locktime,
        )
        .unwrap()
        .as_bytes()
        .to_vec()
    }

    fn verify_p2pqcs_input(tx: &Transaction, input: &P2pqcsSpendInput, block_time: u32) {
        let env = ScriptEnv {
            tx_hash: tx.sighash(0, &input.script_pubkey),
            tx_lock_time: tx.lock_time,
            input_sequence: tx.inputs[0].sequence,
            block_time,
            auth: Arc::new(tx.auth.clone()),
            ..Default::default()
        };
        Engine::new(env)
            .execute(
                &Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap(),
                &Script::from_bytes(input.script_pubkey.clone()).unwrap(),
            )
            .expect("the cold spend must verify");
    }

    fn hash160_from_p2sh(script: &[u8]) -> [u8; 20] {
        // P2SH: OP_HASH160 <20 bytes> OP_EQUAL
        assert_eq!(script.len(), 23);
        assert_eq!(script[0], 0xa9);
        assert_eq!(script[22], 0x87);
        script[2..22].try_into().unwrap()
    }

    #[test]
    fn p2pqcs_spend_signs_with_the_cold_key_and_verifies() {
        let hot = PqKeypair::from_seed([0x31; 32]);
        let cold = PqKeypair::from_seed([0x32; 32]);
        let (_, recipient) = random_wif();
        let (_, change) = random_wif();
        let locktime = 1_700_000_000u32;
        let script = pqcs_script_for(&hot, &cold, locktime);
        let input = P2pqcsSpendInput {
            txid: [0x11; 32],
            vout: 2,
            value_satoshis: 10_000_000,
            script_pubkey: script.clone(),
            redeem_script: None,
        };
        let tx = build_p2pqcs_spend(
            &input,
            &cold,
            &recipient,
            4_000_000,
            10_000,
            Some(&change),
            locktime,
        )
        .unwrap();
        assert_eq!(tx.version, 2);
        assert_eq!(tx.lock_time, locktime);
        assert_eq!(tx.inputs[0].sequence, 0xffff_fffe);
        assert_eq!(tx.auth[0].public_key, cold.public_key_bytes());
        assert_eq!(tx.outputs[0].value, 4_000_000);
        assert_eq!(tx.outputs[1].value, 10_000_000 - 4_000_000 - 10_000);
        assert_eq!(tx.inputs[0].script_sig, vec![0x00, 0x00]);
        verify_p2pqcs_input(&tx, &input, locktime);
    }

    #[test]
    fn p2pqcs_spend_rejects_a_key_that_does_not_match_the_script() {
        let hot = PqKeypair::from_seed([0x41; 32]);
        let cold = PqKeypair::from_seed([0x42; 32]);
        let other = PqKeypair::from_seed([0x43; 32]);
        let (_, recipient) = random_wif();
        let input = P2pqcsSpendInput {
            txid: [0x22; 32],
            vout: 0,
            value_satoshis: 2_000_000,
            script_pubkey: pqcs_script_for(&hot, &cold, 0),
            redeem_script: None,
        };
        let error =
            build_p2pqcs_spend(&input, &other, &recipient, 1_000_000, 10_000, None, 0).unwrap_err();
        assert!(error.to_string().contains("spending key"), "{error}");
    }

    #[test]
    fn p2pqcs_spend_rejects_a_transaction_locktime_below_the_script() {
        let hot = PqKeypair::from_seed([0x51; 32]);
        let cold = PqKeypair::from_seed([0x52; 32]);
        let (_, recipient) = random_wif();
        let input = P2pqcsSpendInput {
            txid: [0x33; 32],
            vout: 0,
            value_satoshis: 2_000_000,
            script_pubkey: pqcs_script_for(&hot, &cold, 1_700_000_000),
            redeem_script: None,
        };
        let error =
            build_p2pqcs_spend(&input, &cold, &recipient, 1_000_000, 10_000, None, 0).unwrap_err();
        assert!(error.to_string().contains("locktime"), "{error}");
    }

    #[test]
    fn p2pqcs_spend_without_change_requires_an_exact_sum() {
        let hot = PqKeypair::from_seed([0x61; 32]);
        let cold = PqKeypair::from_seed([0x62; 32]);
        let (_, recipient) = random_wif();
        let input = P2pqcsSpendInput {
            txid: [0x44; 32],
            vout: 1,
            value_satoshis: 1_000_000,
            script_pubkey: pqcs_script_for(&hot, &cold, 0),
            redeem_script: None,
        };
        let exact =
            build_p2pqcs_spend(&input, &cold, &recipient, 990_000, 10_000, None, 0).unwrap();
        assert_eq!(exact.outputs.len(), 1);
        let error =
            build_p2pqcs_spend(&input, &cold, &recipient, 980_000, 10_000, None, 0).unwrap_err();
        assert!(error.to_string().contains("exact"), "{error}");
    }

    #[test]
    fn p2pqcs_spend_pays_a_q_recipient_and_q_change() {
        let hot = PqKeypair::from_seed([0x71; 32]);
        let cold = PqKeypair::from_seed([0x72; 32]);
        let change_key = PqKeypair::from_seed([0x73; 32]);
        let recipient_key = PqKeypair::from_seed([0x74; 32]);
        let input = P2pqcsSpendInput {
            txid: [0x55; 32],
            vout: 0,
            value_satoshis: 10_000_000,
            script_pubkey: pqcs_script_for(&hot, &cold, 0),
            redeem_script: None,
        };
        let tx = build_p2pqcs_spend(
            &input,
            &cold,
            &recipient_key.address().encode(),
            4_000_000,
            10_000,
            Some(&change_key.address().encode()),
            0,
        )
        .unwrap();
        assert_eq!(
            tx.outputs[0].script_pubkey,
            vtorrent_script::build_p2pqh(&recipient_key.address().hash)
                .unwrap()
                .as_bytes()
        );
        assert_eq!(
            tx.outputs[1].script_pubkey,
            vtorrent_script::build_p2pqh(&change_key.address().hash)
                .unwrap()
                .as_bytes()
        );
    }

    #[test]
    fn p2sh_p2pqcs_script_pubkey_wraps_a_p2pqcs_redeem_script() {
        let hot = PqKeypair::from_seed([0x81; 32]);
        let cold = PqKeypair::from_seed([0x82; 32]);
        let redeem = pqcs_script_for(&hot, &cold, 0);
        let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
        let script = Script::from_bytes(p2sh.clone()).unwrap();
        assert_eq!(
            vtorrent_script::classify_script(&script),
            vtorrent_script::ScriptType::P2SH
        );
        assert_eq!(
            vtorrent_core::crypto::hash160(&redeem),
            hash160_from_p2sh(&p2sh)
        );
    }

    #[test]
    fn p2sh_p2pqcs_script_pubkey_rejects_a_non_p2pqcs_redeem_script() {
        let (_, address) = random_wif();
        let redeem = p2pkh_script_pubkey(&address).unwrap();
        assert!(p2sh_p2pqcs_script_pubkey(&redeem).is_err());
    }

    #[test]
    fn p2sh_p2pqcs_spend_pushes_the_redeem_and_verifies() {
        let hot = PqKeypair::from_seed([0x91; 32]);
        let cold = PqKeypair::from_seed([0x92; 32]);
        let (_, recipient) = random_wif();
        let redeem = pqcs_script_for(&hot, &cold, 0);
        let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
        let input = P2pqcsSpendInput {
            txid: [0x66; 32],
            vout: 0,
            value_satoshis: 10_000_000,
            script_pubkey: p2sh.clone(),
            redeem_script: Some(redeem.clone()),
        };
        let tx = build_p2pqcs_spend(&input, &cold, &recipient, 9_990_000, 10_000, None, 0).unwrap();
        let script_sig = Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap();
        let last_push = script_sig
            .iter()
            .filter_map(|item| match item {
                vtorrent_script::script::ScriptItem::PushData(data) => Some(data),
                _ => None,
            })
            .last()
            .unwrap();
        assert_eq!(last_push, redeem.as_slice());
        verify_p2pqcs_input(&tx, &input, 0);
    }

    #[test]
    fn p2sh_p2pqcs_spend_rejects_a_redeem_that_does_not_match() {
        let hot = PqKeypair::from_seed([0xa1; 32]);
        let cold = PqKeypair::from_seed([0xa2; 32]);
        let other = PqKeypair::from_seed([0xa3; 32]);
        let (_, recipient) = random_wif();
        let redeem = pqcs_script_for(&hot, &cold, 0);
        let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
        let wrong_redeem = pqcs_script_for(&hot, &other, 0);
        let input = P2pqcsSpendInput {
            txid: [0x77; 32],
            vout: 0,
            value_satoshis: 2_000_000,
            script_pubkey: p2sh,
            redeem_script: Some(wrong_redeem),
        };
        let error =
            build_p2pqcs_spend(&input, &cold, &recipient, 1_000_000, 10_000, None, 0).unwrap_err();
        assert!(error.to_string().contains("redeem"), "{error}");
    }
}
