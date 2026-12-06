# P2PQCS governance and SPV implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a P2PQCS cold spending key authorise a governance vote, and let the SPV client verify P2PQH/P2PQCS stake proofs.

**Architecture:** Extend `PqSignedVote::owner` to accept P2PQH (staking hash) or P2PQCS (spending hash). Add a pure P2PQCS vote-selection helper plus a Tauri cold-vote command that loads the encrypted spending seed and pays from V UTXOs. Add a branch-aware SPV PQ verifier mirroring the node’s script engine and re-lock rule.

**Tech Stack:** Rust 2021, `vtorrent-node` governance, `vtorrent-wallet-service`, Tauri 2, React 18 + Vitest, `vtorrent-spv`.

**Spec:** `docs/superpowers/specs/2026-12-06-pqcs-governance-spv-design.md`

## Global Constraints

- P2PQCS cold spending key owns the vote; a hot-staking-key witness must be rejected.
- The `VTRV3` payload, digest, auth index format, tally, thresholds, and lock duration are unchanged.
- The spending seed is read from the encrypted export per vote and never stored or returned.
- The cold-vote command rebuilds the exact P2PQCS script from the export; it does not scan by spending hash across other contracts.
- Locked successors resolve `voting_origin`, `voting_value`, and `voting_origin_height` from `governance.locked_utxos`, matching `record_vote`.
- An origin already in `record.voted_outpoints` is rejected before building.
- SPV parses the auth index from the scriptSig and accepts both `OP_TRUE` (staking hash) and `OP_FALSE` (spending hash + timelock).
- SPV exempts every `value == 0` output from the P2PQCS re-lock rule.
- Existing P2PQH, P2CS, P2PKH, ECDSA governance, and `submit_governance_vote` tests stay green.
- Run Rust tests with `TMPDIR=/tmp/opencode`; UI tests with `pnpm test` and `pnpm lint` in `vtorrent-ui`.

## Review Focus

- A P2PQCS vote signed by the hot staking key must never be counted.
- A locked successor must vote through its preserved origin even when its current height is after the proposal’s creation.
- One cold key backing two contracts must vote with the contract named by the spending-key export.
- An already-voted origin must be rejected before broadcast, not left for block application to fail.
- SPV must reject a cold-branch coinstake with an unsatisfied timelock and accept a valid one.
- SPV must read the witness index the scriptSig actually selects, not assume `auth[0]`.

---

### Task 1: Accept P2PQCS cold-key votes in the governance verifier

**Files:**
- Modify: `vtorrent-node/src/governance.rs`
- Test: `vtorrent-node/src/governance.rs` (`pq_vote_tests`)

**Interfaces:**
- `PqSignedVote::owner(&self, tx, utxo, genesis) -> Result<String>` keeps its
  signature. It now returns the P2PQH hash or the P2PQCS spending hash as the
  owner `Q…` address.

- [ ] **Step 1: Write the failing verifier tests**

In `pq_vote_tests`, add:

```rust
#[test]
fn pq_vote_records_a_p2pqcs_cold_key() {
    let hot = PqKeypair::from_seed([7u8; 32]);
    let cold = PqKeypair::from_seed([8u8; 32]);
    let script = vtorrent_script::standard::build_p2pqcs(
        &hot.address().hash,
        &cold.address().hash,
        0,
    )
    .unwrap();
    let mut f = fixture();
    f.1.script_pubkey = script.as_bytes().to_vec();
    let mut utxos = BTreeMap::new();
    utxos.insert((f.1.txid, f.1.vout), f.1.clone());
    let signed = PqSignedVote {
        vote: f.3,
        outpoint: (f.1.txid, f.1.vout),
        auth_index: 0,
    };
    let digest = signed.digest([0u8; 32]);
    let mut tx = f.5;
    tx.auth = vec![AuthWitness {
        public_key: cold.public_key_bytes(),
        signature: cold.sign_digest(&digest),
    }];
    f.6.process_transaction(&tx, 3, 1_700_000_000, &utxos, f.7, f.1.value, [0u8; 32])
        .expect("cold P2PQCS vote must be accepted");
    let record = &f.6.proposals[&f.3.proposal_id];
    assert_eq!(record.yes, f.1.value);
    let lock = &f.6.locked_utxos[&(f.1.txid, f.1.vout)];
    assert_eq!(lock.voter, cold.address().encode());
}

#[test]
fn pq_vote_rejects_the_p2pqcs_hot_key() {
    // Same fixture, but sign with `hot` and point the witness at the staking
    // hash. `process_transaction` must fail with a staking-script error.
}

#[test]
fn pq_vote_rejects_a_tampered_p2pqcs_cold_signature() {
    // Same fixture with the cold key, flip a signature byte, expect failure.
}
```

