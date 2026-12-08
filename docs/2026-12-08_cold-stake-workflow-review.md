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

One scope gap remains: **P2PQCS withdrawal has no production caller**. PQ
cold-stake contracts can be created, imported, and funded by the desktop app,
and `build_p2pqcs_spend` is implemented and unit-tested, but neither the CLI nor
the Tauri command surface can spend one. That is a separate release decision,
not a P2CS attestation defect.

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

### Important, open — PQ cold-stake withdrawal is library-only

`vtorrent_wallet::tx_builder::build_p2pqcs_spend` is exercised only by unit
tests. `vtorrent-cli cold-stake spend` is P2CS-only, and the Tauri command list
has create/import/fund/reveal commands but no spend command. A holder of a
P2PQCS contract can therefore fund it but cannot withdraw with shipped tooling.
This is tracked separately in `docs/mainnet-readiness.md`.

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
- `cargo test -p vtorrent-cli` — **PASS**.
- `cargo fmt --all -- --check` and `cargo clippy -p vtorrent-cli -p vtorrent-rpc
  --all-targets --all-features -- -D warnings` — clean.
- A clean `--no-cache` Docker build from `c0cdd27` produced the **identical**
  release daemon binary
  `2b77f84fbafbcfc73d552e8d1942df93ad2cb186df3800701f1076a8dd017f2e`,
  matching the running soak image. The CLI/tests/docs changes do not touch the
  daemon source, so the 168-hour window remains valid on `ba16f3e`.

## Merge recommendation

Merge the P2CS CLI hardening. Keep the PQ withdrawal gap open as a launch-scope
decision before the release tag. The remaining Minors do not block the P2CS
path and should follow the window rather than restart it.
