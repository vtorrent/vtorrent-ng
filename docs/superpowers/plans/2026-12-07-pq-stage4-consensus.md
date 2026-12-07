# PQ Stage 4 Consensus Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Raise the block capacity to 2 MB for ML-DSA transactions, align producer and validator accounting, make decode bounds real, bump the P2P protocol, add pinned PQ vectors, and run the stage-4 adversarial review.

**Architecture:** Keep the existing flat bincode block-size rule and double the limit. Scale sigops with the existing `/50` rule, charge `OP_CHECKSIG_PQ` two sigops, and make the staking producer enforce the same size and sigop budget as validation. Harden the decode paths with explicit length checks, since bincode 1.3's slice decoder ignores `with_limit`. Pin deterministic ML-DSA and PQ-consensus bytes as regression vectors, then review the whole PQ branch.

**Tech Stack:** Rust 2021, `bincode` 1.x, `ml-dsa = 0.1.2`, Axum RPC, tokio tests, `cargo-fuzz`.

**Spec:** `docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`

## Global Constraints

- `MAX_BLOCK_SIZE = 2_000_000` bytes.
- `MAX_BLOCK_SIGOPS = MAX_BLOCK_SIZE / 50 = 40_000`.
- `OP_CHECKSIG_PQ` counts as **2 sigops**; `OP_CHECKSIG` / `OP_CHECKSIGVERIFY` stay 1.
- The genesis block is exempt from `MAX_BLOCK_SIZE`; it is about 3.09 MB and is inserted unvalidated.
- `MAX_PAYLOAD_SIZE` stays `4 * 1024 * 1024`; `MAX_BLOCKTXN_BYTES` stays `4 * 1024 * 1024`.
- `PROTOCOL_VERSION = 5`.
- `GETDATA_BYTE_BUDGET = 256 * 1024 * 1024`, keyed per peer connection.
- No activation height; mainnet and the stage-5 soak start on the new rules.
- No consensus fee change. `MIN_RELAY_FEE = 1_000` and `VTR_PQ_HTLC_FEE_SATOSHIS = 100_000` stay.
- No Q… spending, BTC HTLC, overlay, legacy-claim, or wallet/UI scope.
- Use `TMPDIR=/tmp/opencode` for every Rust test command.
- Run `cargo fmt --all -- --check` and clippy with `-D warnings` before each commit.
- Commit after each task; do not squash task commits.

## Review Focus

These are the failure modes the spec implies but individual tests may miss. Each is pinned in the task named.

1. A staking producer assembles a block that validation rejects because it crosses the new size or sigop limit — Task 2.
2. A peer sends a payload just over 2 MB or 4 MB and the decoder allocates before rejecting — Task 4.
3. A 2 MB block cannot propagate because the egress budget is per-IP or the compact-block path stalls — Tasks 6 and 10.
4. An old node peers with v2.0.0 and then rejects its blocks because the protocol version did not move — Task 5.
5. The >2 MB genesis block or a largest-block fixture trips the new limit — Task 3.

---

### Task 1: Consensus constants and PQ sigop cost

**Files:**
- Modify: `vtorrent-node/src/consensus.rs:18-22`
- Modify: `vtorrent-node/src/consensus.rs` tests around `transaction_sigop_count_matches_legacy_rules` and `block_sigop_limit_accepts_the_boundary_and_rejects_one_over`
- Modify: `vtorrent-script/src/standard.rs:625-670`
- Test: `vtorrent-script/src/standard.rs` tests `test_p2pqh_roundtrip_and_sigop_count`, `test_p2pqcs_roundtrip_and_sigops`

**Interfaces:**
- Consumes: existing `count_sigops_raw(script: &[u8], accurate: bool) -> usize` and `legacy_sigop_count`.
- Produces: `MAX_BLOCK_SIZE: usize = 2_000_000`; `MAX_BLOCK_SIGOPS: usize = MAX_BLOCK_SIZE / 50`; `OP_CHECKSIG_PQ` costs 2.

- [ ] **Step 1: Write the failing tests**

In `vtorrent-node/src/consensus.rs` tests, add:

```rust
#[test]
fn pq_checksig_costs_two_sigops() {
    let p2pqh = vtorrent_script::standard::build_p2pqh(&[0x33; 20]).unwrap();
    assert_eq!(outputs(1, p2pqh.as_bytes().to_vec()).legacy_sigop_count(), 2);
}

#[test]
fn block_limits_scale_with_the_pq_block_size() {
    assert_eq!(MAX_BLOCK_SIZE, 2_000_000);
    assert_eq!(MAX_BLOCK_SIGOPS, 40_000);
}
```

