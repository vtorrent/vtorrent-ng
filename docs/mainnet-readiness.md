# vTorrent 2.0 — Mainnet Readiness Checklist

> **Status:** Pre-launch. This document tracks everything required before
> announcing mainnet. Items are grouped by owner (code vs. infrastructure vs.
> operations). Check items off as they complete.

## 1. Code & Consensus Verification

**BTC wallet-state gate:** A missing BTC state file, a pre-v3 file, or an
unknown future version is refused. The daemon can create a first v3 file only
with the explicit `--btc-attest-new-seed` operator assertion, which states that
the seed has no prior BTC history and no outstanding sends or swaps. Legacy
recovery uses `btc-state-stage stage` → `archive` → `promote`, where `promote`
requires the archive to match the staged copy byte-for-byte, the operator to
confirm isolation, ownership, that no sends or swaps are outstanding, and that
the archived copy is complete, and the SHA-256 of the exact archive reviewed.
Neither command can verify those assertions. Mainnet promotion is hard-disabled
pending independent review; regtest promotion remains for testing. The desktop
creates both network state files when it generates a wallet, before publishing
the wallet file, so no separate authorization or consumption step exists.
Wallet state is protected by an OS-level single-writer lock; a second writer is
refused when it cooperates with the same lock path. This is an advisory local
lock: it does not coordinate copied seeds or state on other hosts, direct file
writes, or a process with permission to replace the lock file. Restrict write
access to the data directory, never remove a lock file while a wallet may be
running, and do not run multiple copies of the same BTC seed independently.

BTC state opening records initialization separately from the state file. If the
state disappears while the record remains, even `--btc-attest-new-seed` refuses
to recreate it. Losing or restoring both files from an old backup can still erase
that evidence and requires operator-led recovery; do not re-attest a used seed.

**Torrent incentive spend cap:** automatic payments are bounded per process by
`--torrent-incentive-budget-sats` (default 10 VTR) and per payment by
`--torrent-incentive-payment-cap-sats` (default 1 VTR). Larger obligations are
paid in successive transactions as earlier ones confirm. The cap bounds
principal only; network fees are additional. A payment remains an outstanding
debt until six confirmations; a shallow reorg keeps it pending, and a
transaction missing from both chain and mempool stays pending rather than being
re-paid, because the original can still be mined. An operator must resolve a
permanently stuck transaction. The staking loop skips any coin a mempool
transaction already spends, so a node cannot invalidate its own incentive
payment with its next coinstake. The payment builder refuses to spend the last
staking-eligible UTXO: a node that both stakes and pays incentives must keep a
second spendable coin, or its payments fail closed until one is funded. Receipt-backed accounts are journaled to
`incentive-journal.jsonl` (0600, fsynced) as receipts and settlements arrive;
the journal is replayed at startup, converted to payable debt, and paid. Signed
payment transactions are written to `incentive-payment-intents.json` before
broadcast; startup confirms, rebroadcasts, or safely releases each reservation.
The legacy periodic `incentive-live.json` snapshot is **no longer imported**:
its debts were renumbered on merge, so a stored payment intent could resolve to
a different debt. Startup fails closed while the file exists; verify
`incentive-ledger.json` and `incentive-journal.jsonl`, then archive or remove
it. Bytes transferred after the last peer receipt are not receipt-verified and
are not recoverable after a crash. Session eviction and `remove_torrent` refuse
while debt or an in-flight payment exists.

**Inbound torrent seeding:** off by default. After a restart, start the daemon
with `--torrent-listen` and unlock the wallet to resume saved sessions.
BEP-10 is required, but
BEP-10 alone does not pay: a client that never sends a `ut_vtr_receipt` can still
download, so the payment is voluntary after the fact. Keep an upload limit and
treat `vtr_earned_satoshis` as an estimate until the wallet receives payment.
`--torrent-listen` opens
`--torrent-listen-addr` (default `0.0.0.0:22630`) to inbound peers, and a
completed torrent is registered for serving when the download finishes. Use
`--torrent-announce-port` for a manually forwarded public port. With UPnP,
the seeder advertises the gateway's assigned port to HTTP trackers. See
[inbound seeding](torrent-seeding.md) for setup and discovery limits. The seeder
re-hashes every piece against the metainfo before its first block is sent, only
answers info-hashes it holds, caps concurrent connections
(`--torrent-max-connections`, default 32), honours the upload limiter and the
seed-ratio target, and signs a bandwidth receipt per connection with the hot
wallet once it is unlocked. Without an unlocked wallet it uploads bytes that no
peer running this software can verify or pay for, so unlock before serving. Do
not enable it for content you are not entitled to distribute.

**Desktop backup restriction:** A backup contains the encrypted wallet only.
BTC state, swap recovery records, cold-stake registries and keys, and activity
history are excluded; the user must preserve those files separately. Restore
writes only `wallet.vtr` and leaves recovery files untouched. Restoring over an
existing wallet requires confirmation and, for a 2FA wallet, locked wallet, or
mismatched active wallet path, the current wallet passphrase and 2FA code if
enabled. A successful overwrite keeps a private rollback copy of the previous
wallet under `backups/pre-restore-*.vtr`. Restore also refuses a destination
with an existing swap directory or cold-stake registry, to avoid pairing it
with a different wallet. Preserve such data for reviewed recovery. Wallet-only
bundles remain restorable to a destination without those records. These locks
are advisory and do not protect against non-cooperating writers or state copies
on other hosts.

Manual recovery of those records follows `docs/desktop-recovery-runbook.md`.
There is no in-app override: the runbook requires a stopped node, a full
snapshot, two-person review, and an explicit decision for each record.

- [x] **Genesis block verification**: hash `36ca792aa45ca7850f2789ff2e62ec13e91bd5f2770d6fea8df81bc2da1da8f8`
      (`utxo_root 65185f8a5c055c17bf7053c6b6c42993565bb5586689a8508017005b842f9105`)
      verified via RPC + `test_snapshot_sum_matches_documented_supply` + `test_snapshot_binary_roundtrip`.
      A standalone Python verifier (`scripts/verify-genesis.py`) independently
      parses the snapshot, validates Base58Check prefix 70, rebuilds both
      genesis transactions, and recomputes the txids, merkle root, UTXO root,
      and block hash. It matches the Rust values and runs in CI. A second
      independent human or party review is still desirable.
      See `docs/consensus-parameters.md`.
- [x] **Consensus parameter sign-off**: all values frozen and documented in
      `docs/consensus-parameters.md` (network magic, ports, address/WIF prefixes,
      PoS rules, genesis hash, snapshot totals).
- [ ] **Post-launch checkpoint published and required for new nodes**: after
      height 10,000, publish `HEIGHT:HASH` from two agreeing seeds in
      `docs/checkpoints.md` and start seeds/new nodes with
      `--checkpoint HEIGHT:HASH`. This closes long-range from-genesis forgery;
      block spacing alone does not. See `docs/mainnet-launch-runbook.md` §4.7.
- [x] **Network magic + port freeze**: magic `0x56 0x54 0x52 0x58` ("VTRX"),
      P2P 22526, RPC 22527 (daemon defaults to 22525). See
      `docs/consensus-parameters.md`.
- [x] **Address/WIF prefix audit**: prefix 70 (`V...`) + WIF 198 (`7...`)
      verified end-to-end via wallet import + send + claim on soak. See
      `docs/consensus-parameters.md`.
