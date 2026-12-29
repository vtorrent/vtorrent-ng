# Mainnet launch runbook

Status: procedure for a separately approved mainnet launch. Mainnet is on
hold; the [release decision](mainnet-readiness.md#release-decision) records
the current blockers and the required fresh soak. This file does not approve a
release, a launch, or real-value swaps.

## 1. Launch parameters

Verify these values against the selected source before launch.

| Parameter | Value | Source |
|---|---|---|
| Network magic | `56 54 52 58` (`VTRX`) | `vtorrent-core/src/network.rs:43` |
| P2P port | `22526` | `vtorrent-core/src/network.rs:46` |
| RPC port | `22527` (daemon default `22525`) | `vtorrent-core/src/network.rs:49`, `vtorrent-daemon/src/config.rs:23` |
| Address prefix | `70` (`V…`) | `vtorrent-core/src/network.rs:37` |
| WIF version byte | `198` (uncompressed keys start `7…`; compressed keys start `W…`) | `vtorrent-core/src/network.rs:40`, `vtorrent-core/src/keys.rs:82` |
| Genesis message | `vTorrent 2.0 - Revived 2025 - Old holders made whole - No exchange needed` | `vtorrent-node/src/genesis.rs:20` |
| Genesis timestamp | `1_700_000_000` (frozen) | `vtorrent-node/src/genesis.rs:24` |
| Genesis bits | `0x1e0fffff` | `vtorrent-node/src/genesis.rs:27` |
| Target block time | 60 s | `vtorrent-node/src/consensus.rs:173` |
| Annual reward rate | 5% | `vtorrent-node/src/consensus.rs:148` |
| Min/max stake age | 6 h / 6 d | `vtorrent-node/src/consensus.rs:151`, `vtorrent-node/src/consensus.rs:154` |
| Min stake | 1 VTR | `vtorrent-node/src/consensus.rs:163` |
| Max supply | 20,000,000 VTR | `vtorrent-node/src/consensus.rs:166` |
| Max block size | 2,000,000 bytes post-genesis | `vtorrent-node/src/consensus.rs:19` |
| Max block sigops | 40,000 | `vtorrent-node/src/consensus.rs:22` |
| Protocol version | 5 | `vtorrent-p2p/src/message.rs:107` |
| Governance activation | height 120, without version signalling | `vtorrent-node/src/deployments.rs:47` |
| State rent | disabled by default (`state_rent_expiry_blocks = 0`) | `vtorrent-node/src/consensus.rs:229` |
| Launch-time floor | `LAUNCH_TIME = 1_796_515_200`; height 1 uses that floor, later blocks allow `7_200` seconds | `vtorrent-node/src/consensus.rs:64`, `vtorrent-node/src/consensus.rs:69`, `vtorrent-node/src/consensus.rs:73` |
| DNS seeds | seed1, seed2, seed3 under `vtorrent.org` plus `bootstrap/peers.txt` | `docs/dns-seeds.md` |
| Production timestamp floor | consensus rule, not a launch date | [consensus parameters](consensus-parameters.md#launch-time-floor) |

Genesis is deterministic. It embeds the legacy snapshot with 59,375 addresses
and 11,589,746.63 VTR. Changing `GENESIS_TIMESTAMP`, the genesis message, or
the snapshot invalidates the hash, UTXO root, independent verifier, and
snapshot commitment. Do not redefine these values at launch. The production
timestamp floor is a consensus check; it does not authorize a launch.

## 2. Pre-launch gate

Do not start the launch procedure until all of these items have written
evidence and the maintainer has approved the launch:

- [ ] The [release decision](mainnet-readiness.md#release-decision) is
      approved for a specific source, image, reviewed lockfile, and release
      artifacts. The hold is lifted only by a new recorded decision.
- [ ] Complete the fresh 168-hour soak on the feature-complete image after
      platform validation. An early `DRY RUN PASS` is not sign-off. Use the
      [release runbook](release-runbook.md#3-confirm-the-window) and retain the
      observations and final `signoff.md`.
- [ ] Review the exact shipping SHA under the
      [2.0.0 review policy](release-candidate-rc4.md#review-policy-for-200).
      Record the model, scope, tests, findings, disposition, and verdict.
      Unresolved Critical, High, or release-blocking findings keep the release
      in draft. The limited independent-human-review waiver is recorded, not a
      passed human review.
- [ ] Validate the installed client journeys on Linux, macOS, and Windows
      for the selected build. Keep build results separate from tests performed
      on each host.
- [ ] Verify the selected release checksums and both binary digests with
      `scripts/verify-release.sh` and `scripts/verify-release-image.sh`.
- [ ] Record every operator decision that cannot be derived from the
      repository: signing and key custody, platform signing certificates, and
      the approval for mainnet.
- [ ] If any funded legacy BTC wallet will be migrated, complete and record
      the independent review in `docs/btc-legacy-migration.md` before using
      `--confirm-mainnet-review`. Do not migrate an active wallet or claim
      that the review flag proves ownership.
- [ ] Confirm the [on-call runbook](oncall-runbook.md), pager ownership,
      escalation, monitoring, alert delivery, incident channels, and backups.
      The [backup policy](backup-policy.md) includes seed archives and two
      independent copies of the genesis snapshot and extraction tooling.
- [ ] Verify network configuration on the intended hosts: DNS records,
      bootstrap peers, RPC authentication, rate limits, and monitoring
      targets. Historical deployments are not a current health check.

## 3. Consensus activation and release scope

Governance activates at height 120 without version signalling. The
[governance and state rent record](consensus-parameters.md#governance-and-state-rent)
describes the parameter bounds and the fact that state rent starts disabled.
State rent requires a separate approved governance proposal and never becomes
active merely because the chain starts.

Real-value swaps are **not** approved by mainnet launch alone. The
[atomic-swap timing policy](atomic-swap-protocol.md#timing-policy) gives the
maker the first BTC claim, reserves a six-hour window for the taker's VTR
claim, and caps the BTC window at 48 hours. The
[verification limits](atomic-swap-protocol.md#btc-verification-limits) and
the open adversarial validation gate still apply. A launch decision must
record separate swap approval if any.

The existing BTC-SPV evidence is historical: the
[60/60 fleet-level exercise](soak-log.md#2026-11-24--pass-13-candidate-80f9eef)
used test funds and a particular build. It does not approve the selected
release or real-value activity.

## 4. Launch procedure

1. **Verify the release decision and artifacts.** Record the approved source
   SHA, tree, reviewed `release/Cargo.lock`, toolchain, both binary hashes,
   platform, entrypoint, and release checksums. Run
   `python3 scripts/verify-genesis.py` and retain its output. Confirm that the
   selected commit is the one covered by the review and fresh soak. If only
   documentation or operations records changed, review the exact tag commit
   and verify artifact identity as described in the
   [release decision](mainnet-readiness.md#release-decision).
2. **Cut and publish the release only after approval.** Follow
   [the release runbook](release-runbook.md). Build the draft release from the
   approved tag; confirm the desktop matrix, frontend checks, audits, Rust
   suites, daemon image, and all expected assets before publishing.
   `Cargo.lock`, the two macOS DMG files, the Windows NSIS installer, the Linux
   `.deb`, and the Linux `AppImage` must be present. The checksum job runs in
   the protected `release` environment and requires the tag to be an ancestor
   of `origin/main`. Attach only assets produced by the same tagged workflow
   run. The daemon and `btc-state-stage` hashes verify image content; Docker
   image IDs are informational across stores.
3. **Verify signing status.** A checksum manifest gives integrity, not
   provenance. If `release/minisign.pub` is present, require a valid
   `SHA256SUMS.minisig`. A missing secret is a failure once the public key is
   tracked or `VTR_REQUIRE_SIGNING=1` is set. Apple notarization and Windows
   Authenticode are separate decisions. State any unsigned result in the
   release notes.
4. **Bring up the seeds first.** Deploy the approved binary to the three seed
   hosts, verify the genesis hash and binary identity, and confirm the nodes
   connect to the intended mainnet network. Do not point an isolated regtest
   node at the public seeds.
5. **Publish bootstrap.** Update `bootstrap/peers.txt` and DNS records only
   after the seed configuration is verified. Confirm the published records
   match the intended hosts.
6. **Open the network.** Announce the launch only after the maintainer's
   approval and the pre-launch gate. Monitor peers, block height, alert
   delivery, and disk/RSS budgets.
7. **Verify the first blocks and claims.** Confirm that all seeds agree on the
   genesis hash and height, that height 1 is produced through the bootstrap
   claim path (`POST /api/v1/blockchain/bootstrap`), that ordinary staking
   follows from height 2, and that legacy claims behave as rehearsed. Stop
   and abort if seeds disagree or validation fails.
8. **Publish the launch checkpoint after height 10,000.** After about seven
   days, read the block hash at height 10,000 from at least two independent
   seeds and confirm that they agree. Follow
   [the checkpoint procedure](checkpoints.md#mainnet), including
   `scripts/checkpoint-hash.sh`, then start seeds and new nodes with the
   published `--checkpoint HEIGHT:HASH`. A checkpoint protects against a
   conflicting history through that height; block spacing alone cannot prevent
   long-range forgery.

## 5. Post-launch verification

- All seeds report the same genesis hash and advance together.
- `python3 scripts/verify-genesis.py` passes against the tracked snapshot.
- The deployed source, both binary digests, platform, and entrypoint match the
  recorded release evidence.
- Block cadence is near 60 seconds without sustained divergence.
- A legacy claim succeeds end to end, and the bootstrap claim is visible at
  height 1.
- RPC authentication, rate limits, and monitoring are active.
- The launch checkpoint is published and enforced with `--checkpoint`.
- Monitor the [BTC SPV alerts](../deploy/seeds-monitoring/vtorrent-alerts.yml):
  on a synced node with a scan in progress, `BtcSpvScanStuck` requires a
  nonzero last-scan timestamp older than 10 minutes and holds for 30 minutes,
  while `BtcSpvInitialScanSlow` requires a zero timestamp and holds for 60
  minutes. Verify live behavior on the approved build.

## 6. Rollback and abort

- Before height 1, stop the seeds and fix the issue; there is no chain to
  unwind.
- After blocks exist, a bad launch generally needs a new genesis and
  coordinated restart with a corrected binary. Record the decision in
  `docs/soak-log.md`; do not perform an unreviewed fleet downgrade.
- The historical rollback drill showed that a mixed-version fleet can fail to
  converge after an incompatible output or equal-work fork. Rollback after
  such a fork requires a coordinated re-upgrade or a separately approved new
  genesis. The current PQ block rules and fixed-height governance are not a
  reason to assume an older binary remains compatible.
- Reverting a binary is safe only while no incompatible output exists and the
  reverted binary accepts every block produced since the upgrade. Verify both
  conditions before reverting.

## 7. Post-launch obligations

- Use the [on-call runbook](oncall-runbook.md) for restarts, reorgs, bans,
  and recovery.
- Preserve seed backups, off-site copies, monitoring, and the incident
  channels; assign the pager before launch.
- Complete the remaining security, wallet-differential, swap, and platform
  obligations recorded in the [mainnet readiness checklist](mainnet-readiness.md).
- Never treat a planned soak end, a dry run, a historical exercise, or a
  successful automated check as release approval.

## 8. References

- [Mainnet readiness checklist](mainnet-readiness.md)
- [Soak log](soak-log.md)
- [Consensus parameters](consensus-parameters.md)
- [Release signing](release-signing.md)
- [Release runbook](release-runbook.md)
- [Atomic swap protocol](atomic-swap-protocol.md)
- [BTC SPV soak plan](btc-spv-soak-plan.md)
- [DNS seeds](dns-seeds.md)
- [Checkpoints](checkpoints.md)
- [On-call runbook](oncall-runbook.md)
- [Incident communications](incident-comms.md)
- [Backup policy](backup-policy.md)
- `vtorrent-node/src/genesis.rs`, `vtorrent-core/src/network.rs`,
  `vtorrent-node/src/consensus.rs`.