Update the existing assertions in `vtorrent-script/src/standard.rs`:
- `test_p2pqh_roundtrip_and_sigop_count`: expect `2`.
- `test_p2pqcs_roundtrip_and_sigops`: expect `4` (two `OP_CHECKSIG_PQ` branches).

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib pq_checksig_costs_two_sigops block_limits_scale_with_the_pq_block_size`
Expected: FAIL (`2 != 1`, `1_000_000 != 2_000_000`).
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-script --lib test_p2pqh_roundtrip_and_sigop_count test_p2pqcs_roundtrip_and_sigops`
Expected: FAIL (counts are 1 and 2).

- [ ] **Step 3: Implement the constants and count**

In `vtorrent-node/src/consensus.rs`:

```rust
pub const MAX_BLOCK_SIZE: usize = 2_000_000;
pub const MAX_BLOCK_SIGOPS: usize = MAX_BLOCK_SIZE / 50;
```

In `count_sigops_raw`, split the arm:

```rust
0xac | 0xad => count += 1,
0xb3 => count += 2,
```

Do not change the multisig or P2SH arms.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib sigop`
Expected: PASS, including the 40,000 boundary test.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-script --lib sigop`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node -p vtorrent-script --all-targets -- -D warnings
git add vtorrent-node/src/consensus.rs vtorrent-script/src/standard.rs
git commit -m "feat(consensus): raise the PQ block and sigop limits"
```

---

### Task 2: Producer size and sigop selection

**Files:**
- Modify: `vtorrent-node/src/staking.rs:799-835` (`assemble_block`) and its call at line ~529
- Test: `vtorrent-node/src/staking.rs` tests

**Interfaces:**
- Consumes: `MAX_BLOCK_SIZE`, `MAX_BLOCK_SIGOPS`, `add_p2sh_sigops(total, prevout_script, script_sig)`, `Transaction::legacy_sigop_count()`, `BLOCK_FRAMING_BYTES`.
- Produces: `fn select_pending_transactions(&self, prefix: &Transaction, pending: Vec<Transaction>, utxos: &std::collections::BTreeMap<([u8; 32], u32), crate::chain::Utxo>) -> Vec<Transaction>`; `assemble_block` keeps its current return type but takes `ordered_utxos: &BTreeMap<([u8; 32], u32), Utxo>` before `pending_txs`.

- [ ] **Step 1: Write the failing test**

Add a unit test in `vtorrent-node/src/staking.rs`:

```rust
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
```

The assertion is the contract: a transaction that would add 40,002 sigops is not selected.

- [ ] **Step 2: Run the test to verify it fails**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib producer_skips_a_transaction_that_would_cross_the_sigop_limit`
Expected: FAIL to compile (`select_pending_transactions` not found).

- [ ] **Step 3: Implement the selection helper and align the producer**

Extract the existing loop from `assemble_block` into:

```rust
fn select_pending_transactions(
    &self,
    prefix: &Transaction,
    pending: Vec<Transaction>,
    utxos: &std::collections::BTreeMap<([u8; 32], u32), crate::chain::Utxo>,
) -> Vec<Transaction>
```

It starts with `size = prefix.serialized_size() + BLOCK_FRAMING_BYTES` and `sigops = prefix.legacy_sigop_count()`, rejects the prefix if either bound is already exceeded, then for each candidate:
- skip if `tx.serialized_size() > MAX_BLOCK_SIZE - size`;
- skip if `sigops + tx.legacy_sigop_count() > MAX_BLOCK_SIGOPS`;
- for each input, resolve `utxos.get(&(input.prev_txid, input.prev_vout))` and call `add_p2sh_sigops(&mut sigops, &utxo.script_pubkey, &input.script_sig)`; skip the transaction if it returns `Err`;
- keep the transaction and add its size and sigops otherwise.

Change `assemble_block` to call this helper with the `ordered_utxos` already available in `build_from_kernel_with_proof`, and delete the local `const MAX_BLOCK_SIZE`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib producer_skips_a_transaction_that_would_cross_the_sigop_limit`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib staking`
Expected: PASS for the existing staking/root-parity tests.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-node/src/staking.rs
git commit -m "fix(staking): enforce the producer size and sigop budgets"
```

---

### Task 3: Exact block-size boundary and genesis exemption

**Files:**
- Modify: `vtorrent-node/src/consensus.rs:411-440` and the `check_block_size` usage
- Modify: `vtorrent-node/src/chain/chain_reorg.rs:511-540` if it does not use the helper
- Test: `vtorrent-node/src/consensus.rs` tests; `vtorrent-node/src/genesis.rs` tests or `consensus.rs`

**Interfaces:**
- Produces: `pub(crate) fn check_block_size(block: &Block) -> Result<usize>`; returns the bincode size on success.
- Consumes: `MAX_BLOCK_SIZE`.

- [ ] **Step 1: Write the failing boundary and genesis tests**

In `vtorrent-node/src/consensus.rs` tests:

```rust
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
fn reorg_rejects_a_block_one_byte_over_the_limit() {
    // Build a valid regtest chain, then add a block whose bincode size is
    // MAX_BLOCK_SIZE + 1. `Chain::add_block` must reject it with the size error.
}

