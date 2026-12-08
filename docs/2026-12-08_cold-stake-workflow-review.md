# Cold-stake workflow review — 2026-12-08

**Scope:** P2CS funding attestation, offline spend CLI, P2PQCS library path, and
the daemon/CLI tests on code commit `ba16f3e`.
**Method:** read-only code and design review plus the daemon-backed E2E; no
external audit.

## Verdict

The attestation cryptography and P2CS/P2PQCS script construction are sound: the
signed transcript covers the domain, network, txid, vout, value, script,
block/tip and confirmation state, mempool-spend flag, and issue/expiry times;
version and unknown-field checks fail closed; high-S signatures are rejected.
The P2CS offline spend now derives its value from the real funding transaction,
and the E2E exercises that path against a live daemon.

Both the P2CS and P2PQCS withdrawal paths now have shipped offline callers. The
remaining PQ evidence gap is a daemon-backed funding-to-spend E2E; the CLI test
signs and script-verifies the exact cold-branch transaction offline.

## Findings and disposition

### Critical — attestation-only value could burn the difference

The CLI's optional `--funding-tx` fallback took `value_satoshis` from the signed
attestation. A compromised or buggy pinned attestor could understate a
100,000,000-sat output as 10,000,000; the 10% fee cap and change were then
computed from the lie, while the transaction paid the real remainder as fee.
The `--funding-tx` path already recomputed the value and script from the
transaction.

**Fixed in `bdfa797`:** `--funding-tx` is now required. The CLI always parses
the transaction, checks the txid, vout, and script, and uses
`output.value`/`output.script_pubkey`. The attestation is then checked against
those real terms, so a lying attestation fails the funding comparison.

### Important — the E2E did not exercise the secure path

The readiness text said the CLI derives the value from a transaction matching
the requested txid, but the daemon-backed E2E omitted `--funding-tx` and used
the attestation-only fallback.

**Fixed in `bdfa797`:** the E2E reconstructs the funding transaction from the
existing `GET /api/v1/blockchain/tx/:txid` lookup response, asserts the
reconstructed txid, and passes the serialized transaction to the CLI. It then
completes the same fund → attest → offline sign → broadcast → mine assertion.
No daemon route or release-daemon code was added for the test.

### Important — the wrong-pin subtest was a false positive

The wrong-pin run omitted `--funding-tx`, used `Stdio::null()`, and asserted only
a non-zero exit. It could pass because the confirmation prompt hit EOF or
because the required argument was missing, not because the signature failed.

**Fixed in `bdfa797`:** the subtest now supplies the funding transaction and
pipes `YES` plus the spending passphrase, then asserts the output names the
signature check.

### Important — PQ cold-stake withdrawal had no shipped caller (fixed)

`build_p2pqcs_spend` was exercised only by unit tests; the CLI was P2CS-only and
the Tauri command list had create/import/fund/reveal but no spend command. A
P2PQCS holder could fund a contract but not withdraw with shipped tooling.

**Fixed:** `vtorrent-cli cold-stake spend-pq` loads the encrypted PQ spending
seed, rebuilds the cold ML-DSA key, refuses unless the key derives the exported
`Q…` address, and signs the cold branch with `build_p2pqcs_spend`. It accepts a
raw P2PQCS output or a P2SH-wrapped one with `--redeem-script`, and reuses the
same funding-transaction and attestation checks as the P2CS path.
`cold_stake_pq_offline.rs` exercises both the successful spend (including
script-engine verification of the cold branch) and the key/address mismatch
refusal. A daemon-backed funding-to-spend E2E remains a follow-up because the
daemon RPC does not expose PQ cold-stake funding; the offline test covers the
exact signed transaction and script.

### Minor, open — attestation cross-field consistency

`check_policy` does not enforce `tip_height >= block_height`,
`confirmations == tip_height - block_height + 1`, or an upper TTL bound. This is
the prior Low finding from `docs/2026-11-17_ai-supplementary-review.md` and
remains open. The change belongs in `vtorrent-core`, which is linked into the
daemon, so it is deliberately deferred until the running 168-hour window ends.

### Minor, open — daemon refusal detail

`vtorrent-rpc/src/handlers/cold_stake.rs` maps
`TooFewConfirmations { confirmations, required }` to a static string, contrary
to the design requirement that refusals name values. This is a daemon change and
is deferred with the same window constraint.

### Minor, closed by the Critical fix

The CLI printed “Funding transaction identity is verified” even in
attestation-only mode. With `--funding-tx` required, the statement is now always
true.

## Verification

- `cargo test -p vtorrent-cli --test cold_stake_attestation_e2e` — **PASS**
  (24.1 s debug) against the real daemon funding transaction.
- Release-mode E2E on the fixed code — **PASS** (3.23 s).
- `cargo test -p vtorrent-cli` — **PASS**, including the two new PQ offline
  tests in debug and release mode.
- `cargo fmt --all -- --check` and `cargo clippy -p vtorrent-cli -p vtorrent-rpc
  --all-targets --all-features -- -D warnings` — clean.
- Clean `--no-cache` Docker builds from both `c0cdd27` (P2CS hardening) and
  `218e9da` (PQ withdrawal) produced the **identical** release daemon binary
  `2b77f84fbafbcfc73d552e8d1942df93ad2cb186df3800701f1076a8dd017f2e`,
  matching the running soak image. The CLI/tests/docs changes do not touch the
  daemon source, so the 168-hour window remains valid on `ba16f3e`.

## Merge recommendation

Merge the P2CS CLI hardening and the PQ withdrawal command. The remaining
Minors do not block either offline path and should follow the window rather
than restart it.