- [x] **Script engine differential testing**: 65 script-engine tests covering
      all implemented opcodes (P2PKH, OP_IF/NOTIF/ELSE/ENDIF, VERIFY, arithmetic,
      stack ops, CLTV/CSV, OP_SIZE, OP_NEGATE/ABS/NOT, OP_ADD/SUB, alt-stack,
      2DUP/2DROP, IFDUP, OVER/ROT/SWAP). Fuzz marathon: 11.4B execs, zero crashes.
- [x] **Long-run fuzzing**: 25h continuous (90001s) on all four targets
      (`fuzz_script_engine`, `fuzz_p2p_codec`, `fuzz_tx_deser`,
      `fuzz_btc_psbt`), 2026-08-24→25 — 11.4B / 41.7B / 4.7B / 3.1B
      executions respectively. Zero crashes, zero artifacts.
- [x] **Benchmark regression gate**: `scripts/bench-gate.sh` + 23 committed
      baselines in `vtorrent-node/benches/baselines/`; CI measures the previous
      and current revisions on the same runner to avoid cross-host timing noise,
      then remeasures once before confirming a threshold breach.
- [x] **Genesis bootstrap path**: height-1 bootstrap claim block defined and
      tested; `POST /api/v1/blockchain/bootstrap` mines it. Genesis has no
      stakeable UTXO, so this is the only way a fresh chain begins staking.
      See `docs/superpowers/specs/2026-09-21-genesis-bootstrap-and-stakeable-script-design.md`.
- **Toolchain:** the release image builds with `rust:1.92-slim`, pinned by digest in
  `docker/Dockerfile`. Note that 1.92 produces different daemon bytes than 1.90 for identical
  source, so a 1.90 soak image does not cover a 1.92 build. See
  `docs/toolchain-192-binary-identity.md`.
- [x] **1.92 image coverage: fresh window running.** The maintainer chose to keep the 1.92 image
  rather than record an equivalence waiver. `review-rc21` (daemon `26a0bcd7…`) ran for three hours
  and was superseded by `review-rc22` (adding `/health`), which was in turn superseded by
  `review-rc23` (`2026-12-01T23:22:58Z` → `2026-12-08T23:22:58Z`) for an isolation fix in the P2P
  dial loop. Current window: `vtorrent/node:rc23`, daemon `888ea142…`, SHA `52d1c9d`.
  `review-rc15` remains source-level evidence for the 1.90 build only.
  See `docs/release-candidate-rc23.md`.