`fixture()` returns a tuple; destructuring by field is ugly. Prefer a small
local helper that builds the P2PQCS variant. Keep the existing P2PQH tests
unchanged.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib pq_vote`
Expected: the new P2PQCS tests fail with “requires … P2PQH”.

- [ ] **Step 3: Implement the owner dispatch**

Replace the manual 22-byte P2PQH check in `PqSignedVote::owner` with:

```rust
let script = vtorrent_script::Script::from_bytes(utxo.script_pubkey.clone())
    .map_err(|_| invalid("PQ vote references an invalid script"))?;
let owner_hash: [u8; 20] = match vtorrent_script::classify_script(&script) {
    vtorrent_script::ScriptType::P2PQH => utxo.script_pubkey[1..21]
        .try_into()
        .map_err(|_| invalid("malformed P2PQH vote script"))?,
    vtorrent_script::ScriptType::P2PQCS { spending_hash, .. } => spending_hash,
    _ => {
        return Err(invalid(
            "PQ vote requires a P2PQH stake or a P2PQCS cold-stake output",
        ))
    }
};
```

Then keep the witness length check, `hash160(witness.public_key) == owner_hash`,
and ML-DSA verification. Return `PqAddress { hash: owner_hash, version: 58 }`.
The P2PQH path is unchanged; a P2PQCS witness matching `staking_hash` fails the
`spending_hash` comparison.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib pq_vote`
Expected: all P2PQH and P2PQCS vote tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/governance.rs
git commit -m "feat(governance): accept P2PQCS cold-key votes"
```

---

### Task 2: Pure P2PQCS vote selection with locked-successor handling

**Files:**
- Modify: `vtorrent-node/src/governance.rs`
- Test: `vtorrent-node/src/governance.rs` (`pq_vote_tests` or a new `pqcs_vote_selection_tests` module)

**Interfaces:**
- Produces:
  ```rust
  pub struct PqcsVoteSelection {
      pub utxo: Utxo,
      pub voting_origin: OutPoint,
      pub voting_value: u64,
      pub voting_origin_height: u32,
  }

  pub fn select_pqcs_vote_utxo(
      utxos: &[Utxo],
      governance: &GovernanceState,
      proposal_id: [u8; 8],
      vote_height: u32,
      min_value: u64,
      min_age: u64,
      timestamp: u32,
  ) -> Result<PqcsVoteSelection>;
  ```

- [ ] **Step 1: Write the failing selection tests**

Add tests covering:
- a plain P2PQCS UTXO whose height is before the proposal is selected;
- a locked successor whose current height is after the proposal is selected
  using `lock.voting_origin_height` and `lock.voting_origin`;
- a lock whose origin is already in `voted_outpoints` returns an error
  containing `"already voted"`;
- no candidate returns an error containing `"no matching"`;
- the largest voting value wins when two contracts are present.

Use `GovernanceState::default()`, insert a `ProposalRecord` with
`created_height`, and insert `VoteLock` entries directly; `GovernanceState`
and `VoteLock` fields are public.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib pqcs_vote`
Expected: compile error / missing function.

- [ ] **Step 3: Implement `select_pqcs_vote_utxo`**

For each UTXO:

1. Reject value below `min_value` or age below `min_age`. Do not cap the age:
   `process_transaction` accepts vote stake older than `max_stake_age`.
2. Resolve `(origin, voting_value, origin_height)`:
   - `governance.locked_utxos.get(&(utxo.txid, utxo.vout))` filtered by
     `vote_height < lock.unlock_height` → `(voting_origin,
     voting_value.min(utxo.value), voting_origin_height)`;
   - otherwise `((utxo.txid, utxo.vout), utxo.value, utxo.height)`.
