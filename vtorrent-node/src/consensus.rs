use secp256k1::{Message, PublicKey, Secp256k1};
/// Consensus rules for the vTorrent 2.0 chain.
///
/// vTorrent 2.0 uses Proof-of-Stake (PoS) consensus, matching the original
/// chain's design. Key parameters are preserved from the legacy chain.
use sha2::{Digest as Sha2Digest, Sha256};

use vtorrent_core::time::now_timestamp_u32;

use crate::{
    block::{Block, Transaction, TxType, TX_VERSION_MAX, TX_VERSION_MIN, TX_VERSION_PQ},
    chain::Utxo,
    error::{NodeError, Result},
};

/// Current Unix timestamp as u32 (valid until year 2106).
#[allow(clippy::cast_possible_truncation)]
/// Maximum block size in bytes.
pub const MAX_BLOCK_SIZE: usize = 2_000_000; // 2 MB

/// Legacy block sigop limit: `MAX_BLOCK_SIZE / 50`, matching the legacy client.
pub const MAX_BLOCK_SIGOPS: usize = MAX_BLOCK_SIZE / 50;

/// Check a post-genesis block's exact bincode size.
///
/// Block 0 is exempt: it carries the snapshot claim outputs and is inserted
/// unvalidated by `Chain::new`, so it is larger than `MAX_BLOCK_SIZE` by
/// design.
pub(crate) fn check_block_size(block: &Block) -> Result<usize> {
    let size = bincode::serialized_size(block).unwrap_or(u64::MAX) as usize;
    if size > MAX_BLOCK_SIZE {
        return Err(NodeError::InvalidBlock(format!(
            "Block size {size} exceeds maximum {MAX_BLOCK_SIZE}"
        )));
    }
    Ok(size)
}

/// Maximum producer clock drift for a new block. Keeping this small bounds
/// timestamp grinding: a staker can try only a few slots ahead of wall time,
/// not the old two-hour window.
pub const MAX_FUTURE_BLOCK_DRIFT: u32 = 5;

/// Minimum parent-to-child timestamp spacing for production blocks.
///
/// The target is 60 seconds; five seconds of slack absorbs clock jitter while
/// still capping production at roughly one block per minute. Without this a
/// staker could grind several timestamp slots inside the future window and
/// produce multiple blocks per interval.
pub const MIN_BLOCK_SPACING: u32 = TARGET_BLOCK_TIME as u32 - MAX_FUTURE_BLOCK_DRIFT;

/// Earliest real-world time a production block may carry.
///
/// Set no later than the published mainnet launch time. A later value would
/// reject honest blocks, so rebuild with a new value if launch slips
/// materially. Genesis is frozen at a timestamp
/// years earlier, so without this floor the bootstrap claimer can walk chain
/// time forward in six-day steps and mint the whole bootstrap reward stream in
/// seconds. Test and regtest fixtures opt out through `allow_pow`.
///
/// Unit tests in this crate use a past value so fixed-timestamp fixtures can
/// exercise the other production rules; the shipped library uses the real one.
#[cfg(not(test))]
pub const LAUNCH_TIME: u32 = 1_796_515_200; // 2026-12-06T00:00:00Z
#[cfg(test)]
pub const LAUNCH_TIME: u32 = 1_700_000_000;

/// How far before `LAUNCH_TIME` a production block may be dated.
pub const MAX_PAST_DRIFT: u32 = 2 * 60 * 60;

/// Whether `timestamp` respects the launch-time floor. Regtest and test
/// fixtures pass `allow_pow` and skip the floor.
pub fn timestamp_after_launch_floor(timestamp: u32, height: u32, allow_pow: bool) -> bool {
    if allow_pow {
        return true;
    }
    // The bootstrap block must not predate launch at all; later blocks get a
    // small clock-skew allowance.
    let floor = if height <= 1 {
        LAUNCH_TIME
    } else {
        LAUNCH_TIME.saturating_sub(MAX_PAST_DRIFT)
    };
    timestamp >= floor
}

/// Count a block's signature operations, optionally resolving prevout scripts
/// for the P2SH redeem-script contribution. Mirrors the legacy `CheckBlock`
/// (no prevouts) and `ConnectBlock` (P2SH included) checks.
pub(crate) fn check_block_sigops<F>(block: &Block, mut prevout_script: F) -> Result<()>
where
    F: FnMut(&[u8; 32], u32) -> Option<Vec<u8>>,
{
    let mut total = 0usize;
    for tx in &block.transactions {
        total = total.saturating_add(tx.legacy_sigop_count());
        if total > MAX_BLOCK_SIGOPS {
            return Err(sigop_limit_error());
        }
        for input in &tx.inputs {
            let Some(script) = prevout_script(&input.prev_txid, input.prev_vout) else {
                continue;
            };
            add_p2sh_sigops(&mut total, &script, &input.script_sig)?;
        }
    }
    Ok(())
}

/// Add the P2SH redeem-script sigops for one input and enforce the block limit.
pub(crate) fn add_p2sh_sigops(
    total: &mut usize,
    prevout_script: &[u8],
    script_sig: &[u8],
) -> Result<()> {
    let Ok(script_pubkey) = vtorrent_script::Script::from_bytes(prevout_script.to_vec()) else {
        return Ok(());
    };
    if vtorrent_script::classify_script(&script_pubkey) != vtorrent_script::ScriptType::P2SH {
        return Ok(());
    }
    let Ok(script_sig) = vtorrent_script::Script::from_bytes(script_sig.to_vec()) else {
        return Ok(());
    };
    *total = total.saturating_add(vtorrent_script::standard::p2sh_sigops(
        &script_pubkey,
        &script_sig,
    ));
    if *total > MAX_BLOCK_SIGOPS {
        return Err(sigop_limit_error());
    }
    Ok(())
}

fn sigop_limit_error() -> NodeError {
    NodeError::InvalidBlock(format!(
        "Block exceeds the sigop limit of {MAX_BLOCK_SIGOPS}"
    ))
}

/// Minimum transaction fee in satoshis per byte.
pub const MIN_FEE_RATE: u64 = 10;

/// Coin unit (1 VTR = 100,000,000 satoshis).
pub const COIN: u64 = 100_000_000;

/// Annual PoS interest rate (5% as per original vTorrent spec).
pub const POS_ANNUAL_RATE: f64 = 0.05;

/// Minimum coin age for staking (6 hours in seconds).
pub const MIN_STAKE_AGE: u64 = 6 * 60 * 60;

/// Maximum coin age for staking (6 days in seconds).
pub const MAX_STAKE_AGE: u64 = 6 * 24 * 60 * 60;

/// Minimum coin age used only by explicitly enabled fast regtest networks.
pub const REGTEST_FAST_MIN_STAKE_AGE: u64 = 60;

/// Fast regtest coins remain eligible for the lifetime of a soak run.
pub const REGTEST_FAST_MAX_STAKE_AGE: u64 = u64::MAX;

/// Minimum stake amount (1 VTR).
pub const MIN_STAKE_AMOUNT: u64 = COIN;

/// Maximum supply (20 million VTR).
pub const MAX_SUPPLY: u64 = 20_000_000 * COIN;

/// Maximum value of any single transaction output (the total supply).
/// Any output above this is rejected as an obvious inflation attempt.
pub const MAX_MONEY: u64 = MAX_SUPPLY;

/// Block time target (60 seconds).
pub const TARGET_BLOCK_TIME: u64 = 60;

/// Base block reward in satoshis. Actual reward scales with stake amount and
/// coin age via [`compute_pos_reward`], but this constant provides a sensible
/// floor for daemon startup sanity checks.
pub const BLOCK_REWARD: u64 = COIN;

/// Difficulty adjustment interval (every 2016 blocks, ~1.4 days).
pub const DIFFICULTY_ADJUSTMENT_INTERVAL: u32 = 2016;

/// Compute the PoS block reward for a given stake amount and coin age.
///
/// Formula: reward = stake_amount * annual_rate * coin_age_days / 365
///
/// Uses u128 intermediate arithmetic to avoid f64 precision loss on large
/// stake amounts (20M VTR = 2×10^15 satoshis exceeds f64's 15-digit
/// significant-figure limit).
pub fn compute_pos_reward(stake_amount: u64, coin_age_seconds: u64) -> u64 {
    compute_pos_reward_with(&ConsensusParams::default(), stake_amount, coin_age_seconds)
}