#[test]
fn max_block_fits_the_p2p_payload_cap() {
    let block = sized_block(MAX_BLOCK_SIZE);
    assert!(
        bincode::serialized_size(&block).unwrap()
            < vtorrent_p2p::message::MAX_PAYLOAD_SIZE as u64
    );
}
```

Add a test helper `sized_block(target: usize) -> Block` that builds a one-transaction coinbase block and sizes its single output script so the bincode block size is exactly `target` bytes.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib block_size_boundary_is_exact genesis_is_exempt_from_the_block_size_limit reorg_rejects_a_block_one_byte_over_the_limit max_block_fits_the_p2p_payload_cap`
Expected: FAIL to compile (`check_block_size` and `sized_block` not found).

- [ ] **Step 3: Implement the helper and use it**

```rust
pub(crate) fn check_block_size(block: &Block) -> Result<usize> {
    let size = bincode::serialized_size(block).unwrap_or(u64::MAX) as usize;
    if size > MAX_BLOCK_SIZE {
        return Err(NodeError::InvalidBlock(format!(
            "Block size {size} exceeds maximum {MAX_BLOCK_SIZE}"
        )));
    }
    Ok(size)
}
```

Call it from `validate_block_inner` and from the reorg block-size check. Add a comment at the genesis constructor and/or `check_block_size` that block 0 is exempt because it carries the snapshot claims and is inserted unvalidated by `Chain::new`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib block_size`
Expected: PASS (boundary and genesis).
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib chain`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-node/src/consensus.rs vtorrent-node/src/chain/chain_reorg.rs
git commit -m "fix(consensus): bound post-genesis block size exactly"
```

---

### Task 4: Real decode bounds

**Files:**
- Modify: `vtorrent-node/src/node/chain.rs:44-62`
- Modify: `vtorrent-node/src/node/handler.rs` stake-proof decode around line 2282
- Modify: `vtorrent-p2p/src/message.rs:113-129`
- Test: `vtorrent-node/src/node/chain.rs` new test module; `vtorrent-p2p/src/message.rs` tests

**Interfaces:**
- Produces: `pub(crate) fn ensure_decode_len(bytes: &[u8], limit: usize) -> Result<()>` in `vtorrent-node/src/node/chain.rs`.
- Consumes: `MAX_BLOCK_SIZE`, `MAX_PAYLOAD_SIZE`.

- [ ] **Step 1: Write the failing tests**

In `vtorrent-node/src/node/chain.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_length_guard_rejects_one_byte_over() {
        let over = vec![0u8; crate::consensus::MAX_BLOCK_SIZE + 1];
        assert!(ensure_decode_len(&over, crate::consensus::MAX_BLOCK_SIZE).is_err());
        let at = vec![0u8; crate::consensus::MAX_BLOCK_SIZE];
        assert!(ensure_decode_len(&at, crate::consensus::MAX_BLOCK_SIZE).is_ok());
    }
}
```

In `vtorrent-p2p/src/message.rs` tests:

```rust
#[test]
fn decode_v2_rejects_payloads_over_the_wire_limit() {
    let over = vec![0u8; MAX_PAYLOAD_SIZE as usize + 1];
    assert!(decode_v2::<VersionMsg>(&over).is_err());
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib decode_length_guard_rejects_one_byte_over`
Expected: FAIL to compile (`ensure_decode_len` not found).
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib decode_v2_rejects_payloads_over_the_wire_limit`
Expected: FAIL (the current `with_limit` is a no-op; the all-zero payload decodes or errors for another reason, not the length guard).

- [ ] **Step 3: Add the explicit checks**

In `node/chain.rs`:

```rust
pub(crate) fn ensure_decode_len(bytes: &[u8], limit: usize) -> Result<()> {
    if bytes.len() > limit {
        return Err(NodeError::Chain(format!(
            "Payload length {} exceeds the {limit}-byte decode limit",
            bytes.len()
        )));
    }
    Ok(())
}
```

Call it at the top of `deserialize_block` with `MAX_BLOCK_SIZE`, at the top of `deserialize_tx` with `MAX_BLOCK_SIZE`, and before the stake-proof decode in `handler.rs` with `MAX_BLOCK_SIZE`.

In `p2p/message.rs`, at the top of `decode_v2`:

```rust
if bytes.len() > MAX_PAYLOAD_SIZE as usize {
    return Err(crate::error::P2pError::Decode(
        "payload exceeds MAX_PAYLOAD_SIZE".into(),
    ));
}
```

Keep the existing bincode options; they are compatibility settings, not bounds.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib decode_length_guard_rejects_one_byte_over`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib decode_v2_rejects_payloads_over_the_wire_limit`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib node::handler`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node -p vtorrent-p2p --all-targets -- -D warnings
git add vtorrent-node/src/node/chain.rs vtorrent-node/src/node/handler.rs vtorrent-p2p/src/message.rs
git commit -m "fix(p2p): enforce real decode length bounds"
```

---

### Task 5: Protocol version 5

**Files:**
- Modify: `vtorrent-p2p/src/message.rs:103` and the `MAX_PAYLOAD_SIZE` comment at lines 15-18
- Test: `vtorrent-p2p/src/message.rs` tests; `vtorrent-p2p/src/peer.rs` handshake test

**Interfaces:**
- Produces: `PROTOCOL_VERSION: u32 = 5`; `MAX_PAYLOAD_SIZE` unchanged at 4 MB.

- [ ] **Step 1: Write the failing assertions**

In `vtorrent-p2p/src/message.rs` tests:

```rust
#[test]
fn current_protocol_version_is_five() {
    assert_eq!(PROTOCOL_VERSION, 5);
}
```

The existing `rejects_incompatible_protocol_version` test in `peer.rs` already sends `PROTOCOL_VERSION - 1`; leave it as the handshake regression.

- [ ] **Step 2: Run the test to verify it fails**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib current_protocol_version_is_five`
Expected: FAIL (`4 != 5`).

- [ ] **Step 3: Bump the version and update the comment**

Set `PROTOCOL_VERSION = 5`. Update the `MAX_PAYLOAD_SIZE` doc comment: post-genesis blocks are capped at 2 MB; 4 MB leaves headroom, and the genesis block is not relayed.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib protocol`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib peering`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-p2p -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-p2p/src/message.rs
git commit -m "feat(p2p): bump the live protocol version to 5"
```

---

### Task 6: Per-connection egress budget and compact-block fallback

**Files:**
- Modify: `vtorrent-node/src/node/mod.rs:408` (`peer_served_bytes` key type)
- Modify: `vtorrent-node/src/node/handler.rs:863-990` (`GETDATA_BYTE_BUDGET`, budget key, eviction)
- Modify: `vtorrent-node/src/node/handler.rs:518-620` (`handle_cmpctblock` fallback)
- Test: `vtorrent-node/src/node/handler.rs` tests

**Interfaces:**
- Produces: `peer_served_bytes: HashMap<SocketAddr, (u64, std::time::Instant)>`; `GETDATA_BYTE_BUDGET = 256 * 1024 * 1024`.
- Consumes: `peer_addr: SocketAddr`.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn getdata_budget_is_tracked_per_peer_connection() {
    // Two peers on 127.0.0.1 with different ports request the same block.
    // Assert peer_served_bytes has two entries after both requests.
}

#[tokio::test]
async fn cmpctblock_missing_transactions_requests_a_full_block() {
    // Build a compact block whose transaction set is incomplete.
    // handle_cmpctblock(...).await;
    // Assert a "getdata" request for the block hash was sent and no pending
    // compact block was retained waiting for a blocktxn that may never fit.
}
```

Use the existing `peer(port)` and node fixtures; the assertions are the contract.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib getdata_budget_is_tracked_per_peer_connection cmpctblock_missing_transactions_requests_a_full_block`
Expected: FAIL (one entry per IP; pending compact block retained).

- [ ] **Step 3: Implement the per-connection budget and fallback**

- Change `peer_served_bytes` to key on `peer_addr` (the `SocketAddr`).
- Set `GETDATA_BYTE_BUDGET = 256 * 1024 * 1024`.
- Update the eviction vector type to `Vec<(SocketAddr, Instant)>`.
- In `handle_cmpctblock`, when the decoder reports missing transactions, send a `getdata` request for the full block (one `InvItem { inv_type: Block, hash: block_hash }`) and do not insert into `pending_compact_blocks`. Remove the `getblocktxn`-only path for this node.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib getdata_budget_is_tracked_per_peer_connection cmpctblock_missing_transactions_requests_a_full_block`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib compact`
Expected: PASS for the existing compact-block tests, adjusted for the fallback.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-node/src/node/mod.rs vtorrent-node/src/node/handler.rs
git commit -m "fix(p2p): scale egress and fall back from compact blocks"
```

---

### Task 7: ML-DSA-65 pinned KAT vectors

**Files:**
- Create: `vtorrent-pq/tests/kat.rs`
- Create: `vtorrent-pq/tests/vectors/ml_dsa_65_kat.json`
- Modify: `vtorrent-pq/Cargo.toml` dev-dependencies

**Interfaces:**
- Consumes: `PqKeypair::from_seed`, `sign_digest`, `verify_digest`.
- Produces: a JSON vector with `seed`, `public_key`, `digest`, `signature` (hex strings).

- [ ] **Step 1: Add the test and generator**

Add dev-dependencies:

```toml
[dev-dependencies]
hex = "0.4"
serde_json = { workspace = true }
```

`tests/kat.rs`:

```rust
use vtorrent_pq::{verify_digest, PqKeypair};

#[derive(serde::Deserialize)]
struct Kat {
    seed: String,
    public_key: String,
    digest: String,
    signature: String,
}

fn kat() -> Kat {
    serde_json::from_str(include_str!("vectors/ml_dsa_65_kat.json")).unwrap()
}

#[test]
fn pinned_ml_dsa_65_vector_verifies_and_is_unmoved() {
    let kat = kat();
    let seed: [u8; 32] = hex::decode(&kat.seed).unwrap().try_into().unwrap();
    let digest: [u8; 32] = hex::decode(&kat.digest).unwrap().try_into().unwrap();
    let key = PqKeypair::from_seed(seed);
    assert_eq!(hex::encode(key.public_key_bytes()), kat.public_key);
    assert_eq!(hex::encode(key.sign_digest(&digest)), kat.signature);
    verify_digest(&key.public_key_bytes(), &digest, &hex::decode(&kat.signature).unwrap()).unwrap();
}

#[test]
fn rejects_a_tampered_pinned_vector() {
    let kat = kat();
    let key = PqKeypair::from_seed(hex::decode(&kat.seed).unwrap().try_into().unwrap());
    let digest: [u8; 32] = hex::decode(&kat.digest).unwrap().try_into().unwrap();
    let mut signature = hex::decode(&kat.signature).unwrap();
    signature[0] ^= 0xff;
    assert!(verify_digest(&key.public_key_bytes(), &digest, &signature).is_err());
}
```

Add an ignored generator test:

```rust
#[test]
#[ignore]
fn generate_ml_dsa_65_kat() {
    let key = PqKeypair::from_seed([0x01; 32]);
    let digest = [0x02; 32];
    let json = serde_json::json!({
        "seed": hex::encode([0x01u8; 32]),
        "public_key": hex::encode(key.public_key_bytes()),
        "digest": hex::encode(digest),
        "signature": hex::encode(key.sign_digest(&digest)),
    });
    std::fs::write(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/ml_dsa_65_kat.json"),
        serde_json::to_vec_pretty(&json).unwrap(),
    )
    .unwrap();
}
```

- [ ] **Step 2: Generate the vector and run the test**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-pq --test kat generate_ml_dsa_65_kat -- --ignored`
Expected: creates `tests/vectors/ml_dsa_65_kat.json`.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-pq --test kat`
Expected: PASS on a fresh vector; the signature is deterministic.

- [ ] **Step 3: Verify a dependency change fails the vector**

Run: `git diff --exit-code vtorrent-pq/tests/vectors/ml_dsa_65_kat.json`
Expected: exit 0 after generation is committed; any later `ml-dsa` byte change makes the pinned test fail.

- [ ] **Step 4: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-pq --all-targets -- -D warnings
git add vtorrent-pq/Cargo.toml vtorrent-pq/tests/kat.rs vtorrent-pq/tests/vectors/ml_dsa_65_kat.json
git commit -m "test(pq): pin ML-DSA-65 known-answer vectors"
```

---

### Task 8: PQ consensus format vectors

**Files:**
- Create: `vtorrent-node/tests/pq_consensus_vectors.rs`
- Create: `vtorrent-node/tests/vectors/pq_consensus.json`
- Modify: `vtorrent-node/Cargo.toml` dev-dependencies only if `hex`/`serde_json` are missing

**Interfaces:**
- Consumes: `vtorrent_pq::PqKeypair`, `vtorrent_script::standard::{build_p2pqh, build_p2pqcs, build_pq_htlc}`, `Transaction`, `Htlc`.
- Produces: a JSON vector with:
  - `preimage`, `hash_lock`;
  - `claim_auth_public_key`, `claim_auth_signature`, `refund_auth_public_key`, `refund_auth_signature`;
  - `transaction_serialized`, `transaction_txid`, `transaction_sighash`, `refund_transaction_sighash`;
  - `script_p2pqh`, `script_p2pqcs`, `script_pq_htlc`, `claim_script_sig`, `refund_script_sig`.

- [ ] **Step 1: Write the vector test**

```rust
use vtorrent_node::block::{Transaction, TxInput, TxOutput, TxType};
use vtorrent_pq::PqKeypair;

#[derive(serde::Deserialize)]
struct Vectors {
    preimage: String,
    hash_lock: String,
    claim_auth_public_key: String,
    claim_auth_signature: String,
    refund_auth_public_key: String,
    refund_auth_signature: String,
    transaction_serialized: String,
    transaction_txid: String,
    transaction_sighash: String,
    refund_transaction_sighash: String,
    script_p2pqh: String,
    script_p2pqcs: String,
    script_pq_htlc: String,
    claim_script_sig: String,
    refund_script_sig: String,
}

#[test]
fn pinned_pq_consensus_bytes_are_unmoved() {
    let v: Vectors = serde_json::from_str(include_str!("vectors/pq_consensus.json")).unwrap();
    // Rebuild the same deterministic transaction and scripts, then assert each
    // hex field. The exact builder lives below in `build_vector`.
    let built = build_vector();
    assert_eq!(built.transaction_serialized, v.transaction_serialized);
    assert_eq!(built.transaction_txid, v.transaction_txid);
    assert_eq!(built.transaction_sighash, v.transaction_sighash);
    assert_eq!(built.refund_transaction_sighash, v.refund_transaction_sighash);
    assert_eq!(built.claim_auth_public_key, v.claim_auth_public_key);
    assert_eq!(built.claim_auth_signature, v.claim_auth_signature);
    assert_eq!(built.refund_auth_public_key, v.refund_auth_public_key);
    assert_eq!(built.refund_auth_signature, v.refund_auth_signature);
    assert_eq!(built.script_p2pqh, v.script_p2pqh);
    assert_eq!(built.script_p2pqcs, v.script_p2pqcs);
    assert_eq!(built.script_pq_htlc, v.script_pq_htlc);
    assert_eq!(built.claim_script_sig, v.claim_script_sig);
    assert_eq!(built.refund_script_sig, v.refund_script_sig);
}
```

`build_vector()` uses a fixed seed `[0x03; 32]`, a fixed 32-byte preimage, a `PqHtlc` with fixed V addresses, expiry `1_800_000_000`, amount `100_000_000`, and one input. It builds the claim transaction and the refund transaction, signs each input's sighash with `PqKeypair::sign_digest`, and returns both auth witnesses plus the hex strings. Sign the exact sighash each script branch will verify.

Also add these boundary tests in the same file:

```rust
#[test]
fn claim_requires_a_32_byte_preimage() {
    use std::sync::Arc;
    use vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv};

    let built = build_vector();
    let preimage = hex::decode(&built.preimage).unwrap();
    let mut long = preimage.clone();
    long.push(0);
    let script = Script::from_bytes(hex::decode(&built.script_pq_htlc).unwrap()).unwrap();
    let sighash: [u8; 32] = hex::decode(&built.transaction_sighash)
        .unwrap()
        .try_into()
        .unwrap();
    let auth = AuthWitness {
        public_key: hex::decode(&built.claim_auth_public_key).unwrap(),
        signature: hex::decode(&built.claim_auth_signature).unwrap(),
    };
    let run = |preimage: &[u8]| {
        let mut script_sig = Script::new();
        script_sig.push_int(0);
        script_sig.push_data(preimage).unwrap();
        script_sig.push_opcode(0x51);
        let env = ScriptEnv {
            tx_hash: sighash,
            block_height: 100,
            block_time: 1_800_000_000,
            tx_lock_time: 0,
            input_sequence: 0xFFFF_FFFF,
            utxo_height: 100,
            utxo_timestamp: 1_700_000_000,
            auth: Arc::new(vec![auth.clone()]),
        };
        Engine::new(env).execute(&script_sig, &script)
    };
    assert!(run(&preimage[..31]).is_err());
    assert!(run(&long).is_err());
    assert!(run(&preimage).is_ok());
}

#[test]
fn refund_respects_the_cltv_boundary() {
    use std::sync::Arc;
    use vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv};

    let built = build_vector();
    let script = Script::from_bytes(hex::decode(&built.script_pq_htlc).unwrap()).unwrap();
    let sighash: [u8; 32] = hex::decode(&built.refund_transaction_sighash)
        .unwrap()
        .try_into()
        .unwrap();
    let auth = AuthWitness {
        public_key: hex::decode(&built.refund_auth_public_key).unwrap(),
        signature: hex::decode(&built.refund_auth_signature).unwrap(),
    };
    let run = |lock_time: u32| {
        let mut script_sig = Script::new();
        script_sig.push_int(0);
        script_sig.push_opcode(0x00);
        let env = ScriptEnv {
            tx_hash: sighash,
            block_height: 100,
            block_time: 1_800_000_000,
            tx_lock_time: lock_time,
            input_sequence: 0,
            utxo_height: 100,
            utxo_timestamp: 1_700_000_000,
            auth: Arc::new(vec![auth.clone()]),
        };
        Engine::new(env).execute(&script_sig, &script)
    };
    assert!(run(1_799_999_999).is_err());
    assert!(run(1_800_000_000).is_ok());
}
```

Use the exact expiry and auth witnesses from `build_vector()`. The point is that 31/33-byte preimages and pre-expiry refunds fail, while the exact boundary succeeds.

- [ ] **Step 2: Generate the vector and verify the test fails without it**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --test pq_consensus_vectors` (before adding JSON)
Expected: FAIL (missing `include_str!` file).

- [ ] **Step 3: Generate the JSON with an ignored test**

Add `#[test] #[ignore] fn generate_pq_consensus_vectors()` that writes the same `build_vector()` output to `tests/vectors/pq_consensus.json`, run it, and commit the JSON.

- [ ] **Step 4: Run the test to verify it passes**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --test pq_consensus_vectors`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-node/tests/pq_consensus_vectors.rs vtorrent-node/tests/vectors/pq_consensus.json
git commit -m "test(pq): pin PQ consensus format vectors"
```

---

### Task 9: Fuzz the auth-witness script path

**Files:**
- Modify: `fuzz/fuzz_targets/fuzz_script_engine.rs`
- Create: `fuzz/corpus/fuzz_script_engine/` seed if the directory does not exist

**Interfaces:**
- Consumes: `vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv}`.

- [ ] **Step 1: Write the extended target**

```rust
#![no_main]
use std::sync::Arc;
use libfuzzer_sys::fuzz_target;
use vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv};

fuzz_target!(|data: &[u8]| {
    if data.len() < 22 {
        return;
    }
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&data[..20]);
    let mut script_pubkey = Script::new();
    script_pubkey.push_data(&hash).unwrap();
    script_pubkey.push_opcode(0xb3);

    let witness = AuthWitness {
        public_key: data[20..].to_vec(),
        signature: data[20..].to_vec(),
    };
    let env = ScriptEnv {
        tx_hash: [0u8; 32],
        block_height: 100,
        block_time: 1_700_000_000,
        tx_lock_time: 0,
        input_sequence: 0xFFFFFFFF,
        utxo_height: 100,
        utxo_timestamp: 1_700_000_000,
        auth: Arc::new(vec![witness]),
    };
    let mut script_sig = Script::new();
    script_sig.push_int(0);
    let mut engine = Engine::new(env);
    let _ = engine.execute(&script_sig, &script_pubkey);
});
```

This exercises index bounds, key/signature length checks, and hash mismatch. It does not need a valid ML-DSA signature.

- [ ] **Step 2: Build and run the target briefly**

Run: `cd fuzz && cargo +nightly fuzz run fuzz_script_engine -- -runs=1000`
Expected: builds and exits 0 with no crash. If nightly/libFuzzer is unavailable, record that in the review and do not block the task; the unit tests remain the gate.

- [ ] **Step 3: Add a seed that reaches the PQ opcode**

Create `fuzz/corpus/fuzz_script_engine/seed_p2pqh` with 22 bytes: 20 hash bytes followed by two bytes so the witness is non-empty. Use the Task 8 pinned auth public-key/signature bytes if a larger seed is useful; the target does not need the signature to verify to reach the opcode. Commit it.

- [ ] **Step 4: Record the transaction-decode fuzz gap**

Do not add a `vtorrent-node` dependency to the fuzz crate just for the decode bound. `fuzz_tx_deser` stays on `VersionMsg`; the transaction/block bound is covered by the Task 4 unit test. Record this in the stage-4 review.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
git add fuzz/fuzz_targets/fuzz_script_engine.rs fuzz/corpus/fuzz_script_engine
git commit -m "test(fuzz): exercise OP_CHECKSIG_PQ auth witnesses"
```

---

### Task 10: Multi-node 2 MB relay/reorg and documentation

**Files:**
- Test: `vtorrent-node/src/node/handler.rs` tests (or `vtorrent-node/src/chain/chain_tests.rs`)
- Modify: `docs/consensus-parameters.md`
- Modify: `docs/post-quantum-migration.md`
- Modify: `docs/mainnet-readiness.md`

**Interfaces:**
- Consumes: the new block/sigop limits, protocol 5, and the decode/egress changes.

- [ ] **Step 1: Write the failing multi-node test**

```rust
#[tokio::test]
async fn relays_and_reorgs_a_block_larger_than_one_megabyte() {
    // Two in-memory nodes. Build a valid block with a serialized size above
    // 1_000_000 and below MAX_BLOCK_SIZE, carry it through handle_block on the
    // second node, and assert acceptance. Then build a competing longer branch
    // and assert the second node reorgs to it.
}
```

Keep the block valid for the existing PoS/regtest rules; the point is that the size is above the old limit and below the new one.

- [ ] **Step 2: Run the test to verify it fails**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib relays_and_reorgs_a_block_larger_than_one_megabyte`
Expected: FAIL while the old 1 MB limit is in the path (or fail to compile before the test is complete).

- [ ] **Step 3: Implement the test fixture and update the docs**

- Make the test pass with the new limits.
- `docs/consensus-parameters.md`: block size 2,000,000; sigops 40,000; protocol 5; PQ sigop cost 2; genesis exemption note.
- `docs/post-quantum-migration.md`: mark stage 4 done; record 2 MB/40k/protocol 5; move stage 5 to next; update the effort table.
- `docs/mainnet-readiness.md`: update the PQ paragraph and any 1 MB/protocol references.

- [ ] **Step 4: Run the full verification**

```bash
TMPDIR=/tmp/opencode cargo test --workspace --all-features
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Expected: all exit 0. If the known `vtorrent-btc` repair-lock flake appears, rerun with `--test-threads=1` and record it.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/node/handler.rs docs/consensus-parameters.md docs/post-quantum-migration.md docs/mainnet-readiness.md
git commit -m "test(consensus): cover 2 MB relay and record stage 4"
```

---

### Task 11: Adversarial review, fixes, and soak handoff

**Files:**
- Create: `docs/2026-12-08_pq-stage4-adversarial-review.md`
- Modify: source files named by the findings
- Modify: `docs/soak-log.md` or the soak handoff doc with the image digest

**Interfaces:**
- Consumes: the design checklist in `docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`.
- Produces: a review report, fixes for Critical/Important findings, and a recorded image digest.

- [ ] **Step 1: Dispatch the review**

Use two fresh reviewers if available (or one plus a second focused pass) with the design's six-item checklist: consensus divergence, auth-witness safety, DoS/decode/sigops, state paths, vectors, and docs. Give them the whole PQ branch, not only this diff.

- [ ] **Step 2: Record findings**

Write `docs/2026-12-08_pq-stage4-adversarial-review.md` with Critical/Important/Minor sections, file:line references, and the smallest fix. If a reviewer finds nothing at a severity, say so explicitly.

- [ ] **Step 3: Fix Critical and Important findings with tests**

For each Critical/Important finding, add a failing regression test, fix it, run the focused test, and record the fix. Defer Minors only with a written reason.

- [ ] **Step 4: Run fuzz and the full gates**

Run each reachable fuzz target for at least 10 minutes and record the command/result:

```bash
cd fuzz
cargo +nightly fuzz run fuzz_script_engine -- -max_total_time=600
cargo +nightly fuzz run fuzz_tx_deser -- -max_total_time=600
```

Then rerun the Task 10 full verification commands.

- [ ] **Step 5: Record the soak image handoff**

Build the release image and record the daemon `sha256`:

```bash
git archive HEAD | docker build --no-cache -f docker/Dockerfile -t vtorrent/node:pq-stage4 -
docker run --rm --entrypoint sha256sum vtorrent/node:pq-stage4 /usr/local/bin/vtorrent-daemon
```

Write the image tag, daemon digest, and the fresh-chain requirement into the soak handoff doc. Do not start the 168-hour soak in this stage.

- [ ] **Step 6: Commit**

```bash
git add docs/2026-12-08_pq-stage4-adversarial-review.md docs/soak-log.md
git add <fixed source files>
git commit -m "docs(pq): record the stage 4 adversarial review"
```

---

## Self-Review

- **Spec coverage:** Task 1 covers constants and the PQ sigop cost. Task 2 covers producer size/sigops. Task 3 covers the exact block boundary and genesis exemption. Task 4 covers real decode bounds. Task 5 covers protocol 5 and the P2P comment. Task 6 covers egress and compact fallback. Tasks 7 and 8 cover vectors. Task 9 covers fuzzing. Task 10 covers the multi-node test and docs. Task 11 covers the adversarial review and soak handoff.
- **Step scan:** Each task starts with a failing test or a failing assertion, then implementation, a passing run, and a commit. No step says "handle edge cases" or "write tests" without naming the exact test.
- **Type consistency:** `MAX_BLOCK_SIZE`, `MAX_BLOCK_SIGOPS`, `check_block_size`, `select_pending_transactions`, `ensure_decode_len`, `PROTOCOL_VERSION`, `GETDATA_BYTE_BUDGET`, `peer_served_bytes`, and the vector field names are defined once and reused.
- **Review Focus:** The five failure modes each have a named test in Tasks 2, 4, 6/10, 5, and 3.
- **Proportion:** The plan pins constants, signatures, and assertions; test bodies are concrete where the boundary construction is non-obvious, and implementation bodies are left to the engineer except for the exact helpers the spec fixes.
