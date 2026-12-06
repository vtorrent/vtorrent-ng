# P2PQCS governance and SPV verification design

**Status: proposed 2026-12-06.** Scope: cold-spending-key governance votes and SPV verification of P2PQCS stake proofs.

## Intent

A P2PQCS contract currently has no governance vote owner and no light-client
stake-proof verification. The contract’s **cold spending key** owns the funds,
so it owns the vote; the hot staking key must not be able to vote for the
contract. The desktop app needs a way to sign that vote from the encrypted
spending-key file without storing the spending seed.

The SPV gap is separate: `vtorrent-spv` verifies P2PKH and P2CS coinstakes but
treats a P2PQCS stake as a generic failure. A light client must verify the hot
ML-DSA witness and the P2PQCS re-lock rule.

## Goals

- `PqSignedVote::owner` accepts a P2PQH stake (staking hash) or a P2PQCS
  contract (spending hash); a P2PQCS hot-key witness is rejected.
- New Tauri command `submit_pqcs_governance_vote` that loads the encrypted
  spending-key file, signs the vote digest, pays from V… UTXOs, and broadcasts.
- Governance UI card for cold-stake voting, Tauri-only.
- SPV `verify_pq_signature` for P2PQH and P2PQCS coinstakes, with the P2PQCS
  re-lock rule.
- Tests and documentation.

## Non-goals

- Hot-staking-key voting for P2PQCS. The cold key owns the vote.
- Changing the vote payload, digest, tally, thresholds, or lock duration.
- SPV state-transition proofs; the existing `add_pos_header` fail-closed
  behavior remains.
- RPC hot-wallet voting or swap legs.
- Persisting the cold spending seed in the wallet.

## Constraints

- The `VTRV3` payload and `PqSignedVote::digest` are unchanged. The witness
  stays at `auth_index 0`; the transaction inputs are authorised separately.
- The P2PQCS vote outpoint is referenced, not spent. Governance locks the
  outpoint; the contract remains staked subject to that lock.
- The spending seed exists only in the encrypted export. The vote command
  decrypts it per request, signs, and drops it; it is never persisted or
  returned.
- The payer V… inputs still require the wallet passphrase and 2FA. The
  spending-key file has its own passphrase.
- SPV must mirror the node’s coinstake rule: P2PQCS uses the hot branch
  (`<0> OP_TRUE`), the witness must hash to `staking_hash`, and all value must
  re-lock to the same P2PQCS script.

## Approaches considered

1. **Separate cold-vote command (chosen).** Add
   `submit_pqcs_governance_vote` and a dedicated Governance UI card. The
   existing `submit_governance_vote` path is untouched; the new command shares
   payer selection, auth, admission, and broadcast through an internal helper.
2. **Extend `submit_governance_vote` with optional spending-key arguments.**
   Smaller surface, but nullable secrets and a changed hot path.
3. **Backend/CLI only.** Smallest UI, but the feature is not usable from the
   desktop app.

## Governance verifier

`PqSignedVote::owner` classifies the referenced UTXO:

```rust
match classify_script(&Script::from_bytes(utxo.script_pubkey.clone())?) {
    ScriptType::P2PQH => {
        owner_hash = utxo.script_pubkey[1..21].try_into()?;
    }
    ScriptType::P2PQCS { spending_hash, .. } => owner_hash = spending_hash,
    _ => return Err(...),
}
```

It then requires `hash160(witness.public_key) == owner_hash` and verifies the
ML-DSA signature over `self.digest(genesis)`. The returned `Q…` address is the
owner hash, so a P2PQCS vote is attributed to the cold spending address. A
witness matching the contract’s `staking_hash` fails the spending-hash check.

P2PQH behavior is unchanged. P2CS, P2PKH, and non-cold-stake scripts remain
invalid for `PqSignedVote`.

## Cold-vote command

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

Flow:

1. Parse `proposal_id` and `choice` exactly as `submit_governance_vote`.
2. Load the spending export with `pq_cold_stake_export::load_pq_spending_key`,
   build the cold `PqKeypair`, and compute `hash160(public_key)`. Reject a
   mismatched spending address with the loader/restore rules.
3. Open the node and proposal; require the same voting window as the existing
   vote path.
4. Rebuild the exact P2PQCS script from the export’s staking address,
   spending address, and locktime (also verifying the staking address), then
   use `chain.get_utxos_for_script(script)` rather than scanning by spending
   hash. This keeps a cold key that backs two contracts attached to the
   contract named by the file.
5. For each candidate, resolve the voting origin exactly as `record_vote`
   does: if the UTXO is still vote-locked at the vote height, use its
   `voting_origin`, `voting_value`, and `voting_origin_height`; otherwise use
   the UTXO’s own outpoint/value/height. Require the origin height to be before
   the proposal’s creation, the stake value to be at least the minimum, the age
   to be at least the minimum (governance does not cap vote-stake age), and the
   origin not to be in `record.voted_outpoints`. Also reject an origin that
   already has a pending vote in the mempool. Select the largest valid voting
   value. If none matches, distinguish “no matching contract” from “already
   voted”.
6. Authorize the wallet passphrase/2FA, collect V… payer UTXOs, WIFs, and the
   change address.
7. Build `PqSignedVote { vote, outpoint, auth_index: 0 }` using the current
   unspent contract outpoint, sign `signed.digest(genesis)` with the cold key,
   and build the vote transaction with `build_governance_payment_with_auth`
   from the V… payer UTXOs.
