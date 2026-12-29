# vTorrent 2.0 — Mainnet Readiness Checklist

## Release decision

**Hold mainnet.** As of 2026-12-29, the repository records no replacement
candidate, counted window or sign-off. Do not finalize a retired window,
tag `v2.0.0`, publish a release or change the seeds on this evidence.

The maintainer [retired `release-bf0c6800`](soak-log.md#2026-12-14-retirement-of-release-bf0c6800)
on December 14. **Zero hours carry forward.** The [handover](../HANDOVER.md)
directs work to the [testnet roadmap](testnet-vision.md#7-roadmap-and-acceptance-criteria).
`vTorrent 2.1.0 Testnet` is a proposed name. The existing [public testnet](public-testnet.md)
provides a place to test the clients. Its deployment does not complete the roadmap.

| When | What remains open | Owner |
|---|---|---|
| Before a new window | Complete the testnet features and demonstrate the client journeys. Record the candidate source, reviewed lockfiles, toolchain and image. | Product and release |
| Before a new window | Review security and validate installed clients on Linux, macOS and Windows. Keep build results separate from tests on each host. | Security and release |
| Before release | Complete a fresh 168-hour soak on the feature-complete image. Retain the observations and final `PASS` for that window. | Operations |
| Before a mainnet tag | Close the [security and recovery gates](#known-blockers), verify the exact shipping SHA, repeat CI and the full release checks, and record signing decisions. Obtain the maintainer's approval. | Maintainer and release |
| Before opening mainnet | Verify the seed configuration, monitoring and backups. Assign the pager and confirm incident channels. Obtain a separate launch decision. | Operations and maintainer |
| After launch | Publish the height-10,000 [checkpoint](checkpoints.md#mainnet) after two independent seeds agree. | Operations |

The roadmap ends with a public testnet release. Passing it does not authorize
mainnet. The [release runbook](release-runbook.md) covers artifacts, and the
[launch runbook](mainnet-launch-runbook.md) covers the network. A checked item
below applies to the named build or exercise only. Record new evidence with
its SHA, date and scope before changing a gate.

## 1. Code & Consensus Verification

**BTC wallet-state gate:** A missing BTC state file, a pre-v3 file, or an
unknown future version is refused. The daemon can create a first v3 file only
with the explicit `--btc-attest-new-seed` operator assertion, which states that
the seed has no prior BTC history and no outstanding sends or swaps. Legacy
recovery uses `btc-state-stage stage` → `archive` → `promote`, where `promote`
requires the archive to match the staged copy byte-for-byte, the operator to
confirm isolation, ownership, that no sends or swaps are outstanding, and that
the archived copy is complete, and the SHA-256 of the exact archive reviewed.
For mainnet, first record the independent review of the
[migration procedure](btc-legacy-migration.md) and its tests. Only then may
the operator supply `--confirm-mainnet-review`. The tool checks the flag and
archive, but cannot verify the review, ownership or recovery assumptions
(`vtorrent-daemon/src/bin/btc-state-stage.rs:453-457`; positive and negative
cases in `vtorrent-daemon/tests/btc_state_stage.rs`). The 2.0.0 security review
waiver does not cover this procedure. The desktop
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

- [x] **Genesis block verification**: hash `6dd3b9daba14b55ee4c1e57c99a6d013f24600330cf2fca98e193255dc51ec35`,
      UTXO root `f0ad69a9b506de11c1e3922c0201b7d1c43b78efec50295331b32ce50b58838b`.
      At `2a4fc611`, the independent Python verifier and the Rust node agreed
      on both transaction IDs, the Merkle root, the UTXO root, and the block hash.
      `GET /api/v1/blockchain/block/height/0` exposes `hash` and `merkle_root`.
      The response omits `utxo_root`. Verify that root with the
      [local Linux comparison](consensus-parameters.md#verify-the-genesis-block),
      which requires Python 3. The technical result does not replace the
      [exact-SHA security review](#1-code--consensus-verification) or the
      recorded limited human-review waiver.
- [x] **Consensus parameters**: the [frozen parameters](consensus-parameters.md)
      include network identity, PoS defaults and genesis commitments. The
      [production timestamp floor](consensus-parameters.md#launch-time-floor)
      does not set a launch date. Governance activates at height 120 without
      version signalling. [State rent](consensus-parameters.md#governance-and-state-rent)
      starts disabled and requires a separate approved proposal.
- [ ] **Post-launch checkpoint published and required for new nodes**: after
      height 10,000, publish `HEIGHT:HASH` from two agreeing seeds in
      [the checkpoint record](checkpoints.md#mainnet) and the release notes.
      Start seeds and new nodes with `--checkpoint HEIGHT:HASH`. The pin
      protects against a conflicting history through that height. Block spacing
      alone cannot provide that protection. This step follows launch.
- [x] **Network magic + port freeze**: magic `0x56 0x54 0x52 0x58` ("VTRX"),
      P2P 22526, RPC 22527 (daemon defaults to 22525). See
      `docs/consensus-parameters.md`.
- [x] **Address/WIF prefix audit**: the import, send and claim rehearsal used
      address prefix 70 (`V…`) and WIF version 198. That version encodes as
      `7…` for uncompressed keys and `W…` for compressed keys.
- [x] **Script engine differential testing**: 65 script-engine tests covering
      all implemented opcodes (P2PKH, OP_IF/NOTIF/ELSE/ENDIF, VERIFY, arithmetic,
      stack ops, CLTV/CSV, OP_SIZE, OP_NEGATE/ABS/NOT, OP_ADD/SUB, alt-stack,
      2DUP/2DROP, IFDUP, OVER/ROT/SWAP). Fuzz marathon: 11.4B execs, zero crashes.
- [x] **Long-run fuzzing**: 25h continuous (90001s) on all four targets
      (`fuzz_script_engine`, `fuzz_p2p_codec`, `fuzz_tx_deser`,
      `fuzz_btc_psbt`), 2026-08-24→25 — 11.4B / 41.7B / 4.7B / 3.1B
      executions respectively. Zero crashes, zero artifacts.
- [x] **Benchmark regression gate**: `scripts/bench-gate.sh` uses a 25% default
      threshold and 23 committed baselines in `vtorrent-node/benches/baselines/`.
      CI measures the previous and current revisions on the same runner,
      then remeasures once before confirming a threshold breach.
- [x] **Genesis bootstrap path**: height-1 bootstrap claim block defined and
      tested; `POST /api/v1/blockchain/bootstrap` mines it. Genesis has no
      stakeable UTXO, so this is the only way a fresh chain begins staking.
      See `docs/superpowers/specs/2026-09-21-genesis-bootstrap-and-stakeable-script-design.md`.
- **Toolchain:** the release image builds with `rust:1.92-slim`, pinned by digest in
  `docker/Dockerfile`. Note that 1.92 produces different daemon bytes than 1.90 for identical
  source, so a 1.90 soak image does not cover a 1.92 build. See
  `docs/toolchain-192-binary-identity.md`.
- [ ] **Security review of the exact shipping SHA**. Under the
      [2.0.0 policy](release-candidate-rc4.md#review-policy-for-200), record
      the frontier AI model, SHA, [scope](security-review-request-2026-10-27.md),
      tests, findings, disposition and verdict before tagging. Use that request
      for scope only. Its target has been superseded. Separate inherited results
      from checks on this SHA. Unresolved Critical, High or other release-blocking
      findings keep the release in draft. Focused reviews and evidence checks
      cannot close this item. The maintainer waived independent human security
      review for 2.0.0 only. Disclose the waiver and AI review scope in the notes.
      The waiver gives no approval for a later release or protocol activation.

## 2. Testnet Soak

### Required evidence

- [ ] **Fresh 168-hour window**. After the checks in the [release decision](#release-decision),
      record the approved source, the new chain and fleet, start time, reviewed
      lock, daemon and `btc-state-stage` SHA-256 values, platform and entrypoint.
      Run with BTC SPV on all three nodes. Retain per-node start times, local
      image IDs, raw scrapes, observations and the final report. Follow the
      [release runbook](release-runbook.md#3-confirm-the-window). A scheduled
      end, an early `DRY RUN PASS` or elapsed time alone cannot close the gate.
      Fast regtest staking does not establish mainnet cadence or peer churn.
- [ ] **BTC recovery and scan health**. A synced wallet can keep complete
      history as the retained floor rises. A funded wallet that needs a full
      rescan below that floor cannot reconstruct its history. The wallet
      hides the balance during recovery. `BtcWalletHistoryUnavailable` is
      critical after five minutes blocked. A covered live reorg can resume
      from the undo journal while its cursor remains in range. An unused
      wallet can adopt the floor. A restart can require a full rescan.
      Increase retention to cover the required history and complete the rescan.
      `--btc-birthday` alone cannot restore missing headers. See
      [wallet birthday](btc-spv-soak-plan.md#41-wallet-birthday).

The November 7 [soak policy](soak-log.md#2026-11-07--soak-provenance-decision-for-the-launch-cut)
ties sign-off to the shipping commit. The [November 30 clarification](2026-11-30-test-loop-analysis.md#policy-note)
allows development to continue. A change to the shipping daemon requires a
new window even if only the compiler changed. Earlier runs can support
byte-identical components if the differences have their own tests.

Record the actual soaked SHA. If only documentation or operations records
changed before tagging, show the diff, prove [artifact identity](release-candidate-final.md#artifact-identity)
and review the exact tag commit. Resolve any difference with the maintainer
before claiming coverage. Never relabel an observation or revive a retired window.

### Historical windows and exercises

These entries retain the results for each build. None supplies hours to a
future candidate. Dates on retired windows include planned end times.

> **Run 2 started 2026-09-03 UTC** — fresh consensus-v3 volumes on the dev
> workstation using `docker/testnet/docker-compose.yml` (3 isolated regtest
> nodes, node1 staking 500 VTR with 60s fast-regtest maturity). The previous
> run used pre-v3 persisted blocks and did not count toward this window. Its
> volumes were retained with the `pre-v3-58b256c` suffix.

The 2026-09-08 node3-only canary restart and its availability interruption are
recorded in [the soak operations log](soak-log.md). The three-node continuous
window is not signed off by those drills. Node2 and then node1 subsequently joined
node3 on the versioned release image. Node1's staking-aware upgrade and wallet
recovery are recorded separately in the operations log. Node3 subsequently
received the sync-status fix as a separately recorded
canary, followed by node2 after green CI and an hour of recorded canary health.
Node1 subsequently joined the same release after another green CI gate and
recorded follower observation. All maintenance interruptions remain excluded
from uninterrupted soak measurements.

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
      hits.)*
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
      was disabled on this fleet. The fleet ran `e7691fb`,
      which includes the reorg-safe
      BTC wallet state, durable cold-stake script registry, zeroized WIF
      responses, and the WebSocket token cap; the review candidate `70ea7b9`
      adds the Playwright browser E2E setup, the Vite dev-origin CORS
      allowance, the Tauri path capability fix, the durable cold-stake registry
      persistence fix, the desktop restart/persistence parity fixes, the
      wallet-path confinement, import overwrite guard, version bump, IPC error
      surfacing, and staking ownership warnings, and the live desktop journey,
      restart, and BTC discovery evidence. The frontier-model review's ten findings and three follow-up concerns are addressed across `61f4be4`, `cb765ce`, `f272e64`, `3975693`, `6f82b63`, `07a6881`, `326ce27`, `39da204`, `afe5974`, and `2287026`; verified 2FA enrollment, the torrent control availability, the reviewed send quote, verified encrypted backup and restore, the guided swap workspace, the staking readiness assistant, the activity and recovery center, the cold-stake delegation wizard, node settings and diagnostics, torrent controls and reward accounting, and navigation grouping and accessibility improvements, the external review remediation, the activity journal, and the icon-label audit are in `70ea7b9`. The external review should verify them.
- **Retired 168 h soak with BTC SPV enabled** — candidate
      `6a49727`, image `vtorrent/node:release-candidate-6a49727`, window
      `2026-11-13T19:20:15Z` → `2026-11-20T19:20:15Z`. Three nodes, allocator
      variables pinned, two nodes staking, BTC mainnet SPV, Prometheus on
      `:23973` with 16 healthy rules. **Retired/superseded; this window does not count.**
      The prior `b729e36` fleet was retired at height 2,503 with zero BTC scan
      errors and no alerts; its evidence remains at `/tmp/opencode/release-b729e36/`
      but does not cover this candidate. Later commits are not covered by this
      window; the shipping image needs its own full window.
- **Pass-9 candidate window (`22056d4`)** — image
      `vtorrent/node:22056d4` (ID
      `sha256:390da969fab0e254f38cbc6bbb4bd85d76a5c5d4e376d6e174f994d66e147b9b`),
      window `2026-11-23T06:26:05Z` → `2026-11-30T06:26:05Z`, three nodes,
      restarts 0, heights agreed, Prometheus 3/3. The first live
      torrent paid 585,937 sats (height 4) and node3 staked 10 blocks with the
      200 VTR principal preserved. A second torrent's manual DELETE reproduced
      the unsettled-account removal residual; the live multi-peer split was
      not repeated (single-peer race), so the pass-8 split remains the
      multi-peer proof. The `review-ef1d1a1` window is retired and does not
      count. The manual-removal residual is fixed in pass 10; this pass-9
      window is retired and does not count.
- **Pass-10 candidate window (`d376506`)** — retired by pass 11; its
      168-hour window does not count. The live evidence remains in
      `docs/soak-log.md` and `docs/2026-11-23_ai-supplementary-review-pass10.md`.
- **Pass-11 candidate window (`e091936`)** — **retired by pass 13; does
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
- **Pass-13 candidate window** — **retired by pass 14; does not count.**
      Image `vtorrent/node:80f9eef` (ID
      `sha256:637002a7da23217d7cd276b2b5dfaf74b9e16280abb122a5707297f7ff56dd84`),
      extracted binary
      `37e9d585ca450968d585aa6c48f7fec2fa0bde918bce582cdc9074429cd56f90`,
      window `2026-11-24T13:33:00Z` → `2026-12-01T13:33:00Z`. It was interrupted
      by a host Docker snap auto-refresh and then invalidated by the pass-14
      code changes.
      The observation helper then checked 5-minute `up` samples, down samples,
      and coverage gaps. An hourly watchdog flagged stale observations.
      See `docs/2026-11-24_ai-supplementary-review-pass13.md` and
      `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/WINDOW-RESTART.md`.
- **Pass-14 candidate window** — **retired by pass 15; does not count.**
      Image `vtorrent/node:a0724dd` (ID
      `sha256:569c59327deb126387ebde1decd96bce2689418283862c2162c6eca26803e658`),
      binary `d89ba0886eeab563b253c6a66d7512ca1e2d94688736a61816e95f2c08c26e3c`,
      window `2026-11-24T17:14:00Z` → `2026-12-01T17:14:00Z`. The
      observation helper checked 5-minute `up` samples, down samples, and
      coverage gaps. An hourly watchdog flagged stale observations.
      See `docs/2026-11-24_ai-supplementary-review-pass14.md`.
- **Pass-15 predecessor (supporting evidence only)** — image `vtorrent/node:be78829` (ID
      `sha256:fa0856a025bba41c5a9d54140c3471fb67d732a9259e603d2fb069a853815f99`),
      binary `58462cc05ab1877264736734699d974d1c9e7396ea5ae988a626e3b504fede5f`,
      window `2026-11-25T01:19:30Z` → `2026-12-02T01:19:30Z`. The
      observation helper checked 5-minute `up` samples, down samples, and
      coverage gaps. An hourly watchdog flagged stale observations.
      See `docs/2026-11-25_ai-supplementary-review-pass15.md`. This window
      replaced `review-a0724dd`.
- **RC18 through RC23.** The Rust 1.90 `review-rc15` run could not cover
  the 1.92 build. [RC21](release-candidate-rc21.md) replaced RC18 without
  an equivalence waiver. `review-rc21` (daemon `26a0bcd7…`) ran for three
  hours before [RC22](release-candidate-rc22.md) added `/health`.
  [RC23](release-candidate-rc23.md) fixed isolation (`52d1c9d`, daemon
  `888ea142…`). The `review-rc23` window scheduled for `2026-12-01T23:22:58Z`
  to `2026-12-08T23:22:58Z` is ECDSA-baseline evidence only.
- **PQ stage 5.** `pq-stage5-ba16f3e` retired at `2026-12-08T02:43:45Z`
  without sign-off. See the [soak log](soak-log.md) and
  [post-quantum migration](post-quantum-migration.md).
- [x] **Public testnet launch kit**: VTRP profile, seed-hosted faucet (V… and
      Q… drips), 5-second producer, desktop join/faucet, chain-epoch reset,
      proxy allowlist, runbook, and two-node smoke. See
      `docs/public-testnet.md` and `scripts/smoke/public-testnet.sh`. The
      public testnet was deployed at `seed3.vtorrent.org:23526-23528` with the
      faucet at `https://seed3.vtorrent.org/api/v1/testnet/faucet` (deployed
      2026-12-09); `testnet.json` carries the seeds and URL.
- **Retired December candidate `bf0c6800`.** The window started at
      `2026-12-13T02:19:42Z` and ended early at `2026-12-14T00:41:45Z`
      after 22 h 22 min 3 s. `2026-12-20T02:19:42Z` was the planned end.
      The [candidate record](release-candidate-final.md) identifies fleet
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
      daemon `b608aef5…`, code `bf0c6800`. The first observation and dry run
      remain historical evidence only.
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
- [x] **Historical swap sequence, 2026-08-24.** The original compose stack ran a full
      VTR↔BTC cycle against BTC regtest: VTR HTLC funded (match), BTC HTLC
      funded and confirmed (P2WSH, block 127), taker claimed VTR revealing
      preimage, maker claimed BTC with preimage witness (block 130), refund
      rejected pre-expiry / accepted post-expiry on both chains. Found+fixed:
      BTC txids reported in internal byte order (`915af74`). The claim order
      in this rehearsal has changed. See the [current sequence](atomic-swap-protocol.md#funding-and-claim-sequence).
- [x] **Separate clients.** The [December testnet record](public-testnet.md#live-deployment-2026-12-09)
      covers daemon settlement, both refunds after a forced restart, and both
      claims after restarting two Linux desktop profiles. A separate Linux
      field record on December 19 also verified both desktop refunds after
      expiry and restart. It required a local recovery build to see earlier
      BTC funding. These exercises used test funds and different builds.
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
- [ ] **Legacy wallet differential check**. Before advertising recovery,
      obtain representative owner-supplied wallets and follow the
      [private comparison procedure](wallet-import-verification.md) with
      `db5.3_dump` and `scripts/wallet-import-check.sh`. The parser fixtures
      are synthetic. The August rehearsal did not establish equivalence.
      Retain only the required evidence privately, including tool versions,
      counts and the `PASS` result. Keep wallet files, keys, passphrases and
      raw dumps out of logs and reports.
- [x] **Upgrade/downgrade drill**: 2026-08-24 on soak `vtr-node3` — binary
      swapped under the running container, restarted: chain state loaded from
      disk ("Resuming from persisted chain"), peers re-established, fleet tip
      hash matched; downgrade to prior binary also resumed cleanly; post-drill
      block propagated to all nodes. The host's Docker signal issue was
      resolved separately in `30ac2e1`.

## 3. Network Infrastructure

- [ ] **Launch configuration**. Recheck DNS, bootstrap addresses, network
      magic, binary identity, authenticated RPC and seed agreement for the
      approved build. Previous deployments establish no current health result.
- [x] **Seed nodes deployed**. The [seed record](dns-seeds.md) covers three
      hosts in Germany, Finland and the US, with A records for seed1 through
      seed3 under `vtorrent.org`.
- [x] **Bootstrap peers published**. The deployment replaced the examples in
      [peers.txt](../bootstrap/peers.txt) and confirmed the CDN mirrors then.
- [x] **`BOOTSTRAP_PEERS` constant updated** in
      `vtorrent-p2p/src/peer_manager.rs` to match deployed seeds.
- [x] **Block explorer API** — explicitly deferred with an announcement:
      `docs/explorer-faucet-policy.md` (RPC covers all primitives; minimal
      explorer planned post-launch).
- [x] **Faucet service** — policy documented: no mainnet faucet (hard-capped
      supply); regtest faucet remains for development. See
      `docs/explorer-faucet-policy.md`.

See the [launch runbook](mainnet-launch-runbook.md) for the preflight,
bootstrap claim and rollback limits.

## 4. Release Engineering

- [ ] **Build and review the selected source.** Check the full workspace,
      frontend, standalone tools, CI, advisories and independently rebuilt
      image on the proposed release commit. Use the tracked `release/Cargo.lock`
      as the workspace lock and preserve the lock actually used. Verify both
      binaries, platform and entrypoint. Check the packaged tools and the
      draft asset inventory in the [release runbook](release-runbook.md).
- [ ] **Installed applications.** Record the package digest, host and result
      for Linux, macOS and Windows. Cover the [acceptance journeys](testnet-vision.md#7-roadmap-and-acceptance-criteria),
      including access boundaries, independent discovery, transfer recovery,
      rewards, settlement, interrupted swaps, messaging and blocking. The
      [Linux checks](torrent-testnet-audit-2026-12-14.md#linux-desktop-checks-2026-12-19),
      earlier Intel macOS tests, macOS Docker nodes and CI installer builds
      cover different environments. No current Windows installed-app result
      is recorded here.
- [ ] **Signing decisions.** Confirm the [checksum signing policy](release-signing.md)
      and key custody with the operator. Check Apple Developer ID and
      notarization and Windows Authenticode separately. Record any unsigned
      decision and disclose its consequences. Repository contents cannot
      establish whether the release environment has a secret.
- [ ] **Release notes and approval.** Replace the [draft](release-notes-v2.0.0.md)
      with the selected source, verified assets, review record, known limits
      and completed window. Confirm the maintainer's decision before tagging.

### Earlier release evidence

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
      of the same source produced the **identical daemon binary**
      (`sha256 8c9993fd…`, 2026-10-08). The current tree pins Rust 1.92.0
      in `rust-toolchain.toml` and Docker base images by digest. The root
      `Cargo.lock` is ignored. Release builds use the [reviewed lock](../release/README.md).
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
      a coordinated re-upgrade or a separately approved new genesis. The drill
      predates the current governance and PQ rules. See the [rollback limits](mainnet-launch-runbook.md#6-rollback-and-abort),
      `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/rollback-drill/DRILL.md`, and
      `rollback-reorg/MIXED-FLEET.md`.
- [x] **Release notes drafted** — `docs/release-notes-beta.3.md` (finalized,
      Addendum 4 covers the soak + memory work + P0 fixes).
- [x] **Tag created**: `v2.0.0-beta.3` (2026-10-06), pushed, GitHub Release
      published. This is the beta release only.

## 5. Operations

- [ ] **Launch-week pager.** Assign primary and backup contacts, escalation
      times and handoffs. The [on-call runbook](oncall-runbook.md) covers
      incidents and recovery. It does not assign the rotation.
- [ ] **Monitoring.** Verify the deployed rules, scrape coverage, dashboards,
      notification delivery and external heartbeat. Record a live initial
      scan on the approved build. The [alert rules](../deploy/seeds-monitoring/vtorrent-alerts.yml)
      distinguish two cases on a synced node with a scan in progress:
      `BtcSpvScanStuck` requires a nonzero last scan timestamp over 10 minutes
      old, then holds for 30 minutes. `BtcSpvInitialScanSlow` requires a zero
      timestamp for 60 minutes. Rule tests do not establish live behavior.
- [ ] **Incident communications.** Confirm the status page, Telegram channel
      and X account, and announce how to reach them. Templates and severity
      policy are in [incident communications](incident-comms.md).
- [ ] **Backups.** Verify daily seed archives, 14-day retention and a restore
      drill. Choose the off-site target. The [backup policy](backup-policy.md)
      also calls for two independent copies of the genesis snapshot and the
      extraction tooling. Check the release asset and publish the checksum.
- **Conditional BTC migration.** Before migrating a legacy mainnet wallet,
      record the [independent review](btc-legacy-migration.md) described in
      §1. If no migration is planned, leave `--confirm-mainnet-review` unused.
      Interruption tests in `vtorrent-daemon/tests/btc_state_stage.rs` cover
      publication steps. The [retired image](release-candidate-final.md#artifact)
      contained daemon `b608aef5…` and `btc-state-stage` `1b881212…`.

### Earlier operations evidence

- [x] **Monitoring delivery.** Prometheus on seed1 scraped the fleet.
      Grafana showed height, peers and staking. A controlled `DeliveryTest`
      reached ntfy on 2026-10-29. See the [delivery record](soak-log.md#2026-10-29--production-alert-delivery).
- [x] **Seed1 dead-man heartbeat** tested on 2026-11-13. Prometheus and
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

## Historical follow-ups after the September window

The September 20 freeze has ended. These observations include the memory
thresholds in force at the time. Seed changes still require operator approval.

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
      `docs/soak-log.md`. Seeds then reported `connections=4`, `syncing=false`.
- [x] **`MALLOC_ARENA_MAX` review** — resolved 2026-09-22. `MALLOC_ARENA_MAX=2`
      is pinned in compose and verified live: each node now holds **1** malloc
      arena (was 5/3/3). The arena cap fixed the arena-driven high-water mark,
      but it did **not** stop RSS growth — see the redb cache finding below.
- [x] **redb cache bound (defensive)** — `BlockStore::open` used
      `redb::Database::create`, whose default cache is **1 GiB** (921 MiB read +
      102 MiB write) — far above the node's <150 MiB RSS budget, so it was
      bounded to 64 MiB via `redb::Builder::set_cache_size` (`open_with_cache`
      allows an explicit value). **This did not fix the growth** — see the RSS
      finding below. The bound is still correct on its own merits (a 1 GiB cache
      on a 150 MiB-budget node is a misconfiguration), but it is not the cause.
- [x] **BTC SPV retention and swap exercises.** The
      in-memory header map grew with BTC height (~870k headers ≈ ≥100 MiB on
      mainnet). `HeaderChain` has a configurable retention window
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
      its 24 h window with zero scan errors. The later `dd98176` used a
      four-peer target. The two fleet nodes that had finished scanning used
      237/233 MB, below the revised 256 MiB steady-state alert. A separate taker VTR node broadcasts and
      confirms the claim in `taker_claims_vtr_on_a_separate_node`; the maker
      recognizes the external claim. A 60-cycle one-hour component-level soak
      passed with no failures; the pass-13 **fleet-level 60-cycle soak passed
      60/60** against real Bitcoin Core regtest on 2026-11-24.
      The release-mode refund tests passed. Production-image refund timing
      was explicitly deferred. See the [BTC evidence and limits](btc-spv-soak-plan.md).
- [x] **BTC memory attribution.** The September 25 exercise disabled BTC SPV
      on node1 to isolate core memory. BTC accounted for about 40–47 MiB there.
      The separate regtest probe held about 160 MiB with 140 headers. The
      current `ProcessRssHigh` threshold is 256 MiB for 10 minutes, suppressed
      during active BTC scans. See §5 for the separate scan alerts.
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
      `get_utxos_for_address` allocated per 1 s stake tick (cache per tip);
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
      item above. The [current UTXO rule](../vtorrent-node/src/block.rs)
      excludes data-carrier OP_RETURN outputs and retains the genesis legacy
      claim markers. Disproven along the way: the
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
- **Deferred designs.** The [memory observability](memory-observability-design.md)
      and [parallel fetch](parallel-fetch-design.md) drafts require separate
      review and sign-off before deployment.

### Post-quantum exposure (recorded 2026-12-04)

All value-bearing authorisation was secp256k1 ECDSA, which Shor's algorithm
breaks; the overlay session exchange was X25519. That is the same posture
Bitcoin and Ethereum ship with, and nothing in the release claimed otherwise.

**Decided 2026-12-04: launch delayed.** The code now supports native post-quantum
authorisation. ML-DSA-65 primitives and a `Q…` address format are in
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
pinned ML-DSA/PQ vectors, and the adversarial review. The PQ block rules
apply from the first post-genesis block. Governance has its own activation
height. The next soak requires a fresh image and chain. Legacy P2PKH/P2CS spending, the BTC swap leg,
order-announcement signatures, and the overlay's X25519 authentication remain
Shor-broken. Overlay payload sessions use hybrid X25519 + ephemeral ML-KEM-768;
`overlay.key` is unchanged and the handshake is a hard cut. Overlay discovery
uses UDP 22526, PEX `overlayaddr`, an overlay DHT info-hash, and GitHub seed
lines. Keep the counted VTR fleet isolated. Discovery was tested separately by
`scripts/smoke/overlay-discovery.sh` (two containers, PEX-only, no STUN).
The stage-2
wallet, key-storage, signing, and desktop send/receive slice is complete; plan and measured costs are in
`docs/post-quantum-migration.md`, `docs/pq-wallet-design.md`,
`docs/pq-staking-design.md`, `docs/pq-governance-design.md`,
`docs/pq-cold-staking-design.md`, and
`docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`. The
`review-rc23` window remains ECDSA-baseline evidence and no longer covers the
release image.

## Known blockers

The [release decision](#release-decision) lists the gates in order. The
following security and recovery evidence is still missing:

- [ ] **Maintainer:** record the exact-SHA security review and resolve all
      release-blocking findings under the [2.0.0 policy](release-candidate-rc4.md#review-policy-for-200).
- [ ] **Wallet maintainers:** complete the owner-supplied legacy wallet
      comparison and demonstrate recovery with sufficient BTC history.
- [ ] **Swap maintainers:** validate monitoring, confirmation and durable
      recovery under adversarial conditions on independent nodes. Local
      tests cover reservations, encrypted recovery, per-chain observations,
      automatic BTC monitoring and fee-approved VTR refund replacement.
      [BTC refunds deliberately do not support fee replacement](atomic-swap-protocol.md#btc-refunds-are-not-fee-replaceable).
      The [60/60 fleet exercise](soak-log.md#2026-11-24--pass-13-candidate-80f9eef)
      and the December exercises used test funds. **No real-value swaps are
      approved.** See the [verification limits](atomic-swap-protocol.md#btc-verification-limits).

### Accepted risks and scoped exceptions

- `RUSTSEC-2025-0141`: the maintainer accepted the unmaintained `bincode`
  1.x dependency on November 7 and reconfirmed on November 9. The launch
  cut pins `=1.3.3`. Transaction IDs, block hashes, signing hashes and stored
  blocks depend on that encoding. An incompatible change would require a
  coordinated consensus decision. Controls include the capped `decode_v2`
  path, `MAX_PAYLOAD_SIZE` and `test_decode_v2_rejects_oversized_declared_length`.
- `RUSTSEC-2026-0620`: the [audit exception](../.cargo/audit.toml) covers
  `curve25519-dalek` 4.1.3 on stable Rust. The affected AVX-512 backend in
  4.x needs nightly, and the sole direct consumer uses the unaffected
  `x25519-dalek` path. [The audit script](../scripts/audit-deps.sh) checks
  direct normal dependencies. Reassess if the compiler or consumers change.
  The proposed `x25519-dalek` 3.0.0 and `curve25519-dalek` 5.1.0 upgrade
  was deferred because it changes the daemon bytes.
- The audit after the `serde_json` 1.0.157 update at `aa52b27`, carried into
  `f47a068`, recorded zero unignored vulnerabilities, one ignored advisory
  and nine allowed warnings. Repeat the audits against the selected release
  and torrent-tools locks. The historical result cannot clear a later build.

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
- [x] **BTC HTLC timing corrected.** The maker claims BTC first. The taker
      then uses the revealed secret to claim VTR. At funding,
      `BTC expiry = min(now + 48h, VTR expiry - 6h)`. The wallet requires
      more than one hour for the BTC leg and reserves at least six hours
      before the VTR refund. A refund deadline does not close the claim
      branch. See the [timing policy](atomic-swap-protocol.md#timing-policy).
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

### RC15 observation on 2026-12-01

Window `review-rc15`, `2026-11-29T13:38:13Z` to `2026-12-06T13:38:13Z`, **36 h elapsed of 168 h**.
The fleet ran `vtorrent/node:rc15`, daemon `39900f5e…`, three containers, zero restarts.

| Check | Result |
|---|---|
| Tip agreement | 2123, one hash across all three nodes |
| Prometheus coverage | 8666/8666 scrapes per node, 0 down, 0 gaps > 30 s |
| Errors / restarts | 0 errors, 0 panics, 0 deep reorgs, 0 restarts |
| Reorgs | 35–39 depth-1 reorgs per node (routine at `--regtest-fast-stake`) |
| Staking | active on two nodes: 1482 and 713 blocks staked |
| BTC SPV | synced, height 978,267 |

This observation covers the 1.90 daemon. The scheduled end on December 6
did not establish coverage for the [1.92 build](toolchain-192-binary-identity.md).
See the [release decision](#release-decision) for the current requirements.