3. Skip when `origin_height >= record.created_height`.
4. Remember `already_voted` when `record.voted_outpoints.contains(&origin)`.
5. Keep the candidate with the largest `voting_value`.

Return `already voted` if every viable candidate was already voted, otherwise
`no matching P2PQCS contract` if nothing was viable. A missing proposal is an
error.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib pqcs_vote`
Expected: all selection tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/governance.rs
git commit -m "feat(governance): select P2PQCS vote origins"
```

---

### Task 3: Tauri cold-stake governance vote

**Files:**
- Modify: `vtorrent-tauri/src/commands/desktop.rs`
- Modify: `vtorrent-tauri/src/main.rs`
- Test: `vtorrent-tauri/src/commands/desktop.rs` (new test module) or `vtorrent-tauri/src/commands/node/tests.rs`

**Interfaces:**
- Consumes: Task 2’s `select_pqcs_vote_utxo`, `pq_cold_stake_export::load_pq_spending_key`, `build_p2pqcs`, `build_governance_payment_with_auth`.
- Produces:
  ```rust
  pub async fn submit_pqcs_governance_vote(
      state: State<'_, AppState>,
      proposal_id: String,
      choice: String,
      passphrase: String,
      otp_code: Option<String>,
      spending_key_path: String,
      spending_key_passphrase: String,
  ) -> Result<vtorrent_rpc::handlers::governance::SubmitVoteResponse>;
  ```

- [ ] **Step 1: Write the failing command tests**

Seed a regtest chain with a coinbase block containing:
- a P2PQCS output built from a known hot/cold key and the export’s locktime;
- a V… P2PKH output to the wallet’s default address for the payer.

Set the funding block timestamp inside the stake-age window relative to the
wall clock (for example `now - 100_000`), because the command uses
`now_secs()` for the age check. Insert a `ProposalRecord` directly into
`chain.governance.proposals` with `created_height = 2` and `voting_end = 50`,
mine a second empty block so the best height is 2, and set the node handle.
Create the spending-key export with `export_pq_spending_key`. Then test:

- the cold vote loads the export, selects the P2PQCS output, signs with the cold
  key, admits to the mempool, and relays;
- the recorded vote owner is the cold `Q…` address;
- a second vote for the same origin returns an error containing `"already
  voted"`;
- a wrong spending-file passphrase and a wrong wallet passphrase fail before
  building;
- a proposal whose window is closed fails.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri pqcs_governance`
Expected: compile error / missing command.

- [ ] **Step 3: Implement the command**

In `desktop.rs`:

1. Parse `proposal_id`/`choice` exactly as `submit_governance_vote`.
2. Load `load_pq_spending_key(&path, &file_passphrase)`; build the cold
   `PqKeypair`; rebuild the exact P2PQCS script with
   `build_p2pqcs(staking_hash, spending_hash, export.locktime)`.
3. Lock the node and read the proposal. Compute `height = best + 1`; require
   the same open-window checks as the existing vote path.
4. Collect `chain.get_utxos_for_script(&script)` and call
   `select_pqcs_vote_utxo(...)` with the chain params and `now`.
5. Authorize the wallet passphrase/2FA, collect V… payer UTXOs, WIFs, and the
   default address; refuse if no payer UTXO exists.
6. Build `PqSignedVote { vote, outpoint: (selected.utxo.txid, selected.utxo.vout), auth_index: 0 }`,
   sign its digest with the cold key, and call
   `build_governance_payment_with_auth` with the vote script and payer UTXOs.
7. Admit to the mempool, relay via `tx_submit`, record the activity journal, and
   return `SubmitVoteResponse`.
8. Register the command in `main.rs`.

Share the payer selection, admission, relay, and journal code with
`submit_governance_vote` through a private helper if practical; do not change
that command’s behavior.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri pqcs_governance`
Expected: all cold-vote tests pass; the existing governance tests stay green.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/commands/desktop.rs vtorrent-tauri/src/main.rs
git commit -m "feat(governance): add P2PQCS cold-spending-key votes"
```

---

### Task 4: Governance UI cold-vote card

**Files:**
- Modify: `vtorrent-ui/src/hooks/useNode.tsx`
- Modify: `vtorrent-ui/src/pages/GovernancePage.tsx`
- Test: `vtorrent-ui/src/pages/GovernancePage.test.tsx` (create if absent)

**Interfaces:**
- Produces:
  ```ts
  export function submitPqcsGovernanceVote(input: {
    proposalId: string
    choice: 'yes' | 'no' | 'abstain'
    passphrase: string
    otpCode?: string
    spendingKeyPath: string
    spendingKeyPassphrase: string
  }): Promise<{ txid: string; proposalId: string; choice: string }>
  ```

- [ ] **Step 1: Write the failing UI test**

Mock the hook. Render the Governance page, fill the proposal ID, choice,
spending-key path, file passphrase, wallet passphrase, and OTP, then click
“Submit cold-stake vote”. Assert the hook receives all fields and the success
message appears. Assert the existing P2PQH/ECDSA vote buttons still call
`submitGovernanceVote`. In web mode, assert the cold card says the desktop app
is required.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd vtorrent-ui && pnpm test -- GovernancePage.test.tsx`
Expected: missing hook / missing card.