- [ ] **RC18 frontier AI review**: record the exact-SHA security review and findings disposition under the [RC18 review policy](release-candidate-rc4.md#review-policy-for-200). The maintainer waived independent human review for this release only. The release-evidence review alone does not close this item.

## 2. Testnet Soak

**BTC retained-history blocker:** A wallet refuses to scan when its recorded
birthday is older than the retained header floor, because history below that
floor cannot be reconstructed. The balance stays hidden rather than showing an
incomplete result, and `BtcWalletHistoryUnavailable` raises a critical alert.

Most reorgs no longer reach that guard. The wallet keeps a sparse undo journal —
the outputs each scanned block added and removed, with each removed output's
prior reservation state — persisted inside the UTXO file so one save commits the
set, the cursor, and the journal together. A reorg the journal covers is rewound
to the fork in seconds instead of rescanned from the floor; the balance stays
hidden only until the short post-fork scan finishes, no alert fires, and the
wallet is never spendable mid-rollback. An uncovered reorg with
`birthday >= floor` still takes the full rescan, which is lossless because
nothing the wallet can hold predates the floor. Only `birthday < floor` — a reorg
the journal cannot rewind *and* a wallet that may have used history below the
retained floor — raises the critical alert.

Scope is live-process only. A restart clears the chain cache and with it the
journal, so startup recovery is unchanged and a first scan still starts from the
retained floor.

A wallet that has never scanned has no earlier history to lose: it adopts the
retained floor as its birthday and scans from there, so a fresh installation is
not blocked. The remaining exposure is a wallet that genuinely holds funds below
the floor, which needs `--btc-header-retention 0` (unbounded) or a birthday
below the funding height, plus a complete rescan. Unbounded retention raises
memory and scan cost, so this stays a launch concern rather than a resolved gate.

> **Run 2 started 2026-09-03 UTC** — fresh consensus-v3 volumes on the dev
> workstation using `docker/testnet/docker-compose.yml` (3 isolated regtest
> nodes, node1 staking 500 VTR with 60s fast-regtest maturity). The previous
> run used pre-v3 persisted blocks and does not count toward this window; its
> volumes are retained with the `pre-v3-58b256c` suffix. Check daily with
> `scripts/soak-status.sh`; Grafana at http://localhost:3300 with the
> `GRAFANA_ADMIN_PASSWORD` from `docker/testnet/.env`.

The 2026-09-08 node3-only canary restart and its availability interruption are
recorded in [the soak operations log](soak-log.md). The three-node continuous
window is not signed off by those drills. Node2 and then node1 subsequently joined
node3 on the versioned release image. Node1's staking-aware upgrade and wallet
recovery are recorded separately in the operations log; the seven-day soak remains
pending. Node3 subsequently received the sync-status fix as a separately recorded
canary, followed by node2 after green CI and an hour of recorded canary health.
Node1 subsequently joined the same release after another green CI gate and
recorded follower observation. All maintenance interruptions remain excluded
from uninterrupted soak measurements.

**Soak provenance policy (2026-11-07).** The 168-hour clock belongs to the
commit that actually ships, not to whatever is HEAD while work continues. A code
change restarts it; a fleet run on a superseded commit is evidence, not a gate.
Where a delta is narrow and covered by deterministic tests, the longer run on the
predecessor still counts for the byte-identical components it exercised, and the
delta gets its own targeted evidence. The sign-off therefore names the commit the
window ran on, and that commit must equal the release commit.

**Scope of the gate (2026-11-30).** The window gates the release *tag*, not
development. Merging test, documentation, or CI changes does not wait for a soak
to finish; only a change to the shipping daemon binary puts the release image
back under a fresh window. Development uses `scripts/test-fast.sh` (about four
minutes) for the inner loop and the full suite before a push — see
`docs/testing/README.md`. When a shipping delta lands, start its window and keep
developing; the release waits for the window, nobody else does.

- [x] **3+ node Docker testnet** (`docker/testnet/docker-compose.yml`) ran
      **≥7 days and PASSED** — window `2026-09-29T13:36:22Z` →
      `2026-10-06T13:36:22Z` (+169 h): 3/3 nodes agreed on height (33677) and
      tip hash, 0 reorgs, 0 ERROR/panic, 0 restarts, Prometheus 10002/10002
      samples/node with 0 gaps, memory 152–162 MiB (under the 220 MiB budget).
      See `docs/soak-log.md` 2026-10-06 sign-off. *(Mechanics
      verified 2026-08-30: 3 nodes mesh, faucet mints persist across
      restarts, mesh self-heals after node restart. Fresh v3 run produced and
      propagated PoS block `a6b2a648…fab20` at height 2, then replayed it from
      node2's persistent store after restart; all three tips converged. The
      7-day window restarted 2026-09-03. A staking allocation fix deployed
      2026-09-04 reduced node1 from 207.7 MiB to 61.6 MiB after six kernel
      hits; the continuous-window check remains pending.)*
- [x] **Post-upgrade 7-day soak (run 7)** — fleet rebuilt to
      `vtorrent/node:batch-e7691fb` (code commit `e7691fb`) on 2026-10-21.
      Window started `2026-10-21T02:47:54Z` and ended
      `2026-10-28T02:47:54Z`. Run 6 ended early at this rebuild. Daily
      observations are automated by `scripts/soak-daily.sh` and recorded in
      `~/.local/state/vtr-soak/observations.md`. Initial state: 3/3 nodes at
      height 54,123, same tip, staking, 0 errors/restarts, `syncing=false`.
      Signed off 2026-10-28T03:44Z: 168 h, height 64,086, 3/3 same tip, 9,968
      blocks, max cadence 62 s, zero slow blocks, 10,135/10,135 Prometheus
      samples per node, zero errors or restarts, 9,971 blocks staked. BTC SPV
      was disabled on this fleet; the release fleet still needs rebuilding from
      the final reviewed source with BTC SPV enabled. The fleet runs `e7691fb`,
      which includes the reorg-safe
      BTC wallet state, durable cold-stake script registry, zeroized WIF
      responses, and the WebSocket token cap; the review candidate `70ea7b9`
      adds the Playwright browser E2E setup, the Vite dev-origin CORS
      allowance, the Tauri path capability fix, the durable cold-stake registry
      persistence fix, the desktop restart/persistence parity fixes, the
      wallet-path confinement, import overwrite guard, version bump, IPC error
      surfacing, and staking ownership warnings, and the live desktop journey,
      restart, and BTC discovery evidence. The frontier-model review's ten findings and three follow-up concerns are addressed across `61f4be4`, `cb765ce`, `f272e64`, `3975693`, `6f82b63`, `07a6881`, `326ce27`, `39da204`, `afe5974`, and `2287026`; verified 2FA enrollment, the torrent control availability, the reviewed send quote, verified encrypted backup and restore, the guided swap workspace, the staking readiness assistant, the activity and recovery center, the cold-stake delegation wizard, node settings and diagnostics, torrent controls and reward accounting, and navigation grouping and accessibility improvements, the external review remediation, the activity journal, and the icon-label audit are in `70ea7b9`. The external review should verify them.
- [~] **Release-candidate 168 h soak with BTC SPV enabled** — final candidate
      `6a49727`, image `vtorrent/node:release-candidate-6a49727`, window
      `2026-11-13T19:20:15Z` → `2026-11-20T19:20:15Z`. Three nodes, allocator
      variables pinned, two nodes staking, BTC mainnet SPV, Prometheus on
      `:23973` with 16 healthy rules. **Retired/superseded; this window does not count.**
      The prior `b729e36` fleet was retired at height 2,503 with zero BTC scan
      errors and no alerts; its evidence remains at `/tmp/opencode/release-b729e36/`
      but does not cover this candidate. Later commits are not covered by this
      window; the shipping image needs its own full window.
- [~] **Pass-9 candidate window (`22056d4`)** — image
      `vtorrent/node:22056d4` (ID
      `sha256:390da969fab0e254f38cbc6bbb4bd85d76a5c5d4e376d6e174f994d66e147b9b`),
      window `2026-11-23T06:26:05Z` → `2026-11-30T06:26:05Z`, three nodes,
      restarts 0, heights agree, Prometheus 3/3. In progress. The first live
      torrent paid 585,937 sats (height 4) and node3 staked 10 blocks with the
      200 VTR principal preserved. A second torrent's manual DELETE reproduced
      the unsettled-account removal residual; the live multi-peer split was
      not repeated (single-peer race), so the pass-8 split remains the
      multi-peer proof. The `review-ef1d1a1` window is retired and does not
      count. The manual-removal residual is fixed in pass 10; this pass-9
      window is retired and does not count. Sign-off requires manual evidence
- [~] **Pass-10 candidate window (`d376506`)** — retired by pass 11; its
      168-hour window does not count. The live evidence remains in
      `docs/soak-log.md` and `docs/2026-11-23_ai-supplementary-review-pass10.md`.
- [~] **Pass-11 candidate window (`e091936`)** — **retired by pass 13; does
      not count.** Image `vtorrent/node:e091936` (ID
      `sha256:7449a432d9cc4760fdcc4ac4e4f8bea249c13376035fed24452d2174ad82a589`),
      window `2026-11-23T14:30:53Z` → `2026-11-30T14:30:53Z`. The live DELETE
      was refused 184 times while the 585,937-sat debt was outstanding, then
      succeeded after settlement; node2 served the full transfer. The live
      transfer was single-seeder (node1's locked wallet returned the raw
      empty-address error); the pass-8 split remains the multi-peer proof.
      Correction: the payment paid the **1,000-sat** fee floor, not zero, and
      spent the 200 VTR stake output `85a4…:1`, resetting its age. The
      `review-d376506` window is retired. See `docs/soak-log.md` 2026-11-23 and
      `docs/2026-11-23_ai-supplementary-review-pass11.md`.
- [~] **Pass-13 candidate window** — **retired by pass 14; does not count.**
      Image `vtorrent/node:80f9eef` (ID
      `sha256:637002a7da23217d7cd276b2b5dfaf74b9e16280abb122a5707297f7ff56dd84`),
      extracted binary
      `37e9d585ca450968d585aa6c48f7fec2fa0bde918bce582cdc9074429cd56f90`,
      window `2026-11-24T13:33:00Z` → `2026-12-01T13:33:00Z`. It was interrupted
      by a host Docker snap auto-refresh and then invalidated by the pass-14
      code changes.
      The observation helper checks 5-minute `up` samples, down samples, and
      coverage gaps, and an hourly watchdog alerts if the observation is stale.
      See `docs/2026-11-24_ai-supplementary-review-pass13.md` and
      `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/WINDOW-RESTART.md`.
- [~] **Pass-14 candidate window** — **retired by pass 15; does not count.**
      Image `vtorrent/node:a0724dd` (ID
      `sha256:569c59327deb126387ebde1decd96bce2689418283862c2162c6eca26803e658`),
      binary `d89ba0886eeab563b253c6a66d7512ca1e2d94688736a61816e95f2c08c26e3c`,
      window `2026-11-24T17:14:00Z` → `2026-12-01T17:14:00Z`. In progress; the
      observation helper checks 5-minute `up` samples, down samples, and
      coverage gaps, and an hourly watchdog alerts if the observation is stale.
      See `docs/2026-11-24_ai-supplementary-review-pass14.md`.
- [~] **Pass-15 predecessor (supporting evidence only)** — image `vtorrent/node:be78829` (ID
      `sha256:fa0856a025bba41c5a9d54140c3471fb67d732a9259e603d2fb069a853815f99`),
      binary `58462cc05ab1877264736734699d974d1c9e7396ea5ae988a626e3b504fede5f`,
      window `2026-11-25T01:19:30Z` → `2026-12-02T01:19:30Z`. In progress; the
      observation helper checks 5-minute `up` samples, down samples, and
      coverage gaps, and an hourly watchdog alerts if the observation is stale.
      See `docs/2026-11-25_ai-supplementary-review-pass15.md`. This window
      replaces `review-a0724dd`; do not count any earlier window.
- [ ] **RC23 exact-image soak**: `docs/release-candidate-rc23.md` (window `2026-12-01T23:22:58Z` to `2026-12-08T23:22:58Z`).
- [x] **Public testnet launch kit**: VTRP profile, seed-hosted faucet (V… and
      Q… drips), 5-second producer, desktop join/faucet, chain-epoch reset,
      proxy allowlist, runbook, and two-node smoke. See
      `docs/public-testnet.md` and `scripts/smoke/public-testnet.sh`. The
      public testnet is live at `seed3.vtorrent.org:23526-23528` with the
      faucet at `https://seed3.vtorrent.org/api/v1/testnet/faucet` (deployed
      2026-12-09); `testnet.json` carries the seeds and URL.
- [~] **Final daemon 168 h soak** — **running on `bf0c6800`**.
      Window `2026-12-13T02:19:42Z` → `2026-12-20T02:19:42Z`; fleet
      `release-bf0c6800` (torrent listener enabled), evidence
      `target/release-bf0c6800` (persistent). The first evidence block agreed
      at height 31 with all three nodes BTC-synced at 979,912, every raw
      30-second scrape present, and zero restarts. `release-c9e62745` and
      `release-f516e240` were retired when the daemon changed; the
      `release-49ffbc7b` window was retired when the catalog archive became
      configurable; the `release-9a1a24ba` window for the governance
      stake-reserve fix; the `release-f4780b5b` window for the resoak feature
      batch; the `release-6db444ae` window for the single-file layout bug.
      Candidate image `vtorrent/node:release-bf0c6800`
      (`sha256:c72f658659e38939e03a396850a0a79533527a6ea6a07acf811a32f264e89210`),
      daemon `b608aef5…`, code `bf0c6800`. No shipping-daemon change may land
      during the window. See `docs/soak-log.md` 2026-12-13.
- [x] **Staking soak**: at least one node staked continuously and produced
      blocks at the expected ~60s average over the full 7-day window
      (`2026-09-29T13:36:22Z` → `2026-10-06T13:36:22Z`): node1 staked 1441
      blocks this run, median block interval 61s, 0 errors/restarts. See
      `docs/soak-log.md` 2026-10-06 sign-off.
- [x] **Cold-stake spend recovery**: the two-daemon test funds a P2CS output,
      confirms it, signs a spend offline from the encrypted spending-key
      export, broadcasts it, mines it, and verifies both nodes agree on the
      withdrawal. The offline CLI path is in
      `docs/cold-staking-p2cs-design.md`. The CLI requires `--funding-tx` and
      derives the value and script from that transaction, requires a signed
      funding attestation from a pinned node key, and refuses unless the
      attestation matches the funding terms and reports enough confirmations
      with no mempool spend. **Verified end to end (2026-12-01):**
      `vtorrent-cli/tests/cold_stake_attestation_e2e.rs` funds a P2CS output on
      a real regtest daemon, confirms it past the attestation minimum, takes the
      attestation from `POST /api/v1/cold-stake/funding-attestation`, pins the
      attestor key from the node's startup log, has `vtorrent-cli cold-stake
      spend` verify and sign offline, broadcasts the CLI's raw transaction,
      mines it, and asserts the P2CS output is spent on chain. It also runs the
      same command against a different pinned key and requires a refusal, so the
      test cannot pass by accepting anything. **Independent review completed
      2026-12-08** (`docs/2026-12-08_cold-stake-workflow-review.md`); it found a
      Critical attestation-only value path, fixed in `bdfa797` by requiring
      `--funding-tx`, and the E2E now reconstructs the daemon's real funding
      transaction from the transaction lookup response and asserts its txid.
- [x] **PQ cold-stake withdrawal path**: `vtorrent-cli cold-stake spend-pq`
      loads the encrypted PQ spending seed, verifies the derived `Q…` address,
      accepts raw or P2SH-wrapped P2PQCS outputs, and signs the cold branch
      offline. `cold_stake_pq_offline.rs` verifies raw and P2SH-wrapped spends
      with the script engine and refuses a mismatched key. The desktop now has
      the online two-step path: `quote_pq_cold_stake_spend` selects the largest
      contract output and stores a five-minute quote;
      `spend_pq_cold_stake` rechecks the outpoint, signs with the encrypted
      spending key, admits, and relays. The Staking page's `PqWithdrawPanel`
      drives the review/sign flow, and the UI test covers the quote and confirm
      invocations. The Tauri test
      `pq_cold_stake_funding_can_be_spent_on_chain` funds a P2PQCS output
      through `fund_pq_cold_stake`, confirms it, spends it with the cold key,
      and verifies `Chain::add_block` accepts the spend and consumes the UTXO.
      See the 2026-12-08 cold-stake review and withdrawal design.
- [x] **Atomic swap E2E on testnet**: 2026-08-24 via compose stack — full
      VTR↔BTC cycle against BTC regtest: VTR HTLC funded (match), BTC HTLC
      funded and confirmed (P2WSH, block 127), taker claimed VTR revealing
      preimage, maker claimed BTC with preimage witness (block 130), refund
      rejected pre-expiry / accepted post-expiry on both chains. Found+fixed:
      BTC txids reported in internal byte order (`915af74`). Follow-ups filed
      in Known Issues below.
- [x] **Legacy claim rehearsal**: 2026-08-30 on soak — legacy `wallet.dat`
      (700MB, 1.2M records, OTP-2FA build) fully decrypted via the recovered
      OTP chain (`keyOTP` otaCrypt → mixedHash passphrase → master key);
      117/118 ckeys pass pubkey-match validation. All 7 genesis-snapshot
      addresses verified claimable via `claim/check` (686,314.02 VTR exact
      balance match), one claim (`VXcPus6g...`, 317,449.52 VTR) submitted,
      mined at height 3, double-claim protection verified
      (`already_claimed: true`), wallet balance confirmed. Found+fixed during
      rehearsal: staked blocks were rejected by conflicting mempool txs
      (`2f8602d`) — staking had been wedged permanently; also fixed the
      migrate tool's bogus-key extraction (compact-size prefix + pubkey
      validation, `436eb09`).
- [ ] **Legacy wallet differential check**: run
      `VTORRENT_WALLET_PASSPHRASE='...' scripts/wallet-import-check.sh <wallet.dat>`
      against representative owner-supplied wallets with `db5.3_dump` on
      `PATH`. The committed parser fixtures are synthetic; the 2026-08-30
      rehearsal is separate evidence. Record the tool version, record counts,
      and `PASS` output without the wallet or WIFs.
- [x] **Upgrade/downgrade drill**: 2026-08-24 on soak `vtr-node3` — binary
      swapped under the running container, restarted: chain state loaded from
      disk ("Resuming from persisted chain"), peers re-established, fleet tip
      hash matched; downgrade to prior binary also resumed cleanly; post-drill
      block propagated to all nodes. Note: `docker restart` is broken on the
      soak host for root-owned containers (use `sudo kill <pid>` +
      `docker start`) — investigate separately.

## 3. Network Infrastructure

- [x] **Seed nodes deployed** (3 geographically distributed VPS: DE, FI, US)
      per `docs/dns-seeds.md`; static A records live
      (`seed1/seed2/seed3.vtorrent.org`).
- [x] **Bootstrap peers published**: real IPs appended to
      `bootstrap/peers.txt` (replacing examples); CDN mirrors confirmed fresh.
- [x] **`BOOTSTRAP_PEERS` constant updated** in
      `vtorrent-p2p/src/peer_manager.rs` to match deployed seeds.
- [x] **Block explorer API** — explicitly deferred with an announcement:
      `docs/explorer-faucet-policy.md` (RPC covers all primitives; minimal
      explorer planned post-launch).
- [x] **Faucet service** — policy documented: no mainnet faucet (hard-capped
      supply); regtest faucet remains for development. See
      `docs/explorer-faucet-policy.md`.

> **Launch procedure:** see `docs/mainnet-launch-runbook.md` (params,
> pre-launch gate, consensus-batch decision, launch steps, rollback).

## 4. Release Engineering

- [x] **CI green**: [Actions run 33954016532](https://github.com/vtorrent/vtorrent-ng/actions/runs/33954016532)
      passed on `d128ed7` (2026-09-05): workspace tests, audit, formatting,
      Clippy, Cargo Machete, and the benchmark gate. Subsequent changes still
      require their own green run.
- [x] **Desktop builds verified** on all platforms from the `v2.0.0-beta.3`
      tag (2026-10-06): Linux (deb/rpm/AppImage), macOS (Intel + Apple Silicon),
      Windows x64 (NSIS). All four matrix jobs green; 8 assets published to the
      GitHub Release. (Fixed en route: CWD-dependent `beforeBuildCommand`,
      missing `contents: write`, MSI rejecting a non-numeric pre-release.)
- [x] **Reproducible build check**: two independent clean (`--no-cache`) builds
      of the same source produce the **identical daemon binary**
      (`sha256 8c9993fd…`, 2026-10-08). **Pinned**: `rust-toolchain.toml`
      (1.92.0, guarded by `scripts/check-toolchain-consistency.sh`) + Docker base images by digest. `Cargo.lock` is gitignored
      (workspace-library pattern); release builds should archive the lock used.
      The standalone `tools/torrent-tools` workspace pins its reviewed
      `tools/torrent-tools/Cargo.lock` in Git, and its CI, release, and
      packaging builds pass `--locked`.
- [x] **Pass-14 candidate reproducibility**: two clean `--no-cache` builds
      from `a0724dd` produced the identical daemon binary
      `d89ba0886eeab563b253c6a66d7512ca1e2d94688736a61816e95f2c08c26e3c`
      and the same image ID
      `sha256:569c59327deb126387ebde1decd96bce2689418283862c2162c6eca26803e658`.
      Both clean builds produced the same image ID in this run. The tracked
      lock SHA-256 (`54eee2eb…`), clean worktree status, both build logs, and
      the CI `Docker Image (no-cache)` job are recorded in
      `/mnt/temp/vtorrent-ng-evidence/soak-a0724dd/`.
- [x] **Pass-15 candidate reproducibility**: two clean `--no-cache` builds from
      `be78829` produced the identical daemon binary
      `58462cc05ab1877264736734699d974d1c9e7396ea5ae988a626e3b504fede5f`;
      image IDs `sha256:fa0856a0…` (deployed) and `sha256:4216ec79…` (repro)
      differ only in Docker metadata. Evidence:
      `/mnt/temp/vtorrent-ng-evidence/soak-be78829/`.
- [x] **Rollback drill on the candidate image**: **complete (2026-11-24)**.
      Beta.3 accepted a P2CS output/P2CS coinstake at height 10, and a fresh
      candidate data dir produced genesis + height 1. A data-carrier OP_RETURN
      at height 11 was rejected by beta.3 with a UTXO-root mismatch; a
      candidate-only fleet reorged depth 4 on reconnect; a mixed-version fleet
      did not converge at height 21 (candidate `4ad7c207…` vs beta.3
      `93e60b55…`) because beta.3 lacks the equal-work lower-hash tie-break.
      Result: rollback after an incompatible output or equal-work fork requires
      a coordinated re-upgrade or new genesis. Governance/state rent are not in
      the launch batch. See `docs/mainnet-launch-runbook.md` §6,
      `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/rollback-drill/DRILL.md`, and
      `rollback-reorg/MIXED-FLEET.md`.
- [x] **Release notes drafted** — `docs/release-notes-beta.3.md` (finalized,
      Addendum 4 covers the soak + memory work + P0 fixes).
- [ ] **Release signing** — minisign over `SHA256SUMS` plus Apple/Windows
      code-signing certificates. The workflow supports an optional
      `MINISIGN_SECRET_KEY`; key custody and certificates are operator tasks.
      See `docs/release-signing.md`.
- [x] **Tag created**: `v2.0.0-beta.3` (2026-10-06), pushed, GitHub Release
      published. (Final `v2.0.0` only after §1–§3 complete.)

## 5. Operations

- [x] **Monitoring live**: Prometheus scrapes seed nodes (vtr-seed1 central;
      see `deploy/seeds-monitoring/`); Grafana dashboard shows height/peers/
      staking across the fleet; alerts on stalled height + peer-count drop
      (+ daemon down, disk, RAM) pushed via ntfy. Production delivery was
      verified on 2026-10-29 with a controlled `DeliveryTest` alert. On-call
      rotation/runbook still open below.
- [x] **On-call rotation + runbook**: `docs/oncall-runbook.md` covers node
      restart, ban-list inspection, chain-state recovery, RPC key rotation,
      seed failover/DNS changes, reorg response, and alert triage. Formal
      on-call rotation (who carries the pager) is a launch-week decision.
- [x] **Seed1 dead-man heartbeat** — live since 2026-11-13. Prometheus and
      Alertmanager both run on seed1, so nothing on that host can report that
      seed1 itself is gone; `heartbeat.sh` on seed1 pings an external dead-man
      check (5-minute period, 5-minute grace) every five minutes, but only while
      `monitor-ready.sh` passes. Silence is the alarm. Verified end to end:
      stopping the timer at 05:27:03Z produced exactly one alert around 05:37Z,
      and restarting it at 05:39:32Z produced exactly one recovery
      notification, both confirmed by the operator. The ping URL was shared in
      chat and passed as an installer argument; the operator accepted that
      exposure because the URL only permits pinging this check. No rotation is
      required. The host-to-host SSH alternative (`deadman.sh`) remains documented
      but unused.
- [~] **BTC daemon wallet migration** — the seed-scoped wallet path does not
      load the former `btc_utxos-<network>.json` file. `btc-state-stage` now
      locks the legacy source and destination, ships in the release image, and
      has real SIGKILL interruption tests at each stage/archive/promote
      publication step (`vtorrent-daemon/tests/btc_state_stage.rs`). Procedure:
      `docs/btc-legacy-migration.md`. Mainnet promotion requires the explicit
      `--confirm-mainnet-review` assertion after the review record exists.
      Candidate image `vtorrent/node:release-bf0c6800`
      (`sha256:c72f658659e38939e03a396850a0a79533527a6ea6a07acf811a32f264e89210`),
      daemon `b608aef5…`, `btc-state-stage` `1b881212…`.
- [~] **BTC scan alert bootstrap behavior** — the unshipped rule now reports a
      scan with no successful batch for 30 minutes instead of elapsed time, so a
      long initial scan that keeps progressing stays quiet. `promtool` covers
      progress, no-progress, and unsynced cases. Still needs a live initial-scan
      observation on a candidate carrying the rule.
- [~] **Incident comms channel** — templates, severity policy, and launch-day
      sequence drafted in `docs/incident-comms.md`. The status page, Telegram
      channel, and X account still need to be created or confirmed and
      announced.
- [x] **Backup policy**: `docs/backup-policy.md` — daily cron snapshot of seed
      data dirs (14-day retention); genesis/snapshot binaries in repo + release
      assets, checksums appended at tag time.

## Post-Soak Batch (frozen until 2026-09-20 sign-off)

Items deliberately deferred so the soak window stays uninterrupted. Do **not**
apply any of these before the seven-day sign-off (earliest
`2026-09-20T10:12Z`); each needs its own green CI run and, for the seed
actions, operator approval.

- [x] **`DNS_SEEDS` missing seed3** — fixed in `bdc6868`; `seed3.vtorrent.org`
      is now in `DNS_SEEDS` alongside seed1/seed2. The A record was already
      live (`5.161.90.55`).
- [x] **seed3 monitoring** — verified applied 2026-09-20: the deployed
      `prometheus.yml` on vtr-seed1 and the nginx metrics config on vtr-seed3
      are byte-identical to `deploy/seeds-monitoring/`, and all six targets
      (daemon + node_exporter on all three seeds) report `up`.
- [x] **Production seed binary upgrade** — 2026-09-20: all three seeds were
      running a stale 2026-08-29 binary (217 commits behind, missing the
      protocol-v3 change and every review fix), which caused a false-positive
      `PeerCountZero` alert. Upgraded all three together; see
      `docs/soak-log.md`. Seeds now report `connections=4`, `syncing=false`.
- [x] **`MALLOC_ARENA_MAX` review** — resolved 2026-09-22. `MALLOC_ARENA_MAX=2`
      is pinned in compose and verified live: each node now holds **1** malloc
      arena (was 5/3/3). The arena cap fixed the arena-driven high-water mark,
      but it did **not** stop RSS growth — see the redb cache finding below.
- [x] **redb cache bound (defensive)** — `BlockStore::open` used
      `redb::Database::create`, whose default cache is **1 GiB** (921 MiB read +
      102 MiB write) — far above the node's <150 MiB RSS budget, so it was
      bounded to 64 MiB via `redb::Builder::set_cache_size` (`open_with_cache`
      allows an explicit value). **This did not fix the growth** — see the open
      finding below. The bound is still correct on its own merits (a 1 GiB cache
      on a 150 MiB-budget node is a misconfiguration), but it is not the cause.
- [~] **BTC SPV header chain bounded, active swap soak pending** — the
      in-memory header map grew with BTC height (~870k headers ≈ ≥100 MiB on
      mainnet). `HeaderChain` now has an opt-in retention window
      (`--btc-header-retention`, default 100,000 headers ≈ 11 MiB) that prunes
      strictly below `best_height - retention` while keeping the retained set
      contiguous. Genesis is always kept. Pruning is amortized with a
      1,024-header slack, and a mainnet-scale test inserts 870,000 headers and
      keeps the retained store within 100,000 plus the slack. Two independent
      daemons now agree on a real regtest SPV tip, discover the same funded
      outputs, persist them across restarts, and follow a reorg that
      re-includes the funding transactions
      (`docs/btc-spv-multinode-reorg-test.md`). A full HTLC swap now settles
      against real BTC SPV, including the maker BTC claim and taker VTR claim,
      and a conflicting-spend test proves a reorged-out funding output
      disappears after restart. A mainnet-scale probe on 2026-10-24 synced
      972,892 headers with `--btc-header-retention 100000` and scanned 100,001
      BIP-158 blocks in ~15 min at 181,952–182,452 kB RSS; `1901bb9` fixed the
      two-peer compact-filter agreement needed for a fresh mainnet filter
      chain, and `513efde` added network-group diversity, configured-peer
      priority, and failover. `c465d1b` added five-peer headroom and in-cycle
      retry. The hardened probe synced 972,999 headers and scanned 100,001
      blocks. `7ec3b2f` adds atomic scan health metrics; `/metrics` now reports
      peer groups, scan lag, duration, and failures without blocking during a
      scan. `2c381fa` persists compact-filter peers and tries them before DNS
      seeds. A fresh security review then validated two high and two medium
      findings; `aeb103a` repairs them, and real Bitcoin Core testing exposed a
      restart-lineage gap repaired in `8639a7f`. The `9a22bcd` probe completed
      its 24 h window with zero scan errors. The final source `dd98176` uses a
      four-peer target; a three-node release fleet settled at 237/233 MB after
      scan, below the revised 256 MiB steady-state alert. A separate taker VTR node now broadcasts and
      confirms the claim in `taker_claims_vtr_on_a_separate_node`; the maker
      recognizes the external claim. A 60-cycle one-hour component-level soak
      passed with no failures; the pass-13 **fleet-level 60-cycle soak passed
      60/60** against real Bitcoin Core regtest on 2026-11-24.
      Focused release-mode refund tests pass; production-image refund timing is
      an accepted deferred check. Set
      `--btc-birthday` to the wallet creation height to scan funds older than
      the retained window. See `docs/btc-spv-soak-plan.md`.
- [~] **BTC SPV holds ~40 MiB and is not independently soaked** — a three-node release fleet with BTC SPV on every node settled at 237/233 MB after scan (one node still scanning), below the revised 256 MiB steady-state threshold. `ProcessRssHigh` ignores the expected scan window; `BtcSpvScanStuck` covers a stuck scan. See `docs/soak-log.md` 2026-10-29.
- [~] **BTC SPV holds ~40 MiB and is not independently soaked** — regtest
      isolated soak is flat (~160 MiB, 140 headers); the 2026-10-24 mainnet
      probe synced 972,892 headers and scanned 100,001 BIP-158 blocks at
      181,952–182,452 kB RSS, so the mainnet-scale header/scan path is
      validated. Active swap soak and fleet BTC SPV remain. BTC SPV (only
      enabled when `--btc-*` is passed, for atomic swaps) held **~40–47 MiB** on
      node1 and confounded the RSS measurements. It was disabled for the current
      window to isolate core-node memory. Restore before swap testing and soak
      the BTC-SPV path against its own budget. See `docs/soak-log.md` 2026-09-25.
- [x] **Per-block UTXO-commitment churn — fixed** — the chain and staking rebuilt
      the whole UTXO Merkle tree into fresh buffers every block. Now they reuse
      persistent buffers (`MerkleScratch` + a chain/staking scratch); the root is
      byte-identical (no consensus change). Measured: staking-path allocation
      **637.6 → 30.7 MB (−95%)**, controlled growth **−85%**. Deployed `1d67618`;
      the apply-only node settled at ~245 kB/h (under budget). Design:
      `docs/utxo-commitment-scratch-design.md`.
- [x] **Block bodies — pruned** — `1e254b8` (env + code) bounds in-memory bodies
      to the recent window, serving older bodies from the store. Design:
      `docs/block-body-pruning-design.md`.
- [x] **RSS investigation closed — no live-heap leak** — interval `SIGUSR1`
      heap profile (steady-state window, 90 min): 372 allocation points,
      ~15 MB total transient churn, **peak live ≤ ~0.3 MB**. The residual RSS
      behaviour is **allocator high-water + redb page cache** (bounded, seesaws
      with trims), not unbounded growth. Rate figures must be computed over whole
      trim cycles. Remaining minor optimisations (not leaks):
      `get_utxos_for_address` allocates per 1 s stake tick (cache per tip);
      redb per-block write checksum churn. `docs/soak-log.md` 2026-09-26.
- [x] **RSS growth — startup transient fixed (env only), deployed** — node1 grew
      to 160.4 MiB at ~450 kB/h. **A `dhat` heap profile showed no live-heap
      leak** (live heap *fell* 192.3 → 105.5 MiB peak→end); it is allocator
      retention. **Isolation probes identified staking as the driver**: no
      staking probe plateaued; a staking probe sawtoothed 60–80 MiB.
      **Mechanism:** `attempt_stake` builds a full merkle tree over the entire
      UTXO set (`staking.rs:275-302`), including the 59,375 unspendable genesis
      OP_RETURN outputs; glibc's *dynamic* mmap threshold rose toward 32 MiB, so
      those ~1.8 MiB transients came from the heap and were never returned.
      Pinning `MALLOC_MMAP_THRESHOLD_=131072` + `MALLOC_TRIM_THRESHOLD_=131072`
      was validated head-to-head (RSS 125 vs 183 MiB) and **deployed to all
      three nodes 2026-09-24** (env-only rolling recreate, same image).
      **Fleet result: level 163 → 133 MiB (startup transient returned), but the
      steady-state rate was unchanged at ~477 kB/h** — see the item above; the
      tunables do not bound the chain-proportional growth. RSS budget raised
      180 → 220 MiB on 2026-09-24 as a stopgap (7-day projection ~211 MiB);
      this does not make the growth acceptable for mainnet — see the pruning
      item above. Also still worth doing pre-mainnet: exclude unspendable OP_RETURN
      outputs from the UTXO set (consensus change — moves `utxo_root`; needs a
      fresh genesis, post-soak consensus batch). Disproven along the way: the
      redb-cache hypothesis; retracted: the BTC-SPV and "plateau" claims. See
      `docs/memory-observability-design.md` §7.2–7.7.
- [x] **Release fleet must set the allocator variables** — 2026-11-01. The
      BTC-SPV release launcher set none of them, so the `35ea52e` fleet ran on
      glibc defaults and peaked at **279.5 / 279.7 / 228.2 MiB**, spending 129
      and 189 one-minute samples above the 256 MiB `ProcessRssHigh` threshold.
      A matched two-node comparison on the same image and BTC workload measured
      **162.4–213.0 MiB default vs 116.4–127.6 MiB tuned** across 600 staking
      samples. All three variables (`MALLOC_ARENA_MAX=2`,
      `MALLOC_MMAP_THRESHOLD_=131072`, `MALLOC_TRIM_THRESHOLD_=131072`) are
      required for any BTC-enabled fleet; `docker/testnet/docker-compose.yml`
      already sets them. Verified on a fresh tuned `35ea52e` fleet. See
      `docs/soak-log.md` 2026-11-01.
- [x] **`v2.0.0-beta.3` tag** — released 2026-10-06 after the 7-day soak
      sign-off; desktop build matrix green; GitHub Release published with 8
      assets. See `docs/release-notes-beta.3.md`.
- [ ] **Memory observability + parallel-fetch designs** — both are flag-gated
      drafts (`docs/memory-observability-design.md`,
      `docs/parallel-fetch-design.md`); deploy only after sign-off.

### Post-quantum exposure (recorded 2026-12-04)

All value-bearing authorisation was secp256k1 ECDSA, which Shor's algorithm
breaks; the overlay session exchange was X25519. That is the same posture
Bitcoin and Ethereum ship with, and nothing in the release claimed otherwise.

**Decided 2026-12-04: launch delayed.** v2.0.0 ships with native post-quantum
authorisation instead. ML-DSA-65 primitives and a `Q…` address format are in
`vtorrent-pq`; `Transaction` now carries an `auth` witness list that is always
encoded (the empty list still costs its length prefix), so every txid and the
genesis hash were regenerated before launch, and `OP_CHECKSIG_PQ` verifies
witnesses from that list. The desktop wallet now stores ML-DSA keys (format
v4), lists `Q…` addresses, and can receive and spend P2PQH outputs; P2PQH hot
staking, ML-DSA governance votes, and the P2PQCS cold-stake consensus/producer
path are also implemented. The desktop cold-stake create/import/list/fund/
delegate flow is implemented with PQ as the default and P2CS as a legacy
toggle. P2PQCS cold-spending-key governance votes and SPV verification of
P2PQCS stake proofs are implemented. The VTR swap legs are ML-DSA authorised
(the BTC leg remains ECDSA), and the daemon RPC hot wallet holds a PQ
authorisation key for those swaps and spends both its `V…` and `Q…` UTXOs.
Stage 4 sets a 2 MB post-genesis block, 40,000 sigops, `OP_CHECKSIG_PQ` at 2
sigops, and protocol version 5; it also adds real decode bounds, a
per-connection egress budget, full-block fallback for compact-block receipt,
pinned ML-DSA/PQ vectors, and the adversarial review. There is no activation
height: v2.0.0 starts on these rules, and the stage-5 soak requires a fresh
image and chain. Legacy P2PKH/P2CS spending, the BTC swap leg,
order-announcement signatures, and the overlay's X25519 authentication remain
Shor-broken. Overlay payload sessions use hybrid X25519 + ephemeral ML-KEM-768;
`overlay.key` is unchanged and the handshake is a hard cut. Overlay discovery
uses UDP 22526, PEX `overlayaddr`, an overlay DHT info-hash, and GitHub seed
lines; the 168-hour soak stays isolated, with discovery verified separately by
`scripts/smoke/overlay-discovery.sh` (two containers, PEX-only, no STUN).
The stage-2
wallet, key-storage, signing, and desktop send/receive slice is complete; plan and measured costs are in
`docs/post-quantum-migration.md`, `docs/pq-wallet-design.md`,
`docs/pq-staking-design.md`, `docs/pq-governance-design.md`,
`docs/pq-cold-staking-design.md`, and
`docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`. The
`review-rc23` window remains ECDSA-baseline evidence and no longer covers the
release image.

## Known Blockers

| Blocker | Owner | Notes |
|---|---|---|
| RC18 frontier AI review disposition | Maintainer | Required before final v2.0.0; see RC18 review policy |
| `bincode` 1.x unmaintained in the daemon graph | Code | `RUSTSEC-2025-0141`, warning only, no known exploit. **Accepted and frozen for the launch cut (2026-11-07; re-confirmed 2026-11-09). There is no 2.x migration to make.** bincode 2.0.1 was the last real release and bincode 3.0.0 is a tombstone that publishes only a README and a compile error, so upgrading gains no maintenance. The crate is also not just a wire format here: `txid`, block `hash`, `sighash`, and the stored chain bytes are SHA256 over bincode 1.x output, and `scripts/verify-genesis.py` re-implements that encoding independently to check genesis. Any change of serializer or configuration changes those hashes and therefore needs a new genesis and a coordinated fork, not a dependency bump. Compensating controls: pinned `=1.3.3`, every remote decode goes through the capped `decode_v2` helper, the frame codec rejects payloads above `MAX_PAYLOAD_SIZE`, and the amplification case is covered by `test_decode_v2_rejects_oversized_declared_length`. Retained as a documented residual risk; if an exploitable advisory appears, the response is a consensus change with a fresh genesis. See `docs/soak-log.md` 2026-11-02. Current `cargo audit --file release/Cargo.lock` result after the `serde_json` 1.0.157 bump (`aa52b27`, carried into `f47a068`): **no unignored vulnerabilities, 1 ignored (RUSTSEC-2026-0620, see the row below), 9 allowed warnings**; the warnings are unmaintained `bincode`/`chrono`/`proc-macro-error`, unsound-but-unreachable `glib`/`rand` 0.7.3, and yanked `serde`/`pin-project-lite` lock metadata, none in the daemon's vulnerable path. See `docs/security-review-request-2026-10-27.md` §Dependency audit warnings. |
| `curve25519-dalek` 4.1.3 AVX-512 advisory | Code | `RUSTSEC-2026-0620` (issued 2026-11-29). **Not reachable in our configuration:** for 4.x the affected backend requires a *nightly* compiler, and the release image and CI build on stable; our only consumer is `x25519-dalek`, whose x-only scalar multiplication the advisory explicitly lists as unaffected. `cargo audit` flags it by version, so CI ignores this single ID with the rationale in `.github/workflows/build.yml`. The fix is `x25519-dalek` 3.0.0 + `curve25519-dalek` 5.1.0, which changes the daemon bytes and therefore needs its own soak window: deferred, not dismissed. |
| Atomic-swap confirmation and full recovery | Code | Timing, reservations, encrypted recovery, per-chain observations, automatic BTC monitoring, and fee-approved VTR refund replacement have local fixes. BTC refund fee replacement is intentionally unsupported (a safety interlock, not a gap). Adversarial multi-node validation remains open in `docs/security-review-2026-09-05.md` |

## Known Issues (found during soak/E2E, 2026-08-24)

- [x] ~~**Orphan block announcements cause an immediate peer ban**~~ — FIXED
      2026-09-04: unknown-parent blocks now enter a 64-block/16 MiB bounded
      orphan pool, request their parent from the sender without a penalty, and
      drain recursively when dependencies arrive. The height advertised to new
      peers is also updated while the node runs instead of remaining frozen at
      startup. Live tests forced node2 one block behind: it first recovered
      parent 396 and queued child 397 without banning node1, then independently
      reconnected at 397, saw node1 advertise 398, and proactively caught up.
      All three tips converged after both tests.
- [x] ~~**Staking ticks retained full UTXO-set clones**~~ — FIXED 2026-09-04:
      the one-second fast-regtest loop cloned all ~59,000 genesis UTXOs and
      their scripts before every kernel check. Tokio worker migration spread
      the allocation high-water mark across glibc arenas, growing node1 to
      207.7 MiB while non-staking peers stayed near 45 MiB. Kernel scanning now
      touches only wallet UTXOs; full-set proof/root work runs only after a
      hit and hashes borrowed canonical state. Live validation produced six
      blocks with node1 at 61.6 MiB; workspace tests and strict clippy pass.
- [x] ~~**v3 peers disconnected on every keepalive interval**~~ — FIXED
      2026-09-03: node-level ping/pong dispatch still decoded JSON after the
      v3 peer codec moved these payloads to bincode. Version-aware decoding
      now clears pending nonces; the three-node mesh remained stable.
- [x] ~~**Fast-regtest stakers built blocks that consensus rejected**~~ —
      FIXED 2026-09-03: the staking engine used 60s maturity while chain
      admission and persisted-chain replay still enforced the production 6h
      minimum. Fast-regtest age rules now flow through production, peer
      validation, store replay, and lag reconciliation; normal consensus is
      unchanged.
- [x] ~~**Isolated regtest still contacted the public overlay**~~ — FIXED
      2026-09-04: isolated mode now suppresses overlay startup as well as DHT,
      DoH, DNS, and GitHub bootstrap. Startup labels also report regtest and
      the active fast-stake parameters accurately.
- [x] ~~**Imported wallets are memory-only**~~ — FIXED `8a78acd`: encrypted
      wallet (Argon2id + ChaCha20-Poly1305) persists to `<data-dir>/wallet.json`
      (0600, atomic rename) and is restored locked on startup.
- [x] ~~**SPV wallet UTXO staleness**~~ — FIXED `8a78acd`: BIP-158 scan
      checkpoints only the covered range and loops to tip within one cycle.
- [x] ~~**BTC HTLC locktime mismatch**~~ — RESOLVED: code and docs now agree
      on 48-hour time-based CLTV (matches original design intent; stays longer
      than the ~2.4h VTR window). Block-height CLTV can be revisited at launch
      review if desired.
- [x] ~~**Docker cannot stop root-owned containers**~~ — RESOLVED `30ac2e1`:
      root cause is the **snap-packaged Docker** (AppArmor signal mediation
      denies `snap.docker.dockerd` → `docker-default`, kernel audit log
      confirms). Workaround: soak stack runs with `apparmor=unconfined`
      (trusted images; namespaces/cgroups still apply) and `docker stop` now
      works. Permanent option: migrate to apt `docker-ce`.
- [x] ~~**BTC peer IP cached across restarts**~~ — FIXED `30ac2e1`: `--btc-peer`
      stored as hostname, resolved per sync cycle and per broadcast.
- [x] ~~**Staked blocks rejected by conflicting mempool txs**~~ — FIXED
      `2f8602d` (2026-08-31): a stale mempool tx spending the stake UTXO made
      every staked block fail UTXO validation ("Input not found in UTXO
      set"), wedging staking permanently — the engine rebuilt the same
      invalid template every tick. `build_stake_block` now excludes pending
      txs whose inputs collide with the coinstake. Found via the legacy-claim
      rehearsal; regression test added.
- [x] ~~**Migrate tool produced bogus WIFs**~~ — FIXED `436eb09`: ckey value
      compact-size prefix was never stripped and validation only checked the
      secp256k1 scalar range (random garbage passes ~100% of the time).
      PKCS7 padding + pubkey-match validation now mandatory; OTP-enabled
      wallets (keyOTP/otaCrypt/mixedHash) supported.
- [x] ~~**Testnet daemon could not start**~~ — FIXED `8a2b5d8`: the startup
      magic check compared the core mainnet constant against itself, so
      `--testnet` always bailed ('VTRT' vs compiled 'VTRX').
- [x] ~~**Ban manager maps grow without bound**~~ — FIXED `8a2b5d8`:
      `prune_bans()` now runs on the PEX maintenance tick (was test-only).
- [x] ~~**Local tx submissions fabricated fees**~~ — FIXED `8a2b5d8`: local
      (RPC/wallet) submissions used `add_transaction` (trusts
      `tx.fee_sats()`, which assumes every input is worth 100k sats) and
      skipped script verification; now routed through `admit_with_chain_fee`
      like the P2P path.
- [x] ~~**Desktop swap flow broken end-to-end**~~ — FIXED `53b654d`:
      Tauri `match_dex_order` never recorded swap state (btc_fund always
      failed), `place_dex_order` skipped validation/hash_lock seeding,
      funding reservation leaked on match failure, UTXO-selection TOCTOU,
      cancel had no ownership check, sync_percent always 100%.
- [x] ~~**Mempool capacity eviction orphaned descendants**~~ — FIXED
      `8a2b5d8`: capacity eviction now removes descendants (mirrors the RBF
      frontier eviction); attacker could pair a low-fee tx with a child to
      permanently consume slots.
- [x] ~~**Regtest nodes could reach production seeds**~~ — FIXED `8a2b5d8`:
      regtest shares the mainnet magic/port; `--regtest` now forces
      isolation so locally-minted non-PoS blocks can never reach the live
      network's peer graph.
- [x] ~~**Torrent engine per-peer Metainfo deep clones**~~ — FIXED
      `aaa9a6e`: up to 200 full piece-hash-list copies per torrent; now
      shared via `Arc<Metainfo>`. UDP trackers with hostnames were silently
      skipped (SocketAddr::parse only accepts literal IPs) — now resolved
      via lookup_host (`aaa9a6e`).

> Resolved 2026-08-24: seed nodes deployed (vtr-seed1 DE, vtr-seed2 FI),
> peers.txt published with real IPs, DNS seeds live on `vtorrent.org`.

### Soak status 2026-12-01

Window `review-rc15`, `2026-11-29T13:38:13Z` to `2026-12-06T13:38:13Z`, **36 h elapsed of 168 h**.
The fleet is `vtorrent/node:rc15`, daemon `39900f5e…`, three containers, zero restarts.

| Check | Result |
|---|---|
| Tip agreement | 2123, one hash across all three nodes |
| Prometheus coverage | 8666/8666 scrapes per node, 0 down, 0 gaps > 30 s |
| Errors / restarts | 0 errors, 0 panics, 0 deep reorgs, 0 restarts |
| Reorgs | 35–39 depth-1 reorgs per node (routine at `--regtest-fast-stake`) |
| Staking | active on two nodes: 1482 and 713 blocks staked |
| BTC SPV | synced, height 978,267 |

Sign-off is due after `2026-12-06T13:38:13Z`. Before it counts, the 1.92 image question above must
be settled, because this window is running the 1.90 daemon.