/// The consensus parameters that governance may change (see
/// `docs/governance-implementation-plan.md` Step 0). `Default` equals the
/// compiled constants, so using the default is a **no-op**.
///
/// `MAX_SUPPLY` is deliberately **not** here — it is immutable by design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConsensusParams {
    /// Annual reward rate in basis points (500 = 5%).
    pub pos_annual_rate_bps: u32,
    /// Coin-age cap for **reward accrual** (seconds). Distinct from the
    /// eligibility `max_stake_age`: regtest-fast raises eligibility to
    /// `u64::MAX` but the reward cap stays `MAX_STAKE_AGE`.
    pub reward_age_cap: u64,
    /// Maximum coin age for **eligibility** (seconds).
    pub max_stake_age: u64,
    /// Minimum coin age to stake (seconds).
    pub min_stake_age: u64,
    /// Minimum stakeable amount (satoshis).
    pub min_stake_amount: u64,
    /// Target block time (seconds).
    pub target_block_time: u64,
    /// Lifetime of outputs created after state-rent activation, in blocks.
    /// Zero means state rent is not active. Governance-only.
    pub state_rent_expiry_blocks: u32,
}

impl Default for ConsensusParams {
    fn default() -> Self {
        Self {
            pos_annual_rate_bps: (POS_ANNUAL_RATE * 10_000.0) as u32, // 500
            reward_age_cap: MAX_STAKE_AGE,
            max_stake_age: MAX_STAKE_AGE,
            min_stake_age: MIN_STAKE_AGE,
            min_stake_amount: MIN_STAKE_AMOUNT,
            target_block_time: TARGET_BLOCK_TIME,
            state_rent_expiry_blocks: 0,
        }
    }
}

/// Compute the PoS reward under explicit [`ConsensusParams`].
///
/// Byte-identical to the constant-based path when `params` is the default
/// (verified by `test_compute_pos_reward_with_default_matches_constants`).
pub fn compute_pos_reward_with(
    params: &ConsensusParams,
    stake_amount: u64,
    coin_age_seconds: u64,
) -> u64 {
    // Cap the coin age so an arbitrarily old UTXO cannot earn an unbounded
    // reward. This matches the staking engine's eligibility cap.
    let coin_age_seconds = coin_age_seconds.min(params.reward_age_cap);
    // reward = stake_amount * rate * coin_age_seconds / (86400 * 365)
    // rate = bps / 10_000. Multiply numerator first, divide last.
    let numerator =
        stake_amount as u128 * coin_age_seconds as u128 * params.pos_annual_rate_bps as u128;
    let denominator = 10_000u128 * 86400 * 365;
    (numerator / denominator) as u64
}

/// Compute the stake modifier for the next block from the previous block's
/// stake modifier and hash.
///
/// The modifier is a rolling SHA256d chain: it makes future stake kernels
/// unpredictable until the previous block is confirmed, so a staker cannot
/// pre-compute winning kernels ahead of time (stake grinding resistance).
pub fn compute_stake_modifier(prev_stake_modifier: u64, prev_block_hash: &[u8; 32]) -> u64 {
    let mut data = Vec::with_capacity(40);
    data.extend_from_slice(&prev_stake_modifier.to_le_bytes());
    data.extend_from_slice(prev_block_hash);
    let first = Sha256::digest(&data);
    let second = Sha256::digest(first);
    let mut out = [0u8; 8];
    out.copy_from_slice(&second[..8]);
    u64::from_le_bytes(out)
}

/// Compute the stake kernel hash for a UTXO at a given timestamp, using the
/// current tip's stake modifier.
///
/// kernel = SHA256d(stake_modifier || txid || vout || timestamp)
pub fn stake_kernel_hash(stake_modifier: u64, utxo: &Utxo, timestamp: u32) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(stake_modifier.to_le_bytes());
    hasher.update(utxo.txid);
    hasher.update(utxo.vout.to_le_bytes());
    hasher.update(timestamp.to_le_bytes());
    let first = hasher.finalize();

    let mut hasher2 = Sha256::new();
    hasher2.update(first);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&hasher2.finalize());
    hash
}

/// Check whether a UTXO satisfies the stake kernel difficulty at a timestamp,
/// given the current tip's stake modifier.
///
/// The kernel hash must be below a target proportional to the stake value:
/// target = min(value / 1000, u32::MAX). This is the same check the staking
/// engine uses when producing blocks, so a block that passes validation here
/// provably met the difficulty requirement.
///
/// **Deprecated (v1).** This linear target saturates at `u32::MAX` for any
/// UTXO worth >= 42,949.67 VTR, so such a UTXO passes unconditionally and its
/// owner can produce every block. Retained only to validate historical blocks
/// below [`STAKE_KERNEL_V2_HEIGHT`]; new blocks use
/// [`check_stake_kernel_v2`].
pub fn check_stake_kernel(stake_modifier: u64, utxo: &Utxo, timestamp: u32) -> bool {
    let kernel_hash = stake_kernel_hash(stake_modifier, utxo, timestamp);
    let kernel_val = u32::from_le_bytes([
        kernel_hash[0],
        kernel_hash[1],
        kernel_hash[2],
        kernel_hash[3],
    ]);
    let target = (utxo.value / 1000).min(u32::MAX as u64) as u32;
    kernel_val <= target
}

/// Whether `utxo` counts toward the staked supply for the v2 kernel rule.
///
/// Only P2PKH, P2PQH and P2CS outputs at or above the minimum stake amount can
/// ever win a kernel: the staking engine only stakes a UTXO whose script is its
/// own staking script or a P2CS delegated output. Counting
/// P2SH/P2MS/P2PK/HTLC/NonStandard outputs would let a holder park coins to
/// dilute every honest staker's hit probability without ever winning a kernel.
pub fn is_stakeable(utxo: &Utxo) -> bool {
    is_stakeable_with(&ConsensusParams::default(), utxo)
}

/// Classify stakeable value under the active consensus parameters.
pub fn is_stakeable_with(params: &ConsensusParams, utxo: &Utxo) -> bool {
    if utxo.value < params.min_stake_amount {
        return false;
    }
    let Ok(script) = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone()) else {
        return false;
    };
    matches!(
        vtorrent_script::classify_script(&script),
        vtorrent_script::ScriptType::P2PKH
            | vtorrent_script::ScriptType::P2PQH
            | vtorrent_script::ScriptType::P2CS { .. }
            | vtorrent_script::ScriptType::P2PQCS { .. }
    )
}

/// Whether a UTXO is inside the staking age window at `timestamp`.
pub fn stake_age_eligible(params: &ConsensusParams, utxo: &Utxo, timestamp: u32) -> bool {
    let age = u64::from(timestamp.saturating_sub(utxo.timestamp));
    age >= params.min_stake_age && age <= params.max_stake_age
}

/// Sum the stakeable value that can actually win a kernel at `timestamp`.
///
/// `chain.total_staked` includes coins that have aged out or whose staking key
/// is lost; using it as the kernel denominator lowers the aggregate block rate.
pub fn eligible_stake_value<'a>(
    utxos: impl Iterator<Item = &'a Utxo>,
    params: &ConsensusParams,
    timestamp: u32,
) -> u64 {
    utxos
        .filter(|utxo| {
            is_stakeable_with(params, utxo) && stake_age_eligible(params, utxo, timestamp)
        })
        .fold(0u64, |total, utxo| total.saturating_add(utxo.value))
}

/// Check whether a UTXO satisfies the v2 stake kernel.
///
/// The per-attempt probability is the staker's share of the total staked
/// supply: `P = value / total_staked`. Because the probabilities of all
/// stakers sum to 1, exactly one block is expected per tick in aggregate, and
/// a staker's block share equals its stake share — no stake size can ever
/// reach probability 1 unless it is the entire staked supply.
///
/// The kernel nonce is the header timestamp, but validation bounds it to
/// `MAX_FUTURE_BLOCK_DRIFT` seconds ahead of wall time. A producer can try only
/// a few slots, not the old 7,200-second window.
///
/// Implemented as an exact integer comparison to avoid floating point:
/// `kernel_val / 2^32 <= value / total_staked`
/// `<=> kernel_val * total_staked <= value * 2^32`
///
/// Replaces the v1 rule, which saturated at `u32::MAX` for any UTXO worth at
/// least 42,949.67 VTR. No activation height is needed: v2 is *easier* than v1
/// whenever `total_staked` is below 42,949.67 VTR, so every block on a small
/// chain (including the soak chain, whose only stakeable coins are the
/// staker's ~504 VTR) still validates on replay, while a large chain gets the
/// proportional-share guarantee from genesis.
pub fn check_stake_kernel_v2(
    stake_modifier: u64,
    utxo: &Utxo,
    timestamp: u32,
    total_staked: u64,
) -> bool {
    if total_staked == 0 {
        return false;
    }
    let kernel_hash = stake_kernel_hash(stake_modifier, utxo, timestamp);
    let kernel_val = u32::from_le_bytes([
        kernel_hash[0],
        kernel_hash[1],
        kernel_hash[2],
        kernel_hash[3],
    ]);
    (kernel_val as u128) * (total_staked as u128) <= (utxo.value as u128) << 32
}