- [ ] **Step 3: Implement the hook and card**

- `submitPqcsGovernanceVote` calls `tauriInvoke('submit_pqcs_governance_vote', ...)`; in web mode throws “PQ cold-stake voting requires the desktop app.”
- Add a separate “Cold-stake vote” card with proposal ID, choice, spending-key
  file, file passphrase, wallet passphrase, and 2FA. Use distinct labels/test
  ids from the existing wallet approval card.
- Show the success txid/message from the response.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cd vtorrent-ui && pnpm test -- GovernancePage.test.tsx`
Expected: all Governance tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useNode.tsx vtorrent-ui/src/pages/GovernancePage.tsx vtorrent-ui/src/pages/GovernancePage.test.tsx
git commit -m "feat(ui): add the cold-stake governance vote card"
```

---

### Task 5: SPV verification for P2PQH/P2PQCS stake proofs

**Files:**
- Modify: `vtorrent-spv/src/spv_chain.rs`
- Test: `vtorrent-spv/src/spv_chain.rs` (`#[cfg(test)]`)

**Interfaces:**
- Produces:
  ```rust
  fn verify_pq_signature(
      coinstake: &crate::stake::Transaction,
      utxo: &crate::stake::SpvUtxo,
  ) -> Result<()>;
  ```
- Dispatch in the stake-proof verifier: `P2PQH`/`P2PQCS` → `verify_pq_signature`;
  `P2CS`/`P2PKH` unchanged.

- [ ] **Step 1: Write the failing SPV tests**

Build a P2PQH fixture and a P2PQCS fixture with ML-DSA auth (use
`PqKeypair::from_seed`). The P2PQCS coinstake scriptSig is `<index> OP_TRUE`;
the output re-locks to the same script. Add tests for:

- valid P2PQH coinstake;
- valid P2PQCS hot-branch coinstake;
- valid P2PQCS cold-branch coinstake with a satisfied timelock and `<index> OP_FALSE`;
- witness at `auth[1]` with `<1> OP_TRUE` verifies (index parsing);
- tampered signature and wrong hash are rejected;
- an unsatisfied cold-branch timelock is rejected;
- a positive-valued redirect to another script is rejected;
- a zero-value marker output is allowed;
- a coinstake that re-locks less than `utxo.value` is rejected.

