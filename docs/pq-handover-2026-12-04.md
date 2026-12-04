# Handover: post-quantum migration

**For a fresh session. Read this before touching anything.**
Written 2026-12-04. Supersedes nothing; complements `docs/post-quantum-migration.md`.

---

## 1. The mission

v2.0.0 will launch with **native post-quantum authorisation**. The launch date
moved; there is no deadline pressure. The maintainer explicitly chose "delay
launch" over "ship ECDSA and migrate later".

Decisions already taken — do not re-litigate without cause:

| Decision | Value |
|---|---|
| Scheme | **ML-DSA-65** (FIPS 204, NIST category 3), pure PQ — no ECDSA hybrid |
| Address | version byte **58**, stable `Q…` prefix |
| Registry | 58 ML-DSA-65, 59 ML-DSA-44, 60 Falcon-512, 61 SLH-DSA (reserved) |
| Legacy claims | keep ECDSA forever — old keys cannot change |
| Hybrid | rejected: a quantum adversary defeats the ECDSA leg anyway |

## 2. Where everything is

| Thing | Location |
|---|---|
| `main` | `d052238`, clean, 1,438 workspace lib tests green |
| Work branch | `pq-migration`, at `d052238` (no commits yet) |
| Work in progress | branch **`pq-migration`** at `e6c8437` — "wip(pq): transaction auth field, parked mid-design" (pushed; previously a stash) |
| Design doc | `docs/post-quantum-migration.md` (committed, plus edits in the stash) |
| Primitives crate | `vtorrent-pq` (committed, 10 tests, clippy clean) |

To resume:

```bash
cd /home/pnoch/Development/vtorrent-ng
git checkout pq-migration
git log --oneline -1     # e6c8437
```

That commit carries the `auth` field, the scheme registry, doc edits, and the
`auth: Vec::new()` additions across every `Transaction` literal: 29 files,
+396/-15. It is deliberately **not merged**: 10 tests fail, and the message says
why. Because it lives in history, it cannot be lost the way a stash can.

## 3. What is already done and safe

**`vtorrent-pq`** — committed, independent, 10 tests:

- `PqKeypair` from a 32-byte seed; `sign_digest`; `verify_digest`
- `PqAddress` (Base58Check, version 58 → `Q…`), `scheme()` lookup
- `PqScheme` registry
- Length checks before parsing; rejects tampered sigs, wrong digests, legacy
  addresses

Measured on this workspace: **public key 1,952 B, signature 3,309 B, seed 32 B,
verify ~101 µs, sign ~933 µs, keygen ~331 µs**.

The crate is **inert**: nothing in the daemon graph depends on it. A no-cache
image rebuild is still daemon `888ea142…`.

## 4. The blocker you must understand first

A transaction field cannot be added additively. Proven in the stash's
`block.rs`, standalone:

```
no field, bincode round-trip:                     30 bytes  ✅ decodes
#[serde(default, skip_serializing_if)]            30 bytes  ❌ truncates on decode
#[serde(default)]                                 38 bytes  ✅ decodes
```

`skip_serializing_if` makes bincode emit nothing for the field, which it then
cannot read back. So any new field costs at least its length prefix, and:

- **every txid changes**, therefore the **genesis block changes**, therefore
  every hardcoded genesis hash, merkle root and genesis-fixture vector changes;
- **the sighash changes**, because an existing test pins
  `sighash == SHA256(bincode(tx))`.

That is acceptable *only* because the chain has not launched — genesis is
rebuilt, nobody holds balances. Had this shipped post-launch it would be a hard
fork.

## 5. What failed, precisely

With the field added, **10 of 278 `vtorrent-node` tests fail**:

| Test | Why |
|---|---|
| `block::tests::test_sighash_matches_bincode_reference` | reference hashes `bincode(tx)`; the tail no longer matches the hand-written sighash |
| `genesis::tests::test_genesis_hash_constant_matches` | genesis hash moved, as expected |
| `chain::chain_tests::test_transaction_index_tracks_main_chain_and_reorgs` | txids changed, hardcoded expectations |
| `chain::governance_tests::successful_reorg_keeps_common_proposal_and_removes_abandoned_vote` | same |
| 6 × `chain::stake_proof::tests::*` | stake-proof fixtures embed transaction bytes/hashes |

These are **consensus invariants telling you the format moved**, not test
hygiene. Do not "fix" them by relaxing assertions. They are the specification
for the work:

1. Decide whether `sighash == SHA256(bincode(tx))` is retained (then the sighash
   golden must change) or retired (then document why the two diverge).
2. Regenerate the genesis constant and every embedded vector, and say so in the
   commit message.
3. Rebuild stake-proof and transaction-index fixtures from the new format.

**Do this as a deliberate format change**, not by patching failures one at a
time. That was the mistake in the previous session.

## 6. The next session, in order

**Step 0 — write the format spec before code.** `docs/post-quantum-migration.md`
has the sketch; make it exact:

- field order and types for `AuthWitness` and `Transaction.auth`
- how future fields are versioned (the `version` field, not serde tricks)
- which invariants hold (`sighash == bincode` — yes or no) and which are retired
- the genesis/vector regeneration checklist

**Step 1 — `OP_CHECKSIG_PQ`.** Design is in the doc:

```
scriptSig:    <witness index>
scriptPubKey: <20-byte hash160(pubkey)> OP_CHECKSIG_PQ
```

pop index → read `tx.auth[index]` → require `hash160(pubkey) == hash` → verify
signature over the input's sighash. The witness never enters the stack, so
`MAX_PUSH_SIZE = 520` stays intact.

`ScriptEnv` currently has no access to the transaction. Add
`auth: Arc<Vec<PqWitness>>` (cheap to clone) — `ScriptEnv` derives `Default`, so
this is source-compatible.

**Step 2 — consensus params.** `MAX_BLOCK_SIZE` is 1,000,000; a PQ input is
~5.3 KB, so ~190 inputs/block. Decide a weight model before fees are derived.

**Step 3 — wallet, staking, governance, cold-stake, swaps.** Then vectors,
review, soak.

## 7. Environment traps that cost time last session

- **Never `pkill -f <pattern>` when the pattern appears in your own command
  line.** It killed the shell twice and left 2-hour hung test runs. Use
  `pkill -x name` or kill by PID from `ps`.
- **The full `cargo test --workspace --all-features --lib` takes ~25 min** and
  twice hung because of the above. Prefer per-crate runs while iterating;
  `-p vtorrent-node --lib` is ~46 s.
- **`TMPDIR=/mnt/temp/pass15-tests`** — `/tmp` is a 31 GB tmpfs that has hit
  quota. Always set it.
- **`TMPDIR` also affects `cargo test` temp dirs**; the daemon tests use it.
- **Don't trust a green subset**: `cargo test -p X` passing says nothing about
  the workspace.
- **Verify the daemon digest after any change**, especially before claiming the
  soak still covers the release:
  `docker build --no-cache` from `git archive` and compare to `888ea142…`.

## 8. Soak and release state (for context, not action)

- `review-rc23` window: `2026-12-01T23:22:58Z` → `2026-12-08T23:22:58Z`,
  **60 h elapsed**, 2,181/2,181 Prometheus samples, 0 down, 0 restarts.
- Fleet: `review-rc23-1..3`, RPC `25451-25453`, Prometheus `:25473`,
  key `target/review-rc23-secrets/api-key`.
- Observation: `scripts/soak-observe-candidate.sh` with
  `SOAK_WINDOW_START=$(cat /mnt/temp/vtorrent-ng-evidence/rc23/window-start)`.
- **This window is ECDSA-baseline evidence only.** Once consensus changes, the
  release needs a fresh 168 h window on the PQ image.

## 9. Acceptance criteria for "stage 1 complete"

- [ ] `docs/post-quantum-migration.md` contains the exact wire format and the
      invariant decision.
- [ ] `Transaction.auth` round-trips; a v2 fixture with witnesses produces a
      different txid and sighash than the same transaction without.
- [ ] `OP_CHECKSIG_PQ` verifies a valid witness and rejects: out-of-range index,
      hash mismatch, wrong signature length, signature over another input's
      sighash, and a witness reused across inputs.
- [ ] Genesis constant and all affected vectors regenerated in one commit,
      with the old values listed in the message.
- [ ] `cargo test --workspace --all-features --lib` green, clippy clean.
- [ ] Daemon digest recorded, so the next soak can be checked against it.

## 10. Open questions for the maintainer

1. Weight model versus a flat larger `MAX_BLOCK_SIZE`?
2. Minimum fee derived from witness bytes — flat or size-proportional?
3. Staking key rotation as a stopgap — worth building, or skip since PQ removes
   the reason?
4. Does the legacy-claim path need a deadline (the snapshot's claimability
   window) stated in the UI?