/// Validate a block against the consensus rules.
pub fn validate_block(
    block: &Block,
    prev_height: u32,
    prev_timestamp: u32,
    prev_bits: u32,
    prev_stake_modifier: u64,
    prev_block_hash: [u8; 32],
) -> Result<()> {
    validate_block_inner(
        block,
        prev_height,
        prev_timestamp,
        prev_bits,
        prev_stake_modifier,
        prev_block_hash,
        false,
    )
}

pub(crate) fn validate_block_inner(
    block: &Block,
    prev_height: u32,
    prev_timestamp: u32,
    prev_bits: u32,
    prev_stake_modifier: u64,
    prev_block_hash: [u8; 32],
    allow_pow: bool,
) -> Result<()> {
    // Check block is not empty
    if block.transactions.is_empty() {
        return Err(NodeError::InvalidBlock("Block has no transactions".into()));
    }

    // Check the exact wire size, including the header and bincode framing.
    check_block_size(block)?;

    // Match the legacy client's CheckBlock sigop bound. P2SH redeem-script
    // sigops are added once the UTXO set is available (ConnectBlock).
    check_block_sigops(block, |_, _| None)?;

    // The block height is encoded in the first transaction's lock_time and
    // must be exactly one more than the parent's height.
    if block.height() != prev_height + 1 {
        return Err(NodeError::InvalidBlock(format!(
            "Block height {} does not follow parent height {}",
            block.height(),
            prev_height
        )));
    }

    // Difficulty must never become easier than the parent block's difficulty.
    // (This chain uses a fixed, non-retargeting difficulty; a block that lowers
    // the target would let anyone mine cheap blocks.)
    if block.header.bits != prev_bits {
        return Err(NodeError::InvalidBlock(format!(
            "Block difficulty {} does not match parent difficulty {}",
            block.header.bits, prev_bits
        )));
    }

    // The stake modifier must be derived from the parent block's modifier and
    // hash. This makes the PoS kernel unpredictable ahead of time and prevents
    // stake grinding.
    let expected_modifier = compute_stake_modifier(prev_stake_modifier, &prev_block_hash);
    if block.header.stake_modifier != expected_modifier {
        return Err(NodeError::InvalidBlock(format!(
            "Stake modifier {} does not match expected {}",
            block.header.stake_modifier, expected_modifier
        )));
    }

    // vTorrent-NG is a PoS-only chain. The test-only PoW path exists for
    // deterministic chain-state fixtures and is never enabled by production.
    let first_tx = &block.transactions[0];
    if block.header.is_pos() {
        // Height 1 may be a bootstrap block: a single LegacyClaim that seeds
        // the first stakeable UTXO. Genesis has no stakeable output, so no
        // coinstake can exist yet (T3). The claim itself is validated in the
        // journal (`apply_block_journaled`).
        let is_bootstrap = prev_height == 0
            && first_tx.tx_type == TxType::LegacyClaim
            && block.transactions.len() == 1;
        if first_tx.tx_type != TxType::Coinstake && !is_bootstrap {
            return Err(NodeError::InvalidBlock(
                "PoS block must begin with a coinstake transaction".into(),
            ));
        }
    } else {
        if !allow_pow {
            return Err(NodeError::InvalidBlock(
                "Proof-of-Work blocks are not permitted".into(),
            ));
        }
        if first_tx.tx_type != TxType::Coinbase {
            return Err(NodeError::InvalidBlock(
                "PoW test block must begin with a coinbase transaction".into(),
            ));
        }
    }

    // Exactly one coinbase/coinstake transaction is allowed per block.
    // Any additional coinbase/coinstake transaction would mint value without
    // spending inputs, so it must be rejected.
    for tx in block.transactions.iter().skip(1) {
        if tx.is_coinbase() || tx.is_coinstake() {
            return Err(NodeError::InvalidBlock(
                "Block contains more than one coinbase/coinstake transaction".into(),
            ));
        }
    }

    // Bound producer clock drift tightly: the stake kernel hashes this
    // timestamp, so a large future window would allow grinding.
    // Never let a backwards clock step make an already-accepted parent
    // timestamp look like the future during store replay.
    let now = now_timestamp_u32().max(prev_timestamp);

    if block.header.timestamp > now.saturating_add(MAX_FUTURE_BLOCK_DRIFT) {
        return Err(NodeError::InvalidBlock(format!(
            "Block timestamp {} is too far in the future (now: {})",
            block.header.timestamp, now
        )));
    }

    // Timestamp monotonicity still bounds age and CLTV semantics.
    if block.header.timestamp <= prev_timestamp {
        return Err(NodeError::InvalidBlock(
            "Block timestamp must be greater than previous block".into(),
        ));
    }

    // Production blocks must also leave at least one near-target interval
    // since the parent. Test/regtest fixtures opt out through `allow_pow`.
    if !allow_pow && block.header.timestamp < prev_timestamp.saturating_add(MIN_BLOCK_SPACING) {
        return Err(NodeError::InvalidBlock(format!(
            "Block timestamp {} is less than {} seconds after parent {}",
            block.header.timestamp, MIN_BLOCK_SPACING, prev_timestamp
        )));
    }

    // Anchor production blocks to the published launch time. Genesis is years
    // older, so a parent-only lower bound would let the bootstrap claimer mint
    // years of rewards before the honest chain advances.
    if !timestamp_after_launch_floor(block.header.timestamp, block.height(), allow_pow) {
        return Err(NodeError::InvalidBlock(format!(
            "Block timestamp {} predates the launch floor {}",
            block.header.timestamp,
            LAUNCH_TIME.saturating_sub(MAX_PAST_DRIFT)
        )));
    }

    // Verify merkle root
    let computed_merkle = block.compute_merkle_root();
    if computed_merkle != block.header.merkle_root {
        return Err(NodeError::InvalidBlock("Merkle root mismatch".into()));
    }

    // Validate each transaction
    for tx in &block.transactions {
        validate_transaction(tx)?;
    }

    Ok(())
}

/// Validate a transaction against the consensus rules.
pub fn validate_transaction(tx: &Transaction) -> Result<()> {
    if !(TX_VERSION_MIN..=TX_VERSION_MAX).contains(&tx.version) {
        return Err(NodeError::InvalidTransaction(format!(
            "Unsupported transaction version {} (accepted: {TX_VERSION_MIN}..={TX_VERSION_MAX})",
            tx.version
        )));
    }
    if !tx.auth.is_empty() && tx.version < TX_VERSION_PQ {
        return Err(NodeError::InvalidTransaction(
            "Transaction auth witnesses require version 2".into(),
        ));
    }

    if tx.legacy_sigop_count() > MAX_BLOCK_SIGOPS {
        return Err(NodeError::InvalidTransaction(format!(
            "Transaction exceeds the sigop limit of {MAX_BLOCK_SIGOPS}"
        )));
    }

    if tx.outputs.is_empty() {
        return Err(NodeError::InvalidTransaction(
            "Transaction has no outputs".into(),
        ));
    }

    // Check for zero-value outputs and enforce the per-output money cap
    for (index, output) in tx.outputs.iter().enumerate() {
        let coinstake_marker =
            tx.is_coinstake() && index == 0 && output.value == 0 && output.script_pubkey.is_empty();
        if output.value == 0 && !coinstake_marker {
            return Err(NodeError::InvalidTransaction(
                "Output value cannot be zero".into(),
            ));
        }
        if output.value > MAX_MONEY {
            return Err(NodeError::InvalidTransaction(format!(
                "Output value {} exceeds MAX_MONEY {}",
                output.value, MAX_MONEY
            )));
        }
        if output.script_pubkey.len() > vtorrent_script::script::MAX_SCRIPT_SIZE {
            return Err(NodeError::InvalidTransaction(format!(
                "Output script is {} bytes, exceeds the {} byte script limit",
                output.script_pubkey.len(),
                vtorrent_script::script::MAX_SCRIPT_SIZE
            )));
        }
    }

    if tx.is_legacy_claim() {
        if tx.claim_address.is_none() {
            return Err(NodeError::InvalidClaim("Missing claim address".into()));
        }
        if tx.claim_signature.is_none() {
            return Err(NodeError::InvalidClaim("Missing claim signature".into()));
        }
        if !tx.inputs.is_empty() {
            return Err(NodeError::InvalidClaim(
                "Legacy claim must not have transaction inputs".into(),
            ));
        }
        return Ok(());
    }

    if tx.is_coinstake() {
        // A coinstake must have exactly one input. The reward and `minted`
        // accounting only consider `inputs[0]`, so a multi-input coinstake
        // would let the producer and validator disagree on the reward (T17).
        // The producer only ever emits single-input coinstakes.
        if tx.inputs.len() != 1 {
            return Err(NodeError::InvalidTransaction(format!(
                "Coinstake must have exactly one input, got {}",
                tx.inputs.len()
            )));
        }
        return Ok(());
    }

    if tx.is_coinbase() {
        return Ok(());
    }

    if tx.inputs.is_empty() {
        return Err(NodeError::InvalidTransaction(
            "Transaction has no inputs".into(),
        ));
    }

    // Reject duplicate outpoints. A tx spending the same input twice would
    // otherwise have its input value counted twice by the fee computation
    // (fabricating a high fee) and pass script verification twice, yet can
    // never confirm — the second lookup fails on apply.
    let mut seen_inputs = std::collections::HashSet::with_capacity(tx.inputs.len());
    for input in &tx.inputs {
        if !seen_inputs.insert((input.prev_txid, input.prev_vout)) {
            return Err(NodeError::InvalidTransaction(format!(
                "Duplicate input {}:{}",
                hex::encode(input.prev_txid),
                input.prev_vout
            )));
        }
    }

    Ok(())
}