The existing `make_fixture` is ECDSA/P2PKH-specific; add a small PQ fixture
builder rather than changing it.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-spv --lib pq`
Expected: compile error / missing verifier.

- [ ] **Step 3: Implement the verifier**

Implement:

1. Mirror the engine stack: for P2PQH read the auth index from the **last**
   scriptSig item; for P2PQCS read the branch from the **last** and the auth
   index from the **second-from-last** item. Accept `OP_0`..`OP_16` and
   minimal pushes, and treat any non-zero push as `OP_TRUE` for the branch.
2. Read `auth[index]`; require `PUBLIC_KEY_LEN`.
3. Classify the UTXO script:
   - P2PQH: hash160(pubkey) == script hash;
   - P2PQCS/OP_TRUE: hash160(pubkey) == staking_hash;
   - P2PQCS/OP_FALSE: hash160(pubkey) == spending_hash and the timelock is
     satisfied (`coinstake.lock_time >= locktime`, matching height/time type,
     `header.height`/`timestamp` at or past it, non-final input sequence).
4. Verify `vtorrent_pq::verify_digest` over
   `coinstake.sighash(0, &utxo.script_pubkey)`.
5. For P2PQCS, require every `value > 0` output to equal the UTXO script and
   the re-locked total to be at least `utxo.value`.
6. Dispatch from the stake-proof verifier before the P2CS/P2PKH branches.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-spv --lib pq`
Expected: all new SPV tests and the existing P2CS/P2PKH tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-spv/src/spv_chain.rs
git commit -m "feat(spv): verify P2PQH and P2PQCS stake proofs"
```

---

### Task 6: Documentation and full verification

**Files:**
- Modify: `docs/pq-governance-design.md`
- Modify: `docs/pq-cold-staking-design.md`
- Modify: `docs/post-quantum-migration.md`
- Modify: `docs/mainnet-readiness.md`

- [ ] **Step 1: Update the governance design**

In `docs/pq-governance-design.md`:
- state that a P2PQCS vote is owned by the cold spending key, not the hot key;
- document `submit_pqcs_governance_vote` and the separate UI card;
- describe locked-successor origin handling, duplicate-vote rejection, and
  contract-specific script selection;
- update “Remaining” to remove P2PQCS ownership.

- [ ] **Step 2: Update cold-stake and readiness docs**

- `docs/pq-cold-staking-design.md`: mark the remaining bullets complete and
  describe the cold-vote and SPV paths.
- `docs/post-quantum-migration.md`: update the status paragraph and effort
  table so cold-stake governance/SPV is no longer listed as pending; keep swap
  legs and stage 4/5.
- `docs/mainnet-readiness.md`: update the P2PQCS status sentence.

- [ ] **Step 3: Format and lint**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node -p vtorrent-wallet -p vtorrent-wallet-service -p vtorrent-spv -p vtorrent-tauri --all-targets -- -D warnings
```
Expected: clean.

- [ ] **Step 4: Run backend and UI tests**

```bash
TMPDIR=/tmp/opencode cargo test -p vtorrent-node -p vtorrent-wallet -p vtorrent-wallet-service -p vtorrent-spv -p vtorrent-tauri
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
```
Expected: all pass.

- [ ] **Step 5: Run the workspace gates**

```bash
TMPDIR=/tmp/opencode cargo test --workspace --all-features --lib
TMPDIR=/tmp/opencode cargo test --workspace --all-features
```
Expected: both exit 0. If a known flaky vtorrent-btc repair-lock or
vtorrent-torrent timestamp test fails under parallel load, rerun the specific
test and the workspace gate, and record the flake.

- [ ] **Step 6: Commit**

```bash
git add docs/pq-governance-design.md docs/pq-cold-staking-design.md docs/post-quantum-migration.md docs/mainnet-readiness.md
git commit -m "docs(pq): record P2PQCS governance and SPV verification"
```

- [ ] **Step 7: Confirm no secret artifacts were added**

Run: `git status --short`
Expected: clean.

---

## Self-Review

- **Spec coverage:** Task 1 covers the verifier and cold-key ownership. Task 2 covers locked successors, duplicate votes, and contract-specific selection. Task 3 covers the cold-vote command. Task 4 covers the UI. Task 5 covers both SPV branches, index parsing, timelock, and re-lock. Task 6 covers docs and the full gates.
- **Step scan:** Every task starts with failing tests, then implementation, then a passing run and commit. The selection and SPV tasks name the exact branches and errors.
- **Type consistency:** `PqcsVoteSelection`, `select_pqcs_vote_utxo`, `submit_pqcs_governance_vote`, `submitPqcsGovernanceVote`, and `verify_pq_signature` are defined once and reused.
- **Review Focus:** hot-key rejection (Task 1), locked successor (Task 2), contract selection (Tasks 2/3), duplicate vote (Task 2/3), cold timelock and witness index (Task 5), and zero-value marker (Task 5) each have tests.
- **Proportion:** The plan pins signatures, selection semantics, and test assertions; implementation bodies are left to the engineer except for the verifier dispatch and SPV rule list, which the spec fixes.