8. Admit to the mempool, relay via `tx_submit`, record the activity journal,
   and return `SubmitVoteResponse`.

The payer/auth/admission/broadcast body is shared with the existing PQ vote
command through a private helper. The existing P2PQH and ECDSA fallback paths
are not modified.

## SPV verification

Add to `vtorrent-spv/src/spv_chain.rs`:

```rust
fn verify_pq_signature(
    coinstake: &crate::stake::Transaction,
    utxo: &crate::stake::SpvUtxo,
) -> Result<()>;
```

Rules:

- Classify `utxo.script_pubkey` as `P2PQH` or `P2PQCS`.
- Mirror the engine’s stack order, not fixed scriptSig positions. The node’s
  `OP_IF` pops the top (last) scriptSig item; `OP_CHECKSIG_PQ` then pops the
  expected hash and the next top.
  - `P2PQH`: the last scriptSig item is the auth index.
  - `P2PQCS`: the last item is the branch (`OP_TRUE` hot, `OP_FALSE` cold); the
    second-from-last item is the auth index.
  - Accept non-canonical extra items exactly as the stack order dictates; a
    scriptSig such as `<0> OP_FALSE OP_TRUE` takes the hot branch.
- Read `coinstake.auth[index]`, not a hardcoded `auth[0]`. The node’s
  `OP_CHECKSIG_PQ` uses the pushed index, so a producer may legally use a
  witness other than the first.
- The witness public key must be `PUBLIC_KEY_LEN`, and `hash160(public_key)`
  must match:
  - the P2PQH script hash, or
  - the P2PQCS `staking_hash` on `OP_TRUE`, or
  - the P2PQCS `spending_hash` on `OP_FALSE`.
- The node permits a cold-branch P2PQCS coinstake when the cold key is
  available and the timelock is satisfied. SPV must mirror that: on `OP_FALSE`,
  require `coinstake.lock_time >= locktime`, matching height-vs-time type, the
  containing header’s `height`/`timestamp` at or past the locktime, and a
  non-final input sequence.
- Verify the ML-DSA signature over
  `coinstake.sighash(0, &utxo.script_pubkey)`. The SPV transaction mirror
  already carries `auth`, so the sighash is bit-identical to the node.
- For P2PQCS, apply the P2CS re-lock rule: every output with `value > 0` must
  pay the same P2PQCS script, and the re-locked total must be at least
  `utxo.value`. Zero-value outputs are exempt, matching the node’s marker
  rule.

Dispatch in the stake-proof verifier: P2PQH/P2PQCS go to
`verify_pq_signature`; P2CS and P2PKH keep their current paths.

## UI

The Governance page gets a “Cold-stake vote” card:

- proposal ID, choice, spending-key file path, file passphrase, wallet
  passphrase, and 2FA code;
- a vote button that calls `submitPqcsGovernanceVote`;
- a note that the spending seed is decrypted only for this vote and never
  stored;
- web mode shows “PQ cold-stake voting requires the desktop app.”

The existing proposal row vote buttons remain the P2PQH/ECDSA path. The new card
is separate so a user cannot accidentally route a P2PQH vote through the cold
key or vice versa.

## Tests

Governance:

- cold P2PQCS key records a vote and returns the cold `Q…` owner;
- the P2PQCS hot key is rejected;
- tampered cold signature is rejected;
- P2PQH vote behavior is unchanged.

Tauri:

- cold vote loads the export, rebuilds that export’s P2PQCS script, signs,
  admits, and relays;
- a locked successor uses its `voting_origin`/`voting_origin_height` and votes
  even when the current UTXO height is above the proposal’s creation height;
- an origin already in `voted_outpoints` is a clear “already voted” error;
- one cold key backing two contracts votes with the contract named by the
  export, not the largest contract sharing the key;
- wrong spending-file passphrase and wrong wallet passphrase are rejected;
- no matching P2PQCS contract is a clear error;
- wallet 2FA is required and replay is rejected;
- the existing `submit_governance_vote` tests stay green.

SPV:

- a P2PQCS coinstake with a valid hot witness verifies;
- a valid cold-branch P2PQCS coinstake with a satisfied timelock verifies;
- a witness index other than 0 is read from the scriptSig and verified;
- tampered auth, wrong staking/spending hash, and an unsatisfied cold timelock
  are rejected;
- a zero-value marker output is exempt from the re-lock rule, while a positive
  redirect or a burn is rejected;
- P2PQH and the existing P2CS/P2PKH tests stay green.

UI:

- the cold-vote card calls `submitPqcsGovernanceVote` with the file and wallet
  credentials;
- web mode shows the desktop-only error;
- the existing P2PQH/ECDSA vote path is unchanged.

## Documentation

Update `docs/pq-governance-design.md` (P2PQCS cold-key ownership, new command),
`docs/pq-cold-staking-design.md` (remove the remaining bullets), and
`docs/post-quantum-migration.md` / `docs/mainnet-readiness.md` status.

## Risks

- The spending-key passphrase crosses IPC for the vote request. It is
  zeroized in the backend and never stored; the spending seed itself stays in
  the encrypted file.
- A P2PQCS vote locks the contract outpoint. The staking engine must continue to
  honor the governance lock; the existing `is_utxo_locked` check covers it.
- SPV verification must mirror both P2PQCS branches, the scriptSig witness
  index, the cold timelock, and the re-lock rule, or a light client could
  reject a node-valid block or accept a node-invalid one.