/// Validate a legacy claim transaction against the snapshot.
///
/// Verifies that:
/// 1. The legacy address exists in the snapshot.
/// 2. The signature proves ownership of the legacy private key.
/// 3. The claimed amount matches the snapshot balance.
pub fn validate_legacy_claim(tx: &Transaction, snapshot_balance: u64) -> Result<()> {
    if !tx.is_legacy_claim() {
        return Err(NodeError::InvalidClaim("Not a claim transaction".into()));
    }

    let claim_addr = tx
        .claim_address
        .as_ref()
        .ok_or_else(|| NodeError::InvalidClaim("Missing claim address".into()))?;

    if snapshot_balance == 0 {
        return Err(NodeError::InvalidClaim(format!(
            "Address {} has no balance in snapshot",
            claim_addr
        )));
    }

    // Verify the claimed amount matches the snapshot exactly.
    //
    // A claim for less than the snapshot balance would permanently strand the
    // remainder: the address is marked claimed, so the difference can never be
    // claimed again. Requiring equality makes the whole balance claimable in
    // one transaction and rejects accidental partial claims.
    let claimed_amount = tx.total_output();
    if claimed_amount != snapshot_balance {
        return Err(NodeError::InvalidClaim(format!(
            "Claimed {} but snapshot shows {} (a claim must match the snapshot balance exactly)",
            claimed_amount, snapshot_balance
        )));
    }

    // ── ECDSA signature verification ─────────────────────────────────────────
    //
    // The claim signature is a compact (recoverable) ECDSA proof that the
    // signer controls the private key whose Hash160 matches claim_address:
    //   sig = sign_recoverable(privkey, sha256d("vTorrent Signed Message\n" + claim_address))
    //
    // Signing the claim address (rather than the txid) avoids a circular
    // dependency: the txid includes the signature field, so a signature over
    // the txid could never be constructed.
    let sig_bytes = tx
        .claim_signature
        .as_ref()
        .ok_or_else(|| NodeError::InvalidClaim("Missing claim signature".into()))?;

    // v2: the signature covers the claim's outputs as well as the address.
    // The v1 address-only scheme let anyone copy a valid signature out of the
    // mempool, redirect the outputs to themselves, and permanently lock out
    // the real owner.
    let msg_hash = claim_message_hash_v2(claim_addr, &tx.outputs);
    verify_claim_signature(msg_hash, claim_addr, sig_bytes)
        .map_err(|e| NodeError::InvalidClaim(format!("Signature verification failed: {}", e)))?;

    Ok(())
}

/// Verify a Bitcoin-style signed-message proof for a legacy claim.
///
/// Protocol:
/// 1. Recover the public key from the compact (65-byte) ECDSA signature over
///    the caller-supplied message hash.
/// 2. Derive the P2PKH address from the recovered public key.
/// 3. Compare the derived address to the claimed legacy address.
///
/// The signature must be in compact (65-byte) format:
///   byte[0]  = recovery flag (27–34)
///   byte[1..33] = r
///   byte[33..65] = s
pub fn verify_claim_signature(
    message_hash: [u8; 32],
    claim_address: &str,
    sig_bytes: &[u8],
) -> std::result::Result<(), NodeError> {
    if sig_bytes.len() != 65 {
        return Err(NodeError::InvalidClaim(format!(
            "Expected 65-byte compact signature, got {}",
            sig_bytes.len()
        )));
    }

    // ── Step 1: Build the signed message hash ────────────────────────────────
    let msg = Message::from_digest(message_hash);

    // ── Step 2: Parse the compact signature and recover the public key ────────
    let recovery_id_byte = sig_bytes[0];
    // Bitcoin compact format: recovery_id = (flag - 27) & 3
    // Compressed flag: (flag - 27) >= 4
    let rec_id_raw = (recovery_id_byte.wrapping_sub(27)) & 3;
    let compressed = (recovery_id_byte.wrapping_sub(27)) >= 4;

    let rec_id = secp256k1::ecdsa::RecoveryId::from_i32(rec_id_raw as i32)
        .map_err(|e| NodeError::InvalidClaim(format!("Invalid recovery id: {}", e)))?;

    let rec_sig = secp256k1::ecdsa::RecoverableSignature::from_compact(&sig_bytes[1..65], rec_id)
        .map_err(|e| {
        NodeError::InvalidClaim(format!("Invalid recoverable signature: {}", e))
    })?;

    let secp = Secp256k1::verification_only();
    let recovered_pubkey = secp
        .recover_ecdsa(&msg, &rec_sig)
        .map_err(|e| NodeError::InvalidClaim(format!("Key recovery failed: {}", e)))?;

    // ── Step 3: Derive the address from the recovered public key ─────────────
    let derived_address = pubkey_to_vtorrent_address(&recovered_pubkey, compressed);

    // ── Step 4: Compare to the claimed address ───────────────────────────────
    if derived_address != claim_address {
        return Err(NodeError::InvalidClaim(format!(
            "Address mismatch: signature recovers {} but claim is for {}",
            derived_address, claim_address
        )));
    }

    Ok(())
}

/// Compute the message hash a legacy claim signature must be created over.
///
/// The signed message is the claim address itself (not the txid, which would
/// be circular since the txid embeds the signature). Both the claim RPC
/// (`submit_claim`) and chain validation use this helper so they stay in sync.
///
/// DEPRECATED for validation: this v1 scheme does not commit to the claim's
/// outputs, so a valid signature can be replayed with a different recipient.
/// Use [`claim_message_hash_v2`] for new claims.
///
/// **Compatibility note (T16):** validation accepts only the v2 scheme, so a
/// v1-signed claim can no longer be verified. This is replay-safe — the live
/// and persisted chains contain no legacy claims — but any v1 signature
/// produced by an old client is unusable. Retained only for external callers;
/// no in-repo code calls it.
#[deprecated(note = "v1 claim scheme is unverifiable; use claim_message_hash_v2")]
pub fn claim_message_hash(claim_address: &str) -> [u8; 32] {
    bitcoin_signed_message_hash("vTorrent Signed Message", claim_address)
}

/// Compute the v2 claim message hash, binding the signature to the outputs.
///
/// The signed message commits to the claim address **and** every output
/// (value + scriptPubKey), so a signature observed in the mempool cannot be
/// replayed with a redirected recipient. Domain-separated from v1 by the
/// magic prefix so a v1 signature can never satisfy a v2 check.
pub fn claim_message_hash_v2(claim_address: &str, outputs: &[crate::block::TxOutput]) -> [u8; 32] {
    let mut message = String::with_capacity(claim_address.len() + 32 + outputs.len() * 64);
    message.push_str(claim_address);
    for output in outputs {
        message.push('|');
        message.push_str(&output.value.to_string());
        message.push(':');
        message.push_str(&hex::encode(&output.script_pubkey));
    }
    bitcoin_signed_message_hash("vTorrent Signed Message v2", &message)
}

/// Compute the Bitcoin-style signed message hash.
///
/// Format: SHA256d(magic_prefix + varint(len(message)) + message)
fn bitcoin_signed_message_hash(magic: &str, message: &str) -> [u8; 32] {
    let magic_bytes = format!("{}\n", magic);
    let msg_bytes = message.as_bytes();

    // Encode message length as a Bitcoin varint
    let mut varint = Vec::new();
    let msg_len = msg_bytes.len() as u64;
    if msg_len < 0xfd {
        varint.push(msg_len as u8);
    } else if msg_len <= 0xffff {
        varint.push(0xfd);
        varint.extend_from_slice(&(msg_len as u16).to_le_bytes());
    } else {
        varint.push(0xfe);
        varint.extend_from_slice(&(msg_len as u32).to_le_bytes());
    }

    let mut preimage = Vec::new();
    // Magic prefix length as a single byte (matches Bitcoin signed message format).
    // Safe as long as the magic string is < 256 bytes (current: ~26 bytes).
    let magic_len = u8::try_from(magic_bytes.len()).expect("magic prefix exceeds 255 bytes");
    preimage.push(magic_len);
    preimage.extend_from_slice(magic_bytes.as_bytes());
    preimage.extend_from_slice(&varint);
    preimage.extend_from_slice(msg_bytes);

    // SHA256d
    let first = Sha256::digest(&preimage);
    let second = Sha256::digest(first);
    let mut out = [0u8; 32];
    out.copy_from_slice(&second);
    out
}

/// Derive a vTorrent P2PKH address string from a secp256k1 public key.
///
/// Uses version byte 70 (0x46) which produces addresses starting with 'V'.
fn pubkey_to_vtorrent_address(pubkey: &PublicKey, compressed: bool) -> String {
    let pubkey_bytes = if compressed {
        pubkey.serialize().to_vec()
    } else {
        pubkey.serialize_uncompressed().to_vec()
    };
    let hash160 = vtorrent_core::crypto::hash160(&pubkey_bytes);
    // Version byte 70 = vTorrent mainnet P2PKH
    vtorrent_core::address::Address::from_hash160(&hash160, 70)
        .map(|a| a.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::{BlockHeader, TxOutput};
    use secp256k1::SecretKey;

    fn stake_utxo(value: u64) -> Utxo {
        // A valid 25-byte P2PKH script: OP_DUP OP_HASH160 <20> OP_EQUALVERIFY
        // OP_CHECKSIG. `is_stakeable` accepts only this class (T4).
        let mut script_pubkey = vec![0x76, 0xa9, 0x14];
        script_pubkey.extend_from_slice(&[0x00u8; 20]);
        script_pubkey.extend_from_slice(&[0x88, 0xac]);
        Utxo {
            txid: [3u8; 32],
            vout: 0,
            value,
            script_pubkey,
            height: 1,
            timestamp: 1_700_000_000,
        }
    }

    /// Count how many of `samples` timestamps satisfy a kernel rule.
    fn hit_rate(value: u64, total_staked: u64, samples: u32) -> f64 {
        let utxo = stake_utxo(value);
        let hits = (0..samples)
            .filter(|i| check_stake_kernel_v2(0xdead_beef, &utxo, 1_700_000_000 + i, total_staked))
            .count();
        hits as f64 / samples as f64
    }

    fn test_block(tx: Transaction) -> Block {
        Block {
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
            transactions: vec![tx],
        }
    }

    fn outputs(count: usize, script_pubkey: Vec<u8>) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: Vec::new(),
            outputs: (0..count)
                .map(|_| TxOutput {
                    value: 1,
                    script_pubkey: script_pubkey.clone(),
                })
                .collect(),
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }
    }

    fn sized_block(target: usize) -> Block {
        let mut tx = outputs(1, Vec::new());
        let overhead = bincode::serialized_size(&test_block(tx.clone())).unwrap() as usize;
        tx.outputs[0].script_pubkey = vec![0x51; target - overhead];
        test_block(tx)
    }

    #[test]
    fn transaction_sigop_count_matches_legacy_rules() {
        let p2pkh = vtorrent_script::standard::build_p2pkh(&[0x11; 20]).unwrap();
        assert_eq!(
            outputs(3, p2pkh.as_bytes().to_vec()).legacy_sigop_count(),
            3
        );
        // Oversized output scripts cannot execute, but the legacy counter still
        // charges them so they cannot bypass the block limit.
        assert_eq!(outputs(1, vec![0xac; 20_001]).legacy_sigop_count(), 20_001);
    }

    #[test]
    fn pq_checksig_costs_two_sigops() {
        let p2pqh = vtorrent_script::standard::build_p2pqh(&[0x33; 20]).unwrap();
        assert_eq!(
            outputs(1, p2pqh.as_bytes().to_vec()).legacy_sigop_count(),
            2
        );
    }

    #[test]
    fn block_limits_scale_with_the_pq_block_size() {
        assert_eq!(MAX_BLOCK_SIZE, 2_000_000);
        assert_eq!(MAX_BLOCK_SIGOPS, 40_000);
    }

    #[test]
    fn block_size_boundary_is_exact() {
        let at = sized_block(MAX_BLOCK_SIZE);
        assert_eq!(check_block_size(&at).unwrap(), MAX_BLOCK_SIZE);
        let over = sized_block(MAX_BLOCK_SIZE + 1);
        assert!(check_block_size(&over).is_err());
    }

    #[test]
    fn genesis_is_exempt_from_the_block_size_limit() {
        let genesis = crate::genesis::create_genesis_block();
        assert!(bincode::serialized_size(&genesis).unwrap() as usize > MAX_BLOCK_SIZE);
        assert!(crate::chain::Chain::new_regtest().is_ok());
    }

    #[test]
    fn exactly_two_megabytes_does_not_fail_the_size_stage() {
        let block = sized_block(MAX_BLOCK_SIZE);
        let error = validate_block_inner(&block, 0, 0, 0, 0, [0u8; 32], true).unwrap_err();
        assert!(
            !error.to_string().contains("exceeds maximum"),
            "the exact limit must not fail the size check: {error}"
        );
    }

    #[test]
    fn add_block_rejects_a_block_one_byte_over_the_limit() {
        // Both the main-chain and fork paths call `validate_block_inner`, so
        // this covers the reorg entry point as well.
        let mut chain = crate::chain::Chain::new_regtest().unwrap();
        let mut block = sized_block(MAX_BLOCK_SIZE + 1);
        block.header.prev_block_hash = chain.best_hash().unwrap();
        let error = chain.add_block(block).unwrap_err();
        assert!(error.to_string().contains("exceeds maximum"), "{error}");
    }

    #[test]
    fn max_block_fits_the_p2p_payload_cap() {
        let block = sized_block(MAX_BLOCK_SIZE);
        assert!(
            bincode::serialized_size(&block).unwrap()
                < vtorrent_p2p::message::MAX_PAYLOAD_SIZE as u64
        );
    }

    #[test]
    fn rejects_an_output_script_over_the_script_limit() {
        let too_long = outputs(1, vec![0x51; vtorrent_script::script::MAX_SCRIPT_SIZE + 1]);
        assert!(validate_transaction(&too_long).is_err());
        let at = outputs(1, vec![0x51; vtorrent_script::script::MAX_SCRIPT_SIZE]);
        validate_transaction(&at).expect("a script at the limit must be accepted");
    }

    #[test]
    fn eligible_stake_excludes_young_and_aged_out_coins() {
        let params = ConsensusParams::default();
        let now = 1_700_000_000u32;
        let mut utxo = stake_utxo(1_000 * COIN);

        utxo.timestamp = now;
        assert_eq!(
            eligible_stake_value(std::iter::once(&utxo), &params, now),
            0
        );

        utxo.timestamp = now - params.min_stake_age as u32;
        assert_eq!(
            eligible_stake_value(std::iter::once(&utxo), &params, now),
            1_000 * COIN
        );

        utxo.timestamp = now - params.max_stake_age as u32 - 1;
        assert_eq!(
            eligible_stake_value(std::iter::once(&utxo), &params, now),
            0
        );
    }

    #[test]
    fn block_sigop_limit_accepts_the_boundary_and_rejects_one_over() {
        assert_eq!(MAX_BLOCK_SIGOPS, MAX_BLOCK_SIZE / 50);
        let p2pkh = vtorrent_script::standard::build_p2pkh(&[0x11; 20]).unwrap();
        let at_limit = test_block(outputs(MAX_BLOCK_SIGOPS, p2pkh.as_bytes().to_vec()));
        check_block_sigops(&at_limit, |_, _| None).expect("the limit itself must be accepted");

        // Each redeem script can hold thousands of CHECKSIGs; five P2SH
        // inputs are enough to cross the block limit. The push uses PUSHDATA2
        // and stays within the 10 KB script cap.
        let redeem = vtorrent_script::Script::from_bytes(vec![0xac; 9_990]).unwrap();
        let mut script_sig_bytes = vec![0x4d];
        script_sig_bytes.extend_from_slice(&(redeem.len() as u16).to_le_bytes());
        script_sig_bytes.extend_from_slice(redeem.as_bytes());
        let script_sig = vtorrent_script::Script::from_bytes(script_sig_bytes).unwrap();
        let p2sh = vtorrent_script::standard::build_p2sh(&[0x22; 20]).unwrap();
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: (0..5)
                .map(|index| crate::block::TxInput {
                    prev_txid: [index as u8; 32],
                    prev_vout: 0,
                    script_sig: script_sig.as_bytes().to_vec(),
                    sequence: u32::MAX,
                })
                .collect(),
            outputs: vec![TxOutput {
                value: 1,
                script_pubkey: p2pkh.as_bytes().to_vec(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let over = test_block(tx);
        let error = check_block_sigops(&over, |_, _| Some(p2sh.as_bytes().to_vec())).unwrap_err();
        assert!(error.to_string().contains("sigop"), "{error}");
    }

    #[test]
    fn test_v2_whale_cannot_exceed_its_stake_share() {
        // A whale holding 90% of the staked supply must hit ~90% of kernels,
        // not 100%. Under the v1 rule this UTXO (>= 42,949.67 VTR) would pass
        // unconditionally.
        let total = 1_000_000 * COIN;
        let whale = total * 9 / 10;
        let rate = hit_rate(whale, total, 20_000);
        assert!(
            (rate - 0.90).abs() < 0.03,
            "whale hit rate {rate:.3} should be ~0.90, not 1.0"
        );
        assert!(rate < 0.95, "whale must not dominate: {rate:.3}");
    }

    #[test]
    fn test_v2_sole_staker_still_wins_every_tick() {
        // The only staker owns the whole staked supply, so P = 1 and blocks
        // keep coming at the tick rate (the soak chain's situation).
        let total = 500 * COIN;
        let rate = hit_rate(total, total, 1_000);
        assert_eq!(rate, 1.0, "sole staker must win every tick");
    }

    #[test]
    fn test_v2_small_stake_is_proportional() {
        // A 1% staker hits ~1% of kernels.
        let total = 1_000_000 * COIN;
        let rate = hit_rate(total / 100, total, 100_000);
        assert!(
            (rate - 0.01).abs() < 0.005,
            "1% staker hit rate {rate:.4} should be ~0.01"
        );
    }

    #[test]
    fn test_v2_is_easier_than_v1_below_saturation() {
        // For total_staked < 42,949.67 VTR the v2 rule is strictly easier, so
        // every historical v1 block still validates on replay.
        let total = 500 * COIN;
        let utxo = stake_utxo(total);
        for ts in 1_700_000_000..1_700_000_500 {
            if check_stake_kernel(0xdead_beef, &utxo, ts) {
                assert!(
                    check_stake_kernel_v2(0xdead_beef, &utxo, ts, total),
                    "v2 must accept every v1 hit when total_staked is small"
                );
            }
        }
    }

    #[test]
    fn test_v2_zero_total_staked_rejects() {
        // Defensive: an empty staked supply must not divide by zero or accept.
        assert!(!check_stake_kernel_v2(
            0xdead_beef,
            &stake_utxo(COIN),
            1_700_000_000,
            0
        ));
    }

    #[test]
    fn test_is_stakeable_excludes_op_return_and_dust() {
        // OP_RETURN (genesis distribution) must not dilute the denominator.
        let mut op_return = stake_utxo(1_000_000 * COIN);
        op_return.script_pubkey = vec![0x6a, 0x03, b'V', b'T', b'R'];
        assert!(!is_stakeable(&op_return));
        // Below the minimum stake amount.
        assert!(!is_stakeable(&stake_utxo(MIN_STAKE_AMOUNT - 1)));
        // A normal P2PKH at or above the minimum counts.
        assert!(is_stakeable(&stake_utxo(MIN_STAKE_AMOUNT)));
    }

    #[test]
    fn test_is_stakeable_accepts_p2pkh_p2cs_and_p2pqh() {
        // The staking engine stakes a UTXO whose script is P2PKH/P2PQH (its
        // own key) or P2CS (cold staking); any other class would dilute the
        // denominator without ever winning a kernel (T4).
        fn with_script(script: Vec<u8>) -> Utxo {
            let mut u = stake_utxo(MIN_STAKE_AMOUNT);
            u.script_pubkey = script;
            u
        }

        // P2PKH: OP_DUP OP_HASH160 <20> OP_EQUALVERIFY OP_CHECKSIG
        let mut p2pkh = vec![0x76, 0xa9, 0x14];
        p2pkh.extend_from_slice(&[0x11u8; 20]);
        p2pkh.extend_from_slice(&[0x88, 0xac]);
        assert!(is_stakeable(&with_script(p2pkh)));

        // P2SH: OP_HASH160 <20> OP_EQUAL
        let mut p2sh = vec![0xa9, 0x14];
        p2sh.extend_from_slice(&[0x22u8; 20]);
        p2sh.push(0x87);
        assert!(!is_stakeable(&with_script(p2sh)));

        // P2PK: <33-byte pubkey> OP_CHECKSIG
        let mut p2pk = vec![33];
        p2pk.extend_from_slice(&[0x33u8; 33]);
        p2pk.push(0xac);
        assert!(!is_stakeable(&with_script(p2pk)));

        // OP_RETURN
        assert!(!is_stakeable(&with_script(vec![0x6a, 0x01, 0x00])));

        // NonStandard
        assert!(!is_stakeable(&with_script(vec![0x51, 0x52])));

        // P2CS (cold staking) is stakeable.
        let p2cs =
            vtorrent_script::standard::build_p2cs(&[0x11u8; 20], &[0x22u8; 20], 1_700_000_000)
                .unwrap();
        assert!(is_stakeable(&with_script(p2cs.as_bytes().to_vec())));

        // P2PQH (native ML-DSA staking) is stakeable.
        let p2pqh = vtorrent_script::standard::build_p2pqh(&[0x33u8; 20]).unwrap();
        assert!(is_stakeable(&with_script(p2pqh.as_bytes().to_vec())));

        // A PQ HTLC is value-bearing but never stakeable.
        let pq_htlc = vtorrent_script::standard::build_pq_htlc(
            &[0x44u8; 32],
            &[0x55u8; 20],
            &[0x66u8; 20],
            1_700_000_000,
        )
        .unwrap();
        assert!(!is_stakeable(&with_script(pq_htlc.as_bytes().to_vec())));
    }

    #[test]
    fn timestamp_launch_floor_rejects_pre_launch_blocks() {
        assert!(timestamp_after_launch_floor(LAUNCH_TIME, 1, false));
        assert!(!timestamp_after_launch_floor(LAUNCH_TIME - 1, 1, false));
        assert!(timestamp_after_launch_floor(LAUNCH_TIME, 2, false));
        assert!(timestamp_after_launch_floor(
            LAUNCH_TIME - MAX_PAST_DRIFT,
            2,
            false
        ));
        assert!(!timestamp_after_launch_floor(
            LAUNCH_TIME - MAX_PAST_DRIFT - 1,
            2,
            false
        ));
        assert!(!timestamp_after_launch_floor(1_600_000_000, 2, false));
        assert!(timestamp_after_launch_floor(1_700_000_000, 2, true));
    }

    #[test]
    fn test_pos_reward_calculation() {
        // 1000 VTR staked for 30 days at 5% annual rate, capped at MAX_STAKE_AGE
        // (6 days). Expected: 1000 * 0.05 * 6/365 = ~0.82 VTR.
        let stake = 1000 * COIN;
        let age = 30 * 86400; // 30 days in seconds
        let reward = compute_pos_reward(stake, age);

        // The reward must be capped at the 6-day maximum, not the uncapped
        // 30-day value (~4.1 VTR).
        assert!(reward >= COIN / 2, "Reward {} too low", reward);
        assert!(reward <= COIN + COIN / 2, "Reward {} too high", reward);
    }

    #[test]
    fn test_pos_reward_capped_at_max_age() {
        let stake = 1000 * COIN;
        // 6 days and 60 days must yield the same reward (both capped).
        let at_cap = compute_pos_reward(stake, MAX_STAKE_AGE);
        let beyond_cap = compute_pos_reward(stake, 60 * 86400);
        assert_eq!(at_cap, beyond_cap, "reward must be capped at MAX_STAKE_AGE");
    }

    #[test]
    fn test_validate_empty_transaction() {
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![],
            outputs: vec![],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let result = validate_transaction(&tx);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_coinbase_no_outputs_fails() {
        let tx = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let result = validate_transaction(&tx);
        assert!(result.is_err());
    }

    #[test]
    fn test_coinstake_must_have_exactly_one_input() {
        use crate::block::TxInput;
        let input = || TxInput {
            prev_txid: [1u8; 32],
            prev_vout: 0,
            script_sig: vec![0x51],
            sequence: u32::MAX,
        };
        let outputs = vec![
            TxOutput {
                value: 0,
                script_pubkey: Vec::new(),
            },
            TxOutput {
                value: COIN,
                script_pubkey: p2pkh_script(),
            },
        ];
        // One input is valid.
        let ok = Transaction {
            version: 1,
            tx_type: TxType::Coinstake,
            inputs: vec![input()],
            outputs: outputs.clone(),
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert!(validate_transaction(&ok).is_ok());
        // Zero or multiple inputs are rejected (T17).
        let none = Transaction {
            inputs: vec![],
            ..ok.clone()
        };
        assert!(validate_transaction(&none).is_err());
        let two = Transaction {
            inputs: vec![input(), input()],
            ..ok
        };
        assert!(validate_transaction(&two).is_err());
    }

    #[test]
    fn test_transaction_version_gate() {
        use crate::block::{AuthWitness, TxInput};
        let base = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![TxInput {
                prev_txid: [1u8; 32],
                prev_vout: 0,
                script_sig: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: p2pkh_script(),
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert!(validate_transaction(&base).is_ok());
        assert!(validate_transaction(&Transaction {
            version: 2,
            ..base.clone()
        })
        .is_ok());

        for version in [0, 3] {
            assert!(validate_transaction(&Transaction {
                version,
                ..base.clone()
            })
            .is_err());
        }

        let witness = AuthWitness {
            public_key: vec![0xAA; 8],
            signature: vec![0xBB; 16],
        };
        let old_with_auth = Transaction {
            auth: vec![witness.clone()],
            ..base.clone()
        };
        assert!(validate_transaction(&old_with_auth).is_err());
        let pq = Transaction {
            version: 2,
            auth: vec![witness],
            ..base
        };
        assert!(validate_transaction(&pq).is_ok());
    }

    #[test]
    fn test_validate_legacy_claim_requires_identity_and_signature() {
        let tx = Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert!(validate_transaction(&tx).is_err());
    }

    #[test]
    fn test_production_validation_rejects_pow_blocks() {
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = make_test_block(coinbase, 0x1e0fffff, 42);
        assert!(validate_block(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32]).is_err());
    }

    fn p2pkh_script() -> Vec<u8> {
        let mut s = vec![0x76, 0xa9, 0x14];
        s.extend_from_slice(&[0x11u8; 20]);
        s.extend_from_slice(&[0x88, 0xac]);
        s
    }

    fn claim_tx(height: u32, value: u64) -> Transaction {
        Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: vec![TxOutput {
                value,
                script_pubkey: p2pkh_script(),
            }],
            lock_time: height,
            claim_address: Some("VTest".into()),
            claim_signature: Some(vec![0u8; 65]),
            auth: Vec::new(),
        }
    }

    #[test]
    fn test_height1_bootstrap_claim_block_is_valid() {
        // A PoS block at height 1 whose only tx is a LegacyClaim is a bootstrap
        // block: genesis has no stakeable UTXO, so no coinstake can exist (T3).
        let mut block = make_test_block(claim_tx(1, MIN_STAKE_AMOUNT), 0x1e0fffff, 0);
        block.header.prev_block_hash = [9u8; 32];
        block.header.timestamp = LAUNCH_TIME;
        block.header.stake_modifier = compute_stake_modifier(0, &[9u8; 32]);
        block.header.merkle_root = block.compute_merkle_root();

        let res = validate_block_inner(
            &block,
            0,
            LAUNCH_TIME - 120,
            0x1e0fffff,
            0,
            [9u8; 32],
            false,
        );
        assert!(
            res.is_ok(),
            "bootstrap claim block must validate: {:?}",
            res
        );
    }

    #[test]
    fn test_production_rejects_sub_interval_block_spacing() {
        let mut block = make_test_block(claim_tx(1, MIN_STAKE_AMOUNT), 0x1e0fffff, 0);
        block.header.prev_block_hash = [9u8; 32];
        block.header.stake_modifier = compute_stake_modifier(0, &[9u8; 32]);
        block.header.timestamp = LAUNCH_TIME + MIN_BLOCK_SPACING - 1;
        block.header.merkle_root = block.compute_merkle_root();
        assert!(
            validate_block_inner(&block, 0, LAUNCH_TIME, 0x1e0fffff, 0, [9u8; 32], false).is_err()
        );

        block.header.timestamp = LAUNCH_TIME + MIN_BLOCK_SPACING;
        block.header.merkle_root = block.compute_merkle_root();
        assert!(
            validate_block_inner(&block, 0, LAUNCH_TIME, 0x1e0fffff, 0, [9u8; 32], false).is_ok()
        );
    }

    #[test]
    fn test_height1_bootstrap_requires_single_transaction() {
        // A bootstrap block carries only the claim; extra txs would let a
        // non-claim tx ride along at height 1.
        let mut block = make_test_block(claim_tx(1, MIN_STAKE_AMOUNT), 0x1e0fffff, 0);
        block.transactions.push(claim_tx(1, MIN_STAKE_AMOUNT));
        block.header.prev_block_hash = [9u8; 32];
        block.header.timestamp = 1_700_000_000 + MIN_BLOCK_SPACING;
        block.header.stake_modifier = compute_stake_modifier(0, &[9u8; 32]);
        block.header.merkle_root = block.compute_merkle_root();

        let res = validate_block_inner(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [9u8; 32], false);
        assert!(res.is_err(), "bootstrap block must have exactly one tx");
    }

    #[test]
    fn test_height2_claim_block_is_rejected() {
        // The bootstrap rule is height-1 only.
        let mut block = make_test_block(claim_tx(2, MIN_STAKE_AMOUNT), 0x1e0fffff, 0);
        block.header.prev_block_hash = [9u8; 32];
        block.header.timestamp = 1_700_000_000 + MIN_BLOCK_SPACING;
        block.header.stake_modifier = compute_stake_modifier(0, &[9u8; 32]);
        block.header.merkle_root = block.compute_merkle_root();

        let res = validate_block_inner(&block, 1, 1_700_000_000, 0x1e0fffff, 0, [9u8; 32], false);
        assert!(res.is_err(), "claim block at height 2 must be rejected");
    }

    #[test]
    fn test_height1_coinstake_still_requires_stakeable_utxo() {
        // A height-1 coinstake block is not a bootstrap block and must still
        // begin with a coinstake (it will fail later for lack of a stake UTXO).
        let coinstake = Transaction {
            version: 1,
            tx_type: TxType::Coinstake,
            inputs: vec![crate::block::TxInput {
                prev_txid: [1u8; 32],
                prev_vout: 0,
                script_sig: vec![0x51],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: p2pkh_script(),
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let mut block = make_test_block(coinstake, 0x1e0fffff, 0);
        block.header.prev_block_hash = [9u8; 32];
        block.header.timestamp = LAUNCH_TIME;
        block.header.stake_modifier = compute_stake_modifier(0, &[9u8; 32]);
        block.header.merkle_root = block.compute_merkle_root();

        // Block-level validation accepts the coinstake shape; the journal
        // rejects it for having no stake input. Here we only assert the
        // bootstrap rule did not accidentally accept a non-claim first tx.
        let res = validate_block_inner(
            &block,
            0,
            LAUNCH_TIME - 120,
            0x1e0fffff,
            0,
            [9u8; 32],
            false,
        );
        assert!(res.is_ok(), "coinstake shape is block-valid: {:?}", res);
    }

    #[test]
    fn test_claim_signature_round_trip() {
        let secp = Secp256k1::new();
        let secret_key = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let pubkey = PublicKey::from_secret_key(&secp, &secret_key);
        let claim_address = pubkey_to_vtorrent_address(&pubkey, true);
        let outputs = vec![TxOutput {
            value: 100 * COIN,
            script_pubkey: vec![0x76, 0xa9, 0x14],
        }];

        let msg = Message::from_digest(claim_message_hash_v2(&claim_address, &outputs));
        let rec_sig = secp.sign_ecdsa_recoverable(&msg, &secret_key);
        let (rec_id, sig64) = rec_sig.serialize_compact();
        let mut sig_bytes = vec![27 + rec_id.to_i32() as u8 + 4];
        sig_bytes.extend_from_slice(&sig64);

        let hash = claim_message_hash_v2(&claim_address, &outputs);
        assert!(verify_claim_signature(hash, &claim_address, &sig_bytes).is_ok());
        assert!(verify_claim_signature(hash, "invalid_address", &sig_bytes).is_err());
        assert!(verify_claim_signature(hash, &claim_address, &sig_bytes[..5]).is_err());
    }

    #[test]
    fn test_claim_signature_is_bound_to_outputs() {
        // A signature over one output set must not validate a different one:
        // this is the front-running theft vector the v2 scheme closes.
        let secp = Secp256k1::new();
        let secret_key = SecretKey::from_slice(&[11u8; 32]).unwrap();
        let pubkey = PublicKey::from_secret_key(&secp, &secret_key);
        let claim_address = pubkey_to_vtorrent_address(&pubkey, true);

        let honest = vec![TxOutput {
            value: 500 * COIN,
            script_pubkey: vec![0x76, 0xa9, 0x14, 0xaa],
        }];
        let msg = Message::from_digest(claim_message_hash_v2(&claim_address, &honest));
        let rec_sig = secp.sign_ecdsa_recoverable(&msg, &secret_key);
        let (rec_id, sig64) = rec_sig.serialize_compact();
        let mut sig_bytes = vec![27 + rec_id.to_i32() as u8 + 4];
        sig_bytes.extend_from_slice(&sig64);

        // Attacker redirects the output to themselves.
        let stolen = vec![TxOutput {
            value: 500 * COIN,
            script_pubkey: vec![0x76, 0xa9, 0x14, 0xbb],
        }];
        let attacker_tx = Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs: stolen,
            lock_time: 0,
            claim_address: Some(claim_address.clone()),
            claim_signature: Some(sig_bytes.clone()),
            auth: Vec::new(),
        };
        assert!(
            validate_legacy_claim(&attacker_tx, 1000 * COIN).is_err(),
            "a signature over different outputs must not validate"
        );

        // The honest transaction still validates.
        let honest_tx = Transaction {
            outputs: honest,
            ..attacker_tx
        };
        assert!(validate_legacy_claim(&honest_tx, 500 * COIN).is_ok());
    }

    #[test]
    fn test_validate_legacy_claim_snapshot_bound() {
        let secp = Secp256k1::new();
        let secret_key = SecretKey::from_slice(&[9u8; 32]).unwrap();
        let pubkey = PublicKey::from_secret_key(&secp, &secret_key);
        let claim_address = pubkey_to_vtorrent_address(&pubkey, true);

        let outputs = vec![TxOutput {
            value: 500 * COIN,
            script_pubkey: vec![0x76, 0xa9, 0x14],
        }];
        let msg = Message::from_digest(claim_message_hash_v2(&claim_address, &outputs));
        let rec_sig = secp.sign_ecdsa_recoverable(&msg, &secret_key);
        let (rec_id, sig64) = rec_sig.serialize_compact();
        let mut sig_bytes = vec![27 + rec_id.to_i32() as u8 + 4];
        sig_bytes.extend_from_slice(&sig64);

        let tx = Transaction {
            version: 1,
            tx_type: TxType::LegacyClaim,
            inputs: vec![],
            outputs,
            lock_time: 0,
            claim_address: Some(claim_address.clone()),
            claim_signature: Some(sig_bytes),
            auth: Vec::new(),
        };

        // The claim must match the snapshot balance exactly.
        assert!(validate_legacy_claim(&tx, 500 * COIN).is_ok());
        // Over-claiming is rejected.
        assert!(validate_legacy_claim(&tx, 100 * COIN).is_err());
        // Under-claiming is also rejected: the remainder would be stranded
        // because the address is marked claimed.
        assert!(validate_legacy_claim(&tx, 1000 * COIN).is_err());

        let bad_tx = Transaction {
            claim_signature: None,
            auth: Vec::new(),
            ..tx.clone()
        };
        assert!(validate_legacy_claim(&bad_tx, 500 * COIN).is_err());
    }

    fn make_test_block(first_tx: Transaction, bits: u32, nonce: u32) -> Block {
        let mut block = Block {
            header: crate::block::BlockHeader {
                version: 1,
                prev_block_hash: [0u8; 32],
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_001,
                bits,
                nonce,
                stake_modifier: compute_stake_modifier(0, &[0u8; 32]),
            },
            transactions: vec![first_tx],
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    }

    #[test]
    fn test_compute_stake_modifier_deterministic() {
        let a = compute_stake_modifier(0, &[0u8; 32]);
        let b = compute_stake_modifier(0, &[0u8; 32]);
        assert_eq!(a, b);
        assert_ne!(a, compute_stake_modifier(0, &[1u8; 32]));
        assert_ne!(a, compute_stake_modifier(1, &[0u8; 32]));
    }

    #[test]
    fn test_validate_block_rejects_wrong_stake_modifier() {
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        // make_test_block derives the modifier from (0, [0;32]).
        let block = make_test_block(coinbase, 0x1e0fffff, 42);
        // A different parent modifier must produce a mismatch and be rejected.
        assert!(
            validate_block_inner(&block, 0, 1_700_000_000, 0x1e0fffff, 1, [0u8; 32], true,)
                .is_err()
        );
        // The correct parent modifier is accepted.
        assert!(
            validate_block_inner(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32], true,).is_ok()
        );
    }

    #[test]
    fn test_validate_block_rejects_difficulty_change() {
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = make_test_block(coinbase, 0x1e0fffff, 42);
        // Matching parent difficulty passes
        assert!(
            validate_block_inner(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32], true,).is_ok()
        );
        // Lower (easier) difficulty rejected
        assert!(
            validate_block_inner(&block, 0, 1_700_000_000, 0x1e0ffffe, 0, [0u8; 32], true,)
                .is_err()
        );
    }

    #[test]
    fn test_validate_block_rejects_wrong_height() {
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 5, // wrong height
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = make_test_block(coinbase, 0x1e0fffff, 42);
        assert!(validate_block(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32]).is_err());
    }

    #[test]
    fn test_validate_block_pos_requires_coinstake_first() {
        // PoS block (nonce 0) with a coinbase first tx must be rejected.
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51],
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = make_test_block(coinbase, 0x1e0fffff, 0);
        assert!(validate_block(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32]).is_err());
    }

    #[test]
    fn test_validate_block_rejects_oversized_block() {
        let coinbase = Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![],
            outputs: vec![TxOutput {
                value: COIN,
                script_pubkey: vec![0x51; MAX_BLOCK_SIZE],
            }],
            lock_time: 1,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let block = make_test_block(coinbase, 0x1e0fffff, 42);
        assert!(validate_block(&block, 0, 1_700_000_000, 0x1e0fffff, 0, [0u8; 32]).is_err());
    }
    #[test]
    fn test_compute_pos_reward_with_default_matches_constants() {
        // Step 0 parity: the parameterized path must be byte-identical to the
        // constant-based path for the default params (a no-op).
        let params = ConsensusParams::default();
        assert_eq!(params.pos_annual_rate_bps, 500);
        assert_eq!(params.max_stake_age, MAX_STAKE_AGE);
        for stake in [COIN, 1000 * COIN, 1_000_000 * COIN] {
            for age in [0u64, 60, MIN_STAKE_AGE, MAX_STAKE_AGE, MAX_STAKE_AGE * 10] {
                assert_eq!(
                    compute_pos_reward(stake, age),
                    compute_pos_reward_with(&params, stake, age),
                    "parity mismatch at stake={stake} age={age}"
                );
            }
        }
    }
}
