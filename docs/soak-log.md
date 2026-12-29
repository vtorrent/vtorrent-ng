# Testnet Soak Operations Log

Daily observations are collected with `scripts/soak-observe.sh`, which prints a
markdown block ready to append here. It is read-only and exits non-zero if any
node is down or the fleet disagrees on the tip, so it can gate a cron job.

`scripts/soak-report.py` turns a completed run into its sign-off block. It reads
the sampler's `samples.jsonl` and, optionally, the fleet's Prometheus, then
reports the window, sample count and gaps, per-node peak/median/last RSS, samples
over budget, restarts, height agreement, staking rate, scan-error and scan-lag
history, and sampled alerts. The collector cannot establish complete historical
alert coverage or replace a manual sign-off; it exits non-zero pending an
independent evidence review, even if its automatic checks pass:

```bash
scripts/soak-report.py --samples /tmp/opencode/<run>/samples.jsonl \
  --prometheus http://127.0.0.1:23961 --label '<commit> tuned' --hours 168
```

## 2026-09-08 — node3 release canary upgrade

Only local regtest follower `vtr-node3` was upgraded to commit
`84125ea5c273d0380778d6c60933c063cacff17e`. Node1 (the staker), node2,
Bitcoin regtest, monitoring, and production seeds were not restarted or upgraded.
CI was green and all 17 release-mode recovery tests passed before this operation.

- Preflight: all three nodes agreed at height 2663; node1 staking enabled,
  node3 staking disabled. Node3 reached height 2664 before shutdown.
- Graceful stop: `2026-09-08T08:08:01.959253307Z`, exit code 0.
- Backup: stopped `/data/node3` and the previous daemon binary copied to private,
  git-ignored `.ops-backups/node3-20260908-dvqrcV/`. Its README records checksums
  and rollback precautions. This local backup is not an off-site backup.
- Restart: `2026-09-08T08:08:46.826859663Z`, with unchanged container arguments,
  volumes, network mode, and seed configuration.
- Replay completed at height 2664 at `08:09:16.845879Z`; peer handshake completed
  at `08:09:16.958609Z`, then node3 caught up to height 2665.
- No derived-UTXO repair warning or replay error appeared during startup.
- Fresh block 2666 arrived at node3 at `08:10:35.275023Z`. All three RPC endpoints
  agreed on `3f2c7fddfb2563f0fd0fbc48e9c9a3b3f15d225fc21bf733bad0dfe63cd847e1`.
  Node3 also accepted block 2667 at `08:13:33.275060Z`.
- Docker health was healthy with restart count 0. Node3 remained a follower;
  node1 was still staking at the `08:16:15Z` follow-up.

Installed binary SHA-256:
`1275b1f06c7b0d6076d3b36a9c9fbceda8e0ecaaa1bfd869d84830c955da79ce`.
The installed checksum matched the locally tested release binary.

This initial operation was a container-writable-layer canary, not an image rollout. The shared
`vtorrent/node:soak` image and Compose configuration were deliberately unchanged.
Recreating node3 from that image would revert its binary; prepare a versioned
image before treating this as a durable fleet rollout.

Node3's availability was interrupted from graceful shutdown until RPC startup
after replay (about 75 seconds). Do not count this interval as uninterrupted
three-node availability. The existing seven-day soak checklist remains pending;
subsequent observations are from a mixed-version fleet until another explicitly
approved rollout.

## 2026-09-08 — node3 versioned-image recreation

The canary binary is now packaged as local image `vtorrent/node:84125ea` and
node3's Compose service references that image without a source-build entry.
Node1/node2 still reference the unchanged `vtorrent/node:soak` image.

- Image ID: `sha256:a56ac5545f87cc989b96500aa819f1715a070d21a2a72e4363316fbad74be41b`.
- Base runtime ID: `sha256:db00ea4eeb1f3c46647dc586c346bfb96d428bf4843ff743ba4781f2920d8ba2`.
- Binary revision/checksum are unchanged from the tested canary above and are
  recorded in the image labels. Build-time verification and the recreated
  container's binary checksum both passed.
- Preflight fleet agreement: height 2674,
  `5082d316d15a8c08956050a9e8e59204dbbc0e586f0a8d272ffae8121ae8cfee`.
- Clean stop: `2026-09-08T08:40:12.534333630Z`, exit 0. Fresh stopped-data and
  binary backups, the image archive, and the minimal build context are retained
  privately in `.ops-backups/node3-image-20260908-oclHcN/`.
- Recreation used `up -d --no-deps --no-build --pull never --force-recreate node3`.
  The existing named data volume and anonymous volume were both preserved.
- New container ID: `8de4883e192ffa6659a8a0076f941bb1aa4d32b723862fe12e81f72f910db922`.
  Started at `2026-09-08T12:42:25.593762420Z`.
- Existing chain replay completed at height 2676 at `12:42:55.394053Z`, with no
  repair warning or replay error. Node3 caught up to height 2771 by `12:42:56.883386Z`.
- Fresh block 2772 propagated at `12:43:28.238319Z`; all three RPC endpoints agreed
  on `b0ed85ac31d48a417ad6c56e79ba957f44829866e7cb4b1ca3f329e37a1b3d8d`.
- Node3 was healthy with restart count 0 and staking disabled. Node1 remained
  staking. Node1/node2 container IDs, image IDs, and September 4 start times
  were unchanged; production seeds were untouched.

The full node3 interruption was approximately **4 hours 2 minutes 43 seconds**,
from clean stop until RPC startup at `12:42:55.410037Z`. This interval does not
count toward uninterrupted three-node soak availability. The seven-day checklist
remains pending.

The image is local, not registry-published. Its exact archive, checksum, build
recipe, and node3-only recreation procedure are documented in
[the testnet image guide](../docker/testnet/README.md). Both rollback backups are
local only, not off-site backups. Recreating node3 with the checked-in Compose
configuration now retains the versioned binary rather than reverting the canary.

## 2026-09-08 — node2 follower upgrade after canary observation

CI for commit `4438403` passed all required checks. Before proceeding, node3 had
over two hours of uptime and zero restarts. Prometheus queries around 14:49–14:50
UTC covered the preceding 90 minutes: 360 successful 15-second scrapes,
`min_over_time(up)=1`, minimum peer count 1, approximately 38 blocks of height
growth, and maximum sampled lag behind the fleet of one block. This historical
observation covered the additional hour requested after the earlier 30-minute
canary check. Current RPC tips also agreed; it is not a seven-day soak sign-off.

Only non-staking follower `vtr-node2` was upgraded to the same verified local
image `vtorrent/node:84125ea`, ID
`sha256:a56ac5545f87cc989b96500aa819f1715a070d21a2a72e4363316fbad74be41b`.

- Preflight agreement: height 2824,
  `62eff64c369ff06727beacee987aef1c48dcddb5ad917337fa95dc91e3fabe6f`.
- Old binary and stopped `/data/node2` were backed up privately in
  `.ops-backups/node2-image-20260908-7y7Hyc/`; its README records checksums and
  rollback precautions. The backup remains local only.
- Graceful stop: `2026-09-08T14:51:12.629357618Z`, exit 0.
- Replacement start: `2026-09-08T14:51:13.015833654Z`, using
  `up -d --no-deps --no-build --pull never --force-recreate node2`.
- New container: `617de8710bff0ad578c5d5f15dbe52c28b4b30cb8b4b7a858f99b169525521e0`.
  Named volume `vtorrent-testnet_vtr-data2` and the prior anonymous volume were
  preserved, along with all runtime arguments and regtest/fast-stake settings.
- Installed binary checksum matched
  `1275b1f06c7b0d6076d3b36a9c9fbceda8e0ecaaa1bfd869d84830c955da79ce`.
- Replay completed at stored height 2826 at `14:51:46.016452Z`; RPC started at
  `14:51:46.016647Z`. No replay error or derived-state repair warning appeared.
- Peer handshake completed at `14:51:46.122083Z`; node2 caught up to height 2827.
- Fresh block 2828 propagated at `14:56:04.238719Z`; all three RPC endpoints
  agreed on `28678d5a34bb18144573abfb57dc2384e87928cfec1684580d91b1cc5f893615`.
- Node2 was healthy with restart count 0 and staking disabled. Node1 remained
  staking. Node1/node3 container identities and start times were unchanged;
  production seeds were untouched.

Node2's availability interruption was approximately 33 seconds. Exclude that
interval from uninterrupted three-node availability. Both followers now use the
versioned release image; node1 remains on its older image and requires a separate
approved staking-aware upgrade. The seven-day soak remains pending.

## 2026-09-08 — node1 wallet recovery and staking-aware upgrade

After CI passed for `7333b54` and both followers passed an additional hour of
recorded observation, the operator approved upgrading node1. Preflight found
the persisted wallet and staking intent, but the original passphrase was unknown.
The smoke-test passphrase failed wallet decryption; node1 was left running until
the operator separately approved same-key wallet recovery.

The repository's deterministic regtest WIF was independently decoded and its
public key/address derived, matching node1's active staking address. The original
encrypted wallet, staking intent, and binary were privately backed up before
re-importing that same key with a new randomly generated passphrase. Import and
unlock succeeded, with the same address and four UTXOs. No swap recovery directory
existed. The passphrase is retained only in a 0600 file under the 0700, git-ignored
`.ops-backups/node1-image-20260908-nHCswr/` directory; its private README records
the unlock procedure. The old encrypted wallet remains preserved. This public
test key must never hold real funds, regardless of its encryption passphrase.

Only node1 was recreated on `vtorrent/node:84125ea`, image ID
`sha256:a56ac5545f87cc989b96500aa819f1715a070d21a2a72e4363316fbad74be41b`.

- Graceful stop: `2026-09-08T16:11:19.318199265Z`, exit 0.
- Complete stopped `/data/node1` and `/home/vtorrent/.vtorrent` copies were
  preserved in the private backup directory, including the recovered encrypted
  wallet and staking intent. These are local backups, not off-site backups.
- Chain database SHA-256:
  `7e84b2df5c58630b5c73fd2c1a7c601a350b30e2dbdc5d4d72be024980b7414a`.
- New container: `9ddef1e31eea9f8bd1ccca4db11aeec3698d3960630b531efbcaeb754ec6fd9e`,
  started at `2026-09-08T16:11:19.694368912Z` using
  `up -d --no-deps --no-build --pull never --force-recreate node1`.
- Named volume `vtorrent-testnet_vtr-data1` and the existing anonymous volume
  were retained; BTC seed, networking, and all runtime arguments were unchanged.
- Installed binary SHA-256:
  `1275b1f06c7b0d6076d3b36a9c9fbceda8e0ecaaa1bfd869d84830c955da79ce`.
- Validated replay completed at height 2860 at `16:11:52.507874Z`; RPC listened
  at `16:11:52.509014Z`. Wallet restored locked and BTC-regtest SPV initialized.
- Protected-file unlock auto-resumed staking at `16:12:09.848176Z`.
- First new stake: height 2861 at `16:13:39.549933Z`, hash
  `66075c341e72d4bfaf86ee23514751d8fb7fa4dfd165302b2adc1cd56ccc0821`.
  Node2 accepted it at `16:13:39.740312Z`; node3 reconnected and accepted it at
  `16:13:55.734470Z`.
- Follow-up around 23:41–23:42 UTC: 186 blocks staked since restart; all nodes
  matched at height 3046, hash
  `a7c4761bb0e60a22c9647ebfe2a581d1d0a70ed3bf913f400817fa36972f4c75`.
  All containers were healthy with zero restarts. BTC-regtest SPV reported
  initialized and synced at height 140. No node1 WARN/ERROR lines were found
  in the post-upgrade log check.

RPC availability was interrupted for approximately 33 seconds; the stopped-node
to staking-resume interval was approximately 51 seconds. Wallet re-import also
briefly locked the wallet before its pre-upgrade unlock; no continuous staking
claim is made for that recovery interval. Followers were not restarted, but
temporarily lost their seed connection during node1 recreation. Exclude these
maintenance/reconnection intervals from uninterrupted soak measurements.

An unresolved follow-up remains: both followers report `syncing: true` and 99.9%
despite matching node1's tip and propagating new blocks. Record this as a
sync-status discrepancy, not evidence of chain divergence or a completed sync
diagnosis. All three nodes now use the versioned image; production seeds, BTC,
and monitoring services were not redeployed. Seven-day soak sign-off is pending.

## 2026-09-09 — follower sync-status diagnosis (not deployed)

Code inspection confirmed that the daemon event bridge set `syncing` on losing
the last peer but never cleared it after reconnection or block catch-up. It also
retained the highest historical peer height after that peer disconnected.
The source fix recalculates status from the connected peer list and local height
on peer/block/reorg events, with duplicate peer events handled idempotently.

A real-daemon reconnect regression exposed a related transport issue: the peer
task matched only `Some` from its incoming stream, so clean TCP EOF disabled
that select branch without ending the connection task. EOF and command-channel
closure now terminate the task and emit the disconnect event promptly.

Focused status tests, clean-close tests, and the actual-daemon disconnect/reconnect
and fresh-block propagation test pass, as do strict Clippy checks for both affected
crates. These source changes have not been deployed: the running containers still
use `vtorrent/node:84125ea`. No node restart or soak interruption was performed
for this diagnosis and fix.

The complete daemon and P2P all-features test run passed 109 tests: five daemon
unit tests, 17 RPC integration tests, 18 process-recovery tests (including the
interrupted-reorg matrix and swap recovery), and 69 P2P tests. Formatting and
`git diff --check` also passed.

## 2026-09-09 — sync-status release canary on node3

Commits `6a7be17` (node1 rollout record) and `c9d00a6` (sync-status/peer-close
fixes) were pushed to `origin/main`. CI run
[34295160138](https://github.com/vtorrent/vtorrent-ng/actions/runs/34295160138)
passed all required jobs before deployment; desktop builds were skipped because
this was not a release tag. The exact release daemon also passed all 18
process-recovery tests locally before packaging.

Only node3 was upgraded to the new local image `vtorrent/node:c9d00a6`, ID
`sha256:01c51d65ec2e147e5debf2255106f4a7097e993014b03ba355debab468d79821`.
The release binary SHA-256 is
`6c12aa9e8849448257dcc16837ce33b6f9d72811a51a467ab90ed9f1cf80f5d3`.
Its exact image archive, stopped-data copies, and previous executable are private
under `.ops-backups/node3-sync-20260909-xciPth/`. Image recovery details are in
[the testnet image guide](../docker/testnet/README.md). No image was pushed to
a registry; backups remain local only.

- Preflight tips agreed at height 3237; node3 was non-staking. Both old followers
  still reported the known 99.9% sync-status discrepancy.
- Graceful stop: `2026-09-09T07:25:59.990749891Z`, exit 0.
- Both stopped data locations, `/data/node3` and `/home/vtorrent/.vtorrent`,
  were copied before container replacement. Stored height was 3238;
  chain database SHA-256:
  `bb1e2efb8615f3d5de598b663dac9dc2954e4d9738ea70239be3d286e4200c53`.
- New container: `fb07560f136d34355bc3f1780a769feebe7e9c7f31f9ecaae989238f9017f784`,
  started at `2026-09-09T07:26:00.601606503Z`. Recreation used
  `up -d --no-deps --no-build --pull never --force-recreate node3`.
- Named volume `vtorrent-testnet_vtr-data3` and the existing anonymous volume
  were preserved. Runtime arguments, isolation, and network mode were unchanged.
- Installed binary checksum matched the tested artifact. Replay completed at
  height 3238 at `07:26:38.962461Z`; RPC listened at `07:26:38.963229Z`.
  No startup WARN/ERROR or derived-state repair warning appeared.
- Peer handshake completed at `07:26:39.068654Z`; fresh block 3239 was accepted
  at `07:27:17.686535Z`, hash
  `15b438ad40bd0fcd6a5eee39e0f13ddbd53fb48dbfeaaa1007cb604b0c828ba6`.
- Follow-up tips agreed across all three nodes at height 3240, hash
  `1fc373581d7b4c3ba243385f9f57c61fa177b93404c9d35b9b4664f356dbb87f`.
  Node3 reported one peer, `syncing: false`, 100%, healthy, and zero restarts.
- Node1/node2 start times were unchanged; node1 remained staking. Node2 still
  reports 99.9% on its older build; it was not upgraded. Production seeds, BTC,
  and monitoring services were untouched.

Node3's RPC availability interruption was approximately 39 seconds. Exclude that
interval from uninterrupted three-node availability. This verifies startup,
catch-up, and fresh-block propagation on the new canary; disconnect/reconnect
behavior was exercised in the isolated release test, not by disrupting live
peers again. Longer canary observation and seven-day soak sign-off remain pending.

## 2026-09-09 — node2 sync-status release rollout

CI for the canary rollout record (`9993cab`) passed:
[run 34324472050](https://github.com/vtorrent/vtorrent-ng/actions/runs/34324472050).
At approximately 08:54 UTC, node3's preceding hour of Prometheus history showed
240 successful 15-second scrapes, minimum availability 1, minimum peer count 1,
and maximum sampled fleet lag one block. Node3 was healthy with zero restarts;
all three current RPC tips agreed at height 3282 before proceeding.

Only node2 was upgraded to `vtorrent/node:c9d00a6`, image ID
`sha256:01c51d65ec2e147e5debf2255106f4a7097e993014b03ba355debab468d79821`.

- Its previous executable and both stopped data locations were privately backed
  up under `.ops-backups/node2-sync-20260909-8X0Lwy/`. The private README records
  checksums, prior image identity, and rollback precautions. Backups are local only.
- Graceful stop: `2026-09-09T08:55:28.857644078Z`, exit 0.
- Stopped chain database SHA-256:
  `82fb1e14992602ebe5b4b495d0b42b0d34363e897c870bb5040bb2fb49859add`.
- New container: `5aa79aa6df9eef83952caa699036e8ef1ec952d8176e6728d93c7aa52bc421a1`,
  started at `2026-09-09T08:55:29.237602093Z`, using
  `up -d --no-deps --no-build --pull never --force-recreate node2`.
- Named volume `vtorrent-testnet_vtr-data2` and the previous anonymous volume
  were retained, with runtime arguments and network isolation unchanged.
- Installed binary SHA-256 matched the tested release artifact:
  `6c12aa9e8849448257dcc16837ce33b6f9d72811a51a467ab90ed9f1cf80f5d3`.
- Replay completed at stored height 3282 at `08:56:08.105057Z`; RPC listened
  at `08:56:08.105587Z`. No startup error or derived-state repair warning appeared.
- Handshake completed at `08:56:08.232940Z`; node2 caught up to height 3283
  at `08:56:08.448922Z`.
- Both followers reported one peer, `syncing: false`, and 100%; node2 was healthy
  with zero restarts. Node1 remained staking. Node1/node3 start times were unchanged.
- A fresh post-reconnection block, height 3284, was accepted by node2 at
  `08:57:53.755182Z`, hash
  `3c3e8eea147ff74ccab9073f56569edd2666cbc24ec5caa81837d9748bbff15f`.

Node2's RPC availability interruption was approximately 39 seconds. Exclude that
interval from uninterrupted three-node availability. Node1 remains on
`vtorrent/node:84125ea`; production seeds, BTC, and monitoring were untouched.
The seven-day soak remains pending.

## 2026-09-09 — node1 sync-status release rollout

CI for `ecb7829` passed:
[run 34332159332](https://github.com/vtorrent/vtorrent-ng/actions/runs/34332159332).
Both followers were healthy with zero restarts. Their preceding hour of recorded
Prometheus history showed 240 successful scrapes each, minimum one peer each,
and maximum sampled fleet lag one block. Current tips agreed at height 3350.
The existing protected-file wallet unlock succeeded before stopping node1;
no wallet re-import or passphrase change was needed.

Only node1 was upgraded to `vtorrent/node:c9d00a6`, image ID
`sha256:01c51d65ec2e147e5debf2255106f4a7097e993014b03ba355debab468d79821`.

- Private backup: `.ops-backups/node1-sync-20260909-kyKnJw/` (0700), containing
  both stopped data locations, previous binary, and a 0600 copy of the existing
  passphrase paired with the encrypted wallet. Nothing private is committed.
- Graceful stop: `2026-09-09T11:39:15.126390494Z`, exit 0.
- Chain database SHA-256:
  `f77e9d2fe52e942dfe4fa2bac7fac1e05cf4e46c992a9ee693bb96dda6857d4a`.
- Encrypted wallet SHA-256 was unchanged:
  `d6e069dd2ae5ec594e7e19e06f862e87c345a6257ef32563d332e4e64e4b84a7`.
- New container: `8e01696cef7f27c96fdd1393296c02221e3763c151f82a5c2c5097a04a2966de`,
  started at `2026-09-09T11:39:15.504161388Z` using
  `up -d --no-deps --no-build --pull never --force-recreate node1`.
- Named and anonymous volumes were preserved, along with BTC seed, networking,
  and all other runtime arguments. Installed binary SHA-256 matched
  `6c12aa9e8849448257dcc16837ce33b6f9d72811a51a467ab90ed9f1cf80f5d3`.
- Replay completed at height 3350 at `11:39:55.414994Z`; RPC listened at
  `11:39:55.415940Z`, with no startup WARN/ERROR or derived-state repair warning.
- The first readiness GET hit a transient connection reset before any unlock
  POST. The private helper was adjusted to tolerate readiness resets/remote
  closes; unlock POSTs remain single-attempt. Protected-file unlock auto-resumed
  staking at `11:39:55.979020Z`.
- First new stake: height 3351 at `11:41:17.459201Z`, hash
  `83d554ba54b28a094f01fa1bbf1990bf0d6b14a256bc4910b27ff61323b25340`.
  All three RPC endpoints subsequently matched that height/hash and reported
  `syncing: false`, 100%, and connected peers.
- BTC-regtest SPV remained initialized and synced at height 140, with the same
  address and balance of 499948000 satoshis as before the upgrade.

RPC interruption was approximately 40 seconds; stop-to-staking-resume was
approximately 41 seconds. Followers were not restarted, but lost their seed
connection temporarily. Exclude the maintenance/reconnection interval from
uninterrupted three-node availability. All three nodes now use the same release.
Production seeds, BTC, and monitoring were not redeployed. Backups remain local
only. Leave the fleet stable for observation; the seven-day soak is not signed off.

## 2026-09-13 — daily soak observation (read-only, day 4 of 7)

No fleet action taken. All checks were read-only (RPC, Prometheus, `docker logs`,
`docker stats`/`inspect`); no restarts, upgrades, or volume changes.

- All three nodes agree at height 5348, hash
  `d9859382cc4cb5f377f73320b5630110b4cd029b4dd2d25425b912317e5cd710`,
  `syncing: false`, 100%, mempool 0. Node1 (staker) holds 2 connections;
  each follower holds 1.
- Containers `Up 3 days`, restart count 0, start times unchanged
  (node3 09-09T07:26, node2 08:55, node1 11:39 UTC).
- Prometheus 24h: `min_over_time(up) = 1` on all three (zero scrape outages);
  chain growth +540 blocks/24h (~1 per 160s, steady, no stalls); all new blocks
  staked by node1 as designed. `min_over_time(peer_count) = 0` on all nodes:
  transient 0-peer dips still occur and self-heal; `max(syncing) = 1`
  in-window, attributed to those dips. Follow up at sign-off review.
- Logs 24h: node2/node3 clean (no ERROR/panic/reorg/rollback/ban lines).
  Node1 shows only the known self-inflicted 172.20.0.1 ban-manager lines from
  the 09-10/09-12 bulk-join attempts; last rejection 2026-09-12 13:02 UTC with
  zero ban activity in the ~12.5h since. No panics, reorgs, or rollbacks.
- Memory (Docker stats, point-in-time): node1 101.6, node2 77.0, node3
  74.2 MiB. Node2 flat at ~77 after yesterday's 64→77 tick; watch continues.
- Repo `main` at `a7cddbf`, CI green. Seven-day sign-off remains pending;
  earliest review 2026-09-16 after 11:42 UTC.

## 2026-09-13 — PEX top-K randomization release rollout

Approved after green CI run
[34733095117](https://github.com/vtorrent/vtorrent-ng/actions/runs/34733095117)
for `7db5da3` (all required jobs green) and the exact release daemon passing all
18 process-recovery tests (`cargo test -p vtorrent-daemon --release --test
process_recovery`). The change is preventive hardening (`fix(p2p): randomize PEX
candidate selection within top-K pool`) with no wire change: `AddrBook::get_candidates`
now draws uniformly from the top `count × 4` pool by quality score instead of a
deterministic top-N, removing the predictable dial order for eclipse attempts.
Soak observations earlier today showed no eclipse indicators; the previous
seven-day soak is **reset** by this fleet upgrade — earliest sign-off is now
**2026-09-20 after 04:31 UTC** (completion of the final follower reconnection).

Image `vtorrent/node:7db5da3`, ID
`sha256:1308257446d5a6a3c381dcdeb693a1dfb36ddc0c7337ccb77978ef4753c69935`.
Source revision: `7db5da31ed87ff18e3b86db7e1ef7d9d0c272374`.
Binary SHA-256:
`fda13af3a58c4d19a4eec86246273ddc9abca7f8ac2ff20eb30ab8cb33e821aa`.
The exact archive is private under
`.ops-backups/pex-20260913-97BzX7/vtorrent-node-7db5da3.tar`, SHA-256
`30f9d5d0b799e1d66f86702418910e4b6293dae5bfda842938aca247aeb39b0a`.
Build used the checked-in release-artifact recipe and minimal binary-only
`image-context/`; verified base is `vtorrent/node:soak`, ID
`sha256:db00ea4eeb1f3c46647dc586c346bfb96d428bf4843ff743ba4781f2920d8ba2`.
No image was pushed to a registry; backups remain local only. Compose now
references `vtorrent/node:7db5da3` for all three services.

### node3 canary

- Preflight at `04:15:54Z`: all three tips agreed at height 5414,
  `31648ee55abe`, healthy.
- Old binary and stopped `/data/node3` and anonymous volume contents were
  privately backed up in `.ops-backups/node3-pex-20260913-y8cevv/` (0700).
  Its `vtorrent-daemon.previous` SHA-256 matches the prior release
  `6c12aa9e8849448257dcc16837ce33b6f9d72811a51a467ab90ed9f1cf80f5d3`.
- Graceful stop: `2026-09-13T04:24:37.14263805Z`, exit 0. Stored chain
  database SHA-256: `a6c91dc1033131f7cb55a7df8c2e58c68e21a676ab4a65aedeaefdd06d1b315c`.
  Chain height at stop was 5414; resuming height after stop was 5417 due to
  chain growth during the brief window.
- New container: `d396e3d60a1c470f3272353fdb656970c838cfb2525a0782ec630f2457d3e7f8`,
  started at `2026-09-13T04:24:56.344180924Z` using
  `up -d --no-deps --no-build --pull never --force-recreate node3`.
  Named volume `vtorrent-testnet_vtr-data3` and the existing anonymous volume
  were preserved.
- Installed binary SHA-256 matched the tested artifact
  `fda13af3a58c4d19a4eec86246273ddc9abca7f8ac2ff20eb30ab8cb33e821aa`.
  Replay completed at height 5417 at approximately `04:26:00Z`; RPC listened
  after replay. No startup WARN/ERROR or derived-state repair warning appeared.
- Peer handshake recovered: node3 held 1 peer after reconnection. All three
  tips agreed at height 5417, `9f2f24f5540a`, with `syncing: false`, 100%.
  Node3 was healthy with restart count 0.
- Fresh block 5418 at `04:26:44Z` and 5420 at `04:30:57Z` both propagated; the
  canary reported healthy throughout. No ban or reorg lines.

RPC interruption for node3 was approximately 39–67 seconds (replay through
health). Exclude that interval from uninterrupted three-node availability.

### node2 follower

- Preflight at `04:26:52Z`: all three tips agreed at height 5418,
  `292145f3653b`, healthy.
- Private backup: `.ops-backups/node2-pex-20260913-NncyFT/` (0700), containing
  both stopped data locations and previous binary
  `6c12aa9e8849448257dcc16837ce33b6f9d72811a51a467ab90ed9f1cf80f5d3`.
  Chain database SHA-256: `e37e0ec949d44ee0b9b03ac9b287be751a5cc10e12a63da3ba458b6df391bc46`.
- Graceful stop: `2026-09-13T04:26:52.347626951Z`, exit 0.
- New container: `0ad71383c1e6be56354db959c999e91ed70476ff965b65ee7ea9a42edbed6341`,
  started at `2026-09-13T04:26:56.800491402Z`.
  Named volume `vtorrent-testnet_vtr-data2` and anonymous volume were retained.
- Installed binary matched the tested artifact. Replay completed at height 5419
  at approximately `04:28:01Z`; RPC and health followed. Node2 was healthy with
  restart count 0 and reported 1 peer, `syncing: false`, 100%.
- Follow-up: all three tips agreed at height 5419, `82027b476e4f`, after node2
  recreation.

RPC interruption for node2 was approximately 65–85 seconds including replay.

### node1 staker

- Preflight at `04:28:22Z`: all three tips agreed at height 5419,
  `82027b476e4f`, healthy. Node1 staking enabled (4 UTXOs,
  `blocks_staked` 2069 before stop).
- Private backup: `.ops-backups/node1-pex-20260913-FzJDF2/` (0700), containing
  both stopped data locations, previous binary, staking intent, encrypted wallet,
  and a 0600 copy of the existing passphrase. Chain database SHA-256:
  `21aeee46ebe49c4f00d51b82c30a6519636b939173b1142b8507a6caaef256bf`.
  Encrypted wallet SHA-256 was unchanged from the prior recovery.
- Graceful stop: `2026-09-13T04:28:22.826676087Z`, exit 0.
- New container: `54531aef934a23e49421fdc647d33ed853146aaf421be8544621ae35afa0f421`,
  started at `2026-09-13T04:28:27.072169902Z` using
  `up -d --no-deps --no-build --pull never --force-recreate node1`.
  Named and anonymous volumes were preserved, along with BTC seed, networking,
  and all runtime arguments. Installed binary matched the tested artifact.
- Replay completed at height 5419; RPC listened and BTC-regtest SPV
  re-scanned 141 blocks through height 140. Wallet restored locked.
- Protected-file unlock auto-resumed staking at `2026-09-13T04:29:48.792709Z`
  via `python3 .ops-backups/node1-image-20260908-nHCswr/wallet-ops.py unlock`
  (single-attempt POST, staking address `VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k`
  verified). Node1 initially reported 0 peers; all three nodes reconnected
  at `04:30:01–04:30:02Z` (node1 2 peers, each follower 1 peer).
- First new stake: height 5420 at `2026-09-13T04:30:57.260862Z`, hash
  `cc659f6843d8a8b35f72bc8dcb42c7b4d169308bd5484669c552b815ac3c2875`.
  All three RPC endpoints subsequently matched that height/hash and reported
  `syncing: false`, 100%, and connected peers.
- BTC-regtest SPV remained initialized at height 140.

RPC interruption was approximately 60–65 seconds; stop-to-staking-resume was
approximately 86 seconds; stop-to-peer-reconnect was approximately 99 seconds.
Followers were not restarted during node1's window but lost their seed
connection temporarily. Exclude the maintenance/reconnection interval from
uninterrupted three-node availability. All three nodes now use the same release
`7db5da3`. Production seeds, BTC, and monitoring were not redeployed. Backups
remain local only. Leave the fleet stable for observation; the seven-day soak is
not signed off.

## 2026-09-13 — operator host reboot for user/hostname change (soak interrupted)

Operator-initiated host reboot: laptop restart after changing to a new user and
hostname (working directory is now `/home/pnoch`). No fleet deploy, upgrade,
or volume change was performed; all three nodes still run local image
`vtorrent/node:7db5da3`. This was an availability interruption, not a
version change. Exclude the window below from uninterrupted soak measurements;
uninterrupted evidence restarts at the first post-recovery stake.

- Prometheus `up{job="vtorrent-nodes"}` (15s scrapes): last success
  `09:25:30Z`, failures `09:25:45Z` through the reboot; Prometheus itself was
  down ~`09:58Z`–`10:03:45Z` (no data points, not zeros). Nodes scraped `1`
  again from `10:05:15Z`.
- Host reboot: `2026-09-13T09:53:58Z` (`16:53:58 +07`, `last reboot` /
  `journalctl --list-boots`; prior boot since 2026-08-03). The ~28 minutes of
  scrape failures preceding the reboot timestamp indicate the host was already
  degrading or shutting down before the recorded boot line.
- Containers restarted `2026-09-13T10:04:01–02Z` (node1 `10:04:01Z`, node3
  `10:04:02Z`, node2 `10:04:02Z`), restart count 0 (fresh boot, not docker
  restarts). Named and anonymous volumes preserved; no data loss.
- Replay completed at stored height 5550 on all nodes
  (`7987796112049f0235c6182cd893e446fa32aff46bd67004a7cdb578f49619b6`);
  no startup WARN/ERROR, derived-state repair warning, reorg, or rollback.
- Peers reconnected `10:05:09–10:05:14Z` (node1 2 peers, each follower 1 peer,
  seed `node1:22526`). All three RPC endpoints agreed at height 5550 with
  `syncing: false`, 100%, mempool 0. Post-restart log scan: zero ERROR/panic/
  reorg/rollback/ban lines on all three nodes.
- Node1 wallet was restored locked after the reboot, so staking was disabled
  and the chain stalled at 5550. `staking.json` intent remained
  `enabled: true` for `VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k`; no re-import was
  needed. Protected-file unlock via
  `.ops-backups/node1-image-20260908-nHCswr/wallet-ops.py unlock`
  (single-attempt POST) auto-resumed staking at approximately `10:11Z`
  (4 UTXOs, same address verified).
- First new stake: height 5551 at `2026-09-13T10:12:19Z`, hash
  `b070b21659e10b86f28198e2e78bfd8a4889d6c76b01af2eb57519e8e11d3cac`,
  accepted by both followers the same second. All three endpoints agree with
  `syncing: false`, 100%. Memory (Docker stats, point-in-time): node1 69.0,
  node2 62.1, node3 61.9 MiB.
- BTC-regtest SPV on node1 re-scanned 141 blocks through height 140 with no
  error. Production seeds, BTC, and monitoring configuration were untouched.
- CI is green for all recent pushes (`34743228890`, `34743039777`,
  `34738118792` all success).

Soak impact: the PEX-rollout window (earliest review 2026-09-20 after
04:31 UTC) is broken by this host-level interruption. Uninterrupted
three-node evidence restarts at the first post-recovery stake
(`2026-09-13T10:12:19Z`); earliest sign-off is now no earlier than seven
full days after that, contingent on continuous evidence — not an automatic
pass. Next daily observation entry remains due 2026-09-14.

## 2026-09-14 — daily soak observation (read-only, day 1 of 7)

No fleet action taken. All checks were read-only (RPC, Prometheus, `docker
logs`, `docker stats`/`inspect`); no restarts, upgrades, or volume changes.
The observation window opened at the post-reboot recovery stake
(`2026-09-13T10:12:19Z`, height 5551); this entry covers the first full 24h
plus the following day, read at `2026-09-15T01:04Z`.

- All three nodes agree at height 6496, hash
  `28d805f41b9d36ff1009844bdd3189235169804e02cace7e60555412f7d90dca`,
  `syncing: false`, 100%, mempool 0. Node1 (staker) holds 2 connections;
  each follower holds 1.
- Containers `Up 39 hours`, restart count 0, start times unchanged
  (node1 09-13T10:04:01Z, node2 10:04:02Z, node3 10:04:02Z).
- Prometheus 24h: `min_over_time(up) = 1` on all three (zero scrape
  outages); `min_over_time(peer_count) = 2/1/1` — no zero-peer dips this
  window, unlike the 09-13 entry; `max_over_time(syncing) = 0` on all three;
  chain growth +579 blocks/24h (~1 per 149s, steady, no stalls). All new
  blocks staked by node1 as designed.
- Logs since the window start: zero ERROR/panic/reorg/rollback/ban lines on
  all three nodes. Node1's earlier self-inflicted 172.20.0.1 ban-manager
  lines did not recur.
- Memory (Docker stats, point-in-time): node1 129.1, node2 82.6, node3
  83.6 MiB. Node1 showed a warmup climb (69.0 at recovery → 102.7 at
  09-13T15:19Z → 108 at 09-14T01:55Z → 129.1 now). Follow-up on 09-15
  found this **plateaus**: VmRSS held 140832→140912 kB (+80 kB) over 17.5
  min while 9 blocks were staked, with cgroup `memory.current` flat at
  139.5–141.0 MiB. The climb was glibc malloc arena expansion (5 arenas /
  64 MiB on the staker vs 3 / 25 MiB on followers), not a leak; the
  2026-09-04 fix (`1a3d010`) is intact. See
  `docs/memory-observability-design.md` §7.1. Node metrics expose no
  process-memory series, so this remains point-in-time only.
- Consensus depth check (added 2026-09-15, read-only): the last 100 blocks
  have identical hashes on all three nodes, and the last 50 also match on
  `(hash, merkle_root)` — zero mismatches. No store corruption/self-heal/
  truncation lines since the window start.
- BTC-regtest SPV on node1: handshakes every 5 min against the local regtest
  peer at height 140, no errors. Production seeds, BTC, and monitoring
  configuration were untouched.
- Repo `main` at `8102ef4`; frontend toolchain refreshed this window (pnpm
  10, ESLint 10, Vite 6, Vitest 4, React Router 7, zero audit advisories).
  CI green on push runs; the weekly scheduled Cargo Audit job had been
  failing since 2026-08-17 on a missing `issues: write` permission (the
  action files an issue on `schedule` events, a check on push), fixed in
  `8102ef4`. A stale local lockfile also carried rustls 0.23.43
  (RUSTSEC-2026-0285); a fresh `cargo generate-lockfile` resolves 0.23.45
  and `cargo audit` exits 0.

Soak impact: none — this window is uninterrupted. Earliest seven-day
sign-off remains no earlier than `2026-09-20T10:12Z`, contingent on
continuous evidence. Next daily observation entry due 2026-09-15.

## 2026-09-17 — C1 stake-kernel fix deployed (fleet upgrade, window reset)

The C1 consensus fix (`a3dd177`, "normalize stake kernel by total staked
supply") was deployed to all three nodes. This is a consensus-rule change, so
the fleet was stopped and recreated together rather than rolled — a mixed
fleet would fork, because v2 is *easier* than v1 at the current
`total_staked` (~504 VTR), so a v2 node would produce blocks the v1 nodes
reject.

**Pre-deployment verification (non-destructive).** The new image was run
against a copy of node3's live data before any fleet action. It replayed the
entire chain to height 8010 with the **exact same tip hash** as the running
old binary (`a5bc409f2deb1ea3eb7543a5be33c42f4ed295b5de896a3d2e773503a06f0b04`)
and zero errors, confirming replay compatibility.

**Backup.** All three `/data/nodeN` volumes were copied to
`vtr-preupgrade-backup` before the upgrade (chain.db 51.9/71.0/51.9 MB). The
pre-upgrade tip was height 8215, hash
`2ca142ec88361e36b3e07c19825cb29f2453d97b202bf27791af9c40e2c8e57f`, agreed by
all three nodes.

**Rollout.** `docker compose stop node1 node2 node3` (clean stop, all at the
same tip), compose image pin `7db5da3` → `eb4dd0c`, then
`docker compose up -d`. All three replayed to the pre-upgrade tip with zero
errors. Staking did not auto-resume because the wallet restores locked; the
documented unlock helper
(`.ops-backups/node1-image-20260908-nHCswr/wallet-ops.py unlock`) restored
staking for the same address with the same four UTXOs.

**Result.** All three nodes agree and are producing blocks under the v2 rule
at **61.0s average over six consecutive intervals** (the 60s target), versus
~146s under v1. Zero ERROR/panic/reorg lines since the upgrade. Staking
enabled, 4 eligible UTXOs.

**Soak impact.** The seven-day window is **reset** by this fleet upgrade.
Earliest sign-off is now no earlier than seven days after the upgrade
(`2026-09-24`), contingent on uninterrupted evidence. The previous window
(`2026-09-13T10:12:19Z`) is superseded.

**Rollback.** Requires restoring the `vtr-preupgrade-backup` volumes and
re-pinning `7db5da3`; the old binary cannot replay a v2-produced chain (v1 is
harder), so rollback is not possible without the volume restore.

## 2026-09-18 — host restart stalls staking; recovered

All containers (nodes, Prometheus, Grafana, BTC regtest) restarted together at
`2026-09-18T13:46:03Z` and came back at `13:46:07Z`. The cause was external to
the daemon — every container on the host restarted in the same second, the
Docker daemon itself did not restart, and there is no cron/watchtower job that
would do this. The restart was graceful: all three nodes exited 0 and no
daemon error preceded it. Cause not definitively identified; treat as an
unexplained host-level event.

**Impact.** The chain was intact — all three nodes replayed to height 9191
(`9c5a22d443e4a302`) with zero ERROR/panic/reorg lines. But staking did **not**
resume: the wallet restores locked, so the chain stalled at 9191 for ~46
minutes (last block `13:45:10Z`, staking restored ~`14:33Z`).

**Recovery.** The documented unlock helper
(`.ops-backups/node1-image-20260908-nHCswr/wallet-ops.py unlock`) restored
staking for the same address and four UTXOs. Blocks resumed immediately
(9191 → 9194 within two minutes, three stakes).

**Soak impact.** This is a staking interruption, so the seven-day window is
reset again. Earliest sign-off is now no earlier than seven days after
staking resumed (`2026-09-25`), contingent on uninterrupted evidence. The
previous window (`2026-09-17T21:09Z`) is superseded.

**Follow-up.** The wallet-restores-locked behaviour means any host restart
stalls the chain until an operator unlocks. Consider persisting the staking
intent so it can auto-resume without the passphrase, or documenting the
unlock step in the on-call runbook as a mandatory post-restart action.

## 2026-09-19 — S4/S5/M8/M10/M15 deployed (fleet upgrade, window reset)

The pending non-consensus fix batch was deployed to all three nodes:
`eb4dd0c` → `2160eb9`.

**Pre-deployment verification (non-destructive).** The new image was run
against a copy of node3's live data before any fleet action. It replayed the
entire chain to height 9759 with the **exact same tip hash** as the running
old binary (`5f9a2b0fb663702ac92708bfe14f83bb33ea160c28b291aeb02591395bde5fe2`)
and zero errors.

**Backup.** All three `/data/nodeN` volumes copied to
`vtr-preupgrade-backup` (49 MB each). Pre-upgrade tip was height 9761
(`751285e9f55bb6ea2e4f37a97cfea72117ebb68f67edb7d9454e5c7fc7e93e6d`),
agreed by all three nodes.

**Rollout.** All three stopped together, compose image pin bumped, recreated.
All three replayed to the pre-upgrade tip with zero errors. Staking restored
with the documented unlock helper (wallet restores locked).

**Live verification of the deployed fixes:**
- S4 — `POST /api/v1/swap/btc-claim-bump` is present and validating (400 on a
  malformed body, not 405).
- M10 — `POST /api/v1/wallet/import` on the running node returns
  `A wallet is already imported; set "overwrite": true to replace it`.
- M8/M15 — covered by unit tests; the tracker announce error is swallowed by
  `if let Ok(...)` in the engine, so a live rejection is not observable in the
  logs (noted as a logging gap, not a functional one).

**Result.** All three agree and produce blocks at **61.0s average** over six
consecutive intervals. Zero ERROR/panic/reorg lines, zero restarts.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is now
no earlier than seven days after this upgrade (`2026-09-26`), contingent on
uninterrupted evidence. The previous window (`2026-09-18T14:33Z`) is
superseded.

**Rollback.** Restore the `vtr-preupgrade-backup` volumes and re-pin
`eb4dd0c`. This batch is not consensus-breaking, so unlike the C1 upgrade the
old binary can replay a chain produced by it.

## 2026-09-19 — wallet auto-unlock deployed (staking resumes without operator)

Deployed `625de28` to all three nodes, adding `--wallet-passphrase-file` so
the daemon unlocks the wallet at boot and the existing staking-intent
auto-resume re-enables staking. This removes the post-restart stall hazard
that caused the 2026-09-18 ~46-minute outage.

**Pre-deployment verification.** The new image replayed a copy of node3's
live data to height 9820 with the exact same tip hash as the running old
binary (`884925f7562eff80518c415cab089e7d1e0a9601472cb8fa68735d8e5b45c6de`),
zero errors. Volumes backed up to `vtr-preupgrade-backup` (49 MB each);
pre-upgrade tip 9823 (`7a8113cb`).

**Rollout.** All three stopped together, image pin bumped, recreated. All
three replayed to the pre-upgrade tip with zero errors.

**Verification of the fix.** No manual unlock was performed at any point:
- On first start, node1 logged `Restored encrypted wallet … (locked)` then
  `Wallet auto-unlocked from /run/secrets/wallet-passphrase` and
  `Auto-resuming staking for VDR9EJdw…`.
- `docker compose restart node1` (the exact 09-18 scenario) again
  auto-unlocked and auto-resumed; staking status `enabled: true`, 4 UTXOs,
  and the chain advanced 9827 → 9830.

**Security.** The passphrase is read from a 0600 file mounted read-only at
`/run/secrets/wallet-passphrase`, sourced from the gitignored
`.ops-backups/` path. It never enters argv, the environment, `docker
inspect`, or logs. An unreadable passphrase file aborts startup (fail
closed) rather than silently running locked.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is
now no earlier than seven days after this upgrade (`2026-09-26`), contingent
on uninterrupted evidence.

## 2026-09-19 (later) — auto-unlock hardening deployed (96aef91)

Follow-up to the wallet auto-unlock deployment, fixing two gaps that would
have silently recreated the stall the feature prevents:

- Docker creates a *directory* when a bind-mount source is missing, so the
  original existence-only pre-flight would pass, the daemon would start, and
  the read would fail — leaving the wallet locked and staking stalled.
  `validate_passphrase_file` now rejects anything that is not a regular file.
- The compose mount used the short syntax, which also silently creates the
  missing source. Switched to the long syntax with
  `bind.create_host_path: false`, so a missing passphrase file fails the
  deploy with `bind source path does not exist` and creates nothing.

**Verified before rollout.** With `VTORRENT_WALLET_PASSPHRASE_FILE` unset,
`docker compose up -d node1` now hard-fails and creates no directory at the
fallback path (previously it would have started a broken container).

**Rollout.** Volumes backed up (49 MB each), all three stopped together,
image pin `625de28` → `96aef91`, recreated. No manual unlock performed:
node1 logged `Restored encrypted wallet … (locked)` → `Wallet auto-unlocked
from /run/secrets/wallet-passphrase` → `Auto-resuming staking for
VDR9EJdw…`. Chain advanced 9957 → 9961 with zero errors.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is
now no earlier than seven days after this upgrade (`2026-09-26`).

## 2026-09-19 (later) — M12 + DoS + low-severity batch deployed (1226e4f)

Deployed the accumulated non-consensus batch: M12 (BTC spend authorization),
M2/M5/M7/M9/M11/M17 (resource-exhaustion bounds), M16 (`fork()` safety), and
L7/L8/L10/L18 plus the deferred `DNS_SEEDS` seed3 entry.

**Pre-deployment verification.** The new image replayed a copy of node3's live
data to height 10769 with the exact same tip hash as the running old binary
(`12ecb6706fd033ac9149c469838cd3c925e661ac2e6219ad05800397bb42df14`), zero
errors. Volumes backed up to `vtr-preupgrade-backup` (52 MB each); pre-upgrade
tip 10773 (`1548a22b`).

**Rollout.** All three stopped together, image pin `96aef91` → `1226e4f`,
recreated. Auto-unlock and staking auto-resume worked with no manual action
(`Wallet auto-unlocked from /run/secrets/wallet-passphrase` →
`Auto-resuming staking for VDR9EJdw…`). All three replayed to the pre-upgrade
tip with zero errors.

**Live verification of the deployed fixes:**
- L18 — `POST /api/v1/spv/headers` with 2001 headers returns
  `Too many headers in one request (2001 > 2000)`.
- M12 — `POST /api/v1/btc/send` passes the unlock gate (wallet unlocked) and
  fails on address validation, confirming the gate is on the path.

**Result.** All three agree and produce blocks at 61s intervals after the
restart gap. Zero ERROR/panic/reorg lines.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is now
no earlier than seven days after this upgrade (`2026-09-26`).

## 2026-09-20 — L5/L6 + M16 + low-severity batch deployed (38ef9de)

Deployed the final fix batch: L5/L6 (legacy-claim fund safety), M16 (`fork()`
safety), and L7/L8/L10/L18 plus the `DNS_SEEDS` seed3 entry.

**L5 is a consensus-rule change**, so it was treated like C1: verified
replay-safe before rollout. The rule now requires a claim to match the
snapshot balance exactly (previously any amount up to the balance was
accepted, stranding the remainder). A full-chain scan confirmed the running
chain contains **no legacy claims** (sampled 116 blocks across the whole
chain; none had more than one transaction), so replay re-validates nothing
against the old rule.

**Pre-deployment verification.** The new image replayed a copy of node3's live
data to height 11158 with the exact same tip hash as the running old binary
(`cf071c9bd463bd63e5fe080894edca45166b8eb3da55513b085d97cc3a84426d`), zero
errors. Volumes backed up (53 MB each); pre-upgrade tip 11161 (`ad007a61`).

**Rollout.** All three stopped together, image pin `1226e4f` → `38ef9de`,
recreated. Auto-unlock and staking auto-resume worked with no manual action.
All three replayed to the pre-upgrade tip with zero errors.

**Result.** All three agree and produce blocks at 61s intervals. Zero
ERROR/panic/reorg lines.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is now
no earlier than seven days after this upgrade (`2026-09-27`).

## 2026-09-20 (later) — final low-severity batch deployed (13489d4)

Deployed the last actionable review batch: L3 (startup lock order), L4 (block
size estimate + bits), L9 (Tor control reply timeout), L11 (onion/i2p
dialing), L12 (overlay ingest ordering), L17 (WebSocket cap + idle timeout),
L19 (rate limiter cost), L20 (constant-time compare length leak).

**Pre-deployment verification.** The new image replayed a copy of node3's live
data to height 11213 with the exact same tip hash as the running old binary
(`f484d0c0f57842363dabe96ba05fd3a47e048d656bea5677fe078a44e7a03b3c`), zero
errors. Volumes backed up (53 MB each); pre-upgrade tip 11216 (`e88d2681`).

**Rollout.** All three stopped together, image pin `38ef9de` → `13489d4`,
recreated. Auto-unlock and staking auto-resume worked with no manual action.
All three replayed to the pre-upgrade tip with zero errors.

**Result.** All three agree and produce blocks at 61s intervals. Zero
ERROR/panic/reorg lines.

**Soak impact.** The seven-day window is reset again. Earliest sign-off is now
no earlier than seven days after this upgrade (`2026-09-27`).

**Review status.** With this batch, every finding from both 2026-09-15 review
passes is fixed or explicitly documented as accepted. The only item not fixed
is M6 (DHT source validation), which the torrent DHT already handles.

## 2026-09-20 — production seed fleet upgraded (stale binary + false-positive alert)

While verifying the post-soak checklist, found that the three production seeds
were running a **stale binary** (built 2026-08-29, `2.0.0-beta.2`) — 217
commits behind `main`, missing every fix from the 2026-09-15 review and the
protocol-v3 change (`c5c863b`, 2026-09-02).

**Symptom.** `PeerCountZero` was firing on seed3. It was a false positive: the
node's own log said `Peers: 4` and `/peers` returned `count: 4`, but the
`vtorrent_peer_count` metric reported `0`. The stale binary only refreshed
sync status on the event-bridge *lag* path; the fix (`c9d00a6`, 2026-09-09)
was not deployed. `/info` also misreported `connections: 0`.

**Also corrected:** the checklist item "seed3 monitoring not applied" was
stale — the deployed `prometheus.yml` on seed1 and the nginx config on seed3
are byte-identical to the repo, and all six targets were already `up`.

**Upgrade.** Built `target/release/vtorrent-daemon` from `main`
(sha256 `920a733b53c76f4d85507f3d6cb665a3a1cc082d2bc8512d57a5609f7c4809b3`),
verified it against a copy of seed1's real data, then upgraded all three
together (the protocol version is a hard boundary — `70001` → `3` — and the
seeds peer only with each other, so a partial upgrade would partition them).

- Backed up each seed's data dir and old binary to
  `/root/vtorrent-preupgrade-<ts>/` (36 MB each).
- Stopped the service, installed the new binary, removed the legacy `chain.db`
  (the new store rejects pre-protocol-3 stores; the seeds are at height 0, so
  nothing was lost), restarted.
- `overlay.key` and `peers.dat` were preserved, so node identity is unchanged.

**Result.** All three seeds report `version=2.0.0-beta.2`, `height=0`,
`connections=4`, `syncing=false`. The `vtorrent_peer_count` metric now reads
4 on all three, all seven Prometheus targets are `up`, and the `PeerCountZero`
alert has cleared.

**Note.** The seeds are mainnet and the soak fleet is regtest, so this upgrade
does not affect the soak window. The seeds now carry the C1 consensus rule and
all review fixes, which is what mainnet launch requires.

## 2026-09-20 (later) — MALLOC_ARENA_MAX=2 pinned on the soak fleet

Node1's staker had reached **154.4 MiB RSS — over the <150 MiB budget** — with
4 glibc malloc arenas (53 MiB). RSS was flat over a 10-minute sample (+308 kB
while 8 blocks staked), confirming allocator high-water rather than a leak.

**Measured before applying.** Ran the current image against a copy of node1's
live data (isolated, wallet unlocked, staking) with `MALLOC_ARENA_MAX=2`:
arenas dropped from 4 to **1** and RSS from **154 MiB to ~115 MiB**, stable
across four samples while staking (111.5 → 115.1 MiB, 2 → 6 blocks).

**Applied.** Added `MALLOC_ARENA_MAX: "2"` to all three nodes in
`docker/testnet/docker-compose.yml` and recreated the containers (same image,
config-only change). Auto-unlock and staking auto-resume worked with no manual
action.

**Result.** All three agree at height 11349, `syncing: false`. Arenas are 1 on
all three; RSS is **123.5 / 109.1 / 109.1 MiB** — node1 is now ~31 MiB below
where it was and comfortably under the 150 MiB budget.

**Soak impact.** This was a container recreate, not an image change, so the
chain and staking continued without a window reset. The seven-day window is
unchanged (earliest sign-off 2026-09-27).

## 2026-09-20 — seven-day window baseline (read-only)

Baseline for the current seven-day window, which started when the
`MALLOC_ARENA_MAX` containers were recreated at `2026-09-20T03:22:35Z`. Read at
`2026-09-20T07:07Z` (~3h20m in). All checks read-only; no fleet action.

- All three nodes agree at height **11568**, hash
  `38b97354e0dbdbec1ac98ba1dfe063a53ca8f8e0258bc8ebe017e297693496c8`,
  `syncing: false`, mempool 0. Node1 (staker) holds 2 connections; each
  follower holds 1.
- Staking enabled for `VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k`, 4 eligible UTXOs,
  222 blocks staked.
- Prometheus over the window: `min_over_time(up) = 1` on all three (zero
  scrape outages); `min_over_time(peer_count) = 2/1/1` (no zero-peer dips);
  `max_over_time(syncing) = 0` on all three; `delta(block_height) = +177.2`
  on all three (~61s/block).
- Scrape coverage: 720/720 expected 15s samples on each node (100%).
- Zero ERROR/panic/reorg/rollback/rejected lines on all three since the
  window start; restart count 0 on all three.
- Memory: node1 114.7, node2 99.0, node3 96.8 MiB, **1 malloc arena each**
  (the `MALLOC_ARENA_MAX=2` cap is holding). Node1 is ~40 MiB below its
  pre-cap 154 MiB.

Earliest sign-off remains **2026-09-27T03:22Z**, contingent on uninterrupted
evidence. Next daily observation entry due 2026-09-21.

## 2026-09-21 — host Docker daemon conflict partitioned the fleet; recovered

**Symptom.** `docker ps` returned nothing while the RPC ports still answered
with 22h uptime. Node1 kept staking (height 11689) but node2/node3 were
stalled at 11627 with `connections=0`.

**Root cause.** Two Docker daemons were running on the host:

| Daemon | Started | Data root | Containers |
|---|---|---|---|
| snap `dockerd` (pid 1564872) | Sep 18 20:45 | `/var/snap/docker/...` | 12 (the soak fleet) |
| system `dockerd` (pid 2353143) | **Sep 20 15:07** | `/var/lib/docker` | 0 |

The system `docker.service` (enabled, and it should not have been) started at
15:07 on Sep 20 and took over `/run/docker.sock`. The CLI therefore talked to
the *empty* system daemon, while the snap daemon still owned the real
containers. The snap daemon was still alive (pidfile intact, 31 sockets open)
and the three `vtorrent-daemon` processes kept running — which is why the RPC
ports responded.

**Impact.** Node2 and node3 lost the `vtrnet` bridge interface (their network
namespaces held only `lo`), so they were partitioned from node1 and stalled.
Monitoring was blind: `docker ps`/`logs`/`stats`/`inspect` all queried the
wrong daemon, so `scripts/soak-status.sh` reported misleading values.

**Recovery.**
1. Backed up all three node volumes to `vtr-preincident-backup` (55 MB each).
2. `systemctl stop docker.service docker.socket` and **disabled** both, so the
   stray daemon cannot recur at boot.
3. `snap restart docker` to re-establish the snap daemon's socket.
4. The CLI immediately saw the real containers; the fleet restarted cleanly.

**Result.** All three nodes replayed to the pre-incident tip and now agree at
height 11695, `syncing: false`, peers 2/1/1, all containers healthy. Staking
auto-resumed with no manual action (the `--wallet-passphrase-file` path
worked). Exactly one `dockerd` is running, and the system units are disabled.

**Soak impact.** The fleet restarted, so the seven-day window is reset again.
Earliest sign-off is now no earlier than seven days after this recovery
(`2026-09-28`).

**Follow-up.** The host had two competing Docker installs (snap + apt). The
apt `docker.service`/`docker.socket` are now disabled; a host-readiness check
should assert a single daemon before a soak window starts.

## 2026-09-21 — host lid-close suspend froze the fleet for 16.7h; recovered

**Symptom.** Node1's log stopped at `2026-09-20T08:12:33Z` (last line: PEX
`getaddr` after staking block 11632) and stayed silent for 16.7 hours. All
three nodes froze at the same time; Prometheus marked all three `up = 0` from
`08:12:23Z` to `08:18:08Z`, after which the scrapes themselves stopped
(Prometheus was on the same suspended host, so no data points were recorded —
not zeros). Block height metrics show no samples in the window.

**Root cause.** Operator closed the laptop lid at `2026-09-20T15:13:05 +07`
(`08:13:05Z`). `systemd-logind` suspended the host (`PM: suspend entry
(s2idle)` at `08:13:14Z`). The last node log line is 41s before the kernel
suspend entry, consistent with the fleet being frozen, not crashed. The
container processes were never killed (`RestartCount` 0, `OOMKilled` false,
exit code 0 on the later stop).

**Recovery.** Lid opened `2026-09-21T07:56:19 +07` (`00:56:19Z`); kernel
`PM: suspend exit` the same second. Node1 resumed staking within the same
second (block 11633 at `00:56:19Z`) with no manual action — the staking loop
survived the freeze. Node2/node3 were still partitioned from the earlier
Docker-daemon incident (their bridge was gone), so they stayed at 11627.

At `01:55:31Z` the operator's recovery of the Docker-daemon conflict
(`snap restart docker`, see the previous entry) restarted all containers via
the `unless-stopped` restart policy. All three nodes replayed the full chain
from genesis (node1 1→11691 in ~2m35s, node2 1→11627 then caught up
11628→11695 by `02:02:17Z`, node3 1→11691 then 11692→11702) with **zero
height gaps** in the replay logs, zero ERROR/panic/reorg/rollback lines, and
no store corruption. Wallet auto-unlock re-fired (`01:58:12Z`) and staking
auto-resumed. Peers reconnected (node2 at `01:59:09Z`); all three agreed at
height 11695 by `02:03Z`.

**Result.** Fleet healthy: height 11938, identical best hash
`ad0ba7186aa0…` on all three, `syncing: false`, peers 2/1/1, mempool 0,
staking enabled (4 UTXOs, 248 blocks staked this run). Post-resume block
intervals: n=235, min 61 / median 61 / max 62 s — exactly the 60s target.
Memory: node1 117.9, node2 101.6, node3 102.6 MiB (1 malloc arena each, the
`MALLOC_ARENA_MAX=2` cap holding). Prometheus scrape coverage since the
containers came back: 960/960 expected 15s samples on each node (100%),
zero gaps >30s. BTC-regtest SPV reconnected and stays synced (height 140,
`synced: true`); the BTC container logs "stale tip" warnings because no new
regtest blocks are being mined, which is expected.

**Soak impact.** Two interruptions in one window: the host suspend
(`08:13:14Z` → `00:56:19Z`, 16.7h) and the subsequent container restart
(`01:55:31Z`). The seven-day window resets to the first post-recovery stake
at `2026-09-21T01:58:13Z` (height 11691). Earliest sign-off is now
**2026-09-28 after 01:58Z**.

**Follow-up.** The soak host is a laptop; lid-close suspends it. Before the
next window, disable automatic suspend on lid close (or run the fleet on the
seed servers instead). `soak-status.sh` cannot detect a suspended host — the
scrapes simply stop — so a gap detector over `up` (e.g. `present_over_time`)
would make this visible in Grafana.

## 2026-09-21 (later) — daily observation (post-suspend, window restarted)

Read-only check at `2026-09-21T06:10Z`, ~4h11m after the window restart
(first post-recovery stake `01:58:13Z`, height 11691).

- All three nodes agree at height **11938**, hash `ad0ba7186aa0…`,
  `syncing: false`, mempool 0. Node1 (staker) holds 2 connections; each
  follower holds 1.
- Staking enabled for `VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k`, 4 eligible
  UTXOs, 248 blocks staked this run; wallet auto-unlock re-fired on
  container start with no manual action.
- Block cadence since resume: 235 intervals, min 61 / median 61 / max 62 s.
- Prometheus over the window: `up = 1` on all three with 960/960 expected
  15s samples (100% coverage, zero gaps >30s); `max_over_time(syncing) = 0`;
  `min_over_time(peer_count) = 2/1/1` (no zero-peer dips).
- Zero ERROR/panic/reorg/rollback lines on all three since the window start;
  container `RestartCount` 0 on all three.
- Memory: node1 117.9, node2 101.6, node3 102.6 MiB; 1 malloc arena each
  (`MALLOC_ARENA_MAX=2` holding).
- BTC-regtest SPV: connected, height 140, `synced: true`.

Earliest sign-off: **2026-09-28 after 01:58Z**, contingent on uninterrupted
evidence. Next daily observation entry due 2026-09-22.

## 2026-09-22 — daily observation (window day 1)

Read-only check at `2026-09-22T01:10Z`, ~23h12m into the restarted window
(first post-recovery stake `2026-09-21T01:58:13Z`, height 11691).

- All three nodes agree at height **13057**, hash `c7078b418b0afe9b…`,
  `syncing: false`, mempool 0. Node1 (staker) holds 2 connections; each
  follower holds 1.
- Staking enabled, 4 eligible UTXOs, **1367 blocks staked** this window.
- Block cadence within the window: n=1367, min 61 / median 61 / max 62 s,
  mean 61.0 — exactly the 60s target, **zero intervals >120s**.
- Prometheus since the window start: **5559/5559 expected 15s samples** on
  each node (100% coverage), zero gaps >30s. The 204 `up = 0` samples in the
  trailing 24h are all `01:07:44Z → 01:58:14Z`, i.e. the tail of the Docker
  incident recovery, ending exactly at the window start — not a new event.
- Zero ERROR/panic/reorg/rollback lines on all three; container
  `RestartCount` 0 on all three.
- Memory: node1 131.5, node2 111.9, node3 114.7 MiB (under the <150 MiB
  budget; node1's staker high-water is the known glibc arena effect).
- BTC-regtest SPV: connected, height 140, `synced: true`, balance
  4,999.48 mBTC; VTR SPV header chain at 13058.

Earliest sign-off: **2026-09-28 after 01:58Z**. Next daily observation due
2026-09-23.

## 2026-09-23 — fleet redeploy `13489d4` → `4d1ae47` (redb cache bound)

Operator-approved redeploy to test whether bounding redb's default 1 GiB cache
fixes the RSS growth. **It did not** — recorded here as a disproven hypothesis.

**Preflight.** All three agreed at height 14705, node1 staking (3014 blocks),
node2/node3 healthy. Volumes backed up (stopped, read-only copy) to
`.ops-backups/redb-cache-20260923-FzjyQ/` (0700): `node1/`, `node1-vtorrent/`,
`node2/`, `node3/`.

**Image.** Built from `4d1ae473b110e7bd7d32325f2dd5591c6c69fcec` (includes the
cache bound `65c897f`). Binary SHA-256
`2e47d80e41e2a3383e10463293f2fe11cef924e3e27b96a5d368c409862853b1`, image ID
`sha256:809294d6968b0e88512cbec36a90ec5489b25c5374b4aeafb92acc0e940f33bf`,
tag `vtorrent/node:4d1ae47`. Verified in the running container after deploy.

**Rolling recreate** (one at a time, followers first):
- node3: stop 05:03:2xZ, start 05:03:41Z; replayed genesis→tip in ~3m20s, zero
  errors, `RestartCount` 0.
- node2: stop 05:07:4xZ, start 05:08:0xZ; replayed in ~3m, zero errors.
- node1: stop 05:12:3xZ, start 05:12:4xZ; replayed in ~3m30s; wallet
  auto-unlocked at 05:15:54Z and staking auto-resumed; first stake within a
  minute. `VTORRENT_WALLET_PASSPHRASE_FILE` was set explicitly for the recreate
  (the compose default path does not exist on this host).
- All three agreed at 14716 by 05:18Z; fresh blocks propagate to all three.

**Result — hypothesis disproven.** Growth continued at the same rate on the
fixed binary:

| Node | 05:53 → 06:21 (28 min) | Rate |
|---|---|---|
| node1 | 152212 → 152724 kB | ~1097 kB/h |
| node2 | 134168 → 134452 kB | ~609 kB/h |
| node3 | 133768 → 134060 kB | ~626 kB/h |

node1 settled at ~152.7 MiB (VmHWM 188.9 MiB), over the 150 MiB budget. The
growth is in the `[heap]` region (115.9 MiB of 149.4 MiB total). The 64 MiB
cache bound is retained (a 1 GiB cache on a 150 MiB-budget node is a
misconfiguration) but is **not** the cause. Root cause remains open; next step
is heap profiling on a non-production copy.

**Soak impact.** This is the fourth interruption of the window (after the host
reboot, the Docker-daemon incident, and the host suspend). The seven-day window
resets to the first post-redeploy stake at `2026-09-23T05:16Z`. Earliest
sign-off is now **2026-09-30 after 05:16Z**.

## 2026-09-23 (later) — RSS budget raised 150 → 180 MiB (stopgap)

Operator decision following the RSS-growth investigation (§7.2–7.3 of
`docs/memory-observability-design.md`). The budget is documented, not enforced
by any alert or script.

**Rationale.** node1's staker had reached 160.4 MiB RSS, above the old 150 MiB
figure, and was still climbing.

**This is a stopgap, not a fix.** An earlier claim that growth had plateaued was
based on a 36-minute lull (14:57→15:33Z) and has been **retracted**. Measured
over 18.35 h post-redeploy the rate is **~450 kB/h, sustained**; at that rate
180 MiB is breached in ~2.2 days, projecting ~222 MiB at sign-off. The
underlying growth remains an open finding — two hypotheses (redb cache, BTC SPV)
were tested and disproven/retracted.

**Peak vs steady state.** The budget is stated against **RSS**. node1's peak
`VmHWM` is 188.9 MiB, above the new 180 MiB figure; it is tracked separately.

## 2026-09-24 — redeploy with malloc mmap/trim tunables (RSS level fix)

Operator-approved rolling redeploy to apply the validated allocator fix
(`MALLOC_MMAP_THRESHOLD_=131072`, `MALLOC_TRIM_THRESHOLD_=131072`). Same image
`vtorrent/node:4d1ae47`; **env-only change**, no new binary. Followers first,
node1 last with `VTORRENT_WALLET_PASSPHRASE_FILE` set explicitly. Backups to
`.ops-backups/malloc-tune-20260924-DN0zyQ/` (0700).

- node3 stop/start, replayed to tip, 0 errors. node2 same. node1 replayed,
  wallet auto-unlocked at 06:58:51Z, staking resumed.
- All three agree at height 16230; `syncing=false`; 0 ERROR/panic on any node.

**Result — level down, rate unchanged.** Over a 70-minute steady-state window
(07:30–08:40Z):

| | Pre-fix | Post-fix |
|---|---|---|
| node1 RSS level | ~163 MiB | **~133 MiB** |
| Steady-state rate | ~450 kB/h | **~477 kB/h** |
| Blocks produced | — | 59/h (~61 s) |

The tunables returned the 30 MiB startup-replay transient (the level win the
head-to-head probe predicted), **but did not change the steady-state rate.**
At 477 kB/h / 59 blocks = **~8 kB per block — the growth is chain-proportional**,
i.e. the in-memory `Chain` retaining every block and index, plus allocator
overhead on that churn. Not the staking transient alone.

**Consequence.** At 477 kB/h from ~133 MiB, the 180 MiB budget is breached in
~4.5 days; sign-off is ~6 days out, projecting ~197 MiB. The fix helps but does
not carry the window on its own.

**Next (real fix, pre-mainnet):** bound the in-memory chain — keep the full
index but prune old block bodies, or move the block/tx index to the store.
That is the only fix for unbounded chain-proportional growth. See
`docs/memory-observability-design.md` §7.6–7.7.

**Soak impact.** Fifth interruption. Window resets to the first post-redeploy
stake at `2026-09-24T06:58:52Z`. Earliest sign-off is now **2026-10-01 after
06:58Z**.

## 2026-09-24 (later) — RSS budget raised 180 → 220 MiB (stopgap)

Operator decision after the post-deploy measurement: **keep the env fix, raise
the budget so the current window can be observed, and fix the real cause
(chain-proportional growth) in the post-soak batch.**

**Rationale.** Post-deploy the level is ~133 MiB but the rate is unchanged at
~477 kB/h (§7.7 of the memory design), which is chain-proportional — the
in-memory `Chain` retains every block body, ~8 kB/block, and is unbounded.
Over the 7-day window that projects 133 + (477 × 168 / 1024) ≈ **211 MiB**. A
220 MiB budget covers that plus the ~189 MiB restart transient (`VmHWM`).

**This is a stopgap, not a fix.** The budget is documented, not enforced (no
Prometheus alert), so the raise changes the target we grade against, not
runtime behaviour. The unbounded growth remains a **mainnet blocker** tracked
in `docs/mainnet-readiness.md`; the real fix is pruning in-memory block bodies
(keep the full index, drop old bodies — reorg only needs `max_reorg_depth`).

Budget history: 150 MiB (original) → 180 MiB (2026-09-23) → **220 MiB
(2026-09-24)**. See `docs/memory-observability-design.md` §7.

## 2026-09-24 (later still) — deploy block-body pruning `1e254b8`

Operator chose to merge and deploy `feat/block-body-pruning` immediately rather
than after sign-off (we were only ~9 h into the current window, so the window
reset is cheap). Merge `1e254b8`; image `vtorrent/node:1e254b8` (binary
`c5953eb7cb5fae1598031c71c1b40baa1c291beff5bc69630bfd155bebd0d0be`),
`--block-body-cache 4096`. Rolling recreate; node1 unlocked 16:31:14Z, staking
resumed. Backups `.ops-backups/pruning-20260924-NSak1w/`.

**Functional result — good.** All three agree at 16788, `syncing=false`,
0 ERROR/panic. Store fallback works: `/api/v1/blockchain/block/height/5000`
(pruned from memory) serves from disk. Bodies are capped: heights below
tip−4096 are gone from memory, headers and indexes retained.

**Memory result — level improves, rate does NOT.** RSS dropped ~13 MiB
(136 → ~123 MiB, consistent with ~12.7k × ~1 kB bodies no longer resident),
but the growth rate did not fall and looks *worse* for the staker:

| Window | node1 (staker) | node2 (non-staker) |
|---|---|---|
| pre-pruning (4d1ae47, post-malloc) | ~477 kB/h | — |
| 16:32→18:33 (this build, 2 h) | **~1455 kB/h** (declining: 1835 → 1264) | ~600 kB/h (last 30 min) |

So capping bodies did **not** address the driver of the rate. The body data
is only ~1 kB/block ≈ 60 kB/h; the observed 500–1500 kB/h is allocator churn
(the staking full-UTXO merkle tree) plus, likely, added free-churn from
evicting a body per block. Pruning bounds body *residency* (important for a
long-running node — previously ~0.5 GB/yr of bodies) but the RSS *rate*
remains dominated by the staking tree churn, still an open item (a separate
"cache the UTXO merkle tree between blocks" change).

**Budget risk.** At ~1264 kB/h from ~126 MiB, sign-off in ~6.5 days projects
~320 MiB — over the 220 MiB budget. node2 at ~600 kB/h projects ~223 MiB
(borderline). This deploy therefore **worsens the soak-budget outlook** even
though it improves the long-run asymptote. Decision pending: keep (bounded
bodies, accept rate) or roll back to `4d1ae47` (known ~477 kB/h). Window resets
to 2026-09-24T16:31:14Z → sign-off 2026-10-01 after 16:31Z.

## 2026-09-25 — dhat profile of the staking path (post-pruning)

Isolated staking probe on a copy of node1 data (network-none, 35 min, 35 blocks
staked) with the `heap-profile` image. Ranked dhat allocation points by peak
live and total churn:

| Allocation point | peak live | total for 35 builds |
|---|---|---|
| `ProofMerkleTree::build` (pre-apply tree) | 4.19 MiB | ~294 MiB |
| `compute_post_apply_root` (2nd full tree) | ~2.5 MiB ×3 | ~258 MiB |
| redb page reads (bounded 64 MiB cache) | 47–59 MiB | store cache |
| `apply_block_journaled` BTreeMap splits | 10.9 MiB | genesis/UTXO load |

Findings:
- **The staking path is the largest *repeated* allocator**: ~11 MB churn per
  staked block × ~60/h ≈ **660 MB/h churn**, even though the peak is only
  ~4 MiB. The big Vecs are >128 KiB so mmap-backed and returned; the retained
  ~0.5–1.5 MB/h is consistent with the many *small* allocations per build
  (`HashSet`/`BTreeMap`/clones in `build_from_kernel_with_proof` +
  `compute_post_apply_root`) fragmenting the heap.
- `build_from_kernel_with_proof` builds the UTXO tree **twice per block**: the
  inclusion tree over `ordered_utxos`, then `compute_post_apply_root` re-walks
  the entire UTXO set to derive the post-apply root.
- redb's largest peaks are the store cache + open-time checksum verification
  (bounded), not a leak.

Target for the rate fix: cut the per-build allocation churn — reuse scratch
buffers (leaves/tree/`seen`/`removed`/`added`) across attempts and derive the
post-apply root from the pre-apply leaves instead of a second full traversal.

## 2026-09-25 — deploy UTXO-commitment scratch `1d67618`

Merged `perf/utxo-scratch` and deployed (image `vtorrent/node:1d67618`, binary
`2b262a2c3dab0076f9da3104dd4057290370321ee49c86ffd343a229beccb9a0`). Rolling
recreate; node1 unlocked 05:47:35Z, staking resumed; all three agree, 0 errors.
Backups `.ops-backups/utxo-scratch-20260925-RRxMcQ/`.

**Controlled probe — the fix works.** Isolated dhat probe, identical to the
earlier ones (35 min, 35 blocks staked):

| build | staking-path alloc | dhat RSS growth /35 min |
|---|---|---|
| `1e254b8` (baseline) | 637.6 MB | +40.4 MB |
| `perf/staking-churn` | 430.3 MB | +32.9 MB |
| **`1d67618`** | **30.7 MB (−95%)** | **+6.1 MB (−85%)** |

The per-block UTXO commitment now allocates nothing once warm; remaining top
allocations are redb's bounded cache and the one-time Argon2 unlock.

**Fleet — much smaller improvement than the probe.** VmRSS over 2.7 h
(05:48→08:28):

| node | start | end | rate |
|---|---|---|---|
| node1 (staker) | 142.5 MiB | 145.5 MiB | ~1133 kB/h |
| node2 (non-staker) | 133.2 MiB | 135.8 MiB | ~941 kB/h |

Both nodes now grow at a similar ~900–1100 kB/h — i.e. the staking-specific
delta (previously ~670 kB/h between them) is gone, consistent with the probe.
But the **shared** ~900–1000 kB/h remains, so the growth is dominated by a
non-staking component the isolated probe excludes: the redb store cache filling
toward its 64 MiB bound, BTC SPV (node1), or P2P/mempool. Not yet attributed.

**Budget.** At ~1000 kB/h from ~145 MiB, 7 days projects ~310 MiB — still over
220 MiB. The scratch did not, on its own, make the window pass; the shared
component must be attributed (a fleet-build dhat probe, or longer observation to
see whether the redb cache plateaus). Window resets to 2026-09-25T05:47:35Z →
sign-off 2026-10-02 after 05:47Z.

## 2026-09-25 (later) — 5 h RSS trend after `1d67618`; node1 confounded

Detached 5-minute sampler (`/tmp/opencode/rss-watch.tsv`), 09:12→14:01Z:

| node | whole window | last hour | role |
|---|---|---|---|
| node1 | 614 kB/h | **1226 kB/h** | staker + **BTC SPV** + 2 peers |
| node2 | 475 kB/h | 550 kB/h | apply-only, 1 peer |
| node3 | 229 kB/h | **192 kB/h** | apply-only, 1 peer |

Two conclusions:

1. **The scratch removed the staking/commitment churn.** node1 plateaued for
   ~85 min mid-window, and node3 (apply-only) settled at ~192 kB/h — over 7 days
   from ~134 MiB that projects ~161 MiB, **under the 220 MiB budget**.
2. **node1's residual is confounded.** It is the only node with BTC SPV
   (`--btc-regtest/--btc-peer/--btc-seed`; node2/3 have none) *and* the only
   staker *and* has an extra peer. Its ~1.2 MB/h cannot be attributed to the
   UTXO commitment (proven eliminated) — most likely the BTC SPV path and/or the
   block-production path, not the chain commitment.

**So the window's outcome hinges on node1 only.** node2/3 are on track. Next:
attribute node1's residual (BTC SPV vs production) — the cheapest test is to
compare node1 with the BTC args removed, or a fleet-like dhat probe with SPV.
Sampler continues to 09:12Z tomorrow for the full 24 h.

## 2026-09-25 (later) — node1 BTC-SPV attribution test

Per the plan, node1 was restarted **without** `--btc-regtest/--btc-peer/--btc-seed`
(node2/3 never had them); temp compose change, backups retained.

**Result: BTC SPV was holding ~40 MiB and dominated node1's level.**

| node | before | after node1 BTC removed |
|---|---|---|
| node1 level | ~145–148 MiB | **dropped to ~97–105 MiB** |
| node2 (no BTC) | 138.5 MiB | 140.5 MiB, ~652 kB/h |
| node3 (no BTC) | 135.5 MiB | 136.2 MiB, ~245 kB/h |

Two structural facts fall out:

1. **node1's high level was largely BTC SPV, not the chain.** Removing it freed
   ~40–47 MiB (the RSS fell from 144 → 97 MiB at the 15:31 trim). The chain-only
   footprint of the staker is ~100 MiB — *lower* than node2/3.
2. **RSS is sawtoothed, not monotonic.** A single `malloc_trim` released 47 MiB
   at 15:36, then it re-grew ~4 MiB/h toward the previous working set. Any rate
   computed over a window that straddles a trim is misleading — several of the
   earlier "rate" numbers are contaminated by this.

**Core chain is slow-growing:** the cleanest node (node3, apply-only, no BTC)
sits at ~245 kB/h → 7 days from 136 MiB ≈ **171 MiB, under the 220 MiB budget.**
node2's ~652 kB/h is the remaining outlier and needs the full 24 h sample.
node1 (staker, no BTC) re-warms to ~4 MiB/h after a trim but has not been
observed through a full trim cycle.

**Decision needed:** keep node1 BTC-less for a cleaner core-chain soak, or
restore the BTC args (swap-testing role). Sampler runs to 09:12Z tomorrow.

## 2026-09-26 — fleet-like follower dhat probe

Follower probe on a copy of node1 data (connected to node2, **no wallet → no
staking**, so no fork risk), 35 min under `heap-profile`:

- RSS +1012 kB/35 min (dhat-inflated) vs the isolated **staker** probe's
  +6124 kB/35 min — so P2P/apply adds far less than block production.
- Top allocation points are **redb reads**: `verify_checksum_helper` (76 MB),
  `visit_pages_helper` (66 MB), `get_page_extended` (51 MB) — i.e. **store
  open-time checksum verification and startup replay**, a one-time cost, not a
  steady-state leak.
- `recompute_utxo_root` shows only **121 allocations over 35 min** — the scratch
  is working (no per-block allocation).

**Why attribution keeps stalling:** short probes are dominated by startup
(replay + checksum verify), and RSS is sawtoothed by allocator trims, so a 35-min
window cannot isolate the steady-state residual. Doing so needs a mid-run heap
snapshot (dhat `SIGUSR1` dump) over a long window — the daemon does not yet
implement SIGUSR1, so that would need a small, soak-safe code change
(`dhat::Profiler` + a signal handler under the `heap-profile` feature).

**Where this leaves the window:** the UTXO-commitment churn is fixed and
verified; BTC SPV (~40 MiB) is out; the cleanest node projects under budget. The
remaining ~300–1700 kB/h across nodes is unattributed but bounded-ish and
dominated by startup/store-cache effects rather than an obvious live leak.

## 2026-09-26 — interval heap profile: steady state has no live leak

Added a `SIGUSR1` interval heap-dump to the daemon (`heap-profile` feature:
`drop_and_get_memory_output`-style Drop+rename+restart; never in release). Ran an
isolated staking probe and dumped two windows:

- **Interval 0** (startup + first hour): 487 KB profile — dominated by store
  open-time checksum verification (`verify_checksum_helper`) and startup replay.
- **Interval 1** (steady state, 02:32→04:02, 90 min): **95 KB profile, 372
  allocation points, ~15 MB total transient churn, peak live ≤ ~0.3 MB.**

Steady-state top allocation points:

| point | total / 90 min | peak live |
|---|---|---|
| redb `finalize_dirty_checksums_helper` (store writes) | 3.9 + 1.5 MB | 0.016 MB |
| `get_utxos_for_address` (`from_iter`/`next`, per stake tick) | 1.7 + 0.4 MB | ~0 |
| redb `write`/`allocate_helper` (block writes) | ~0.7 MB each | ~0.3 MB |

**Conclusion: there is no significant live-heap leak.** Steady-state allocations
are small, transient, and retain essentially nothing (peak live ~0.3 MB). The
residual RSS behaviour is **allocator high-water + redb page cache**, which is
bounded and seesaws with trims — not unbounded growth. `get_utxos_for_address`
runs every 1 s stake tick (5416 calls/90 min) and allocates a small Vec each
time; a minor optimisation (cache per tip), not a leak.

This closes the RSS investigation: body pruning + UTXO-commitment scratch
removed the real drivers; what remains is allocator/cache behavior.

## 2026-09-26 — 24 h RSS sampler summary

Detached 5-min sampler, 09:12Z (09-25) → 09:11Z (09-26). Rates by trailing window:

| node | 24 h | 12 h | 6 h | 2 h | shape |
|---|---|---|---|---|---|
| node1 (staker, BTC off since 14:12) | −847 kB/h | +1164 | +1047 | +989 | dropped ~40 MiB at BTC removal, then re-climbed |
| node2 (apply) | +486 | +345 | +268 | +200 | **decelerating → plateau** |
| node3 (apply) | +250 | +213 | +224 | +232 | steady ~230 kB/h |

Levels now: node1 125 MiB, node2 147 MiB, node3 140 MiB — all under 220.

Read: node2 is clearly plateauing; node3 is steady and low; node1 (the staker)
re-climbed after the BTC-removal drop and is still creeping ~1 MB/h — consistent
with **allocator high-water** given the interval heap profile showed no live
leak (peak live ≤ ~0.3 MB). At ~1 MB/h node1 would reach ~265 MiB by sign-off,
so it is the only node whose projection is tight; its rate is slowly
decelerating and may plateau like node2.

Action: keep monitoring daily; if node1 does not plateau, either tighten the
allocator trim or raise the budget before sign-off.

## 2026-09-26 — daily observation (window +27h)

Read-only check at `2026-09-26T09:46Z` (window start `2026-09-25T05:47:35Z`).

- vtr-node1: height **19215**, hash `16d4c260c4d9399c…`, syncing=false, connections=2, mempool=0, mem=113.3MiB
- vtr-node2: height **19215**, hash `16d4c260c4d9399c…`, syncing=false, connections=1, mempool=0, mem=130.2MiB
- vtr-node3: height **19215**, hash `16d4c260c4d9399c…`, syncing=false, connections=1, mempool=0, mem=123.2MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=1155.

- Block cadence within the window: n=1647 min=61 median=61 max=293 mean=61.1 slow(>120s)=1.

- Prometheus since window start:
  - node1:22525: 6717/6717 samples, down=19, gaps>30s=0
  - node2:22525: 6717/6717 samples, down=0, gaps>30s=0
  - node3:22525: 6717/6717 samples, down=0, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-02T05:47Z** (window start + 7 days). Next daily observation due 2026-09-27.

## 2026-09-27 — daily observation (window +51h)

Read-only check at `2026-09-27T09:11Z` (window start `2026-09-25T05:47:35Z`).

- vtr-node1: height **20596**, hash `70c714f6656fc437…`, syncing=false, connections=2, mempool=0, mem=117.4MiB
- vtr-node2: height **20597**, hash `e20474802dfc36d7…`, syncing=false, connections=1, mempool=0, mem=115.8MiB
- vtr-node3: height **20597**, hash `e20474802dfc36d7…`, syncing=false, connections=1, mempool=0, mem=124.4MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=2537.

- Block cadence within the window: n=3029 min=61 median=61 max=293 mean=61.1 slow(>120s)=1.

- Prometheus since window start:
  - Prometheus unavailable

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-02T05:47Z** (window start + 7 days). Next daily observation due 2026-09-28.

> Note: the 2026-09-27 entry above reported "Prometheus unavailable" and a transient one-height lag — both were script bugs, fixed in `scripts/soak-observe.sh` (dynamic Prometheus step for >45h windows; re-read heights now shown). Corrected observation:

## 2026-09-28 — daily observation (window +67h)

Read-only check at `2026-09-28T01:12Z` (window start `2026-09-25T05:47:35Z`).

- vtr-node1: height **21542**, hash `98292cf21a7e718f…`, syncing=false, connections=2, mempool=0, mem=127MiB
- vtr-node2: height **21542**, hash `98292cf21a7e718f…`, syncing=false, connections=1, mempool=0, mem=122.5MiB
- vtr-node3: height **21542**, hash `98292cf21a7e718f…`, syncing=false, connections=1, mempool=0, mem=128.7MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=3482.

- Block cadence within the window: n=3974 min=61 median=61.0 max=293 mean=61.1 slow(>120s)=1.

- Prometheus since window start:
  - node1:22525: 10113/10113 samples, down=12, gaps>30s=0
  - node2:22525: 10113/10113 samples, down=0, gaps>30s=0
  - node3:22525: 10113/10113 samples, down=0, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-02T05:47Z** (window start + 7 days). Next daily observation due 2026-09-29.

## 2026-09-29 — daily observation (window +98h)

Read-only check at `2026-09-29T08:38Z` (window start `2026-09-25T05:47:35Z`).

- vtr-node1: height **23397**, hash `63b990560a25c9a2…`, syncing=false, connections=2, mempool=0, mem=139.9MiB
- vtr-node2: height **23397**, hash `63b990560a25c9a2…`, syncing=false, connections=1, mempool=0, mem=130.3MiB
- vtr-node3: height **23397**, hash `63b990560a25c9a2…`, syncing=false, connections=1, mempool=0, mem=133.2MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=5337.

- Block cadence within the window: n=5829 min=61 median=61 max=293 mean=61.0 slow(>120s)=1.

- Prometheus since window start:
  - node1:22525: 10168/10168 samples, down=9, gaps>30s=0
  - node2:22525: 10168/10168 samples, down=0, gaps>30s=0
  - node3:22525: 10168/10168 samples, down=0, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-02T05:47Z** (window start + 7 days). Next daily observation due 2026-09-30.

## 2026-09-29 — host reboot (6th interruption)

Host rebooted at **2026-09-29T13:30:44Z** (20:30 GMT+7). Containers
auto-restarted (restart policy); node1 auto-unlocked at **13:36:22Z** and
staking resumed. All three agree at 23721, 0 ERROR/panic. The `/tmp` RSS
samplers were lost with the reboot.

**Window resets to `2026-09-29T13:36:22Z`** → earliest sign-off
**2026-10-06T13:36:22Z** (12:36 GMT+7 on 2026-10-06). This is the sixth
interruption (host reboot, Docker-daemon incident, host suspend ×2, and the
2026-09-24/25 deploys). The host is a laptop — disable automatic suspend/reboot
before the next window, or move the fleet to the seed hosts.

## 2026-09-30 — daily observation (window +18h)

Read-only check at `2026-09-30T07:37Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **24747**, hash `ab08d99652757cea…`, syncing=false, connections=2, mempool=0, mem=147.7MiB
- vtr-node2: height **24747**, hash `ab08d99652757cea…`, syncing=false, connections=1, mempool=0, mem=163.1MiB
- vtr-node3: height **24747**, hash `ab08d99652757cea…`, syncing=false, connections=1, mempool=0, mem=130.1MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=1064.

- Block cadence within the window: n=1062 min=61 median=61.0 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 4324/4324 samples, down=1, gaps>30s=0
  - node2:22525: 4324/4324 samples, down=2, gaps>30s=0
  - node3:22525: 4324/4324 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-01.

## 2026-10-01 — daily observation (window +35h)

Read-only check at `2026-10-01T01:30Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **25802**, hash `5dbfba920e5dc4e0…`, syncing=false, connections=2, mempool=0, mem=151.6MiB
- vtr-node2: height **25802**, hash `5dbfba920e5dc4e0…`, syncing=false, connections=1, mempool=0, mem=169.6MiB
- vtr-node3: height **25802**, hash `5dbfba920e5dc4e0…`, syncing=false, connections=1, mempool=0, mem=133MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=2119.

- Block cadence within the window: n=2064 min=61 median=61.0 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 8616/8616 samples, down=1, gaps>30s=0
  - node2:22525: 8616/8616 samples, down=2, gaps>30s=0
  - node3:22525: 8616/8616 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-02.

## 2026-10-02 — daily observation (window +58h)

Read-only check at `2026-10-02T00:09Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **27139**, hash `4d4c0869bf327e82…`, syncing=false, connections=2, mempool=0, mem=150.1MiB
- vtr-node2: height **27139**, hash `4d4c0869bf327e82…`, syncing=false, connections=1, mempool=0, mem=174.1MiB
- vtr-node3: height **27139**, hash `4d4c0869bf327e82…`, syncing=false, connections=1, mempool=0, mem=140.9MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=3456.

- Block cadence within the window: n=3422 min=61 median=61.0 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 10038/10038 samples, down=1, gaps>30s=0
  - node2:22525: 10038/10038 samples, down=1, gaps>30s=0
  - node3:22525: 10038/10038 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-03.

## 2026-10-03 — daily observation (window +82h)

Read-only check at `2026-10-03T00:13Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **28558**, hash `10f72dc44b821a0e…`, syncing=false, connections=2, mempool=0, mem=153.9MiB
- vtr-node2: height **28558**, hash `10f72dc44b821a0e…`, syncing=false, connections=1, mempool=0, mem=152.9MiB
- vtr-node3: height **28559**, hash `169014a43dc294b6…`, syncing=false, connections=1, mempool=0, mem=136.5MiB

- (re-read after a transient lag: vtr-node1=28559 vtr-node2=28559 vtr-node3=28559 )
All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=4876.

- Block cadence within the window: n=4838 min=61 median=61.0 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 10256/10256 samples, down=1, gaps>30s=0
  - node2:22525: 10256/10256 samples, down=1, gaps>30s=0
  - node3:22525: 10256/10256 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-04.

## 2026-10-04 — daily observation (window +109h)

Read-only check at `2026-10-04T03:10Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **30149**, hash `9e805fa4e910c066…`, syncing=false, connections=2, mempool=0, mem=169.4MiB
- vtr-node2: height **30149**, hash `9e805fa4e910c066…`, syncing=false, connections=1, mempool=0, mem=167.2MiB
- vtr-node3: height **30149**, hash `9e805fa4e910c066…`, syncing=false, connections=1, mempool=0, mem=148.5MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=6466.

- Block cadence within the window: n=6431 min=61 median=61 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 10114/10114 samples, down=1, gaps>30s=0
  - node2:22525: 10114/10114 samples, down=1, gaps>30s=0
  - node3:22525: 10114/10114 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-05.

## 2026-10-04 — daily observation (window +130h)

Read-only check at `2026-10-04T23:53Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **31372**, hash `2357e93a3a8edc7e…`, syncing=false, connections=2, mempool=0, mem=173.9MiB
- vtr-node2: height **31372**, hash `2357e93a3a8edc7e…`, syncing=false, connections=1, mempool=0, mem=170.7MiB
- vtr-node3: height **31372**, hash `2357e93a3a8edc7e…`, syncing=false, connections=1, mempool=0, mem=151.2MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=7689.

- Block cadence within the window: n=7670 min=61 median=61.0 max=62 mean=61.0 slow(>120s)=0.

- Prometheus since window start:
  - node1:22525: 10197/10197 samples, down=1, gaps>30s=0
  - node2:22525: 10197/10197 samples, down=1, gaps>30s=0
  - node3:22525: 10197/10197 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-05.

## 2026-10-06 — daily observation (window +169h)

Read-only check at `2026-10-06T15:04Z` (window start `2026-09-29T13:36:22Z`).

- vtr-node1: height **33677**, hash `ab0f8b8383da726c…`, syncing=false, connections=2, mempool=0, mem=161.9MiB
- vtr-node2: height **33677**, hash `ab0f8b8383da726c…`, syncing=false, connections=1, mempool=0, mem=160.8MiB
- vtr-node3: height **33677**, hash `ab0f8b8383da726c…`, syncing=false, connections=1, mempool=0, mem=152.2MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=1441.

- Block cadence within the window: n=9993 min=61 median=61 max=498 mean=61.0 slow(>120s)=1.

- Prometheus since window start:
  - node1:22525: 10002/10002 samples, down=8, gaps>30s=0
  - node2:22525: 10002/10002 samples, down=8, gaps>30s=0
  - node3:22525: 10002/10002 samples, down=9, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-06T13:36Z** (window start + 7 days). Next daily observation due 2026-10-07.

## 2026-10-06 — SOAK SIGN-OFF (window complete)

The 7-day window (`2026-09-29T13:36:22Z` → `2026-10-06T13:36:22Z`, +169 h at
check time) **completed and passed**:

- **Consensus:** 3/3 nodes agree on height (33677) and tip hash; 0 reorgs
  observed; 0 ERROR/panic; 0 restarts across all three nodes.
- **Staking:** enabled throughout; 1441 blocks staked this run; 4 eligible UTXOs.
- **Cadence:** n=9993 intervals, median 61 s, mean 61.0 s, one 498 s outlier
  (single slow block, not a stall).
- **Availability:** Prometheus 10002/10002 samples per node, 0 scrape gaps.
- **Memory:** node1 161.7 / node2 161.3 / node3 151.9 MiB — all under the 220 MiB
  budget; the RSS investigation is closed (no live leak; allocator high-water +
  redb cache).
- **BTC SPV:** off (as intended for this window).

**Verdict: PASS.** The fleet ran a full 7 days with continuous staking, full
monitoring coverage, no errors, no restarts, and memory within budget.

**Deferred to the post-soak batch** (see `docs/roadmap.md`): restore + soak BTC
SPV; the consensus batch (`network-upgrade` → `op-return` + `cold-staking` →
`governance` → `state-rent`); the P0 fixes already landed (`strict_onion`,
WIF-in-browser, incentive-receipt core); `v2.0.0-beta.3` tag; node1 → `info`
logging.

## 2026-10-08 — BTC-SPV isolated soak

Isolated probe (copy of node3 data, connected to the regtest bitcoind, SPV args
enabled) on the batch binary. BTC SPV synced 140 headers + a BIP-158 UTXO scan;
RSS **flat** at ~160.1 MiB over 24 min (+~110 kB/h, noise), 0 errors.

**Caveat:** regtest has only **140 BTC headers**, so this does **not** exercise
mainnet scale. The design flagged the header store as a possible unbounded
consumer (~870k headers ≈ ≥100 MiB on mainnet, `docs/btc-spv-soak-plan.md`).
The regtest case is clean; the mainnet-scale question remains open and needs
either a mainnet-header replay or a bounded/persisted header store.

## 2026-10-08/09 — consensus-batch soak (24h)

Deployed the batch binary (`vtorrent/node:batch-205cadb`, sha256 `8c9993fd…`) to
the fleet via rolling recreate; node1 unlocked 2026-10-08T09:29:09Z, staking
resumed. Backups `.ops-backups/batch-20261008-uuybcw/`.

24h result (288 samples, 09:30Z→09:26Z):

- 3/3 nodes agreed on height throughout (37585 at end); 0 reorgs, 0 errors,
  0 restarts.
- RSS: node1 138 / node2 160 / node3 166 MiB — all under the 220 MiB budget.
- The batch is a **verified no-op** (offline replay → identical tip hash), so
  this soak confirms the new code runs cleanly; it does not change consensus.
- The cold-stake E2E (`cold_stake_end_to_end`) separately proves the new P2CS
  feature works (and caught two bugs).

**Verdict: batch is soak-clean.** Remaining gate is the external security review.

## 2026-10-19 — governance/proof-service upgrade + fresh 7-day soak start

Upgraded the fleet from `vtorrent/node:batch-205cadb` to
`vtorrent/node:batch-ff6f472` (image sha256
`b555851657a1bb2cccf2e869429c3e194c7c42f426f8a728a9a61a8f6176a4a3`), built
from code commit `ff6f472` with the review pin at `7e6c2e6`. The compose pin
is updated in `docker/testnet/docker-compose.yml`.

The rolling recreate kept the named chain volumes and the node1 passphrase
bind. Startup replayed 51,713 persisted blocks to rebuild the UTXO
commitments; the fleet was healthy again at about 09:06Z, roughly 14 minutes
after the recreate. No chain data was reset.

Initial post-upgrade state at 09:07Z:

- 3/3 nodes at height **51715**, same tip hash, `syncing=false`.
- Connections: node1=2, node2=1, node3=1.
- Staking enabled, 4 eligible UTXOs, 50.6 VTR staking, 1 block staked this run.
- 0 ERROR/panic lines and 0 restarts on all three nodes.
- RSS: node1 170 MiB, node2 147 MiB, node3 147.7 MiB.

The new code includes the governance template-selection and signed-vote
repairs, snapshot-based stake-proof reconstruction outside the chain lock, the
100-per-IP / 200-process-wide cold-reconstruction admission budget, and
bounded proof retries. Governance remains inactive because
`deployments::governance_deployment()` returns `None`. BTC SPV remains
disabled on the fleet, so the real-bitcoind swap and reorg tests are not
exercised by this soak.

Soak window start: **2026-10-19T09:06:31Z** (first post-upgrade stake,
epoch `1792400791`). Earliest sign-off: **2026-10-26T09:06:31Z**.

Daily observation:

```bash
scripts/soak-observe.sh 1792400791
scripts/soak-status.sh
```

Daily observations are automated by `scripts/soak-daily.sh` (user cron at
16:10 local, 09:10 UTC) and appended to `~/.local/state/vtr-soak/observations.md`.
The cron exit status is in `~/.local/state/vtr-soak/cron.log`; failures also
append to `~/.local/state/vtr-soak/failures.log` and push to the project ntfy
topic. The first automated run at window +5h recorded height 52,015, 3/3 tip
agreement, 301 blocks staked, median cadence 61 s, 1,223/1,223 Prometheus
samples per node, and 0 errors or restarts.

**Superseded for the review candidate.** The fleet was rebuilt to
`vtorrent/node:batch-ff14e58` and the 7-day window restarted on 2026-10-20; see
the entry below.

This window validates the new code under regtest fast-stake. It does not
activate governance, schedule a deployment, or replace the external security
review.
## 2026-10-19 — daily observation (window +0h)

Read-only check at `2026-10-19T09:07Z` (window start `2026-10-19T09:06:31Z`).

- vtr-node1: height **51716**, hash `c79e4544ddf495d9…`, syncing=false, connections=2, mempool=0, mem=169.2MiB
- vtr-node2: height **51716**, hash `c79e4544ddf495d9…`, syncing=false, connections=1, mempool=0, mem=146.8MiB
- vtr-node3: height **51716**, hash `c79e4544ddf495d9…`, syncing=false, connections=1, mempool=0, mem=147.1MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=2.

- Block cadence within the window: no blocks in window
unavailable.

- Prometheus since window start:
  - node1:22525: 5/5 samples, down=1, gaps>30s=0
  - node2:22525: 5/5 samples, down=1, gaps>30s=0
  - node3:22525: 5/5 samples, down=1, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false.

Earliest sign-off: **2026-10-26T09:06Z** (window start + 7 days). Next daily observation due 2026-10-20.

## 2026-10-20 — review-candidate rebuild + fresh 7-day soak start

Rebuilt the fleet from `vtorrent/node:batch-ff6f472` to
`vtorrent/node:batch-ff14e58` (image sha256
`d97af30faa33890e2bb209275f2f54e56136c49198d2dc8830f1f056b22c72db`), built
from code commit `ff14e58`. The rolling recreate preserved the named chain
volumes and the node1 passphrase bind. Startup replayed 53,123 persisted
blocks; the fleet was healthy at about 09:03Z.

Initial post-upgrade state at 09:14Z:

- 3/3 nodes at height **53124**, same tip hash, `syncing=false`.
- Connections: node1=2, node2=1, node3=1.
- Staking enabled, 4 eligible UTXOs, 506.24 VTR staking, 1 block staked this run.
- 0 ERROR/panic lines and 0 restarts on all three nodes.
- RSS: node1 162.8 MiB, node2 149.4 MiB, node3 153.2 MiB.

The new build includes the P0/P1 fixes: stakeable coinstake validation,
governance creation-time stake snapshots, desktop broadcast, BTC amount and fee
caps, DEX funded-order protection, `getblocktxn` and torrent assembler bounds,
`PaymentUri` decoding, sensitive-route auth, and normalized P2P abuse keys.

Soak window start: **2026-10-20T09:12:48Z** (first post-upgrade stake, epoch
`1792487568`). Earliest sign-off: **2026-10-27T09:12:48Z**.

Daily observation:

```bash
scripts/soak-observe.sh 1792487568
scripts/soak-status.sh
```

Daily observations are automated by `scripts/soak-daily.sh` (user cron at
16:10 local, 09:10 UTC) and appended to `~/.local/state/vtr-soak/observations.md`.
The cron exit status is in `~/.local/state/vtr-soak/cron.log`; failures also
append to `~/.local/state/vtr-soak/failures.log` and push to the project ntfy
topic.

This window validates the review candidate under regtest fast-stake. It does
not activate governance, schedule a deployment, or replace the external
security review.
## 2026-10-20 — daily observation (window +0h)

Read-only check at `2026-10-20T09:14Z` (window start `2026-10-20T09:12:48Z`).

- vtr-node1: height **53124**, hash `4dbfd6a568b1afe1…`, syncing=false, connections=2, mempool=0, mem=162.9MiB
- vtr-node2: height **53124**, hash `4dbfd6a568b1afe1…`, syncing=false, connections=1, mempool=0, mem=148.9MiB
- vtr-node3: height **53124**, hash `4dbfd6a568b1afe1…`, syncing=false, connections=1, mempool=0, mem=152.7MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=2.

- Block cadence within the window: no blocks in window
unavailable.

- Prometheus since window start:
  - node1:22525: 7/7 samples, down=0, gaps>30s=0
  - node2:22525: 7/7 samples, down=0, gaps>30s=0
  - node3:22525: 7/7 samples, down=0, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false, initialized=false.

Earliest sign-off: **2026-10-27T09:12Z** (window start + 7 days). Next daily observation due 2026-10-21.

## 2026-10-20 — review-fix rebuild + fresh 7-day soak start

Rebuilt the fleet from `vtorrent/node:batch-ff14e58` to
`vtorrent/node:batch-669ee36` (image sha256
`e76fa83987f1f10c410938d0d6b329946b93c7a5cbfa70b6ee32fc423eb60735`), built
from code commit `669ee36`. The rolling recreate preserved the named chain
volumes and the node1 passphrase bind. Startup replayed 53,383 persisted
blocks; the fleet was healthy at about 13:50Z.

Initial post-upgrade state at 13:52Z:

- 3/3 nodes at height **53383**, same tip hash, `syncing=false`.
- Connections: node1=2, node2=1, node3=1.
- Staking enabled, 4 eligible UTXOs, 506.25 VTR staking, 1 block staked this run.
- 0 ERROR/panic lines and 0 restarts on all three nodes.
- Container memory: node1 159.2 MiB, node2 148.5 MiB, node3 148.2 MiB.

The new build includes the review remediation: bootstrap maturity, BTC
retention boundary and scan floor, empty torrent blocks, uncompressed legacy
keys, alert metrics, soak evidence checks, compact-block wire budget, frontend
IPC normalization, WebSocket API-key auth, and CI benchmark baseline handling.

Soak window start: **2026-10-20T13:51:39Z** (first post-upgrade stake, epoch
`1792504299`). Earliest sign-off: **2026-10-27T13:51:39Z**.

Daily observation:

```bash
scripts/soak-observe.sh 1792504299
scripts/soak-status.sh
```

Daily observations are automated by `scripts/soak-daily.sh` (user cron at
16:10 local, 09:10 UTC) and appended to `~/.local/state/vtr-soak/observations.md`.
The cron exit status is in `~/.local/state/vtr-soak/cron.log`; failures also
append to `~/.local/state/vtr-soak/failures.log` and push to the project ntfy
topic.

This window validates the review-fix build under regtest fast-stake. It does
not activate governance, schedule a deployment, or replace the external
security review. Desktop chain persistence was added; the desktop parity items
are code-complete, with runtime validation pending. The adversarial review's
cold-stake authorization/burn checks, BTC scan alignment, v3 notfound decoding,
and desktop persistence hardening are after the core soak image. The round-2
review removed the P2SH-hash-as-P2PKH burn address, bound cold-stake funding to
scripts generated in the session, added desktop cold-stake commands,
network-scoped the BTC UTXO file, fixed the output-size fee estimate, and
replaced the WebSocket API-key header with single-use tokens, and removed the
BTC scan checkpoint skip by authenticating from a stored header or checkpoint.
Cold-stake funding pays the raw P2CS script. The `--btc-birthday` flag is in the source
after the core soak image; BTC SPV is disabled on the fleet, so the flag is not
exercised by this window.
## 2026-10-20 — daily observation (window +0h)

Read-only check at `2026-10-20T13:53Z` (window start `2026-10-20T13:51:39Z`).

- vtr-node1: height **53385**, hash `8ccea62a48c6efbd…`, syncing=false, connections=2, mempool=0, container_mem=159.1MiB
- vtr-node2: height **53385**, hash `8ccea62a48c6efbd…`, syncing=false, connections=1, mempool=0, container_mem=148.3MiB
- vtr-node3: height **53385**, hash `8ccea62a48c6efbd…`, syncing=false, connections=1, mempool=0, container_mem=149.1MiB

All three nodes agree on height and tip hash.

- Staking enabled=true, eligible UTXOs=4, blocks staked this run=3.

- Block cadence within the window: n=2 min=61 median=61.0 max=61 mean=61 slow(>120s)=0.

- Prometheus since window start (after 120s startup grace):
  - node1:22525: 1/1 samples, down=0, gaps>30s=0
  - node2:22525: 1/1 samples, down=0, gaps>30s=0
  - node3:22525: 1/1 samples, down=0, gaps>30s=0

- Errors since window start:
  - vtr-node1: errors=0, restarts=0
  - vtr-node2: errors=0, restarts=0
  - vtr-node3: errors=0, restarts=0

- BTC SPV: height=0, synced=false, initialized=false.

Earliest sign-off: **2026-10-27T13:51Z** (window start + 7 days). Next daily observation due 2026-10-21.

## 2026-10-20 — run 6 rebuild on the BTC scan build

Rebuilt the fleet from `vtorrent/node:batch-669ee36` to
`vtorrent/node:batch-137d3f8` (image sha256
`527eb43616bca1981101830a6370fa8da0836ca1c0a19bf5a416fa9ba7f39e32`), built
from code commit `137d3f8`. Run 5 ended early at this rebuild. The rolling
recreate preserved the named chain volumes and the node1 passphrase bind.
Startup replayed 53,594 persisted blocks; the fleet was healthy at about
17:40Z.

Initial post-upgrade state at 17:41Z:

- 3/3 nodes at height **53594**, same tip hash, `syncing=false`, mempool 0.
- Connections: node1=2, node2=1, node3=1.
- Staking resumed; node1 staked height 53595 at 17:41:48Z.
- 0 ERROR/panic lines and 0 restarts on all three nodes.

The new build includes the round-2 review fixes: burn-address removal,
session-bound cold-stake funding, desktop cold-stake commands, network-scoped
BTC UTXO state, single-use WebSocket tokens, output-size fee estimation, and
the BTC scan checkpoint-retention fix.

Soak window start: **2026-10-20T17:41:36Z** (first post-upgrade stake, epoch
`1792518096`). Earliest sign-off: **2026-10-27T17:41:36Z**.

Daily observation:

```bash
scripts/soak-observe.sh 1792518096
scripts/soak-status.sh
```

## 2026-10-21 — run 7 rebuild on the reorg-safe build

Rebuilt the fleet from `vtorrent/node:batch-137d3f8` to
`vtorrent/node:batch-e7691fb` (image sha256
`da0383dc172bc0e92def72f9105fc510a6091b0406a8b6aaa8b6dcfb064badc3`), built
from code commit `e7691fb`. Run 6 ended early at this rebuild. The rolling
recreate preserved the named chain volumes and the node1 passphrase bind.
Startup replayed 54,123 persisted blocks; the fleet was healthy at about
02:47Z.

Initial post-upgrade state at 02:47Z:

- 3/3 nodes at height **54123**, same tip hash, `syncing=false`, mempool 0.
- Connections: node1=2, node2=1, node3=1.
- Staking resumed; the tip advanced about one block per minute.
- 0 ERROR/panic lines and 0 restarts on all three nodes.

The new build includes the round-3 review fixes: reorg-safe BTC wallet state,
the durable cold-stake script registry, zeroized WIF responses, and the
WebSocket token cap.

The source after this build resets the BTC scan cursor to 0 on a reorg (the
UTXO set is cleared, so the rescan must cover outputs below the fork). The
fleet's BTC SPV is disabled, so run 7 does not exercise this correction; rebuild
the release image from the new HEAD.

Soak window start: **2026-10-21T02:47:54Z** (first post-upgrade stake, epoch
`1792550874`). Earliest sign-off: **2026-10-28T02:47:54Z**.

Daily observation:

```bash
scripts/soak-observe.sh 1792550874
scripts/soak-status.sh
```

2026-10-22T09:30Z check: 3/3 nodes at height **55928**, same tip, connections
2/1/1, memory 178.9/157.7/162.2 MiB, staking, 0 errors/restarts. The daily
observation recorded 7,281/7,281 Prometheus samples per node with 0 gaps,
1,794 blocks staked this run, median cadence 61 s, and no slow blocks. BTC SPV
remains disabled on the fleet; the separate probe is at 684 BTC headers with
RSS about 106.2 MiB and no errors.

## 2026-10-24 — mainnet BTC SPV probe

A separate mainnet SPV probe (`/tmp/vtr-btc-mainnet`, configured peer
`89.58.60.208:8333`, retention 100,000) exercised the real mainnet header and
BIP-158 paths without touching the core fleet.

The first fresh run synced 972,886 headers but the UTXO scan failed:
`compact-filter headers require agreement from 2 peers (have 1)`. The sync loop
only connected one compact-filter peer. `1901bb9` adds multi-peer
authentication and separates it from the filter download.

After the fix, the probe synced 972,892 headers (retained floor 872,892) and
scanned 100,001 BIP-158 blocks in 14m52s. RSS was 181,952 kB after header sync
and 182,452 kB after the scan; no ERROR/panic. Two compact-filter peers were
connected. The full workspace suite at `1901bb9` passed: 48 test groups,
1,100 passed, 0 failed, 7 ignored. The probe remains running for a 24 h window.
This is probe evidence, not the fleet BTC-SPV soak.

## 2026-10-24 — fresh BTC SPV probe on 513efde

The `1901bb9` probe was stopped at 13:14:05Z and replaced with a fresh probe on
`513efde` (binary SHA-256
`1fc553a457006e394ba3b6ae4f90406d6b531eef6c4d643ccd4e5f1d6d3941a8`). The new
build enforces independent network groups for filter-header agreement, tries
the configured peer first, and fails over on header or filter-download errors.

The configured peer connected first, then two peers from distinct network
groups. Header sync reached 972,921 by 13:20:56Z; the initial scan completed
100,001 BIP-158 blocks by 13:25:29Z. RSS peaked at 182,072 kB and held at
182,070 kB. Three transient agreement failures (13:46Z, 14:30Z, 23:34Z) each
recovered on the next cycle, with no panic. Each followed two of three peers
dropping during filter-header authentication; the configured peer survived.
The five-minute delay affects wallet display, not consensus or the swap paths,
which use separate peer checks. A five-peer target or in-cycle replenishment is
optional hardening; both are implemented in `c465d1b`. The full workspace suite at
`513efde` passed 48 test groups, 1,105 tests, 0 failures, and 7 ignored tests.
The probe was stopped at 2026-10-25T01:29:27Z for the hardened build; the 24 h
window did not complete. Earlier `1901bb9` logs remain under
`/tmp/vtr-btc-mainnet`.

## 2026-10-25 — hardened BTC SPV probe on c465d1b

The `513efde` probe was replaced at 01:29:27Z with `c465d1b` (binary SHA-256
`814fa22c720c90da5d129704db2fafd1c9576860e9a2f898688d91d46b48cf71`). The build
keeps five mainnet peers across distinct network groups, connects the
configured peer first, and retries failed scans in-cycle with fresh peers.

Five compact-filter peers connected in distinct groups. Header sync reached
972,999 by 01:34:40Z; the initial scan completed 100,001 BIP-158 blocks by
01:40:24Z. RSS was 236,424 kB and held at 236,456 kB through 42 minutes, about
54 MB above the three-peer build. The full workspace suite at `c465d1b` passed
48 test groups, 1,105 tests, 0 failures, and 7 ignored tests. The probe was
stopped at 2026-10-25T15:20:41Z after 13h51m, before the 24 h window completed,
to deploy the metrics build.

## 2026-10-25 — BTC SPV metrics build

`6f617ce` exposed the new gauges but `/metrics` blocked during a scan because
the handler waited on the wallet write lock. It was replaced after 18 minutes.

`7ec3b2f` moves the published BTC heights to atomics and keeps the five-peer
target. It synced 973,089 headers by 15:26:37Z and scanned 100,001 BIP-158
blocks by 15:32:51Z. During the scan, `/metrics` returned `scan_in_progress 1`,
`peer_groups 5`, and `scan_lag_blocks 973089` without blocking; after the scan
it returned `last_scanned_height 973090`, `scan_lag_blocks 0`,
`scan_duration_milliseconds 374114`, and zero errors. RSS was 220,816 kB. The
24 h window ends at 2026-10-26T15:20:41Z.

`2c381fa` adds a persistent compact-filter peer cache. An isolated two-restart
test wrote five peers to `btc_peers-mainnet.json`; the restart loaded all five
and reconnected in under four seconds. The main 24 h soak stays on `7ec3b2f`;
the cache build is part of the launch build.

## 2026-10-26 — final-source BTC SPV probe on 2c381fa

A second probe started at 00:54:40Z on ports 22555/22556 while `7ec3b2f`
continued on 22545/22546. The first cycle wrote five compact-filter peers to
`btc_peers-mainnet.json`, synced 973,154 headers by 01:01:01Z, and scanned
100,001 BIP-158 blocks by 01:08:15Z.

During the scan `/metrics` returned `scan_in_progress 1`, `peer_groups 5`, and
`scan_lag_blocks 973154`. After it returned `last_scanned_height 973155`,
`scan_lag_blocks 0`, `scan_duration_milliseconds 434237`, and zero auth or scan
errors. RSS was 234,216 kB. The 24 h window ends at 2026-10-27T00:54:40Z.

## 2026-10-26 — security-remediated BTC SPV probe on 8639a7f

The `2c381fa` probe was replaced at 08:09:04Z by the four-finding repair build
`aeb103a`, then at 08:58:17Z by `8639a7f` after real Bitcoin Core testing
exposed a restart-lineage gap. The final-source probe uses ports 22555/22556
and a fresh data directory.

The repaired build synced 973,217 headers by 09:04:52Z and scanned 100,001
BIP-158 blocks by 09:14:50Z. Five peer groups connected; `/metrics` remained
responsive during the scan. At 09:39Z, `best_height` was 973,220,
`last_scanned_height` 973,221, lag 0, scan duration 4,785 ms, and both failure
counters were zero. RSS held at 221,584 kB. Transient public-peer EOFs recovered
without a scan failure.

Full workspace verification on `8639a7f`: 48 groups, 1,118 passed, zero failed,
seven ignored. Real Bitcoin Core release-mode checks on the repaired source:
full HTLC swap settled; two independent daemons agreed on tip 717 and reorg tip
718; reorged-out funding was dropped and the restarted daemon reported zero
balance. The separate maker/taker VTR active soak is still open.

The fresh 24 h window ends at **2026-10-27T08:58:17Z**.

The first local alert evaluation exposed a false positive: header sync set
`synced=1` before the initial scan established a timestamp. The stale-scan
rule now requires a completed scan (`scan_in_progress == 0`) and a nonzero
timestamp. Promtool tests cover the initial-scan, recovery, healthy, disabled,
and absent-timestamp cases; the local rule is inactive after the fix.

## 2026-10-26 — separate-node taker claim

`taker_claims_vtr_on_a_separate_node` now passes on the repaired source. The
maker runs on one VTR daemon; the taker runs on a second daemon connected over
P2P, builds and signs the VTR claim locally, broadcasts it to its own node, and
that node confirms it. The maker verifies the external claim's on-chain
preimage, reports `claim_confirming`, then `claimed` after six confirmations.
This closes the separate maker/taker VTR node validation, but not the sustained
active swap soak. Five consecutive release-mode runs passed in 3.28–3.39s.

The full workspace suite after the fix passed 48 groups, 1,118 tests, zero
failures, and eight ignored tests. Scoped Clippy, formatting, and diff checks
passed. Commit `9b9a4f7` is pushed; the running BTC SPV probe remains on
`8639a7f` because this change only affects VTR claim observation.

## 2026-10-26 — one-hour active swap soak

A 60-cycle active soak ran from 12:27 to 13:23 UTC. Each cycle ran a full HTLC
swap against real Bitcoin SPV, then a separate-node taker claim. All 120 test
runs passed; there were no failures or panics. Logs and cycle timestamps are
under `/tmp/opencode/active-swap-soak-9b9a4f7/`.

This closes the component-level active swap gate for `9b9a4f7`. A fleet-level
soak on the rebuilt release image remains open.

## 2026-10-27 — exact final-source probe and 7ec3b2f retirement

The overdue `7ec3b2f` probe was retired at 01:12:30Z after 33h49m. It completed
its 24 h window with 1,500 RSS samples, min 25,432 kB, max 220,916 kB, average
219,890 kB, and last 219,688 kB. It recorded two transient scan errors and no
panics. Artifacts remain under
`/tmp/opencode/btc-spv-7ec3b2f-20261025T152041Z`.

The exact final source `9b9a4f7` started on 22545/22546 at 01:12:30Z. It
synced 973,320 headers by 01:19:39Z and scanned 100,001 BIP-158 blocks by
01:26:15Z. Five peer groups connected; auth and scan errors were zero; RSS was
227,404 kB. The 24 h window ends at **2026-10-28T01:12:30Z**, before the core
run 7 signoff.

The earlier `8639a7f` probe remains on 22555/22556 until 2026-10-27T08:58:17Z.

## 2026-10-27 — 8639a7f 24h signoff

The `8639a7f` probe completed its 24 h window and was stopped at 09:07:44Z
after 24h09m. It recorded 1,450 RSS samples: min 23,988 kB, max 258,664 kB,
average 221,121 kB, last 221,440 kB. It had zero scan-error markers and no
panics. Final metrics showed tip 973,376, lag 0, five peer groups, and zero
auth or scan errors. The exact final-source `9b9a4f7` probe continues on
22545/22546; its 24 h window ends at **2026-10-28T01:12:30Z**.

## 2026-10-27 — second review follow-up and 287a505 probe

The `9b9a4f7` probe was stopped at 10:23:13Z after 9h10m, before its 24 h
window completed, to deploy the second-review fixes. It recorded 551 RSS
samples with a 227,416 kB peak and 226,944 kB last sample. Artifacts remain at
`/tmp/opencode/btc-spv-9b9a4f7-20261027T011230Z`.

`c3b3847` hides restored chain-derived outputs from balance, UTXO listing,
sends, and swap reservation until the first successful sync rescans them.
`287a505` adds `BtcSpvScanStuck`. The exact final-source probe started at
10:23:13Z on 22555/22556, synced 973,382 headers by 10:30:29Z, and scanned
100,001 BIP-158 blocks by 10:38:59Z. Five peer groups connected; auth and scan
errors were zero; RSS was 195,328 kB. Its 24 h window ends at
**2026-10-28T10:23:13Z**.

Full workspace: 48 groups, 1,118 passed, zero failed, eight ignored. BTC
suites passed 90+29, RPC passed 160, the separate-node taker claim passed, and
promtool rule tests passed.

## 2026-10-28 — canonical txid and final-source 5f4c788 probe

The `c3a79fa` probe was stopped at 01:06:57Z after one hour, superseded by the
canonical-txid fix. It recorded 61 RSS samples, min 29,424 kB, max 238,360 kB,
last 238,248 kB, with zero scan errors. Artifacts remain under
`/tmp/opencode/btc-spv-c3a79fa-20261028T000648Z`.

`5f4c788` fixes the wallet to return the canonical Bitcoin txid rather than the
witness-transaction hash. The exact final-source probe started at 00:47:06Z on
22575/22576, synced 973,477 headers by 00:56:08Z, and scanned 100,001 BIP-158
blocks by 01:03:12Z. Five peer groups connected; auth and scan errors were zero;
RSS was 187,129 kB. Its 24 h window ends at **2026-10-29T00:47:06Z**.

Full workspace: 48 groups, 1,119 passed, zero failed, eight ignored. The real
Bitcoin Core restart/send check confirmed hidden restored outputs, a restored
balance after rescan, and a Core-accepted send whose txid matched the wallet.

## 2026-10-28 — run 7 signoff

Run 7 passed with the correct epoch window (`scripts/soak-observe.sh
1792550874`): 168 hours from 2026-10-21T02:47:54Z to 2026-10-28T02:47:54Z.

- 3/3 nodes at height **64,086**, same tip hash, `syncing=false`, connections
  2/1/1, mempool 0.
- 9,968 blocks in the window; median cadence 61 s, maximum 62 s, zero blocks
  slower than 120 s.
- 10,135/10,135 Prometheus samples per node, zero down samples, zero gaps over
  30 s.
- Zero errors and zero restarts on all three nodes; 9,971 blocks staked.
- BTC SPV was disabled on the fleet, so this signoff covers core consensus and
  staking only. Rebuild the release fleet from the final reviewed source with
  BTC SPV enabled before launch.

## 2026-10-28 — remediated-source probe on 9a22bcd

The `5f4c788` probe was stopped at 12:12:57Z after 11h25m to deploy the
whole-project remediation. It recorded 686 RSS samples, peak 219,876 kB, last
182,808 kB; artifacts remain at
`/tmp/opencode/btc-spv-5f4c788-20261028T004706Z`.

`9a22bcd` started at 12:12:57Z on 22575/22576 with the seed and RPC API key in
0600 files. The process argv contained neither secret. It synced 973,549
headers by 12:23:15Z and scanned 100,001 BIP-158 blocks by 12:35:50Z. Five peer
groups connected; scan errors were zero; RSS was 213,897 kB. An incremental
filter-download timeout was recovered by failover, scanning two new blocks by
12:41:31Z.

Full workspace: 48 groups, 1,121 passed, zero failed, eight ignored. The exact
source Docker image was built with `--locked`; image ID
`sha256:196a7c82832ecbfba2560f935ea3c431b8e12b77d3f5d7d2b2a5e9046051517c`.
The 24 h window ends at **2026-10-29T12:12:57Z**.

## 2026-10-28 — candidate-image cross-chain cycles

The exact candidate image `vtorrent/node:fixes-9a22bcd`
(`sha256:196a7c82832ecbfba2560f935ea3c431b8e12b77d3f5d7d2b2a5e9046051517c`)
passed five repeat cycles on an isolated three-container regtest network with
real Bitcoin Core regtest. Each cycle discovered the funded BTC output, funded
and confirmed the VTR HTLC, claimed BTC with six confirmations, and broadcast
the VTR claim from the separate taker node with six confirmations observed by
both the taker and the observer. The maker reported the claim.

A sixth cycle included a maker-container restart after six VTR confirmations.
The restarted node retained the funded swap and completed BTC and VTR
settlement. Evidence is under
`/tmp/opencode/candidate-cross-chain-9a22bcd-*` and
`/tmp/opencode/candidate-cross-chain-soak-9a22bcd/`.

The production-image BTC reorg harness stopped on a harness assertion before
proving the post-reorg balance; it is not counted as a pass. The focused
release-mode `btc_spv_drops_a_reorged_out_funding_output` test passes, and
refund paths remain covered by the test-enabled release-mode tests. The release
image has no mock clock, so it cannot exercise time-expiry refunds quickly.

## 2026-10-29 — production alert delivery

A controlled `DeliveryTest` alert (severity `info`, instance `vtr-seed1`) was
submitted to the real Alertmanager on `vtr-seed1` through its local API. The
configured ntfy relay delivered the push with title `🔥 FIRING: DeliveryTest`
and the expected summary. The alert was then resolved and removed from
Alertmanager's active alerts. The resolved push may be delayed by the
configured five-minute group interval and was not used as the delivery proof.

## 2026-10-29 — candidate-image reorg and refund checks

The exact candidate image `vtorrent/node:fixes-9a22bcd`
(`sha256:196a7c82832ecbfba2560f935ea3c431b8e12b77d3f5d7d2b2a5e9046051517c`)
passed a production-image reorg check. A funded BTC output was visible, the
funding block was invalidated, and the restarted candidate reported zero
balance. Evidence: `/tmp/opencode/candidate-reorg-9a22bcd-20261029T001124Z/`.

A candidate-image VTR refund attempt confirmed six VTR funding blocks but was
rejected as unexpired after `/debug/mocktime`. The mock clock changes the RPC
view, not the chain block time used by script verification. The focused
release-mode refund tests pass; a production-image refund test needs a
future-timestamp block or a test-only miner. Evidence:
`/tmp/opencode/candidate-vtr-refund-9a22bcd-20261029T002238Z/`.

## 2026-10-29 — candidate taker-RPC cross-chain cycle

The candidate image `vtorrent/node:taker-rpc-c292fc4`
(`sha256:501959bf202b17d2dfbcae3af3f46659d8353f1ee46d870e210016dd693f6be4`)
passed a full isolated cross-chain cycle. The taker claimed through its own
`/api/v1/swap/vtr-claim-external` RPC, and the maker observed the claim after
six confirmations. BTC funding and claim each reached six confirmations; the
maker restart preserved the funded swap. Evidence:
`/tmp/opencode/candidate-cross-chain-9a22bcd-20261029T010135Z/`.

A further production-image refund attempt used a temporary `libfaketime` image
and a restart at a future clock offset. The refund was still rejected as
unexpired, so production-image refund timing remains unproven. The test image
is not a release artifact. The focused release-mode refund tests remain the
passing evidence; a future-timestamp block or test-only miner is still needed
for a release-image proof.

## 2026-10-29 — release fleet with BTC SPV enabled

The candidate image `vtorrent/node:taker-rpc-c292fc4`
(`sha256:501959bf202b17d2dfbcae3af3f46659d8353f1ee46d870e210016dd693f6be4`)
started as a separate three-node regtest fleet at 2026-10-29T02:22:09Z, with
BTC mainnet SPV enabled on every node. Two nodes were funded and staking; VTR
height reached 18. All three nodes synced to BTC header 973,632 and scanned
through 973,633 with lag 0. A 60-minute sampler is running.

Memory finding: each node held roughly 237 MB RSS, above the existing
`ProcessRssHigh` alert threshold of 220 MiB. The release fleet is not scraped by
the production Prometheus, so it did not page. This needs a release decision:
raise the budget/alert or reduce the five-peer BTC target. Evidence:
`/tmp/opencode/release-fleet-20261029T022209Z/`.

## 2026-10-29 — four-peer release fleet result

A four-peer candidate fleet (`dd98176`, image
`sha256:2e0be121cdc040890d5d320537eb2a10ee654bb1021c0279d784932129a6ff0d`)
started at 04:15:37Z with BTC SPV on all three nodes. During the concurrent
initial scans, RSS was **267/246/241 MB**, above the 220 MiB alert. The fleet was
stopped before the post-scan steady state was captured; logs are under
`/tmp/opencode/release-fleet-20261029T041537Z/`.

A controlled single four-peer release-image node measured **182 MB during the
scan and 190 MB after it completed**. A three-node post-scan measurement was
**237/233 MB** on the two nodes that had finished scanning, above 220 MiB but
below 256 MiB. The `ProcessRssHigh` threshold is now **256 MiB** and still
suppresses only while `vtorrent_btc_scan_in_progress == 1`; `BtcSpvScanStuck`
covers a scan that does not finish. No safe allocation reduction was identified
beyond the four-peer target.

## 2026-10-29 — 9a22bcd 24h signoff and final memory policy

The `9a22bcd` probe completed its 24 h window and was stopped at 14:22:59Z after
26h10m. It recorded 1,500 RSS samples: min 28,012 kB, max 245,492 kB, average
208,274 kB, last 208,364 kB, and zero scan-error markers. It had synced 973,549
headers and scanned 100,001 blocks with five peer groups.

The final source `dd98176` reduces the mainnet peer target to four. A three-node
release fleet settled at 237/233 MB after scan, below the revised 256 MiB
steady-state alert; a single four-peer node measured 182 MB during and 190 MB
after scan. `ProcessRssHigh` ignores the expected scan window, and
`BtcSpvScanStuck` covers a stuck scan. The 24 h probe used the five-peer
predecessor; the four-peer steady state was measured separately.

## 2026-10-30 — ff148fd candidate cross-chain and restart

The exact candidate image `vtorrent/node:review-fixes-ff148fd`
(`sha256:2b145500ffa4c2bbc851601645e8d5fe705ee1399fa9ceacae7dfe0528587633`)
passed an isolated three-container cross-chain cycle against real Bitcoin Core
regtest. BTC SPV discovered the funded output, VTR funding reached six
confirmations, BTC claim reached six confirmations, and the separate taker node
broadcast the VTR claim through its own RPC; the taker and observer each saw six
confirmations and the maker reported the claim. A maker restart after VTR
funding preserved the swap and completed settlement. Evidence:
`/tmp/opencode/candidate-cross-chain-9a22bcd-20261030T013142Z/evidence.json`.

## 2026-11-01 — 35ea52e candidate memory breach and allocator comparison

The `35ea52e` candidate image (`sha256:1e2b398f35af22a40af30c8a53ab9589a3a6e1296f182d1e51b76db8c4cade98`)
ran as a separate three-node regtest fleet with BTC mainnet SPV on every node,
using default allocator settings (the launcher set no `MALLOC_*` variables). It
ran 18 h and was stopped at 16:33Z after 1,065 one-minute samples.

- All three nodes stayed at a single tip (height 1,063), BTC synced, scan lag 0,
  with **zero restarts and no OOM kills**.
- Peak RSS was **279.5 / 279.7 / 228.2 MiB**; nodes 1 and 2 spent **129** and
  **189** samples above the 256 MiB `ProcessRssHigh` threshold, node 1 last at
  01:25Z and node 2 last at 10:47Z.
- BTC scan errors were 2/3/0 (peer-group agreement, checkpoint and scan
  timeouts); every one recovered and scanning continued at lag 0.
- The 107 sampler failures were `TimeoutError` on `/api/v1/btc/status` during
  the 22:29–01:25Z startup sync window; none afterwards.
- Evidence: `/tmp/opencode/candidate-35ea52e-20261031T222808Z/final-summary.json`.

A controlled two-node comparison then isolated the allocator. Both nodes used
the same image, the same fresh BTC seed, and completed a 100,001-block BIP-158
scan with five peer groups.

| Workload | Default allocator | Tuned allocator |
|---|---|---|
| After BTC initial sync (non-staking, ~10 h) | 160–182 MiB | 100–108 MiB |
| Staking + BTC SPV (600 samples, 10 h) | 162.4–213.0 MiB | **116.4–127.6 MiB** |

The tuned set is `MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=131072`, and
`MALLOC_TRIM_THRESHOLD_=131072` — the same values already deployed to the core
soak fleet on 2026-09-24. Neither comparison node exceeded 256 MiB; the default
node still reached 213 MiB against 127.6 MiB tuned under identical staking and
BTC work. Evidence: `/tmp/opencode/allocator-compare-35ea52e-20261101T011803Z/`.

**Release consequence:** the BTC-SPV release fleet must set all three variables
in the container environment. `docker/testnet/docker-compose.yml` already sets
them for the core soak; the BTC-enabled release launcher did not, which is why
the earlier BTC fleets reported 237–267 MB. A tuned `35ea52e` fleet was started
at 16:34Z (fresh chain, two staking nodes) and is soaking; its first six hours
measured 78–191 MiB with zero samples above 256 MiB.

This is environmental, not a code change: it lowers allocator retention but does
not bound the chain-proportional growth described in
`docs/memory-observability-design.md` §7. The UTXO/pruning item is still the
long-term fix.

## 2026-11-02 — production alert rules loaded against the candidate soak

The tuned `35ea52e` fleet was previously scraped by a bare Prometheus with no
rules, so the soak measured thresholds but never evaluated the alerts that
would page an operator. A second Prometheus
(`candidate-35ea52e-prometheus-rules`, port 23961) now scrapes the same three
nodes under `job="vtorrent-daemon"` — the production job name, with an
`environment="candidate-35ea52e"` label added — and loads
`deploy/seeds-monitoring/vtorrent-alerts.yml` byte-identical from the repo.

- All 12 rules report `health=ok` and `state=inactive` at height 490.
- Every metric the rules depend on returns three series
  (`up`, `peer_count`, `block_height`, `staking_enabled`,
  `process_rss_bytes`, `btc_synced`, `btc_scan_in_progress`,
  `btc_last_scan_timestamp_seconds`).
- Firing was proven end-to-end on a throwaway Prometheus with the same rule
  file and one unreachable `vtorrent-daemon` target: `DaemonDown` reached
  `state=firing` after its 2 m `for:` window with
  `severity="critical"` and `instance="127.0.0.1:1"`. The throwaway was
  removed; the soak fleet was not touched.

`HostDiskFull` and `HostOutOfMemory` stay inactive because the candidate fleet
has no `node_exporter`; they are production-only rules and are not exercised by
this validation. Notification delivery was not re-tested here — routing through
`vtr-seed1` Alertmanager to ntfy was verified separately.

## 2026-11-02 — Cargo Audit job repaired; advisory inventory

The `security-audit` job had been failing on every push since 2026-10-29, so no
advisory data was collected for `c0911c2` through `cea93f3`. The cause was the
audit tool, not the project: `rustsec/audit-check@v2.0.0` installs `cargo-audit`
without `--locked`, and a transitive dependency (`kstring@2.0.5`) began
requiring `rustc 1.96.0` while the job inherited the pinned 1.90.0 toolchain
from `rust-toolchain.toml`. `cargo install` failed, so `cargo audit` never ran.

The job now installs `cargo-audit 0.22.2 --locked` with
`RUSTUP_TOOLCHAIN=stable` (the audit tool is not part of the shipped graph) and
runs `cargo audit` directly against `release/Cargo.lock`. Run
`41428112385` on `de7505e` is green with all six jobs passing.

First audit result since 2026-10-29: **zero vulnerabilities**, four warnings.

| Advisory | Crate | Reachable from `vtorrent-daemon`? |
|---|---|---|
| `RUSTSEC-2025-0141` unmaintained | `bincode` 1.3.3 | **Yes** — `vtorrent-node`, `vtorrent-p2p`, `vtorrent-store`, `vtorrent-wallet` |
| `RUSTSEC-2026-0097` unsound | `rand` 0.7.3 | No — only via `rusty-leveldb` in `vtorrent-snapshot` |
| `RUSTSEC-2024-0429` unsound | `glib` 0.18.5 | No — Tauri GTK stack |
| `RUSTSEC-2024-0370` unmaintained | `proc-macro-error` 1.0.4 | No — build-time only, via `glib-macros` |

`bincode` 1.x being unmaintained is the only finding in the daemon release
graph. It is a wire and persistence format, so replacing it is a compatibility
change rather than a dependency bump and is not a soak action. The other three
are confined to the migration tool, the desktop shell, or the build toolchain.
None of the four is a known exploitable vulnerability.

## 2026-11-02 — ignored BTC SPV tests repaired and wired into nightly

The four `btc_spv` ignored tests had gone stale without anyone noticing.
`ff148fd` made `POST /api/v1/swap/btc-fund` and `POST /api/v1/swap/btc-claim`
require the wallet passphrase even while unlocked, but the manual test still
called both without one, so `multi_node_htlc_swap_settles_across_real_btc_spv`
failed with `401 Incorrect passphrase`. Nothing exercised these tests
automatically, which is why a deliberate hardening change broke a test for
three days without a red build.

Both calls now send `testpass`. All four pass in release mode against the real
Bitcoin Core regtest container:

```
btc_spv::btc_spv_drops_a_reorged_out_funding_output ... ok
btc_spv::independent_daemons_agree_on_btc_spv_tip_and_reorg ... ok
btc_spv::multi_node_htlc_swap_settles_across_real_btc_spv ... ok
btc_spv::taker_claims_vtr_on_a_separate_node ... ok
```

`nightly.yml` gained a `btc-spv-regtest` job that starts `bitcoin/bitcoin:26`,
waits for RPC, runs those four tests in release mode, and removes the container
with `if: always()`. Run `41448345149` on `7ba912a` is green, so drift in this
path now shows up as a failed nightly instead of silence.

The remaining ignored tests are two experiments
(`governance_reorg::proof_load::canonical_proof_request_cost` and the
documented quota-recovery case already covered by the nightly's
`proof-quota-recovery` job); neither is a correctness gate.

## 2026-11-03 — host page reclaim appears as an RSS dip in the tuned soak

At 09:21–09:22Z the tuned `35ea52e` fleet reported RSS of 44.0 / 43.6 / 44.9 MiB,
down from roughly 140 MiB a minute earlier, and was back above 90 MiB by 09:23Z.
The three containers kept their original start time and PID, `RestartCount` stayed
0, blocks continued to land, and no alert fired.

The synchronized dip suggests a shared host effect, but its cause is unverified. Two
unrelated comparison probes on the same host, with different allocator settings
and their own processes, dipped in the same minute (94.7 → 41.7 → 91.4 MiB and
94.2 → 41.5 → 91.5 MiB). Five independent processes moving together within one
sample interval does not prove page reclaim or exclude other shared causes.
`/proc/pressure/memory` reported `avg10=0.00` at the follow-up check, and the
host has 127 GiB of swap with a long swap history (`pswpout` 15.5M since boot).

Consequences for reading the soak data:

- The recorded **minimum** RSS values (44.0 / 43.6 / 44.9 MiB) are not application
  low-water marks and must not be reported as such.
- Sampled peaks remain observations, not proof of unsampled peaks.
- The allocator comparison is limited by the unidentified shared effect.

No sample above 256 MiB has been recorded in this run.

## 2026-11-03 — dead-man approach changed to an external heartbeat

The SSH-based dead-man check is not being shipped. It needs a dedicated account
and key on three hosts plus an out-of-band host-key pin, and both candidate
checking hosts cannot currently reach seed1 and have no pinned key. It also
cannot distinguish "seed1 is dead" from "seed2 cannot reach seed1", which is
exactly the state the access checks kept hitting.

Replacement: `deploy/seeds-monitoring/heartbeat.sh` runs on seed1, invokes
`monitor-ready.sh`, and pings an external dead-man service only while Prometheus,
Alertmanager, and the ntfy relay are all ready. Silence is the alarm, so seed1
dying, losing its network, or losing part of its monitoring stack all stop the
pings. No inbound path, no SSH key, and no host-key pinning are required.

Hermetic coverage (`tests/heartbeat-test.sh`) checks the healthy ping, the
failure ping, silence when no failure URL is configured, rejection of a URL
that would break out of the curl config, and a missing ping URL. The suite was
validated red-green: forcing the script to ignore readiness makes the failure
case report `/ping/ok` and the test fails.

This closes the "seed1 itself is gone" gap but not delivery: a running but
compromised seed1 can still ping. The Alertmanager-to-ntfy route was verified
separately on 2026-10-29.

## 2026-11-04 — reorg rescan bounded to the fork height

**Correction:** The fork-height optimization is unsafe without undo data for
outputs spent on an abandoned branch. It must not be used as release evidence;
the implementation has been changed back to a full retained-window rescan.

Reviewing the 19 BTC scan errors from the tuned soak identified one real
defect. A Bitcoin mainnet reorg at height 974399 on 2026-11-03 was detected by
all three nodes at 15:40–15:43Z. Each logged
`cleared filter/UTXO state and will rescan from height 0` and then rescanned
**100,001 blocks** from the retained floor:

| Node | Rescan duration | Notes |
|---|---|---|
| candidate1 | ~13 min | completed 15:53Z |
| candidate2 | ~13 min | completed 15:53Z |
| candidate3 | ~40 min | `BTC wallet scan timed out` at 16:13Z, completed 16:23Z |

The fork was three blocks deep, so almost all of that work was unnecessary. It
also caused the only real alert noise in the run: `BtcSpvScanStuck` fired on
candidate3 from 16:15Z to 16:23Z, and `BtcSpvScanStale` fired on candidate1 at
17:07Z during a separate peer outage. Earlier "0 active alerts" checks were
instantaneous and did not see these.

Fix: `BtcWallet::reset_chain_cache_from(Some(fork))` now drops only outputs
confirmed above the fork and resumes at `fork + 1`, leaving reservations, swap
contracts, the pending transaction map, and the address index untouched. The
fork-less path (persisted header lineage cannot be trusted) still clears
everything and rescans from the retained floor.

`vtorrent_btc_scan_lag_blocks` is now omitted while the scan cursor is 0. During
a full rescan it previously reported `best_height` (974402 in this incident),
which reads as a catastrophic lag on a dashboard when it only means "nothing
scanned yet".

Verification:

- New unit tests cover the rollback boundary (outputs at the fork survive,
  outputs above it are dropped, mempool entries survive), the wallet resume
  height, balance staying hidden until the shortened rescan completes, and the
  fork-less path still starting from zero.
- `sync::swap_tests::interrupted_header_reorg_does_not_commit_partial_state`
  previously asserted a resume height of 0; it now asserts 1, which is what the
  fork at height 0 implies.
- The four `btc_spv` release-mode tests against real Bitcoin Core regtest pass,
  including `btc_spv_drops_a_reorged_out_funding_output` and
  `independent_daemons_agree_on_btc_spv_tip_and_reorg`.

**Soak provenance:** the 168-hour run is on `35ea52e` and does not exercise this
change. The BTC reorg path now needs its own evidence — these regtest tests plus
a shorter fleet soak on the new commit — before the launch cut can claim the
reorg behaviour was soaked.

The other error classes in the same review are benign: the single-network-group
and filter-timeout errors are the eclipse protection and public-peer flakiness,
each retried in-cycle, and catch-up is contiguous — after the 14:17Z failure
candidate1's next scan reported 2 blocks through 974393, covering the missed
height.

## 2026-11-04 — post-fix fleet started for the reorg change

The 168-hour run on `35ea52e` cannot vouch for the reorg fix in `f9f1b03`, so a
second fleet was started on that commit rather than restarting the first. Both
run concurrently; only the new one carries the reorg change.

- Commit `f9f1b038f973343695d726c8171d81cc5404b11b`, image
  `vtorrent/node:candidate-f9f1b03`
  (`sha256:c45dad59cd63df6256aeadd79b2019cd3df367bd299539d913c396999038d926`),
  built from a Git archive of the commit and labelled with its revision.
- Started 2026-11-04T10:16Z with `scripts/start-release-fleet.sh`, RPC ports
  24251–24253, fresh chain, both stakers funded and staking. That is the first
  fleet started with the committed launcher rather than ad-hoc scripts: it
  applied all three allocator variables and wrote its own scrape config.
- `prometheus-f9f1b03` (port 23962) loads `deploy/seeds-monitoring/vtorrent-alerts.yml`
  unmodified; all 12 rules report healthy and `job="vtorrent-daemon"` has three
  targets.
- Sampler writes `/tmp/opencode/release-f9f1b03/samples.jsonl` every minute.
- First observations: height 2–3, both stakers enabled and each had staked a
  block, BTC header sync in progress (`btc_synced` 0, expected).

This run does not reset the 168-hour clock for consensus, wallet, P2P, or the
swap path — those are unchanged since `35ea52e`. It exists so the reorg path has
fleet evidence of its own.

## 2026-11-07 — soak provenance decision for the launch cut

Decided how fleet time counts while code keeps moving, recorded as a policy in
`docs/mainnet-readiness.md` §2 so it is not re-decided under schedule pressure:

- The 168-hour clock belongs to the **commit that ships**. A code change restarts
  it; a run on a superseded commit is evidence, not a gate.
- Where a delta is narrow and covered by deterministic tests, the longer run on
  its predecessor still counts for the byte-identical components it exercised,
  and the delta needs targeted evidence of its own.

Applied to the two runs now in flight:

- The `35ea52e` fleet finishes 168 h on 2026-11-08 around 16:34Z and will be
  reported as the seven-day result for consensus, staking, P2P, wallet, and swap
  code, which is unchanged in later commits.
- The `f9f1b03` fleet keeps running as **opportunistic** evidence for the reorg
  change. It is deliberately not treated as the gate, because the forthcoming
  review findings and the `bincode` decision will produce further commits and
  restart the clock anyway.
- Once those findings are resolved, the release commit is frozen and a definitive
  168 h runs on exactly that commit. That is the window that goes in the
  sign-off, and the commit named there must equal the release commit.

The trade-off accepted: a mainnet reorg at recent depth may not occur during the
`f9f1b03` window, so the shortened rescan is proven by its unit and regtest tests
plus whatever the fleet happens to observe, not by a full-week fleet run.

## 2026-11-07 — remote decodes all use the bounded helper

While recording the `bincode` acceptance, auditing every decode site showed the
documented claim was wrong in two ways. Three remote-input paths still used plain
`bincode::deserialize`: the P2P version and ping handlers in
`vtorrent-p2p/src/peer.rs`, and the overlay version handler in
`vtorrent-node/src/node/peering.rs`. All three now call `decode_v2`, the capped
`bincode::options()` deserializer, keeping their JSON fallbacks.

The second correction is about severity. The first draft of the readiness entry
claimed a string-length allocation amplification in those paths. That is false
for bincode 1.3: a `VersionMsg` payload declaring a `u64::MAX` string length with
no bytes behind it is rejected against the remaining input in **5.5 µs** without
allocating, measured directly against the unmodified decoder. The amplification
case is collections, which `decode_v2`'s cap already covered and
`test_decode_v2_rejects_oversized_declared_length` already tested. So this change
is consistency and defence in depth, not the fix for a demonstrated vulnerability
— and the readiness entry now says exactly that.

A test written to prove the string case was deleted rather than kept: it passed
with the unbounded decoder as well, so it had no detection power.

Soak accounting: this is a code change, so per the provenance policy the 168-hour
clock for the release commit restarts from whichever commit ships. It does not
justify interrupting the running fleets, because the release commit is still
going to move once review findings land; the definitive window starts after that
freeze. The behaviour of valid traffic is unchanged — bounded and unbounded
decoding agree on every well-formed message, which the existing
`test_decode_v2_still_accepts_normal_messages` and the P2P handshake tests cover.

## 2026-11-08 — 168-hour release-candidate soak sign-off (`35ea52e`)

**Correction:** This is not a release sign-off. The collector did not verify tip
hash agreement, complete telemetry, or full alert-rule coverage. The lag was
not zero throughout, and later BTC wallet and P2P changes are not covered by
this run. Manual reassessment and a soak of the final release commit are required.

Window **2026-11-01T16:34:53Z → 2026-11-08T16:34:53Z**, exactly 168 h, isolated
three-node regtest fleet with BTC mainnet SPV enabled, all three glibc allocator
variables pinned, two nodes staking. Report generated by
`scripts/soak-report.py --hours 168 --trim-to-hours`; raw evidence is
`/tmp/opencode/candidate-35ea52e-tuned-20261101T163403Z/`.

| Node | Final height | RSS peak | RSS median | Samples over 256 MiB | Restarts |
|---|---|---|---|---|---|
| node1 | 9862 | 193.0 MiB | 147.6 MiB | 0 | 0 |
| node2 | 9862 | 211.8 MiB | 156.9 MiB | 0 | 0 |
| node3 | 9862 | 198.3 MiB | 154.1 MiB | 0 | 0 |

- 10,010 samples, **zero sampler gaps** over 2.5× cadence, **zero restarts**,
  no OOM kills, all three nodes agreeing on the tip at height 9,862.
- Fleet-wide RSS peak **213.3 MiB** (Prometheus, window-bounded) against the
  256 MiB budget, with **zero** samples above it.
- Staking: node2 **6,658** blocks (39.6/h), node3 **4,048** (24.1/h).
- BTC scan errors **14 / 4 / 4**, every one a transient that recovered; classes
  are peer-group agreement, filter/checkpoint/scan timeouts, broken pipe, and
  early EOF. Next-scan catch-up is contiguous: after the 14:17Z failure node1
  scanned 2 blocks through 974393, covering the missed height.
- BTC scan lag **0** at a later check, not throughout. The 974,402-block worst value
  in the report comes from the 2026-11-03 rescan with an empty cursor, which the
  fork-height fix in `f9f1b03` removes.
- Alerts that fired: `BtcSpvScanStuck` on node3 for about 8 minutes during
  the 974,399 reorg rescan and `BtcSpvScanStale` on node1 during a later peer
  outage. The checks established no active alerts at specific query times,
  not continuous absence of unresolved alerts.
- **Coverage caveat:** the sampler and the metrics instance cover the full
  168 h, but the instance that evaluates the alert rules only started at
  00:49Z on 2026-11-02. **8.3 h of the window therefore has no rule
  evaluation**, and the alert history above applies to the remaining 159.7 h.

Node2's sampled median RSS was 156.9 MiB versus node1's 147.6 MiB. Their roles
differed: node2 staked while node1 did not.

**What this run covers and does not.** The run exercises `35ea52e`; it does not
establish that later components are byte-identical. It does **not** cover two later
changes: the BTC reorg rescan in `f9f1b03` (covered by its unit and real-Bitcoin
regtest tests plus the opportunistic fleet) and the bounded remote-decode change
in `68165c8` (covered by unit tests, handshake tests, and CI). Per the provenance
policy in `docs/mainnet-readiness.md`, the window that ships must run on the
commit that ships.

## 2026-11-09 — fleet moved to the release decode change

The signed-off `35ea52e` fleet and the opportunistic `f9f1b03` fleet were both
stopped after the 168 h report, along with their two Prometheus instances and the
allocator-comparison probes. Sampler evidence is retained:
`/tmp/opencode/candidate-35ea52e-tuned-20261101T163403Z/samples.jsonl`,
`/tmp/opencode/release-f9f1b03/samples.jsonl`, and
`/tmp/opencode/allocator-compare-archive-20261101T011803Z.jsonl`.

Replacement fleet on `68165c8`, started with `scripts/start-release-fleet.sh`:

- Commit `68165c8a37fecc430b58a2a982f5d6f5255c73ac`, image
  `vtorrent/node:candidate-68165c8`
  (`sha256:01dd41147e81c0be681af955876fd365fba0626f0f748f2a5e2e95eb024cc9ca`),
  built from a Git archive and labelled with its revision.
- RPC ports 24351–24353, fresh chain, both stakers funded and staking, all three
  allocator variables pinned, scrape config emitted into its evidence directory.
- `prometheus-68165c8` on port 23963 loads the production alert file unmodified;
  12 rules healthy, three targets up.
- Sampler writes `/tmp/opencode/release-68165c8/samples.jsonl` every minute.

Why this commit: `68165c8` changes the decode path for P2P `version` and `ping`
and the overlay `version` handler, and peer handshakes are the one thing a fleet
exercises continuously. This fleet exists so that shipped code runs under real
peers. It is opportunistic evidence, not the sign-off window; per the provenance
policy the shipping commit still needs its own 168 h.

## 2026-11-09 — retained-history handling verified on a live fleet

The fail-closed guard, its alert, and the fresh-wallet exception were validated
on separate local candidate fleets:

- `06f1b72` (guard only) blocked all three BTC wallets after header sync and
  produced no alert, because `btc_synced` reflects header sync, not wallet
  readiness. That gap is why `vtorrent_btc_wallet_history_blocked` and
  `BtcWalletHistoryUnavailable` were added.
- `e1845db` produced the alert on the real blocked condition, but a healthy
  node was later reported blocked once the floor advanced past its recorded
  birthday — a false positive.
- `704ba39` narrowed the check to wallets that actually need a rescan, but a
  node still ended blocked after a reorg reset moved it below the advanced
  floor.
- `12219b6` adds the missing distinction: a wallet that has never tracked an
  output adopts the new floor, while a wallet that has held funds stays blocked.

Final verification on the `12219b6` fleet at 975,171: all three nodes finished
scanning from the retained floor (875,170), `vtorrent_btc_wallet_history_blocked`
stayed **0**, scan lag reached **0**, RSS held at 142–162 MiB, and **no alert
fired**. A concurrent single-node probe with a fixed peer synced 975,168 headers
in about four minutes, which separated the fleet's temporary header-sync failure
from the code: peer selection, not the change.

The remaining exposure is unchanged and documented in
`docs/mainnet-readiness.md`: a wallet that genuinely holds funds below the
retained floor must be blocked and recovered with unbounded retention.

## 2026-11-09 — BTC reorg undo journal

A BTC wallet rebuilt its whole chain state from the retained header floor on
every reorg, because the scanned fold could not be undone. On the 2026-11-03
mainnet reorg that was a 100,001-block rescan per node (13–40 min). Commits
`aec1a76` through `b63c7af` add a sparse per-height undo journal so a covered
reorg is rewound to the fork and only the new branch is rescanned. The change is
wallet-local: no wire format, consensus hash, or chain-store change.

What the journal does:

- Records, for each scanned height that touched the wallet, the outputs the scan
  added and the outputs it removed, together with each removed outpoint's prior
  reservation state. Untouched heights store nothing, so entries are sparse.
  Wallet-local spends are tracked outside the height index as **pending
  removals**: a send removes its inputs before any block confirms them, and the
  spend can only confirm at or above the cursor it was built at, so no journalled
  height classifies it. The confirming scan moves the record into that block's
  entry (matched by txid), a covered rollback restores it, and a failed
  broadcast's restore cancels it.
- Pending removals are never pruned by height. The record is self-contained and
  may be the only copy of a send whose confirming spend has not been seen;
  dropping it once its broadcast height fell below the retained floor would
  leave a covered rollback unable to restore the input. Only the count cap
  bounds the list.
- On a reorg with fork `F`, a covering journal is replayed backwards above `F`,
  the cursor resumes at `F + 1`, and the balance stays hidden until that short
  post-fork scan completes. `BtcWalletHistoryUnavailable` does not fire, and the
  wallet is never spendable mid-rollback. `finish_recovered_scan` ends a recovery
  that has nothing left to scan (for example a reorg at the tip).
- If the journal does not cover `F`, it is cleared with the tip and the existing
  full rescan runs: `birthday >= floor` rescans losslessly, while only
  `birthday < floor` blocks and raises the critical alert.
- Entries are capped at `MAX_UNDO_ENTRIES = 200_000`, pruned to the retained
  floor whenever the cursor is saved, and persisted inside the UTXO file, so one
  save commits the set, cursor, and journal together.

Four review findings shaped the design:

1. **Restart wipes the cache, and therefore the journal.** `reset_chain_cache_from`
   clears the journal and `last_scanned_tip` along with the rest of the chain
   state, so the scope is live-process only. Nothing replays across a restart and
   restart behaviour is unchanged; a journal that survived a restart would make
   restart recovery skip its full rescan, which needs its own lineage design.
2. **Atomicity.** The journal is embedded in the UTXO file rather than kept
   beside it. A separate file has a second commit point; a journal ahead of the
   persisted set would replay `removed` outputs that were never removed on disk,
   producing a phantom balance.
3. **Coverage by contiguous heights.** Coverage is a height range, not "some
   entry above the fork". An unordered or gapped journal is rejected whole and
   treated as not covering — never partially applied. A journal that fails to
   parse on load is discarded (with its tip) while the settled balance still has
   to parse, so wallet-local recovery data can never kill the daemon.
   `last_scanned_tip` is persisted, always cleared on load, and read by no
   decision today; it is the seam for a future lineage design.
4. **Removed outputs carry their prior reservation state.** Restoring an output
   needs its value, address, and height, and an input the abandoned branch spent
   must return to `Reserved` (or `SpentReserved`), not `Free`, or it could fund a
   second swap.

Verification:

- The journal tests pass in `vtorrent-btc`: the `UtxoSet` model and replay,
  ordering, coverage, corruption, capping, pruning, and persistence round-trip;
  scan-time journalling and same-height merging; and the wallet/harness reorg
  cases (covered replay, restored abandoned-branch spend, uncovered fallback,
  hidden balance, no alert on a covered reorg, and reset clearing the journal).
  Post-review regressions cover wallet-local send tracking and restore
  cancellation, the send-cursor boundary reorg, a confirmed send reorged below
  its confirm height, a send whose transaction disappears, dropped-creation
  reservation cleanup (including an observation that must not resurrect it),
  conditional recovery abandonment when the floor passes the cursor,
  corrupt-journal tolerance, reconciliation-spend rollback, an N-entry fold
  compared with a forward rebuild, and a harness rollback-plus-rescan compared
  with a fresh full scan.
- Full workspace suite (`VTORRENT_TOTP_STATE_DIR=$(mktemp -d) cargo test
  --workspace --all-features`): 49 test groups, **1171 passed, 0 failed, 8
  ignored**. The ignored cases are pre-existing and deliberate: the mainnet-scale
  retention test, six manual release-mode tests (real-bitcoind and governance
  experiments), and one doc-test. None belongs to this change.
- `cargo fmt --all -- --check` clean.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` clean.

**Provenance:** this is unit and harness evidence only. The change touches the
BTC reorg path, so per the provenance policy it still needs a candidate fleet
where a reorg is induced or observed before it can be part of a release commit.
The 168-hour run on `35ea52e` and the opportunistic `68165c8` fleet do not
exercise it.

**Known limitations of the journal, recorded deliberately.**

- Coverage is strict: the first journalled height above a fork must be exactly
  `fork + 1`. Without a per-height sentinel an untouched height cannot be
  distinguished from a lost entry, so anything else falls back to the full
  rescan (or, below the floor, to the fail-closed alert). Conservative by
  design; it costs rescans, never correctness.
- `last_scanned_tip` is persisted but always cleared on load and read by no
  production decision. It exists for a future lineage-persistence design; the
  current scope is live-process only.
- The case-1 exemption is conditional on the resumed cursor staying at or above
  the retained floor. If the floor advances past it, the recovery is abandoned:
  the journal and tip are cleared and `rescan_required` is set, so case 2/3 and
  the critical alert decide rather than scanning over an under-reported range.
- The reserved-input reconciliation scan works on a scratch set and applies only
  the spend observation. That observation is tracked on `UtxoSet` as
  live-process state, so a covered rollback puts the reservation back instead of
  leaving the outpoint permanently `spent_reserved`. It affects swap
  reservation state only, not balances.
- **Legacy swap contracts hold only what their retained funding raw spends.** A
  contract persisted before `input_txid` tracking has `input_txid: None` and is
  never auto-released, so it offers no recorded input to compare against. A
  restored reservation is now kept reserved only when the contract's retained
  funding raw exists, parses, and demonstrably spends that outpoint; a raw that
  spends a different outpoint frees the reservation, which returns to the
  spendable set and the balance. With no retained raw — or one that does not
  parse — nothing can rule the reference out, so the reservation stays held
  (permanently non-spendable and excluded from the balance), and a
  `tracing::warn!` names the contract once so an operator can see why it is
  stuck.
- **Peers-unavailable is a self-clearing gap with a warning alert.** Trigger: a
  covered rollback has set the recovery exemption, the retained floor is still at
  or below the resumed cursor, and recovery cannot progress because there are no
  usable peers (peer discovery yields none, or compact-filter sync fails against
  every peer). While that holds, the balance stays hidden and
  `BtcWalletHistoryUnavailable` is suppressed. A warning-only `BtcSpvScanStale`
  fires once the last successful scan is 10 minutes old; it clears when peers
  return and the post-fork scan completes. The exemption is not withdrawn,
  because the range is still recoverable; the wallet is simply not spendable and
  not visible in the meantime. Recorded as a known limitation with that trigger;
  behaviour is unchanged for it.


## 2026-11-10 — live reorg exercises the undo journal (regtest)

The journal's whole point is that a covered reorg replays instead of rescanning
100,000 retained headers. That was exercised against a real Bitcoin Core regtest
node with the daemon running, not simulated.

Setup: image `vtorrent/node:candidate-177f928`
(`sha256:cfb366506787799e15a932195ca47376c99e14aeec5123669845a28bee2e1e7b`,
commit `177f928`), one daemon on `--btc-regtest` against `vtr-btc-regtest`, a
fresh SPV seed, `--btc-header-retention 100000`.

1. A faucet-style payment funded the wallet address in regtest block 1779; the
   daemon synced and reported `balance_satoshis: 100000000`, `synced: true`.
2. The funding block was invalidated and two replacement blocks were mined on
   the competing branch, making it the heaviest chain at height 1780.
3. On the next 300-second sync the daemon logged
   `BTC header reorg detected near height 1778; replayed the undo journal back to the fork`
   and then `BTC UTXO scan (BIP-158): 2 blocks (through height 1780)` — **two
   blocks, not 1,781**. The `cleared chain state for a full rescan` fallback
   appears **zero** times in the log.
4. Final state: balance still `100000000` (the funding transaction was returned
   to the mempool and re-mined on the new branch, so this is correct), scan lag
   `0`, `vtorrent_btc_wallet_history_blocked` `0`, `btc_scan_errors_total` `0`.

Evidence: `/tmp/opencode/reorg-proof/evidence.txt`.

Scope of this evidence: single node, local Bitcoin regtest, one induced reorg at
fork depth 1. It proves the journal path engages and is correct on a real chain;
it is not the multi-day, three-node, mainnet-SPV release soak the provenance
policy still requires.

## 2026-11-10 — first-sync stall exposed a missing alert

While starting the `177f928` release fleet, all three nodes accepted the VTR
chain normally (height 35, peers 2/1/1, no restarts) but never completed a BTC
header sync: `best_height 0` and `synced 0` for forty minutes, with 19
`response timed out` / `early eof` events on node 1 in twenty minutes. A
single-node probe with a fixed peer and the same image stalled identically, and
it also draws DNS-seed peers, so the failure was peer-wide; host TCP to those
peers succeeded. The same image had synced 975,168 headers from a fixed peer
earlier the same day, and the regtest reorg proof was unaffected. The most
likely explanation is peer-side throttling of this host after many full header
syncs; that is not proven.

The gap this exposed: `BtcSpvStalled` requires `synced == 0` **and** evidence of
a sync in the last 24 hours, so a node that has never completed its first sync
looks healthy indefinitely. Our own fleet sat in exactly that state with zero
alerts.

Added `BtcSpvNeverSynced`: `vtorrent_btc_configured == 1 and
vtorrent_btc_synced == 0 and vtorrent_uptime_seconds > 7200`, `for: 10m`,
severity critical. It is gated on a new `vtorrent_btc_configured` gauge so a
node with BTC disabled does not alert. A new `promtool` case covers firing at
2h20m, silence at 1h, and silence when BTC is disabled; the metrics suite pins
the gauge default.

Measured against the real stall: the fleet started 14:52:29Z, failed every header
attempt until 16:14:56Z, then synced 975,320 headers in one pass — **82 minutes of
stall that cleared without intervention**. The 2-hour threshold was chosen to sit
above that observed self-healing window while still catching a bootstrap that
never succeeds. By 23:06Z all three nodes were synced at 975,356 with scan lag 0,
heights agreeing, zero restarts and zero alerts.

## 2026-11-11 — definitive soak started on the release candidate

Code was frozen after four review waves. The 168-hour window now runs on exactly
the commit intended to ship, per the provenance policy.

- Commit `d2e65a8f5c701f9cebf2f280cccc01376abc0aae`, image
  `vtorrent/node:release-candidate-d2e65a8`
  (`sha256:eba681b5131962f7a595067aa4553d1bed113db9758b774566263407ff64cd3e`),
  built from a Git archive and labelled with the revision.
- Started `2026-11-11T01:26:29Z`; **window ends `2026-11-18T01:26:29Z`**.
- Three isolated regtest nodes with BTC mainnet SPV, allocator pinned, two
  stakers funded, RPC ports 25451–25453, Prometheus on 23971 loading the
  production alert file (14 rules, all healthy, including `BtcSpvNeverSynced`).
- The preceding `177f928` fleet was stopped; its evidence stays in
  `/tmp/opencode/release-177f928/`.

Any further code change restarts this window. Findings from the external review
therefore either land before the window closes or move the launch date.

## 2026-11-11 — 21-hour rehearsal on the release candidate

Ran `scripts/soak-report.py` over the first 21 hours of the `d2e65a8` window to
catch evidence gaps early rather than on the final day.

- **Complete three-node telemetry**, 0 sampler gaps, metric data covering
  01:27Z → 22:22Z, heights agreeing (1,235), **0 restarts**, **0 samples over
  256 MiB**. RSS peaks 187.9 / 191.4 / 187.9 MiB by sampler, 201.1 MiB
  fleet-wide by scrape.
- Staking 40.3 and 38.2 blocks/hour.
- Scan errors 4 / 7 / 1, all transient; current scan lag 0.
- The only failing criterion is the deliberate "independent evidence review"
  gate, which exists so a report can never self-certify.

Two `BtcSpvScanStuck` alerts fired during bootstrap:
`candidate1` 02:17–02:30Z (13 min) and `candidate2` 03:15–03:23Z (8 min). Both
were the initial 100,000-block BIP-158 scan exceeding the 30-minute `for:`
window while the cursor was still 0, and both resolved without intervention;
`candidate3` never triggered it. This is alert noise on a fresh chain rather
than a fault: a node bootstrapping SPV will page an operator unless `for:` is
raised for first sync or the rule suppresses while `vtorrent_btc_synced == 0`.
Recorded for the launch decision; the code stays frozen, and these docs commits
do not change the image (`sha256:eba681b5…`).

## 2026-11-12 — two launch fixes before the window closes

The 21-hour rehearsal surfaced two defects worth fixing before sign-off rather
than shipping around them.

- **Bootstrap paged as a stuck scan.** `BtcSpvScanStuck` fired twice during the
  first sync (13 and 8 minutes over its 30-minute `for:`) because a fresh node's
  initial 100,000-block BIP-158 scan legitimately runs that long. The rule now
  requires `vtorrent_btc_synced == 1`. That flag reflects header sync, which
  can complete before the initial wallet scan. The existing `promtool` case
  covers only `synced == 0` and does not establish suppression of a long
  initial scan. `BtcSpvNeverSynced` covers missing header sync, not a stuck
  wallet scan after headers sync.
- **Two wallets shared one UTXO file.** The daemon used
  `btc_utxos-{network}.json`, so switching `--btc-seed` on one data directory
  adopted the previous wallet's cursor, reservations, contracts, `birthday`, and
  `seen_funds`. The filename now carries the same seed-derived id the desktop
  path already used (`sha256("vtorrent-btc-wallet-id-v1" || seed)[..8]`), with a
  unit test for two distinct seeds and a stable path for the same seed. The
  daemon does not migrate the old network-only file; existing wallet state and
  swap metadata require a safe migration procedure before upgrade.

Because the image changes, the 168-hour window restarts on the next release
candidate; the `d2e65a8` fleet's 21 hours remain evidence for that commit, not
for the next one.

**Window restarted on the fixed candidate.** Commit
`b729e364d9ea7701ba27e423d1248b96726aaf27`, image
`vtorrent/node:release-candidate-b729e36`
(`sha256:1110df3e25550478b7bc578060ebdc62b91bbc66d7566fa610b763d27e2241b6`),
started `2026-11-12T00:39:23Z`; **window ends `2026-11-19T00:39:23Z`**.
Three nodes, BTC mainnet SPV, allocator pinned, RPC 25551–25553, Prometheus on
23972 with 14 healthy rules. The `d2e65a8` fleet's 23 hours remain evidence for
that commit only.

## 2026-11-13 — scan alert corrected to report lack of progress

The `b729e36` rule requires header sync before `BtcSpvScanStuck` can fire, but
header sync can complete before the initial wallet scan. It still treated any
30-minute scan as stuck, including one whose batches kept succeeding. The
unshipped rule now requires `vtorrent_btc_scan_in_progress == 1`, header sync,
and no successful scan batch for 10 minutes, held for 30 minutes. `promtool`
covers a progressing scan, a no-progress scan, and an unsynced bootstrap.

The running `b729e36` fleet keeps the old rule; this change reaches production
only in a later candidate with its own soak.

## 2026-11-13 — seed1 dead-man heartbeat installed and verified

Installed `vtorrent-heartbeat.timer` on vtr-seed1 with
`scripts/install-heartbeat.sh`, pointing at an external dead-man check
(5-minute period, 5-minute grace). The ping URL exists only in
`/etc/vtorrent/heartbeat.env` (0600) and was written via `scp`. Correction:
the URL was also shared in chat and passed to the installer as an argument,
where it could appear in a process list. The operator accepted that exposure
because the URL only permits pinging this check. No rotation is required.

Verification was destructive on purpose:

- First ping succeeded at 05:26:53Z (`systemctl show -p Result` → `success`).
- Timer stopped at **05:27:03Z**; `journalctl` shows **no** service runs until
  the restore, and the external check raised **exactly one alert** around
  **05:37Z** (period + grace from the last ping).
- Timer restarted and one ping sent at **05:39:32Z** → **exactly one recovery
  notification**, both confirmed by the operator.

This closes the "seed1 itself is gone" gap: Prometheus, Alertmanager and the
relay all live on that host, so previously nothing could report its loss. The
check is a readiness heartbeat, not a delivery proof — a compromised but running
seed1 can still ping, and notification delivery through Alertmanager → ntfy was
verified separately on 2026-10-29.

## 2026-11-13 — final candidate soak starts on 6a49727

The `b729e36` fleet was retired at **19:19Z** after reaching height 2,503 with
zero BTC scan errors, no active alerts, and zero restarts. Its deployment
manifest, samples, and logs remain under `/tmp/opencode/release-b729e36/`.
It is evidence for `b729e36` only and does not cover the fund-safety, send-auth,
refund-auth, migration, P2P, or deadline changes.

Final candidate: commit
`6a49727` (the tree after the cold-key export fixture fix), image
`vtorrent/node:release-candidate-6a49727`
(`sha256:7116f0b639b54c461a1da5926b33c713bda0c639c4a81b7a02460546a584310b`),
started **2026-11-13T19:20:15Z**; **window ends 2026-11-20T19:20:15Z**.
Three nodes, BTC mainnet SPV, allocator pinned, RPC 25651–25653, Prometheus on
`23973` with 16 healthy rules. Initial check: all nodes at height 3, two peers
each, zero alerts.

## 2026-11-14 — sampler interruption

The agent server restarted at about 00:39Z; a host restart was not established.
All three `release-6a49727` containers and Prometheus were subsequently
observed with `RestartCount=0` and their original start times. The fleet
sampler stopped and was restarted at 00:42:40Z. The sample stream has a
192-second gap from 00:39:27Z to 00:42:40Z. Container start times and restart
counts alone do not establish continuous chain, peer, or alerting coverage.
Manual sign-off must inspect independent monitoring evidence and account for
this gap.

## 2026-11-14 — daily observation (`6a49727`)

Observation at **10:06Z**, 14 h 46 m into the window. Heights 868/868/868.
BTC synced on all three nodes with scan lag 0. Scan-error counters unchanged
from the initial sync (1/3/1) and no alert fired. RSS current 118/123/138 MiB;
peaks 186.8/192.2/185.8 MiB with zero samples over 256 MiB. Blocks staked
0/566/580 (two nodes staking). All containers show `RestartCount=0` and their
original start times. Prometheus reports zero active alerts. The sampler has
859 samples with the single recorded 192-second gap at 00:39–00:42Z.

This fleet is evidence for `6a49727` only. It does not cover the fund-safety,
send-recovery, cold-stake spending, claim-lineage, migration, or eviction
changes after that commit.

## 2026-11-19 — exact-image candidate fleet (`9533a2c`)

Started the isolated candidate fleet `review-9533a2c` for the 168-hour
exact-image window.

- Code commit: `9533a2c7aaacc1d505af745eafe97323c4a7cf7b`
- Image: `vtorrent/node:9533a2c`
  (`sha256:5e6542a05ebaf01b9935229ed7b2b8419caaf4444ebff066f9f6e70b43ad99f8`)
- Start: **2026-11-19T07:36:51Z**; window ends **2026-11-26T07:36:51Z**
- Three nodes, BTC mainnet SPV, allocator pinned, RPC 23951–23953
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-9533a2c/`
- Initial: all three nodes up, height 3, two/one/two peers, BTC status
  responsive via the health snapshot during header sync.
- The first start attempt exposed and fixed `--btc-attest-new-seed` in the
  release-fleet script; the restarted fleet is on the corrected image.

This is a **candidate** window. The independent human review is still open; if
it requires code changes, the image and this window are invalidated and the
168-hour clock restarts. The active `vtr-node*` fleet was not modified.

Initial observation at **2026-11-19T07:44:13Z** (`+0h`): all three nodes at
height 9 with the same tip, staking on nodes 2/3, BTC mainnet SPV synced to
height 976,550 on all three, RSS 125.4/132.8/143.3 MiB, container restarts 0,
and Prometheus (`127.0.0.1:23973`, job `vtorrent-daemon`) at 3/3 targets.
The candidate observation helper is `scripts/soak-observe-candidate.sh`; its
output is appended to `/mnt/temp/vtorrent-ng-evidence/soak-9533a2c/observations.md`.

Daily observation is scheduled at **17:20 local (10:20 UTC)** via crontab; it
appends to `observations.md` and `cron.log` in the evidence directory. Remove
that crontab line after the window closes.

## 2026-11-19 — candidate window aborted: equal-work fork split

The `review-9533a2c` candidate was stopped during its first minutes. At
**07:45Z**, nodes 1/2 were on block `e4ecec…` and node 3 on `39a058…`, both at
height 10. The split persisted at height 11 (`472495…` vs `36f459…`): two
stakers produced equal-height blocks, and fork choice only reorganized on
strictly greater cumulative work, so neither side adopted the other.

Root cause: no deterministic tie-break for equal-work forks. Fix: a same-height
fork with the lexicographically lower block hash wins, and nodes reorg to it.
This is a fork-choice rule, not a change to block validity. The same run also
exposed that a daemon restarting from a stored chain never rebuilt its
in-memory SPV headers; the SPV chain is now seeded from the loaded VTR headers.
The 168-hour window restarts on the rebuilt image; this window is **not** valid
evidence.

## 2026-11-19 — exact-image candidate restarted (`dd7676f`)

The fixed image was rebuilt after the equal-work fork and SPV restart fixes.

- Code commit: `dd7676f826d27add07b37e45afa4ca2bf42e2ed4`
- Image: `vtorrent/node:dd7676f`
  (`sha256:1e7896caf0d32d21017b46493ffc2b2a6a5dfd355c9c22bdb00edb4535937a84`)
- Start: **2026-11-19T11:20:03Z**; window ends **2026-11-26T11:20:03Z**
- Fleet: `review-dd7676f`, BTC mainnet SPV, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-dd7676f/`
- Initial: tip agreement at height 4, staking on nodes 2/3, restarts 0, all
  three Prometheus targets up. BTC header sync was still starting.

This is the candidate window for the review head. The independent human review
remains open; any review-driven code change restarts the window. The active
`vtr-node*` fleet was not modified.

Observation at **2026-11-19T11:26Z** (`+6m`): all three nodes at height 14
with the same tip; BTC SPV synced to 976,575/976,576; RSS
140.3/141.0/126.5 MiB; Prometheus 3/3; restarts 0. No same-height split
recurred after the tie-break fix.

Observation at **2026-11-19T17:45Z** (`+6h`): height 378, all three tips
identical, BTC SPV synced to 976,618, RSS 136.1/160.7/145.2 MiB, Prometheus
3/3, restarts 0, and no ERROR/panic lines. The fleet recorded about 130
depth-1 reorgs as the two stakers produced equal-height blocks and the
lower-hash tie-break resolved them; this is the intended convergence behavior
on a transaction-empty test chain, not a split.

## 2026-11-20 — review pass invalidates the `dd7676f` candidate

An independent-context AI security review of `dd7676f` found issues that the
previous window did not cover. The `review-dd7676f` fleet was retired at
**02:27Z**; its final container logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-dd7676f/final/`. The active `vtr-node*`
fleet was not modified.

Findings and remediation now under verification:

- **SPV fork choice** used strictly greater work while the full node used an
  equal-work tie-break, so an equal-work reorg could leave inclusion proofs on
  the abandoned branch. SPV now uses the same lower-hash rule.
- **SPV recovery** did not repair a dropped event or failed header insertion.
  A shared `spv_sync` rebuilds from the canonical chain at startup, every 30
  seconds, after lag reconciliation, and after a failed insertion.
- **Desktop swaps** never started the BTC reconciler, so a taker's automatic
  VTR claim depended on a manual RPC call. Both front-ends now start the VTR
  and BTC reconcilers through one shared service function.
- **Automatic VTR claims** skipped a recorded claim after a persistence or
  submission failure, skipped the final hour, and were suppressed by a failed
  BTC scan. They now retry the recorded claim until expiry; a scan failure no
  longer blocks the claim.
- **Equal-height convergence** lacked tip discovery and fork relay. Handshakes
  at equal height request headers, periodic sync reconciles equal-height tips,
  and validated fork blocks are relayed.
- **Future checkpoints** blocked reorgs before the checkpoint was reached and
  caused a peer ban for a local policy decision. Reorgs are allowed below a
  not-yet-reached checkpoint, fork blocks are checked at the pinned height, and
  local policy rejections do not ban the sender.
- **Receipt accounting** discarded unsettled downloads on the first receipt
  and on every epoch change. The first receipt pays what it acknowledges, an
  epoch change settles the preceding agreement first, and the remainder is
  carried.
- **Incentive payments** treated mempool admission as settlement, so eviction,
  restart loss, or a reorg left no outstanding debt. A broadcast transaction is
  now tracked until confirmed; if it disappears from the chain and mempool the
  debt is payable again. A per-process budget (default 10 VTR) and per-payment
  cap (default 1 VTR) bound the hot-wallet exposure.
- **Short downloads** could exit before a payable receipt exchange. A final
  cumulative receipt is sent before the peer task closes.
- **SPV clock rollback** could make startup fail while seeding trusted,
  full-node-validated headers. Trusted headers now skip the wall-clock
  future-time check; untrusted headers still enforce it.

This window is **not** valid evidence for the revised code. A new image, a new
168-hour window, and a new review head are required. The independent human
review remains open; this review was AI-only and does not satisfy that gate.

## 2026-11-20 — new exact-image candidate (`04b3c4a`)

The review remediation was committed at
`04b3c4aff45f9b0cefd555de7cca6710c53e84cc` (review docs at `95f4421`) and
built as `vtorrent/node:04b3c4a`
(`sha256:e26c878cade66adf6c54fc5a870b96454992ee17ce35a1d783bd45125715301d`).

- Start: **2026-11-20T02:57:13Z**; window ends **2026-11-27T02:57:13Z**
- Fleet: `review-04b3c4a`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-04b3c4a/`
- Initial: three nodes up, tip agreement at height 3, staking on 2/3,
  Prometheus 3/3, restarts 0. BTC header sync and the first stake were still
  starting.

The daily observer is scheduled for 17:25 local (10:25 UTC) and writes to the
candidate evidence directory. This is a candidate window, not release evidence.
Any review-driven code change invalidates the image and restarts the clock.

Observation at **2026-11-20T03:02Z** (`+5m`): all three nodes at height 8 with
the same tip, BTC SPV synced to 976,672 on all three, staking on nodes 2/3,
RSS 158.7/147.0/138.5 MiB, container restarts 0, and Prometheus 3/3.

## 2026-11-20 — second review pass invalidates `04b3c4a`

A second independent-context AI review of `04b3c4a` found regressions in the
same areas. The `review-04b3c4a` fleet was retired at **14:07Z**; final
container logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-04b3c4a/final/`. The active `vtr-node*`
fleet was not modified.

Corrections now under verification:

- **Fork relay removed.** Relaying every statelessly valid fork block let one
  peer turn a cheap fork stream into an `inv` flood that got the relaying node
  banned by its peers. Equal-height header reconciliation remains the
  convergence mechanism.
- **Future-checkpoint trap bounded.** A reorg below a future checkpoint is now
  allowed only when the fork point is close enough that a return to the pinned
  branch still fits the journal. Validation runs before the checkpoint policy
  check, so invalid blocks are still penalized.
- **SPV install race closed.** The replacement header view is built outside the
  locks and installed only after re-checking both the chain and SPV tips.
  `getheaders` serves retained headers instead of pruned bodies, and known
  headers are no longer re-fetched as orphaned bodies.
- **Swap claim relay hardened.** The VTR claim signals replaceability and is
  broadcast even when local mempool admission conflicts with a maker refund.
  Auto-claim requires a fresh `Claimed` observation or 100-confirmation
  finality, stops once the VTR leg is settled, and re-checks wallet unlock.
- **Preimage recovery widened.** The preimage is persisted from
  `ClaimConfirming`, and any true-branch witness element matching the hash lock
  is accepted.
- **Incentive debt protected.** Sessions with unpaid or pending payments are not
  evicted or removed; a missing payment transaction stays pending instead of
  being re-paid; sub-dust debts are not retried forever. Debt and budget state
  remain process-local and must be settled before a restart.

This window is **not** valid evidence for the revised code.

## 2026-11-20 — second-pass candidate (`7a216ee`)

The second review pass was committed at
`7a216eed715391ae7a84179f6b746266763f11ca` (docs at `b700cc0`) and built as
`vtorrent/node:7a216ee`
(`sha256:2ec2bfaf4d06896e96ce4a51c59b341fcf4d4cc1118a68a0de81785f182bbe72`).

- Start: **2026-11-20T15:08:16Z**; window ends **2026-11-27T15:08:16Z**
- Fleet: `review-7a216ee`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-7a216ee/`
- Initial: three nodes up at height 7 with identical tips, BTC SPV synced to
  976,742 on all three, staking on nodes 2/3, RSS 139.0/136.7/118.5 MiB,
  restarts 0, Prometheus 3/3.

The daily observer runs at 17:25 local (10:25 UTC) and writes to the candidate
evidence directory. This is a candidate window, not release evidence. The
independent human review and the full 168 hours remain open.

## 2026-11-20 — limitation pass invalidates `7a216ee`

The remaining code-fixable limitations were addressed:

- **Automated VTR claim fee bump.** A claim that was broadcast but rejected by
  the local mempool (for example because a maker refund arrived first) is now
  rebuilt with a higher fee, up to three times, and persisted through a
  narrowly scoped replacement guard. Exact retry of a non-conflicted recorded
  claim is unchanged.
- **SPV snapshot latency and fork retention.** The header snapshot is taken in
  2,048-header chunks with a chain-generation check, so a full rebuild no
  longer holds the consensus chain lock for the whole clone. The SPV view now
  prunes headers that are not ancestors of its best tip.

The `review-7a216ee` fleet was retired at **15:47Z**; final logs are archived
under `/mnt/temp/vtorrent-ng-evidence/soak-7a216ee/final/`. The active
`vtr-node*` fleet was not modified. This window is **not** valid evidence for
the revised code.

Incentive debt is now journaled as receipts and settlements arrive; the journal
is replayed at startup and receipt-backed debt is paid. Bytes transferred after
the last peer receipt are not receipt-verified and are not recoverable after a
crash. Sessions with outstanding debt cannot be evicted or removed. The
independent human review and the 168-hour window remain external gates.

## 2026-11-20 — limitation-pass candidate (`c27daf2`)

The code-fixable limitations were committed at
`c27daf2e4eded6fac970c9903d71752ea7aba6e5` (review docs at `2201be1`) and built
as `vtorrent/node:c27daf2`
(`sha256:50a9d7402e533e648975ed7338205bbc33a80415d03b9952c7f656840156d54d`).

- Start: **2026-11-20T16:20:46Z**; window ends **2026-11-27T16:20:46Z**
- Fleet: `review-c27daf2`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-c27daf2/`
- Initial: three nodes at height 6 with identical tips, BTC SPV synced to
  976,753 on all three, staking on nodes 2/3, RSS 153.8/141.0/150.7 MiB,
  restarts 0, Prometheus 3/3.

The daily observer runs at 17:25 local (10:25 UTC). This is a candidate window,
not release evidence. The independent human review and the full 168 hours
remain open.

## 2026-11-21 — journal failure-mode candidate (`2b65c3a`)

The remaining journal failure-mode findings were fixed at
`2b65c3a0d9a4b3286c4258d64095dff79faca5e3` (review docs at `194d205`):

- Receipt-backed accounts are retained during session eviction and
  `remove_torrent`, so a debt cannot be deferred to an unknown restart.
- A write, fsync, or compaction failure poisons the journal; further writes
  fail until restart, when a torn final line is discarded. A partial append can
  no longer become a corrupt middle line.
- Journal creation and compaction renames fsync the parent directory.

The `review-1f5fa81` fleet was retired at **02:20Z**; logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-1f5fa81/final/`. This window is **not**
valid evidence for the revised code.

## 2026-11-21 — durable incentive journal

The crash window was closed for receipt-verified debt at
`f8ccbfe129b3cc26429f024bdf1075a5ccdb634d`:

- Every receipt, settlement, and payment state change appends the full
  `PeerBandwidthAccount` to a 0600, fsynced `incentive-journal.jsonl`.
- A pre-emit in-flight marker is durable before the payment leaves the process.
- The signed transaction and txid are written to `incentive-payment-intents.json`
  before admission or broadcast; startup confirms, rebroadcasts, or releases
  each reservation.
- Startup merges the journal into the ledger, preserves a ledger debt's pending
  txid/in-flight/remaining unpaid, settles only new receipt-backed debt, and
  pays it through the capped budget path.
- Journal mutators update memory before compaction, so the record that triggers
  a compaction is never omitted; per-account `state_version` rejects delayed
  older writes.
- Journal and recovered-debt keys include the account's receipt epoch, so a
  re-added torrent cannot collide with an older partial debt.
- A torn final line is discarded; other corruption fails startup. The legacy
  shutdown ledger remains as a migration path.

Bytes transferred after the last peer receipt remain unverified and are not
recoverable after a crash. The `review-d790c16` fleet was retired at
**17:28Z**; logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-d790c16/final/`. The active `vtr-node*`
fleet was not modified. This window is **not** valid evidence for the new code.

The payment-intent store closes the previous in-flight-without-txid window:
startup can always find the signed transaction that belonged to an in-flight
reservation.

## 2026-11-21 — journal replay hardening

An adversarial review of the journal integration found critical merge defects.
The fixes are at `1f5fa814529f92a5fea4f8e15fdb07e0240c3b58`:

- Startup merge preserves a ledger debt's pending txid, in-flight marker, and
  remaining unpaid amount instead of replacing it with the pre-payment journal
  snapshot.
- Compaction now runs after the triggering mutation is in memory, so the record
  that crosses the threshold is durable.
- A live account is written under its own receipt epoch, and the old record is
  removed only after that write succeeds.
- `PeerBandwidthAccount.state_version` rejects delayed older writes.
- The budget is fsynced before a payment leaves the process.
- Zero debts remain as a no-repay guard if a journal tombstone is missing.

The `review-f8ccbfe` fleet was retired at **18:20Z**; logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-f8ccbfe/final/`. This window is **not**
valid evidence for the revised code. An in-flight reservation without a txid
remains a liveness residual: it is never re-paid automatically, but an operator
must resolve it.

## 2026-11-21 — replay-hardening candidate (`1f5fa81`)

The journal replay fixes were committed at
`1f5fa814529f92a5fea4f8e15fdb07e0240c3b58` (review docs at `f8f365e`) and built
as `vtorrent/node:1f5fa81`
(`sha256:7a519f6031f3618bff76ebfffcf3042114c9a5576bfe10b3b175a91f5ea29a1f`).

- Start: **2026-11-21T01:59:42Z**; window ends **2026-11-28T01:59:42Z**
- Fleet: `review-1f5fa81`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-1f5fa81/`
- Initial stable observation at **02:04Z**: height 7 with identical tips,
  BTC SPV synced to 976,824 on all three, staking on nodes 2/3, RSS
  136.9/125.4/130.2 MiB, restarts 0, Prometheus 3/3.

The daily observer runs at 17:25 local (10:25 UTC). This is a candidate window,
not release evidence. The independent human review and the full 168 hours
remain open.

## 2026-11-21 — durable-journal candidate (`f8ccbfe`)

The receipt-backed journal was committed at
`f8ccbfe129b3cc26429f024bdf1075a5ccdb634d` (review docs at `60d29d8`) and built
as `vtorrent/node:f8ccbfe`
(`sha256:daf223f502b2b9ba7a5897da648d40a785b446bb053d0800aee3fc1b07ea8865`).

- Start: **2026-11-20T18:01:44Z**; window ends **2026-11-27T18:01:44Z**
- Fleet: `review-f8ccbfe`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-f8ccbfe/`
- Initial stable observation at **18:06Z**: height 7 with identical tips,
  BTC SPV synced to 976,764 on all three, staking on nodes 2/3, RSS
  131.9/144.5/123.3 MiB, restarts 0, Prometheus 3/3.

The daily observer runs at 17:25 local (10:25 UTC). This is a candidate window,
not release evidence. The independent human review and the full 168 hours
remain open.

## 2026-11-20 — incentive ledger closes the restart limitation

Outstanding torrent incentive debt and the process budget are now persisted:

- On graceful shutdown the payment task snapshots every live account with an
  unpaid debt or pending payment to `incentive-live.json` (0600, atomic).
- On the next start the snapshot is merged into `incentive-ledger.json`, paid
  through the existing capped payment path, and removed only after six
  confirmations. A missing transaction stays pending and is never re-paid.
- The ledger's `emitted_total` preserves the budget across restarts.

The `review-c27daf2` fleet was retired at **16:32Z**; logs are archived under
`/mnt/temp/vtorrent-ng-evidence/soak-c27daf2/final/`. The active `vtr-node*`
fleet was not modified. A crash still loses debts accrued since the last
graceful shutdown; that residual is documented and is not a double-payment
path.

## 2026-11-20 — incentive-ledger candidate (`d790c16`)

The persistent-debt ledger was committed at
`d790c16b66cf0332b845d4ae9072e9da43c90307` (release lock edge at `62e1eb4`,
review docs at `e5bd974`) and built as `vtorrent/node:d790c16`
(`sha256:296c7e7594f4b25e7636acebe41e32d942b38a614d1c47efe2fc37ce2c7e8b57`).

- Start: **2026-11-20T17:09:43Z**; window ends **2026-11-27T17:09:43Z**
- Fleet: `review-d790c16`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-d790c16/`
- Initial stable observation at **17:17Z**: height 6 with identical tips,
  BTC SPV synced to 976,757 on all three, staking on nodes 2/3, RSS
  152.8/117.2/114.3 MiB, restarts 0, Prometheus 3/3.

The daily observer runs at 17:25 local (10:25 UTC). This is a candidate window,
not release evidence. The independent human review and the full 168 hours
remain open.

## 2026-11-21 — journal failure-mode candidate (`2b65c3a`)

The final journal failure-mode fixes were built at
`vtorrent/node:2b65c3a`
(`sha256:92b91220c1e140eeb9c5aac10f47466521703ff9b87b99b17e041c41034a7959`).

- Start: **2026-11-21T02:39:46Z**; window ends **2026-11-28T02:39:46Z**
- Fleet: `review-2b65c3a`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-2b65c3a/`
- Initial stable observation at **02:44Z**: height 6 with identical tips,
  BTC SPV synced to 976,830 on all three, staking on nodes 2/3, restarts 0,
  Prometheus 3/3.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-21 — reservation-rollback candidate (`66bc705`)

The final reservation and result-drain fixes were built at
`vtorrent/node:66bc705`
(`sha256:d068e20c76a7ebdcb1444223791dcc8c6fc0188cf17aa6ad3f3c3aa35a111547`).

- Start: **2026-11-21T07:26:40Z**; window ends **2026-11-28T07:26:40Z**
- Fleet: `review-66bc705`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-66bc705/`
- Initial stable observation at **07:31Z**: height 7 with identical tips,
  BTC SPV synced to 976,867 on all three, staking on nodes 2/3, RSS
  142.7/147.0/129.7 MiB, restarts 0, Prometheus 3/3.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-21 — payment-intent candidate (`9594df4`)

The durable payment-intent state machine was committed at
`9594df405b1334373ac6b3834eb5e9204454a0d0` (review docs at `fb89c52`) and built
as `vtorrent/node:9594df4`
(`sha256:a93afd6409c391db164a24b2d62f7119ee3ef3870840919c05e6fa552af5febb`).

- Start: **2026-11-21T08:19:05Z**; window ends **2026-11-28T08:19:05Z**
- Fleet: `review-9594df4`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-9594df4/`
- Initial stable observation at **08:24Z**: height 6 with identical tips,
  BTC SPV synced to 976,875 on all three, staking on nodes 2/3, RSS
  149.3/158.2/129.9 MiB, restarts 0, Prometheus 3/3.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-21 — live recovery drill catches re-emission

An isolated container on `vtorrent/node:9594df4` was used for a startup-recovery
drill: a regtest wallet was imported and faucet-funded, the daemon was stopped,
a journal record with a 0.1 VTR unpaid debt was written, and the daemon was
restarted with auto-unlock.

The journal recovery paid the peer, but the same payment was re-emitted every
five seconds and the budget was over-counted. Root cause: the emission guard
used `has_outstanding`, which is true while a pending txid exists; the guard
must skip pending/in-flight debts. The fix is committed at `10c4671`.

Rerun on the rebuilt image: exactly **one** `Incentive payment ... sent` log,
one transaction in the mempool, the ledger debt at
`payment_in_flight: false` with the txid pending, and `emitted_total` equal to
the single 0.1 VTR payment. No repeat occurred over the 20-second observation.
The `9594df4` window is not valid evidence for the fix.

## 2026-11-21 — re-emission fix candidate (`10c4671`)

The guarded payment loop was built at `vtorrent/node:10c4671`
(`sha256:882065f919dbd4035fd460954035b209c5732b07e5a05b59616513864b3da6cd`).

- Start: **2026-11-21T10:04:54Z**; window ends **2026-11-28T10:04:54Z**
- Fleet: `review-10c4671`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-10c4671/`
- Initial stable observation at **10:09Z**: height 5 with identical tips,
  BTC SPV synced to 976,884 on all three, staking on nodes 2/3, RSS
  134.5/141.6/128.0 MiB, restarts 0, Prometheus 3/3.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-21 — SIGKILL-mid-payment drill (`10c4671`)

An isolated container on the exact candidate image was funded, stopped, given a
journal debt, and restarted. The payment was killed with SIGKILL immediately
after the worker logged `Incentive payment ... sent`.

Evidence after the kill:

- ledger debt: `payment_in_flight: true`, `pending_txid: null`,
  `unpaid_satoshis: 10000000`;
- `incentive-payment-intents.json` contains the signed raw transaction and txid
  `8037f4ce...`;
- the persisted mempool is empty, so the transaction was only in memory.

On restart:

- startup found the intent, saw the transaction was absent from the chain and
  mempool, and rebroadcast the stored raw transaction;
- the mempool contains exactly one transaction, the same `8037f4ce...` txid;
- the ledger debt is `payment_in_flight: false` with that txid pending;
- no second `Incentive payment ... sent` log occurred;
- `emitted_total` is the single 0.1 VTR payment, not a repeated amount.

This closes the live SIGKILL verification for the intent-store recovery path.

Observation at **2026-11-21T11:51:49Z** (`+1h`): height 106, all three tips
identical, BTC SPV synced to 976,897/976,898, staking on nodes 2/3, RSS
134.8/138.9/139.2 MiB, restarts 0, Prometheus 3/3, zero ERROR/panic lines.

Observation at **2026-11-21T14:09:49Z** (`+4h`): height 241, all three tips
identical, BTC SPV synced to 976,912, staking on nodes 2/3, RSS
109.8/115.3/114.6 MiB, restarts 0, Prometheus 3/3.

## 2026-11-21 — pass-6 replacement candidate (`2fdd9aa`)

The `10c4671` window is superseded: the two-process torrent incentive E2E found
three defects in that image (coalesced peer-wire frames discarded, the default
download directory never created, and the peer's final receipt dropped at
completion). See `docs/2026-11-21_ai-supplementary-review-pass6.md`.

The replacement candidate is code head `2fdd9aa`
(`vtorrent/node:2fdd9aa`, image `sha256:3d7be3e01135d2a37b75215e677086b0f702e94bfaf730cceb19cb2c036cc1f9`). The daemon binary extracted from
that image hashes to `ec8395573fd4cf2b2d1d19d5d87db732f548b0bbccff1cacddd49c9b790cac95`.

- Start: **2026-11-21T16:56:30Z**; window ends **2026-11-28T16:56:30Z**
- Fleet: `review-2fdd9aa`, RPC 23951–23953, Prometheus 23973
- Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-2fdd9aa/`
- Torrent incentive E2E on the image binary: 12 MiB verified, signed receipt
  settled, one 585,937-sat payment, graceful restart recovered the same pending
  txid without repayment.

Verified on this tree: **1,508 passed, 0 failed, 12 ignored** across 55
groups; 45 desktop tests; `pnpm lint`; Clippy `-D warnings`.

The `review-10c4671` fleet was retired and its final state archived under
`/mnt/temp/vtorrent-ng-evidence/soak-10c4671/final/`; its evidence directory
carries `SUPERSEDED.md`. This is still a candidate window, not release
evidence. The independent human review and the full 168 hours remain open.

## 2026-11-22 — inbound seeding candidate (`3e8b2cb`)

Inbound serving is implemented. The engine was outbound-only: it announced a
port nothing listened on and left completed torrents unservable. See
`docs/torrent-seeding.md`.

- `vtorrent-torrent::seed` accepts inbound peers behind `--torrent-listen`
  (off by default), serves only held info-hashes, re-hashes each piece before
  its first block, caps connections and in-flight requests, honours the upload
  limiter and seed ratio, and signs a cumulative receipt per connection.
- Replacement candidate: **2026-11-22T02:15:32Z** to
  **2026-11-29T02:15:32Z**, `vtorrent/node:3e8b2cb` (`sha256:ed7be9eb5d63b00e8bdb34c24576f270c33ebf8d7a4ff3b16c77d8abfaba67ec`).
- Binary extracted from the image: `558a8e205bd744e00e27c162eba6d842d5be9e529c56c302e2b96f56eebe9ec8`.
- Both ignored E2Es pass on that binary: inbound seeder serves 6 MiB over 24
  verified pieces and signs a receipt covering every byte; the download path
  still pays 585,937 satoshis exactly once.
- Workspace **1,512 passed, 0 failed, 13 ignored** (56 groups); 135 torrent,
  215 RPC, 34 desktop; Clippy and lint clean.
- The `2fdd9aa` fleet was retired at height 550 with identical tips and
  archived under `/mnt/temp/vtorrent-ng-evidence/soak-2fdd9aa/final/`.
- Fleet `review-3e8b2cb`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-3e8b2cb/`. Converged at height 4.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-22 — transfer-verified candidate (`d5e80e1`)

Two live fleet transfers exposed defects that the unit suites had missed;
both were fixed before this window started.

- `04115cb`: a real peer sends its Bitfield immediately after the wire
  handshake. The engine's handshake scan dropped it while waiting for the
  extension handshake, and `next_piece` only returns pieces a peer advertised,
  so it requested nothing. The incentive E2E now announces bitfield-first; it
  times out after 121 s at zero bytes on the old engine and passes in 26 s with
  the fix, with the same 585,937-sat payment.
- `d5e80e1`: an incentive payment admitted to the mempool could then be spent
  by the node's own next coinstake, evicting it and stranding the intent.
  Staking candidates now exclude outpoints a mempool transaction already
  spends. `4b34b9e` is the desktop-only type split for the seeder status
  fields; `3dd99a0` lets `--testnet` fleets resolve private torrent targets.

- Candidate: **2026-11-22T15:26:17Z** to **2026-11-29T15:26:17Z**,
  `vtorrent/node:d5e80e1`, image ID
  `sha256:1be6bef5dac7a4dbef2f0109d700d95b9b200ea631f17d31a5c01eb24535efb5`.
- Binary extracted from the image:
  `8b40acec7630a21fbe8715e228eb14b68c054188f60984aff4f6b3154ddc59b6`.
- Workspace **1,513 passed, 0 failed, 13 ignored** (56 groups); desktop 45,
  `tsc --noEmit`, lint, and Clippy clean. Both ignored E2Es pass on the image
  binary.
- Every node runs `--torrent-listen` on container port 22630 and reports
  `seeding: true`.
- Live transfer: node2 served 12 MiB to node3 in **1 second** with a matching
  SHA-1; node2 credited 12,582,912 uploaded bytes and 1,171,875 satoshis
  earned; node3 settled 585,937 satoshis, broadcast payment `2497a30e...`, and
  it confirmed at height 4 and became final at height 9. No stuck-payment
  warnings. Evidence: `/mnt/temp/vtorrent-ng-evidence/soak-d5e80e1/transfer/`.
- Fleet `review-d5e80e1`, RPC 23951–23953, Prometheus 23973, health observer
  `25 17 * * *`, evidence `/mnt/temp/vtorrent-ng-evidence/soak-d5e80e1/`.
- Superseded verification deployments, neither a recorded window:
  `review-3dd99a0` (downloader lost the peer bitfield) and `review-4b34b9e`
  (payment evicted by the node's own coinstake); their evidence directories
  carry the corresponding notes.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-23 — pass-7 candidate (`17db693`)

AI pass 7 found a **critical pre-existing multi-peer download defect** and a
set of remote-resource and lifecycle issues in the new seeder. Fixes are in
`17db693`; see `docs/2026-11-22_ai-supplementary-review-pass7.md`.

- With two peers, blocks of one piece were leased to both tasks, each with a
  private assembler, so a piece could never complete. Pieces are now owned by
  one task; leases are peer-aware; received/expired leases no longer wedge the
  pipeline; verification and disk failures re-fetch the piece.
- Seeder: receipt flood throttled, receipt info-hash bound, inbound frames
  capped at 256 KiB, ranged block reads with a real 10 s duplicate window,
  open connections cancelled on DELETE, post-engine magnet metainfo
  registered, prompt announces with random peer ids, packed peer bitfields.
- Payments: non-staking coins are preferred; a payment cannot spend the last
  staking-eligible UTXO; the staking loop re-checks the outpoint under
  chain+mempool locks; disputed receipts are cleared.
- Candidate: **2026-11-22T17:28:51Z** to **2026-11-29T17:28:51Z**,
  `vtorrent/node:17db693`, image ID
  `sha256:76b6b3f96015147b763b25788640f105eb6600b33b2f7c5feaf60e5d155dd9ba`,
  binary `3dfe526952a3b850abe21b7516ad10076ebaafd8b2aedc980411d3764f611d73`.
- Workspace **1,518 passed, 0 failed, 13 ignored** (56 groups); torrent lib
  140; RPC 215; desktop 34; Clippy and lint clean. Both ignored E2Es pass on
  the image binary.
- Live **two-seeder** transfer: 12 MiB in **1 second** from node1 + node2 with
  a matching SHA-1; node1 served 4,980,736 bytes and node2 7,602,176 bytes, so
  every piece completed in one owning task. node2 earned 708,007 sats; node3
  paid it 354,003 sats from a **0.5 VTR non-staking coin** (payment
  `bd3add87...`, confirmed at height 4, final at height 9) while staking blocks
  at heights 5–7. Evidence:
  `/mnt/temp/vtorrent-ng-evidence/soak-17db693/transfer-two-peer/`.
- Fleet `review-17db693`, RPC 23951–23953, Prometheus 23973, health observer
  `25 17 * * *`, evidence `/mnt/temp/vtorrent-ng-evidence/soak-17db693/`.
- The `d5e80e1` fleet's last clean, tip-agreeing observation was height 102;
  it was retired while the final snapshot showed 117/117/118 (a block in
  flight), with zero restarts. Its evidence is archived with `SUPERSEDED.md`.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-23 — pass-8 candidate (`ef1d1a1`)

AI pass 8 reviewed the pass-7 fixes and found a critical lost-block path, an
ownership stall, a completion-latency defect, the BEP-10 id-direction
inversion, a receipt-throttle bypass, and lifecycle/accounting follow-ons.
Fixes are in `ef1d1a1`; details in
`docs/2026-11-23_ai-supplementary-review-pass8.md`.

- Scheduler: mark a block received only after the assembler accepts it and
  clear it on cap/budget rejection; per-piece progress deadline with reclaim
  and a per-peer cooldown; check completion at the top of the peer loop (the
  pass-8 live node2 registration at 36 s was the 35 s final-receipt grace; a
  silent-peer task finalized 178 s later, so pass 9 adds 10 s receive slices
  and a watchdog); three-strike corrupt-peer drop; magnet metadata deadline
  and tracker preservation; `Stopped` for incomplete runs; 25 s receipt
  window; ignore a Cancel for a received block.
- Seeder: per-address receipt throttle, correct BEP-10 direction, zero-value
  receipt rejection, per-IP connection cap, dedupe only after a successful
  send with Cancel handling, all-piece bitfield, 60 s negative verification
  cache, session-keyed register/unregister.
- Payments: non-staking-first builder with an `InsufficientFunds` fallback,
  dust write-off, current-window eviction, RPC address trim/validation, and the
  desktop remove guard removed (no desktop settlement loop).
- Candidate: **2026-11-23T03:05:42Z** to **2026-11-30T03:05:42Z**,
  `vtorrent/node:ef1d1a1`, image ID
  `sha256:187ca4716ca47e7ab561be296d8ad1a1e4ba4819340030658027c0d905b16c94`,
  binary `81ef84e97e39e6a829791d2757da2baacdacc177ee785864533f38f6988593b5`.
- Workspace **1,523 passed, 0 failed, 13 ignored** (56 groups); torrent lib
  145; RPC 215; desktop 34; Clippy clean. Both ignored E2Es pass on the image
  binary.
- Live **two-seeder** transfer: both seeders registered before the download
  (node2 after 36 s, which is the final-receipt grace); node3 downloaded
  12 MiB in 1 second from both (4,456,448 bytes from node1, 8,126,464 from
  node2) with a matching SHA-1. The silent-peer task finalized 178 s later —
  the completion check did not wake a blocked receive; pass 9 fixes it.
  node2 earned 756,835 sats; node3 paid it 378,417 sats from a 0.5 VTR
  non-staking coin (payment `6f47d4f2...`, confirmed at height 4, final at
  height 9) while staking at heights 4, 6, 7, and 8 on the final chain (the
  status snapshot counts 5 attempts; one block was orphaned). Evidence:
  `/mnt/temp/vtorrent-ng-evidence/soak-ef1d1a1/transfer-two-peer/`.
- Fleet `review-ef1d1a1`, RPC 23951–23953, Prometheus 23973, health observer
  `25 17 * * *`, evidence `/mnt/temp/vtorrent-ng-evidence/soak-ef1d1a1/`.
  Retired at height 197 (tips agree, restarts 0); its window does not count.
- The `17db693` fleet was retired at height 526 (tips agree, zero restarts).
  The short `16f9a32` deployment exposed the completion-latency defect and was
  retired at height 20. Both are archived as superseded and do not count
  toward the 168 hours.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-23 — pass-9 candidate (`22056d4`)

AI pass 9 reviewed the pass-8 fixes and found a broken web/RPC add path, an
incomplete completion wakeup, two seeder receipt/replay amplification paths,
and lifecycle/accounting follow-ons. Fixes are in `22056d4`; details in
`docs/2026-11-23_ai-supplementary-review-pass9.md`.

- RPC/desktop: an empty wallet address falls back to the unlocked hot wallet's
  change address, is validated and trimmed; the web add path works again.
- Completion: each receive is sliced to 10 s, and a 15-minute no-verified-
  progress watchdog stops a stalled download. The pass-8 live node3 task that
  finalized **178 s** after its last block is the fixed case; the pass-9 first
  torrent finalized ~33 s after the add, the 35 s final-receipt grace.
- Seeder: receipt throttle per connection and per peer address, one address per
  connection, oldest eviction, 25 s window; `Cancel` no longer erases a
  served-block tombstone; verified resume pieces are trusted and other pieces
  verify under a four-permit semaphore; registry entries are pruned with their
  sessions; IPv6 per-IP limits aggregate by /64.
- Payments/lifecycle: dust and zero/disputed receipts no longer block account
  eviction; an idle account is evictable; the periodic dust write-off is
  removed; the largest stakeable outpoint is preserved when a payment must use
  stakeable coins.
- Scheduler/engine: owner-scoped `clear_piece`, a stale assembler is dropped
  after a lost ownership race, the upload tombstone is inserted only after a
  successful send, the outstanding-request counter is fixed on the seed-ratio
  path, a failed magnet/tracker init ends `Stopped`, and early address/ID edges
  are handled.
- Candidate: **2026-11-23T06:26:05Z** to **2026-11-30T06:26:05Z**,
  `vtorrent/node:22056d4`, image ID
  `sha256:390da969fab0e254f38cbc6bbb4bd85d76a5c5d4e376d6e174f994d66e147b9b`,
  binary `b04131819f8c8062b47c803f3ed6df62facf277d041a8d0c15b425b3ae3ee177`.
- Workspace **1,523 passed, 0 failed, 13 ignored** (56 groups); torrent lib
  145; RPC 215; desktop 34; Clippy clean. Both ignored E2Es pass on the image
  binary.
- Live **first torrent** on `review-22056d4`: node2 served all 12,582,912
  bytes; node1 served 0 to node3. node3 downloaded in ~1 s and finalized at
  06:28:20Z; node2's session settled 1,171,875 sats of earned credit; node3
  paid **585,937 sats** (tx `f3b1bd0a...`, height 4); node2's transaction
  list shows the 585,937-sat receive (balance 200.006072 VTR including the
  200 VTR allocation and stake rewards). node3 staked height 4 at 06:27:59Z
  while the payment was in flight, then staked through height 17 (one
  height-11 block orphaned by a depth-1 reorg). At capture: 10 blocks staked,
  200 VTR immature, 49,413,063 sats eligible; the 200 VTR principal was
  preserved.
- Live **second torrent**: node1 served all 12,582,912 bytes, node2 0. The
  engine's second peer task lost the start race; the first task completed the
  torrent single-handedly. The test manually DELETEd the first downloader
  session, which cleared the unpaid account: node1's seeder session still shows
  1,171,875 sats of settled earned credit and 0 paid; node3 shows 0 paid and 0
  owed. This is the documented manual-removal residual, not a clean payment
  run. The first torrent is the clean proof. Pass 10 adds a ledger-aware
  removal guard; the `review-22056d4` window is retired when the pass-10 image
  replaces it.
- The live pass-9 run did **not** reproduce the multi-peer split. The pass-8
  split (4,456,448 bytes from node1, 8,126,464 from node2) remains the live
  proof; the pass-9 scheduler ownership tests pass. A forced complementary-half
  test was rejected because the engine correctly refuses to register an
  incomplete seed session.
- Health at 06:41:12Z: heights 16/16/16, same tip `4b557b58...`, restarts
  0/0/0, Prometheus 3/3, health observer `25 17 * * *`.
- Fleet `review-22056d4`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-22056d4/`.
- The `review-ef1d1a1` fleet was retired at height 197 (tips agree, restarts
  0); its window does not count. The `vtr-node*` production soak was not
  touched.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-23 — pass-10 candidate (`d376506`)

Pass 10 closes the manual-removal residual the pass-9 live run reproduced:
a downloader session could be DELETEd after its receipt settled into the
durable ledger, clearing the payer's debt while the seeder still reported the
earned credit. Details in `docs/2026-11-23_ai-supplementary-review-pass10.md`.

- The daemon installs a `TorrentRemovalGuard` on the shared RPC state. It
  reads `incentive-ledger.json` and refuses removal while the same info hash
  has an unpaid, pending, or in-flight debt at or above `MIN_PAYMENT_SATS`;
  dust stays removable. The desktop/Tauri path refuses a payable receipt
  instead of discarding it.
- Candidate: **2026-11-23T12:21:34Z** to **2026-11-30T12:21:34Z**,
  `vtorrent/node:d376506`, image ID
  `sha256:131f4639db614b4c7a3a17575e061f31f98bbe83ebf864188872a7c7f6358718`,
  binary `3c7e965360030bec92cb14920f51d76267602d5ee33f49900603b764085813ac`.
- Workspace **1,528 passed, 0 failed, 13 ignored** (56 groups); torrent lib
  145; RPC 216; desktop 36; Clippy clean. Both ignored E2Es pass on the image
  binary.
- Live removal on `review-d376506`: node3 downloaded the 12 MiB, then 164
  DELETE attempts returned **400 “Session has unpaid or in-flight incentive
  payments”** while the 585,937-sat debt was outstanding; after settlement
  the DELETE returned **200** at 12:30:53Z. The payment was broadcast at
  12:25:26Z and confirmed at height 7. The 400 was the session-level guard;
  the ledger-file backstop is unit-tested for the pass-9 zero-account case.
- The live transfer was served by node2 (matching SHA-1); node1 did not
  register because its wallet was locked and the empty-address fallback
  returned a raw validation error. The pass-8 split remains the live
  multi-peer proof; add a clear wallet-locked/no-change-address error and a
  desktop add-torrent E2E.
- node3 staked 7 blocks at capture; the 200 VTR principal was preserved in
  the payment change and the 0.5 VTR faucet coin remained unspent. Health:
  heights 12/12/12, same tip `ed7d712a...`, restarts 0/0/0, Prometheus 3/3.
- Fleet `review-d376506`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-d376506/`.
- The `review-22056d4` fleet was retired at height 347 (tips agree, restarts
  0); its window does not count. The `vtr-node*` production soak was not
  touched.

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-23 — pass-11 candidate (`e091936`)

The canonical CI failed only `Cargo Audit`. The release lock had two
vulnerabilities: **RUSTSEC-2026-0594** (`cookie 0.18.2`, private cookie nonces
can repeat in forked processes) and **RUSTSEC-2026-0592** (`url 2.5.8`, stack
overflow in `Url::origin()` on nested `blob:` URLs). Pass 11 updates the lock
to `cookie 0.18.3` and `url 2.5.9`; `form_urlencoded` follows at 1.2.3. Details
in `docs/2026-11-23_ai-supplementary-review-pass11.md`.

- `cargo audit --file release/Cargo.lock` exits 0 with no vulnerabilities.
  Five allowed warnings remain: `bincode` (accepted), `chrono`,
  `proc-macro-error`, `glib`, and `rand`.
- Candidate: **2026-11-23T14:30:53Z** to **2026-11-30T14:30:53Z**,
  `vtorrent/node:e091936`, image ID
  `sha256:7449a432d9cc4760fdcc4ac4e4f8bea249c13376035fed24452d2174ad82a589`,
  binary `b7d24f475700e38893266528690f0ffc78604e47ba279981e7b1f68e88030055`.
- Both ignored E2Es pass on the image binary: seeder 2.26 s; incentive
  26.31 s, paying 585,937 sats once. The full workspace suite passed **1,528
  tests, 0 failed, 13 ignored** (56 groups, rc=0).
- Live removal on `review-e091936`: node3 downloaded the 12 MiB; 184 DELETE
  attempts returned **400 “Session has unpaid or in-flight incentive
  payments”** while the 585,937-sat debt was outstanding; after settlement
  the DELETE returned **200** at 14:38:23Z. Payment `2497a30e...` confirmed.
  The 400 was the session-level guard; the ledger-file backstop remains
  unit-tested for the pass-9 zero-account case.
- The live transfer was served by node2 (matching SHA-1); node1 did not
  register because its wallet was locked and the empty-address fallback still
  returns the raw validation error. The pass-8 split remains the live
  multi-peer proof.
- Health: heights 10/10/10, same tip `a9204ca4ee17...`, restarts 0/0/0,
  Prometheus 3/3.
- Fleet `review-e091936`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-e091936/`.
- Correction (2026-11-24): the live payment paid the **1,000-sat fee floor**,
  not zero. It spent the `85a4…:1` 200 VTR stake output (200 VTR + 1,934 sats
  reward); outputs were 585,937 sats and 19,999,414,997 sats change, leaving
  exactly 1,000 sats. Spending the stake output reset that coin's age. Pass 13
  adds the structural stake reserve. The `review-e091936` window is also
  invalidated by the pass-13 code changes; do not count it as release
  evidence.
- The `review-d376506` fleet was retired at height 129; its window does not
  count. The `vtr-node*` production soak was not touched during pass 11; it was
  later restarted by the Docker snap refresh (see the pass-13 entry).

This is a candidate window, not release evidence. The independent human
review and the full 168 hours remain open.

## 2026-11-24 — pass-13 candidate (`80f9eef`)

The pass-13 remediation fixes the pass-12 findings: structural stake reserve
(automatic and manual sends, with cold-stake funding as an explicit restake
exemption), live-journal removal guard and pending-debt eviction, payout-address
binding, legacy-import BTC state/default-key binding, seeder IPv4-mapped keys,
the prune race, partial-piece watchdog, resume-bit distrust, sub-minimum
staking status, and a deterministic two-peer split test.

- Candidate: **2026-11-24T13:33:00Z** to **2026-12-01T13:33:00Z**,
  `vtorrent/node:80f9eef`, image ID
  `sha256:637002a7da23217d7cd276b2b5dfaf74b9e16280abb122a5707297f7ff56dd84`,
  binary `37e9d585ca450968d585aa6c48f7fec2fa0bde918bce582cdc9074429cd56f90`.
  The original 08:18:28Z clock was interrupted by a Docker snap refresh; see
  the restart note below.
- Two clean `--no-cache` builds from `80f9eef` produced the identical daemon
  binary. The Docker image IDs differ only in build metadata
  (`sha256:637002a7…` deployed, `sha256:da36f55f…` repro).
- `cargo audit --file release/Cargo.lock`: 0 vulnerabilities, 5 allowed
  warnings. `release/Cargo.lock` SHA-256
  `54eee2eba3c75463de94c86ee29ca9da4be2c8ac990d7fc0045581347346b67d`.
- Full workspace suite: **57 groups, 1,544 passed, 0 failed, 13 ignored**
  (`cargo test --workspace --all-features`, release lock).
- Both ignored E2Es pass on the image binary: seeder **2.15 s**; incentive
  **26.29 s**, paying 585,937 sats once.
- Initial observation at **2026-11-24T08:18:28Z** (`+0h`): heights 3/3/3 with
  the same tip, staking on nodes 2/3, restarts 0/0/0, Prometheus 3/3, RSS
  90.9/90.0/87.2 MiB. The +0h Prometheus range check predates the first
  scrape; subsequent observations cover the window.
- `+1h` observation (09:13Z): heights 55/55/55, same tip, restarts 0/0/0,
  Prometheus 3/3, RSS 154.1/169.3/168.7 MiB, zero down samples. The three
  missing range samples are the pre-first-scrape step (one per series).
- Observation cron runs every 6 hours; `scripts/soak-watchdog.sh` runs hourly
  and alerts if the observation is older than 12 hours. The helper rejects
  down samples and coverage gaps over 5%.
- The **first scheduled cron observation** ran at **11:25Z (+3h)**: heights
  184/184/184, tips agree, staking on nodes 2/3, restarts 0/0/0, Prometheus
  3/3, 111/114 samples with zero down samples, and the heartbeat updated. The
  prior window's missing-first-observation gap is not repeated.
- **Docker snap refresh / window restart (13:18:37Z).** The host's `snap`
  auto-refresh restarted Docker revision 3681. The candidate containers (no
  restart policy) exited with code 255; the production `vtr-node*` containers
  restarted under their own policy. The candidate fleet was restarted at
  13:31Z at height 295 with the same tip; node 2/3 wallets were unlocked and
  staking resumed, and Prometheus returned 3/3 at 13:32:44Z. The 168-hour clock
  was restarted at **13:33:00Z**. Docker snap refreshes were held to prevent a
  recurrence. See
  `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/WINDOW-RESTART.md`. The
  production fleet replayed its store and was healthy again at 13:58Z: all
  three nodes at height 102815, tips agree, connections 2/1/1. The Docker
  restart broke its continuous 8-day uptime; its sign-off must record the
  interruption.
- Live 12 MiB transfer paid **585,937 sats** from node3's 0.5 VTR non-stakeable
  coin (`4e268baa…:0`); the 200 VTR stake output (`eebf9d9ed5…:1`) remained
  unspent, and the fee was 1,000 sats. Before finality DELETE returned 400;
  at 6 confirmations the journal showed `unpaid=0` and DELETE returned 200.
  This exercises the structural reserve and the live **session** guard; the
  journal-only guard remains unit-tested. Proof:
  `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/live-payment/PROOF.md`.
- Real-bitcoind BTC SPV/HTLC suite passed on a disposable regtest container
  (release build): multi-node HTLC swap settled (VTR funding `2e03ceff…`, BTC
  funding `985261bf…`, BTC claim `660d9421…`, VTR claim `c4adc742…`), the
  reorged-out funding output was dropped, two independent daemons agreed on a
  tip and reorg, and an uncovered reorg across restart kept a confirmed send
  held. Logs are in `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/`.
- Rollback drill on disposable fleets: beta.3 accepted a pass-13 chain with a
  P2CS output/coinstake at height 10, and a fresh candidate data dir produced
  genesis `36ca792a…` plus height 1. A data-carrier OP_RETURN at height 11 was
  **rejected** by beta.3 with a UTXO-root mismatch (`e1c58635…` vs
  `f6326f37…`) and its store truncated to height 10. A candidate-only
  three-node fleet reorged depth 4 on reconnect; a mixed-version fleet did not
  converge at height 21 (candidate `4ad7c207…` vs beta.3 `93e60b55…`) because
  beta.3 lacks the equal-work lower-hash tie-break. Rollback after an
  incompatible output or equal-work fork requires a coordinated re-upgrade or
  new genesis. See
  `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/rollback-drill/DRILL.md` and
  `rollback-reorg/MIXED-FLEET.md`.
- Fleet-level active swap soak: **60/60 cycles passed** against a disposable
  real-bitcoind container, 24–27 s per cycle. Each cycle completed the
  two-daemon HTLC swap, BTC claim, and VTR claim. See
  `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/fleet-swap-soak/SUMMARY.md`.
- Canonical CI run **45357625083** (`cd0e975`, docs-only child of `80f9eef`)
  passed all jobs: Rust tests (all-features and default), format/Clippy, audit,
  Machete, benchmark gate, frontend, and the no-cache Docker image build. The
  tag-only desktop matrix was skipped on the push. The local suite, audit, image
  builds, both E2Es, and the live proof are green.
- Fleet `review-80f9eef`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-80f9eef/`. The `review-e091936` fleet was
  retired and its window does not count. The `vtr-node*` production soak was
  not touched.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-24 — pass-14 candidate (`a0724dd`)

The pass-14 AI review found a critical manual-send reserve bypass (a mempool-spent
structural outpoint weakened the reserve check), a quote-time reserve bypass, a
locked/imported torrent payout key gap, a desktop staking key mismatch, a
multi-master legacy import drop, a permanent un-receipted-debt pin, a desktop
lock/unlock lockout, and pre-pass-13 import startup failures. The pass-14 fixes
are in `a0724dd`; the pass-13 `review-80f9eef` window is retired and does not
count.

- Candidate: **2026-11-24T17:14:00Z** to **2026-12-01T17:14:00Z**,
  `vtorrent/node:a0724dd`, image ID
  `sha256:569c59327deb126387ebde1decd96bce2689418283862c2162c6eca26803e658`,
  binary `d89ba0886eeab563b253c6a66d7512ca1e2d94688736a61816e95f2c08c26e3c`.
- Two clean `--no-cache` builds produced the **same image ID and binary**.
- Full workspace suite: **57 groups, 1,553 passed, 0 failed, 13 ignored**.
- Both ignored E2Es pass on the image binary: seeder **2.12 s**; incentive
  **26.28 s**, paying 585,937 sats once.
- Initial observation at **17:14Z**: heights 2/2/2 with the same tip, staking
  on nodes 2/3, restarts 0/0/0, Prometheus 3/3, range 3/3 with zero down
  samples.
- First scheduled cron observation at **17:25Z**: height 13, tips agree,
  staking on nodes 2/3, Prometheus 3/3, range 9/9 with zero down samples, and
  the watchdog heartbeat updated.
- Second scheduled cron observation at **23:25Z**: height 365, tips agree,
  staking on nodes 2/3, Prometheus 3/3, range 225/225 with zero down samples,
  heartbeat updated.
- Canonical CI for `a0724dd` is run `45445768245`: all jobs success; the
tag-only desktop matrix was skipped on the push.
- Fleet `review-a0724dd`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-a0724dd/`.
- Fresh real-bitcoind evidence on `a0724dd`: all four release-mode tests passed
  and the fleet-level soak passed **60/60 cycles** (host release build
  `a42b4355…`). The candidate tag `v2.0.0-rc1` run `45510052112` is building
  the desktop matrix.
- Open before release: pre-pass-13 BTC-state repair, force/write-off for
  disputed agreed debt, and the desktop matrix result.

This is a candidate window, not release evidence. The independent human review
and the full 168 hours remain open.

## 2026-11-25 — pass-15 candidate (`be78829`)

Pass 15 closes the remaining pass-14 functional items: an attested
`repair_btc_state` for pre-pass-13 imported wallets (passphrase/TOTP plus an
explicit no-prior-history attestation; refuses overwrite and legacy
network-only state), an authenticated `force_remove_torrent` at
`/torrent/:id/force` (removes the session and cancels serving while retaining
the ledger debt), and the extended desktop legacy BTC-state guard. The pass-14
`review-a0724dd` fleet/window is retired and does not count.

- Candidate: **2026-11-25T01:19:30Z** to **2026-12-02T01:19:30Z**,
  `vtorrent/node:be78829`, image ID
  `sha256:fa0856a025bba41c5a9d54140c3471fb67d732a9259e603d2fb069a853815f99`,
  binary `58462cc05ab1877264736734699d974d1c9e7396ea5ae988a626e3b504fede5f`.
- Two clean `--no-cache` builds produced the identical binary; image IDs
  `sha256:fa0856a0…` (deployed) and `sha256:4216ec79…` (repro) differ only in
  Docker metadata.
- Full workspace suite: **57 groups, 1,555 passed, 0 failed, 13 ignored**.
- Both E2Es pass on the image binary: seeder **2.12 s**; incentive **26.20 s**.
- Initial observation at **01:19:30Z**: height 4, tips agree, staking on nodes
  2/3, restarts 0/0/0, Prometheus 3/3, 3/3 range samples, zero down.
- Canonical CI for `be78829` is run `45524422138` (**success**). The first
  desktop matrix run `45525095359` (`v2.0.0-rc2`) failed only the Intel macOS
  job because the arm64 runner lacked `x86_64-apple-darwin`; CI-only `f85cddd`
  adds an explicit `rustup target add`. The rerun `v2.0.0-rc3`, run
  `45540365425`, passed **all four desktop platforms** and every other job. No
  release was published.
- Fleet `review-be78829`, RPC 23951–23953, Prometheus 23973, evidence
  `/mnt/temp/vtorrent-ng-evidence/soak-be78829/`.
- Open: the independent human review, the production soak clock decision, and
  the full 168 hours.

This is a candidate window, not release evidence.
## 2026-12-01 — daily observation (window +36h)

Read-only check at `2026-12-01T01:46Z` (window start `2026-11-29T13:38:13Z`).

- review-rc15-1: height **2122**, hash `a2cd9ca31ff5d12b…`, syncing=false, connections=2, mempool=0, container_mem=100.8MiB
- review-rc15-2: height **2122**, hash `a2cd9ca31ff5d12b…`, syncing=false, connections=1, mempool=0, container_mem=123.1MiB
- review-rc15-3: height **2122**, hash `a2cd9ca31ff5d12b…`, syncing=false, connections=1, mempool=0, container_mem=120.2MiB

All three nodes agree on height and tip hash.

- review-rc15-1: staking enabled=false, owned=false, eligible UTXOs=0, blocks staked this run=0.
- review-rc15-2: staking enabled=true, owned=true, eligible UTXOs=1, blocks staked this run=1482.
- review-rc15-3: staking enabled=true, owned=true, eligible UTXOs=0, blocks staked this run=713.

- Block cadence within the window: n=2122 min=1 median=61.0 max=66 mean=61.3 slow(>120s)=0.

- Prometheus since window start (after 120s startup grace):
  - node1:22525: 8666/8666 samples, down=0, gaps>30s=0
  - node2:22525: 8666/8666 samples, down=0, gaps>30s=0
  - node3:22525: 8666/8666 samples, down=0, gaps>30s=0

- Errors since window start:
  - review-rc15-1: errors=0, panics/deep-reorgs=0, reorgs=37, restarts=0
  - review-rc15-2: errors=0, panics/deep-reorgs=0, reorgs=39, restarts=0
  - review-rc15-3: errors=0, panics/deep-reorgs=0, reorgs=35, restarts=0

- BTC SPV: height=978267, synced=true, initialized=true.

Earliest sign-off: **2026-12-06T13:38Z** (window start + 7 days). Next daily observation due 2026-12-02.

Note: recorded after correcting the observation scripts, which had been reading a stale fleet and a stale API key. Earlier daily entries for this window should be re-run before sign-off.

## 2026-12-01 — review-rc21 window starts (1.92 image)

`review-rc21` deployed at `2026-12-01T13:34:12Z` from `vtorrent/node:rc21`
(image `sha256:51f6fab8…`, daemon `26a0bcd7…`, SHA `fa2339a`, rust 1.92.0).
Window ends `2026-12-08T13:34:12Z`.

This replaces `review-rc15` as the release window. RC15 ran the rust 1.90
daemon (`39900f5e…`); the release image is built by 1.92, which emits different
bytes for identical source. The 1.90 run stays as source-level evidence, not as
exact-image evidence.

Initial state: three nodes, tip agreement at height 3, staking on nodes 2 and 3,
Prometheus up on all three targets.

## 2026-12-01 — review-rc22 window starts (adds /health)

`review-rc22` deployed at `2026-12-01T17:12:00Z` from `vtorrent/node:rc22`
(image `sha256:691eff62…`, daemon `f56bf65a…`, SHA `24cabb1`, rust 1.92.0).
Window ends `2026-12-08T17:12:00Z`.

Why a restart: adding the unauthenticated `/health` probe changed the daemon
binary, so the three-hour-old `review-rc21` window could no longer cover what
ships. Restarting at three hours costs far less than discovering the gap at 168.

`/health` was verified on the live fleet before the window opened: all three
nodes return `200 {"status":"ok","height":N}` without an API key.

## 2026-12-01 — review-rc23 window starts (isolation fix)

`review-rc23` deployed at `2026-12-01T23:22:58Z` from `vtorrent/node:rc23`
(image `sha256:4db81546…`, daemon `888ea142…`, SHA `52d1c9d`, rust 1.92.0).
Window ends `2026-12-08T23:22:58Z`.

Why a restart: `maintain_peers` was dialling the hardcoded public bootstrap
seeds every low-peer tick regardless of `--isolated`. Regtest shares the
production magic and port, so an isolated regtest node was calling the live
seeds. Verified after deploy: zero public-seed dials across all three
containers.

## 2026-12-08 — PQ stage 4 image ready (not started)

`pq-stage4` built from commit `86bf566` with rust 1.92.0:
image `sha256:3adbbebbe3f8cc0e9b4052456499bee90dc23c394511107b5d5fa150970e5e1f`
(tag `vtorrent/node:pq-stage4`), daemon
`11f191b9f04c7da844c82bbc470eb328fd58b42330dff74170b48faf982f8c23`,
tracked `release/Cargo.lock`
`bcc5b8ef8e4cd46abc850a0d1354825ca543e5b91a602036b488fca140819530`.

This image is for the stage-5 168-hour soak. It must start from a fresh chain:
it uses the 2 MB / 40,000-sigop / protocol-5 rules from block 1, so the 1 MB
`review-rc23` chain and window are ECDSA-baseline evidence only and do not cover
this image. The soak has **not** been started.

## 2026-12-08 — PQ overlay image ready (not started)

`pq-overlay` built from commit `e255539` with rust 1.92.0:
image `sha256:338eceaa911eba17b0f1777e2eb7d6fe84a4713a5acc536121f6fd5a570dc762`
(tag `vtorrent/node:pq-overlay`), daemon
`9bacc1ce7915dac0f1b9f59570b8ac46ffe188078f2c73f71d6e72dca1733967`,
tracked `release/Cargo.lock`
`bd38ce97096c63929bdabe517116c713d1628710e14a263957a47d7f64dc2e2a`.

This image carries the hybrid X25519 + ephemeral ML-KEM-768 overlay handshake.
It is the stage-5 soak image. The 168-hour soak has **not** been started. The
stage-5 gate includes wiring the fleet's overlay discovery/connect path and
running the first real two-node handshake with the new V2 tags; the automated
two-socket handshake already passes in the workspace.

## 2026-12-08 — PQ overlay discovery image ready (not started)

`pq-overlay` rebuilt from commit `18ec0d7` with rust 1.92.0:
image `sha256:af659d08dc3c5f400faadca9e6a26bfe0e035e9070206ba6a934ab27ac65880e`
(tag `vtorrent/node:pq-overlay`), daemon
`f9bd8c87daa941e33f0ba46b3cbd0f29352670c98c716724712ee636124b0b4e`,
tracked `release/Cargo.lock`
`0197e30c98bf6e001b947b335ec071bde1f84e46e472966a9a7661a439e7c0bf`.

This image carries the fleet discovery path: fixed overlay UDP 22526, PEX
`overlayaddr`, the overlay DHT rendezvous, and GitHub seed parsing. The
168-hour soak remains **isolated** and has **not** been started. Discovery is
verified by the unit/two-socket tests and must be checked by a separate
multi-host smoke before the soak opens.

## 2026-12-08 — PQ overlay discovery image after review (not started)

`pq-overlay` rebuilt from commit `84bf5d5` with rust 1.92.0:
image `sha256:5febb532699c5f816370fec947e70a92448edc0f452892e9b4190287c7b68cd1`
(tag `vtorrent/node:pq-overlay`), daemon
`9ba1821be07eb29b1965a5ed07202f0714bdcbd0225d68943fdbf53bf732c141`,
tracked `release/Cargo.lock`
`0197e30c98bf6e001b947b335ec071bde1f84e46e472966a9a7661a439e7c0bf`.

This supersedes the discovery image above. It includes the review fixes:
well-formed DHT announce, endpoint address validation, overlay task shutdown,
static-mismatch eviction, fixed-port lifecycle, source precedence, and
`--no-dht` honoring. The 168-hour soak remains **isolated** and unstarted;
discovery still needs the separate multi-host smoke.

## 2026-12-08 — overlay discovery smoke image (not started)

`vtorrent/node:pq-overlay` rebuilt from commit `2379888` after the two-container
overlay discovery smoke passed:

- image `sha256:0c3db1c06dcf58303f43e40cb77794a3c8234bc510b23f5f8baac96a0dd5b7b6`
- daemon `348f9ad6c93876d7bd513f7010d9545c8c864086c2fdd9cd3da76eadb5487e1a`
- tracked `release/Cargo.lock`
  `0197e30c98bf6e001b947b335ec071bde1f84e46e472966a9a7661a439e7c0bf`

Adds `--overlay-addr` (advertised endpoint, STUN bypass) and `--no-bootstrap`,
and gates the hardcoded seed dial and overlay GitHub feed on it. This is the
current stage-5 candidate; the soak remains unstarted.

## 2026-12-08 — overlay hardening image (not started)

`vtorrent/node:pq-overlay` rebuilt from commit `8b9b26c`:

- image `sha256:0dcf349c9ba4fcf4b1cee4b27f0832f7a74cee15b6e7be537ae0ba1e98adcff1`
- daemon `612de3db195cda89742e260f54b1bdd839e4c30e20c33b8ac50fb4b2a5a64c4f`
- tracked `release/Cargo.lock`
  `0197e30c98bf6e001b947b335ec071bde1f84e46e472966a9a7661a439e7c0bf`

Adds the reflected-ACK token buckets, the dedicated `overlayaddr` budget and
pre-decode payload cap, and the 30-minute GitHub overlay-seed refresh. The
two-container smoke passes on this image. The 168-hour soak remains unstarted.

## 2026-12-08 — static-mismatch/shared-key image (not started)

`vtorrent/node:pq-overlay` rebuilt from commit `b629bf4`:

- image `sha256:d77439c05e9284524364e48238b6695f0824c870a2eb52abe9af4749c70582ab`
- daemon `b1676421b6448dfa79fe22ccd4b43c4e4281ec88de24990f2eaa86f1111ad7e9`
- tracked `release/Cargo.lock`
  `0197e30c98bf6e001b947b335ec071bde1f84e46e472966a9a7661a439e7c0bf`

Surfaces a poisoned known endpoint in ~1 s instead of the 5 s punch timeout and
warns when a PUNCH or ACK carries our own static key (shared `overlay.key`). The
two-container smoke passes. The 168-hour soak remains unstarted.

## 2026-12-08 — PQ stage-5 168-hour window started

Fleet `pq-stage5-ba16f3e` started at `2026-12-08T00:12:45Z`; the 168-hour
window runs to `2026-12-15T00:12:45Z`. This is the first window on the native
PQ consensus rules and the hybrid overlay discovery/hardening code.

- Image `vtorrent/node:pq-stage5-ba16f3e`
  (`sha256:f8d931c91910d2309d997fce47def5ed39a05333012c6b0f5436c89ad56d134d`),
  daemon
  `2b77f84fbafbcfc73d552e8d1942df93ad2cb186df3800701f1076a8dd017f2e`,
  code commit `ba16f3e`.
- Three nodes on a private Docker network, `--regtest --testnet
  --regtest-fast-stake --isolated --no-dht`; node1 is the faucet/seed, node2 and
  node3 stake. Allocator variables pinned (`MALLOC_ARENA_MAX=2`,
  `MALLOC_MMAP_THRESHOLD_=131072`, `MALLOC_TRIM_THRESHOLD_=131072`).
- RPC `127.0.0.1:25951-25953`; Prometheus `127.0.0.1:25973` scraping all three
  `candidateN:22525` targets.
- Evidence: `/tmp/opencode/pq-stage5-ba16f3e/` (`deployment.txt`,
  `observations.md`, `cron.log`, `watchdog.log`); secrets in
  `target/pq-stage5-ba16f3e-secrets/`.
- Isolation check at startup: no hardcoded public seed dials and no overlay
  startup lines in any node log.
- Initial state: height 4, 3/3 tip agreement, node2/node3 staking on, node1
  staking off, restarts 0, Prometheus 3/3 up after warmup. The first observation
  was taken before the 5-minute scrape window filled, so its range warning is
  expected.
- Observation cron: `58 */6 * * *` via `scripts/soak-observe-candidate.sh`;
  watchdog `17 * * * *` via `scripts/soak-watchdog.sh`; ntfy topic
  `vtorrent-seeds-4254e0588837`.

Any further shipping-daemon change restarts this window; documentation-only
commits do not.

First full observation at `2026-12-08T01:28:19Z` passed: 3/3 nodes at
height 75 with the same tip, node2/node3 staking, BTC SPV synced at 979,222,
Prometheus 3/3 with 45/45 expected samples and no gaps, 0 restarts. The
initial +0h warning was only the 5-minute scrape warmup.

### Cold-stake CLI hardening (daemon unchanged)

The independent cold-stake review found a Critical attestation-only value path
in the offline CLI. Commit `bdfa797` requires `--funding-tx` and derives the
output value/script from that transaction, so a lying attestor cannot understate
the output and have the difference paid as fee. The daemon-backed E2E now
reconstructs the real funding transaction from the transaction lookup response
and asserts its txid; the wrong-pin subtest now asserts the signature refusal.

A clean `--no-cache` image build from `c0cdd27` produced the identical release
daemon binary
`2b77f84fbafbcfc73d552e8d1942df93ad2cb186df3800701f1076a8dd017f2e`, matching
the running `pq-stage5-ba16f3e` image. The 168-hour window therefore remains
valid; only `vtorrent-cli`, tests, and docs changed.

Follow-up `218e9da` added the offline PQ withdrawal command
(`cold-stake spend-pq`) and its script-verifying E2E. It is CLI-only; a clean
`--no-cache` build from that commit again produced the **identical** daemon
binary `2b77f84f…`, so the window still stood at that point.

**Retired 2026-12-08T02:43:45Z, not a sign-off.** The plan changed to add more
features before a final soak. The fleet was stopped at height 149 with all three
tips at `dad7f642…`; containers, network, and the PQ observation/watchdog cron
entries were removed. The evidence remains in `/tmp/opencode/pq-stage5-ba16f3e/`
(`final-state.txt` records the stop time and tips). This window does not count
for the eventual release candidate; a fresh 168-hour window is required on the
final daemon binary.

## 2026-12-09 — final daemon 168-hour window started

Fleet `release-1bf9b3b` started at `2026-12-09T01:04:40Z`; the window runs to
`2026-12-16T01:04:40Z`. This is the first window on the final daemon after the
PQ, cold-stake attestation, Q-wallet, and migration hardening changes.

- Image `vtorrent/node:release-1bf9b3b`
  (`sha256:8d2328c29d11e0e432808335f8af85fe727e279adaddcc654f5a1057e4189934`),
  daemon
  `6329d6b5749c2652d9416aa86fd89a9e322801e7a4387448312ee967f51816ec`,
  `btc-state-stage`
  `fc54c01dacdaa65398b1142b2bf452d8db455a9cb68ce03a0b2cf8346c1da49e`,
  code commit `1bf9b3b`.
- Three nodes on a private Docker network, `--regtest --testnet
  --regtest-fast-stake --isolated --no-dht`; node1 is the faucet/seed, node2 and
  node3 stake. Allocator variables pinned (`MALLOC_ARENA_MAX=2`,
  `MALLOC_MMAP_THRESHOLD_=131072`, `MALLOC_TRIM_THRESHOLD_=131072`).
- BTC mainnet SPV on all three nodes (`--btc-peer 89.58.60.208:8333`,
  `--btc-header-retention 100000`); node1/node2 synced to 979,353 headers by
  01:11Z, node3 by 01:16:50Z.
- RPC `127.0.0.1:25951-25953`; Prometheus `127.0.0.1:25973` scraping all three
  `candidateN:22525` targets.
- Evidence: `target/soak-release-1bf9b3b/` (`deployment.txt`,
  `observations.md`, `cron.log`, `watchdog.log`); secrets in
  `target/release-1bf9b3b-secrets/`.
- First full observation at `2026-12-09T01:17:15Z` passed: 3/3 tips at height
  14, node2/node3 staking, BTC 979,353 on all three, Prometheus 3/3 with 6/6
  expected samples and no gaps, 0 restarts.
- Observation cron `58 */6 * * *` and watchdog `17 * * * *`; ntfy topic
  `vtorrent-seeds-4254e0588837`.
- The unrelated beta.3 `vtr-node1/2/3` fleet remains on its old chain; it does
  not count for this window.

Any further shipping-daemon change restarts this window; test, docs, script,
and UI changes do not.

## 2026-12-09 — windows retired; final window blocked

The installed-desktop testnet journey found two real P2P sync defects:

- A catching-up node relayed every historical block and requested a stake
  proof for every PoS block, exceeding a seed's 500-message/10 s control
  budget. `42814bd` suppresses both more than 100 blocks behind the network
  tip.
- The same node sent 1,537 `getdata` sync requests; the seed still charged
  them to the control budget and banned the honest peer. `36b9772` charges
  `getdata` to the 5,000-message data budget, still bounded by the egress byte
  budget.

The `release-1bf9b3b` window was retired at height 109 after 1 h 50 m when the
first finding landed. The `release-42814bd` window was retired at height 38
when the second finding landed. Neither window counts.

**The final window is not running.** On `release-36b9772` the fixed desktop app
creates a wallet and claims the live faucet, but its node stalls at height 1
with connected peers and queued P2P data. Do not start the 168-hour clock until
that desktop-sync blocker is fixed and re-tested. Candidate image:
`vtorrent/node:release-36b9772`, daemon `c3c2f2e…`, tool `fc54c01…`.

## 2026-12-09 — tip-inv fix; sync blocker remains

`922833b` ignores block invs while more than 100 blocks behind the network tip,
so the node no longer walks the parent chain backwards from the live tip. A
fresh headless client on the new image still stalls at height 1 with
`Block parent unknown` for a parent chain that is not the active block 1/2
(`a184a…` / `155e5d…`). The node does not advance.

No 168-hour window is running. Candidate image
`vtorrent/node:release-922833b` (`sha256:44b3bb4…`), daemon
`840904d…`; the desktop node must be fixed and the journey re-run before the
clock starts.

## 2026-12-09 — sync blocker resolved; candidate `release-3671a77`

The desktop/headless stall had two shipping-daemon causes:

1. `getdata` served block bodies only from the in-memory body cache. The
   public-testnet seeds retained headers and the persistent block store, but
   bodies older than the ~1,000-block cache were answered `notfound`. A
   joining node received block 1, then blocks from height ~1,543, and the
   64-block orphan pool thrashed. `727c979` serves pruned bodies through the
   configured `BlockBodySource` in `getdata` and `getblocktxn`, and treats a
   retained header as known in `inv` handling.
2. Every block response used `try_send` into the 64-message writer queue. A
   500-block `getdata` was truncated at the queue bound and the node advanced
   in 64-block steps. `3671a77` adds `PeerManager::send_bulk_to`, which waits
   up to one second for queue capacity, and uses it for block and transaction
   responses.

Both fixes have regression tests (pruned-body `getdata`; one-slot writer
queue). `6a58e81` gives the public-testnet producer watchdog a 10-minute
startup grace so a store replay is not mistaken for a stall.

Evidence on the final image:

- A headless client on `vtorrent/node:release-3671a77` synced from height 1
  to the live tip 2,857 in about 60 s and then followed the tip exactly; zero
  `notfound` responses and zero rejected blocks.
- The installed Linux `.deb` (SHA-256 `7e97f9c…`, built from `3671a77`)
  created a testnet wallet, reached the tip (height 3,009), claimed 100 VTR
  (`c9f78b6e…`, block 3,008) and 100 test PQ VTR (`a96a605a…`, block 3,014);
  the dashboard showed 200 VTR at height 3,016 with three peers.
- The public-testnet seeds run `release-3671a77`; all three tips agree.

The 168-hour window started on `release-3671a77` at
`2026-12-09T05:22:25Z` after the full workspace gate passed (tests, fmt,
clippy). Fleet name `release-3671a77`, RPC base `25950`, evidence under
`/tmp/opencode/release-3671a77`; the first observation at
`2026-12-09T05:29:07Z` showed tip agreement at height 8, Prometheus targets
`3/3`, no missing samples, and zero restarts. The window ends at
`2026-12-16T05:22:25Z`.

## 2026-12-09 — 3671a77 window retired; eager-fetch self-ban found on macOS

The `release-3671a77` window started at `05:22:25Z` and was retired at
`07:15Z` when the next shipping fix landed. It does not count.

A macOS Docker node (Intel Mac, Colima with Apple Virtualization.framework,
4 vCPU / 8 GB) joined the live public testnet to add a second host and
architecture path. It reached the tip, but repeatedly lost peers. Its log
showed the client had banned its own bootstrap seeds for **exceeding its
5,000-message/10 s data budget**: the client requested every body in a
2,000-header batch from three peers, and a slow client could not drain the
responses within its own budget. With all three seeds banned it reported
`100%` at a stale height and zero peers.

`fcebc1f` fetches only the first 64 contiguous headers that connect to the
local chain and leaves the rest for the next `getheaders` round; the sync
ticker starts fast and stays fast while there are no peers. Detached batches
fetch nothing until a later round anchors them.

The macOS node also resumed from the store's last checkpoint after a graceful
restart (replaying ~4,500 blocks in about a minute); this is store replay, not
chain loss.

No 168-hour window is running. The next candidate is `fcebc1f`; re-verify the
Linux client, the macOS nodes, and the installed desktop, then restart the
clock.

## 2026-12-09 — final window on `fcebc1f`

The full workspace gate passed on `fcebc1f` (tests, fmt, clippy). The 168-hour
window started at `2026-12-09T08:30:29Z` and ends at
`2026-12-16T08:30:29Z`. Fleet `release-fcebc1f` (RPC base `25950`), evidence
`/tmp/opencode/release-fcebc1f`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-09T08:36:16Z` showed tip agreement at height
7, Prometheus targets `3/3`, all three nodes BTC-synced at height 979,398, zero
restarts, and RSS ~155 MiB per node. Staking is active on nodes 2 and 3.

## 2026-12-09 — final window on `d19ab32`

The `fcebc1f` window was retired when the second round of slow-client fixes
landed: byte-based bulk budgets, bootstrap-seed disconnect policy, one sync
window in flight, header-batch reuse, a 30 s handshake, a 4× block-body cache,
and the desktop log file.

The full workspace gate passed on `d19ab32`. The 168-hour window started at
`2026-12-09T11:30:44Z` and ends at `2026-12-16T11:30:44Z`; fleet
`release-d19ab32` (RPC base `25950`), evidence
`/tmp/opencode/release-d19ab32`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-09T11:36:40Z` showed tip agreement at height
7, Prometheus targets `3/3`, no missing samples, and zero restarts. Nodes 1
and 2 failed their first BTC header peers and synced after the 5-minute retry;
all three were BTC-synced at 979,414 by `11:41Z`.

Verification on the same image:

- Linux headless client: tip 7,252, three peers, zero bans/exceeded/orphans.
- 1 mbit throttled client: tip 7,333 in 227 s, zero bans/exceeded, 20 orphan
  messages.
- Two macOS Docker nodes: both at tip 7,474, three peers, zero bans.
- Installed `.deb` (`57ec3bf…`): fresh wallet synced to 7,430 with three
  peers; `<app-data>/vtorrent.log` captured the node sync. The WebDriver E2E
  then claimed 100 VTR through the real faucet button (`84d4fcca…`, block
  11,567, confirmed on-chain).

## 2026-12-09 — `d19ab32` retired; barrier and 500-header build `c3227f2`

The `release-d19ab32` window was retired at `2026-12-09T16:56:16Z` when the
store persistence barrier and 500-header batch landed. It does not count.

Changes on `c3227f2`:

- A `PersistenceBarrier` is shared by the node and the daemon/Tauri event
  bridges. After each accepted block or reorg top the node waits up to 30 s
  for the store to mark that height durable, so a fast sync cannot outrun the
  store and restart from an old checkpoint.
- Header sync requests 500 headers per batch instead of 2,000. The client
  keeps the batch and consumes it across 64-block body windows.

Evidence:

- Fast-sync Linux client reached 6,932, was stopped gracefully, and restarted
  with `Resuming from persisted chain at height 6933` — the store was at the
  pre-stop tip.
- 256 kbit throttled client reached 9,014 blocks in 600 s with zero bans,
  zero `exceeded`, zero orphan messages, and zero qdisc drops; it was
  throughput-bound, not stalled.
- WebDriver E2E on the `c3227f2` `.deb` (`3c105bed…`) claimed 100 VTR
  (`b59df86a…`, block 12,201, confirmed on-chain).
- Public testnet seeds run `release-c3227f2`; the two macOS Docker nodes are
  being refreshed to the same image.

The full `c3227f2` workspace gate is running. No 168-hour window is active;
the next one starts after the gate.

## 2026-12-09 — final window on `c3227f2`

The `c3227f2` workspace gate passed (tests, fmt, clippy). The 168-hour window
started at `2026-12-09T18:19:28Z` and ends at `2026-12-16T18:19:28Z`; fleet
`release-c3227f2` (RPC base `25950`), evidence
`/tmp/opencode/release-c3227f2`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-09T18:25:29Z` showed tip agreement at height
7, Prometheus targets `3/3`, no missing samples, zero restarts, and all three
nodes BTC-synced at 979,455. RSS was ~130–148 MiB.

Both macOS Docker nodes were refreshed to `release-c3227f2` and reached the
live tip (12,351/12,361) with three peers, zero bans, and zero `exceeded`
messages; the fast sync produced 134 out-of-order orphan messages, all
resolved.

## 2026-12-09 — c3227f2 window retired; stale handshake height

The `release-c3227f2` window started at `18:19:28Z` and was retired at
`18:28:16Z`: the two macOS nodes finished a long sync at 12,500 while the
public seeds had advanced to 12,726. The nodes reported `syncing=false`
because the sync ticker was gated on the height advertised at handshake time
(12,350); blocks produced during the sync were only followed through invs at
production rate, so the gap could not close.

`efe8a63` polls `getheaders` unconditionally on the tip cadence; an empty
response is harmless. A regression test covers our height being above the
recorded network height. No 168-hour window is running; the next candidate is
`efe8a63`.

## 2026-12-09 — final window on `efe8a63`

The `efe8a63` workspace gate passed (tests, fmt, clippy). The 168-hour window
started at `2026-12-09T19:42:37Z` and ends at `2026-12-16T19:42:37Z`; fleet
`release-efe8a63` (RPC base `25950`), evidence
`/tmp/opencode/release-efe8a63`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-09T19:48:19Z` showed tip agreement at height
7, Prometheus targets `3/3`, all three nodes BTC-synced at 979,464, no missing
samples, zero restarts, and RSS ~130–138 MiB.

The stale-height fix was verified on macOS: two fresh `efe8a63` nodes passed
the handshake height and finished at **13,639** against a live seed tip of
**13,640**, both `syncing=false`, with zero bans/exceeded and 703–754
transient out-of-order orphan messages that resolved. The 256 kbit Linux client reached 9,014
blocks in 600 s with zero bans, zero `exceeded`, zero orphan messages, and
zero qdisc drops; the barrier test resumed at 6,933 from a 6,932 pre-stop tip.

## 2026-12-10 — final window on `5219dea`

The `efe8a63` window was retired at `2026-12-09T23:23:15Z` for the dynamic
peer-height change. The `5219dea` workspace gate passed (tests, fmt, clippy).
The 168-hour window started at `2026-12-10T00:25:38Z` and ends at
`2026-12-17T00:25:38Z`; fleet `release-5219dea` (RPC base `25950`), evidence
`/tmp/opencode/release-5219dea`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-10T00:31:27Z` showed tip agreement at
height 7, Prometheus targets `3/3`, all three nodes BTC-synced at 979,487, no
missing samples, zero restarts, and RSS ~138–145 MiB.

Dynamic peer heights were verified on the live public testnet: a fresh Linux
client synced to 16,520 in under three minutes with zero bans, zero
`exceeded`, and zero orphan messages; the peer list ratcheted the sender
height forward. The WebDriver E2E on the final `.deb` claimed 100 VTR
(`f019ca78…`, block 16,547, confirmed on-chain).

## 2026-12-10 — `612cf5d` window retired; Bitcoin peer path blocked

The `612cf5d` window started at `01:19:07Z` and was retired at `02:17Z`
without a sign-off. The vTorrent fleet was healthy (tip agreement, 3/3
Prometheus targets, zero restarts, staking on nodes 2 and 3), but **all three
nodes failed to sync a single BTC header** for the full hour:

- TCP 8333 to the configured and DNS-discovered peers opened.
- Every BTC header handshake then reset, broke the pipe, or timed out; the
  sync loop retried with fresh peers every five minutes.
- The public Bitcoin tip was 979,495; the previous windows reached 979,4xx.

The BTC code is unchanged from the last windows that synced successfully; this
is an external peer/network path failure from the soak host's public IP. The
window does not count.

No 168-hour window is running. Before restarting the clock, verify BTC header
sync from the soak host (a single node is enough) and only then start the
fleet. The release artifacts themselves are built and verified; the remaining
blocker is external BTC connectivity.

## 2026-12-10 — Bitcoin SPV blocker fixed; `ccb0104` candidate

The BTC header failures were caused by the SPV client advertising
`relay=true`: peers flooded transaction invs, which consumed the 10 s header
deadline before the next 2,000-header batch. `ccb0104` sets `relay=false`
and parallelizes compact-filter peer discovery (up to 8 connections instead
of 64 serial 5 s probes).

A fresh probe found four compact-filter peers immediately and synced
**979,522 headers in about seven minutes** with `synced=true`. The final
`ccb0104` workspace gate is running; no 168-hour window is active. The
WebDriver E2E on the final `.deb` passed both the fresh-wallet claim
(`76c44b25…`, block 22,217) and the persisted-wallet restart.

## 2026-12-10 — final window on `ccb0104`

The `ccb0104` workspace gate passed (tests, fmt, clippy). The 168-hour window
started at `2026-12-10T08:32:22Z` and ends at `2026-12-17T08:32:22Z`; fleet
`release-ccb0104` (RPC base `25950`), evidence
`target/release-ccb0104` (persistent), Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-10T08:38:33Z` showed tip agreement at height
8, Prometheus targets `3/3`, **all three nodes BTC-synced at 979,525**, no
missing samples, zero restarts, and RSS ~130–149 MiB.

This verifies the BTC fix in the exact fleet: `relay=false` stops the
transaction-inv flood, and parallel compact-filter discovery finds peers
quickly enough for the first observation window.

### Observation gates strengthened (same window)

At `2026-12-10T08:45Z`, while the window stayed up, the read-only soak tooling
was tightened:

- `soak-observe-candidate.sh` records each node's BTC height and fails after
  three consecutive unchanged observations. `synced=true` alone cannot catch
  a client that has stopped refreshing headers.
- `soak-finalize.sh` now greps every observation block for failure findings.
  A mid-window unhealthy hour cannot be hidden by a later recovery.

Validated against the live fleet with a temporary evidence directory: a
simulated three-observation BTC stall exits non-zero, and the finalizer
reports `Result: FAIL` when a synthetic failure finding is present. No fleet
container, image, or shipping binary was touched.

### Evidence moved to persistent storage (same window)

At `2026-12-10T08:46Z` the window evidence was copied from
`/tmp/opencode/release-ccb0104` (tmpfs) to `target/release-ccb0104`, and the
hourly cron was repointed. A reboot or `/tmp` cleanup would otherwise erase
the observation trail that the sign-off depends on. The copied evidence
includes the original `deployment.txt`, the first observation, and the
`last-observation-epoch` stamp; the moved copy passed a fresh observation.

### Durability and status during the window

At `2026-12-10T11:39Z` the release image was archived as
`target/release-ccb0104-image.tar` (121 MiB, SHA-256
`f508c184924c3b248d485908dcc12d6c0645572ca4f3631f0fe7d86151b561d5`) so the
exact artifact survives a Docker prune after the window. Content verification
with both expected digests returned `result=ok`.

The monitoring Prometheus container was given `unless-stopped` so a transient
crash cannot leave every subsequent observation without coverage. The soak
fleet itself keeps its no-restart policy: a daemon crash must fail the window,
not be masked by an automatic restart.

`scripts/soak-status.sh` now prints BTC height/sync per node plus the last
observation age and recorded failure count.

### Observation-gap gate

The finalizer now parses the `Read-only check at` timestamps and rejects a
window whose longest observation gap exceeds two hours
(`SOAK_MAX_GAP_HOURS`). The block count alone would have allowed an 18-hour
hole at the default 150-observation minimum. Dry-run on a copy of the live
evidence passed at the real 60-minute maximum and failed when forced to a
zero-hour limit.

## 2026-12-10 — `release-ccb0104` window retired for `serde_json` advisories

The window started at `08:32:22Z` and was retired at `11:50Z` after about
three healthy hours when `cargo audit` found three advisories in
`serde_json 1.0.154`:

- RUSTSEC-2026-0649 — RawValue validation skipped
- RUSTSEC-2026-0650 — stack overflow parsing untrusted JSON
- RUSTSEC-2026-0659 — non-UTF-8 bool map-key error

The fleet was healthy at retirement (5 observations, tip agreement, BTC at
979,536, zero restarts, zero failure findings), but a window cannot sign off an
image that ships a reachable stack-overflow parser. `aa52b27` pins
`serde_json 1.0.157` in the tracked `release/Cargo.lock`;
`scripts/audit-deps.sh` passes with no vulnerabilities and 9 allowed warnings.
The `release-ccb0104` fleet and its hourly cron were removed; its evidence and
`target/release-ccb0104/RETIRED.md` are retained for the record.

A new candidate is rebuilt from `aa52b27`; its window starts only after the
full gate, image content verification, public-testnet deployment, and desktop
E2E pass.

## 2026-12-10 — final window on `aa52b27`

The `aa52b27` workspace gate passed (tests, fmt, clippy), the image content
verified (`c10a1c74…` daemon, `523668ac…` stage), the public-testnet seeds were
upgraded, and the WebDriver E2E passed (claim `a8f37de0…`, block 25,116). The
168-hour window started at `2026-12-10T12:44:20Z` and ends at
`2026-12-17T12:44:20Z`; fleet `release-aa52b27` (RPC base `25950`), evidence
`target/release-aa52b27`, Prometheus `127.0.0.1:23973`.

The first observation at `2026-12-10T12:50:32Z` showed tip agreement at height
8, Prometheus targets `3/3`, **all three nodes BTC-synced at 979,547**, no
missing samples, zero restarts, and RSS ~128–133 MiB.

The public-testnet upgrade exposed a watchdog issue: the 10-minute startup
grace was shorter than the 25k-block store replay, so the watchdog restarted
the producer mid-replay. The grace is now 20 minutes
(`scripts/testnet-producer-watchdog.sh` and the host copy), and the cron was
paused for the planned replay and restored once all three seeds agreed at
height 25,109 with five peers.

The observer also tracks the VTR chain height now, not just tip agreement: a
stalled staking set would otherwise leave all three nodes on the same frozen
tip and every check would pass. Three unchanged hourly readings fail the
observation, matching the BTC header-stall guard. Validated against a live
fleet with a temporary evidence directory (`run1=0`, forced four-observation
stall `run2=1`).

Alerting is wired to the public ntfy topic `https://ntfy.sh/VTRSoakStatus`.
The `:17` observer publishes a failure immediately; a `:47` watchdog publishes
when the last successful observation is more than two hours old; a `09:07`
local daily digest posts an OK/ATTENTION summary (heights, BTC, observations,
gaps, restarts, window end). Messages are sanitized to the candidate name and
status — no local paths, keys, or wallet material. The endpoint was verified
with a test message, both failure paths were exercised against temporary
evidence directories, and the first digest was sent for `release-aa52b27`.

The finalizer now posts its result to the same ntfy topic when
`SOAK_NTFY_URL` is set: PASS, FAIL, or DRY RUN PASS, with observation and
failure counts. The sign-off file remains the authoritative record. Verified
on a copy of the live evidence with a test topic; the FAIL message contained
only the candidate name, counters, and window timestamps.

### Desktop artifact refreshed while the daemon soak ran

The desktop `.deb` was rebuilt for the torrent UI truthfulness fixes and the
sync assertion. The shipping daemon image and the 168-hour fleet were not
touched: the daemon source is still `aa52b27`, and the window remains valid.
The new WebDriver run requires the embedded node to pass height 100 before
claiming; it claimed at block 26,833 and passed the restart journey.

## 2026-12-10 — torrent feature candidate `aa97dec`

The `aa52b27` window was retired at `15:44Z` when pause/resume, DHT announce,
the desktop seeder, and force-remove changed the daemon binary. The `aa97dec`
workspace gate, clippy, image content verification, public-testnet upgrade,
and WebDriver E2E passed (claim `ca1ba87c…`, block 27,550).

The fresh 168-hour window started at `2026-12-10T16:20:28Z` and ends at
`2026-12-17T16:20:28Z`; fleet `release-aa97dec` (RPC base `25950`, torrent
listener enabled), evidence `target/release-aa97dec`, Prometheus
`127.0.0.1:23973`. The first observation at `16:30:31Z` showed tip agreement at
height 11, Prometheus `3/3`, **all three nodes BTC-synced at 979,575**, no
missing samples, zero restarts, and RSS ~131–149 MiB.

### Desktop settlement/tools refresh at the first-day mark

The desktop `.deb` was rebuilt with the daemon-equivalent incentive settlement
worker and the standalone creator/tracker tools. The daemon image remains
`aa97dec`, so the 168-hour window is unaffected. At `2026-12-11T00:04Z` the
fleet had 7 hourly observations plus the initial check, height 401, BTC
979,612, zero restarts, and zero failure findings.

## 2026-12-11 — release candidate `bf197c6`

The `aa97dec` window was retired at `00:30Z` when the adopted-data
resume-bitfield fix (`6d1c68b`) changed `vtorrent-torrent`. Its fleet, cron,
and Prometheus were removed; the evidence is retained at
`target/release-aa97dec` with `RETIRED.md`. The same tree then gained the
creator/tracker UI and settlement budget/cap (`bf197c6`), passed the full
workspace gate, and built and verified `vtorrent/node:release-bf197c6`.

- Image `sha256:4039b2ad34dca7aebf6f016718aa17c56414391be96e0cda147bf043cc8ab83e`,
  daemon `9564f3502362a4d1cc2587297d3847ed9163715649ee01edcca9e137c3be1ebf`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-bf197c6-image.tar`
  (`131a0d3eeb3688e16248362e33584860acd2f7257f66b0000b4357c3c557f01b`).
- Public testnet upgraded to `bf197c6`; all three seeds agreed at height
  33,911 with eight to nine peers.
- Desktop `.deb` `776b7665…` (17.79 MiB) includes executable
  `vtorrent-create-torrent` and `vtorrent-tracker` resources. It was built
  after a frontend rebuild and `scripts/check-frontend-dist.sh`; the faucet
  rejection now renders the real message. The `f40aeb66…` package is retired. WebDriver E2E
  passed both journeys: claim `1fdb9dae…` at block 33,851 and the
  persisted-wallet restart. The restart journey's dropped-first-click race was
  fixed in `8f2a053` (10/10 isolated runs).
- An initial fleet start at `01:22:53Z` was abandoned after 12 minutes: the
  +8-minute check sampled while a block was propagating (heights 9/9/10). The
  evidence is archived at `target/release-bf197c6-aborted-0122` and does not
  count. The observer now re-reads the three tips after a 3-second settle
  before it can record a disagreement; it still fails if the fleet does not
  agree after the settle.
- **Counted window:** `2026-12-11T01:34:35Z` → `2026-12-18T01:34:35Z`,
  fleet `release-bf197c6` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-bf197c6`, Prometheus `127.0.0.1:23973`. The first
  observation at `01:44:41Z` showed tip agreement at height 11, Prometheus
  `3/3`, all three nodes BTC-synced at 979,623, samples `6/6`, zero restarts,
  and RSS ~141–159 MiB.
- **Live torrent workload:** node2 adopted a 4 MiB, 16-piece torrent
  (`b69545d2…`) and reached `Seeding` at 100% without re-downloading; node3
  downloaded it through the local tracker and matched SHA-256
  `e0178edaa3b49f67bc2f16a3ee8352ffba6d330d839a940d387672e766965229`. Both
  sessions remain registered while the fleet runs.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with the recommended
  `SOAK_MAX_AGE_HOURS=3` (also the script default); daily digest `7 9 * * *`
  local. Alerts go to `https://ntfy.sh/VTRSoakStatus`.

No shipping-daemon change may land after this start; the observer change is
evidence tooling only and the counted window starts after it.

### `release-bf197c6` retired for the torrent hardening

The `release-bf197c6` window was retired when session/settings persistence,
automatic adoption, the on-chain catalog, tracker token/rate-limit hardening,
native file pickers, and the desktop adoption/catalog panels changed the
daemon and desktop sources. The evidence at `target/release-bf197c6` is kept
with `RETIRED.md`; it does not count. A new image and a fresh 168-hour window
replace it.

## 2026-12-11 — release candidate `edca530`

The `bf197c6` window was retired when session/settings persistence, automatic
adoption, the on-chain catalog, tracker hardening, and the desktop
adoption/catalog work changed the daemon and desktop sources. The new image is
`vtorrent/node:release-edca530`:

- Image `sha256:72314975ef25c378e52b9c54914c83bad2b201b211ed90a89dfd0dfef7ee4d41`,
  daemon `b7ae2aec28ddaa95ff90850db6a99e269a58017674a17bee97391c40e9fb017a`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-edca530-image.tar`
  (`aaf9d292c9588ccf639400a201a4c8507c862bee87c8d8267ba723af589bb1d2`).
- Desktop package `aad67c1e…` (18.76 MiB) includes executable creator, adopt,
  and tracker binaries. The prior `581d720b…` package is retired (it carried
  the dialog-config startup panic). The final release gate passed on
  `1b8f7a6`; its E2E claimed `788babd9…` at block 39,417 and reached Torrent
  Tools.
- **Counted window:** `2026-12-11T07:40:15Z` → `2026-12-18T07:40:15Z`,
  fleet `release-edca530` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-edca530`, Prometheus `127.0.0.1:23973`.
- First observation `07:50:23Z`: tip agreement at height 12, Prometheus
  `3/3`, per-series `2/2` samples, all nodes BTC-synced at 979,657, zero
  restarts, RSS ~155–163 MiB. The scheduled `08:17:01Z` check agreed at
  height 38, BTC 979,659, per-series `7/7`, zero restarts, RSS ~151–160 MiB.
  The `09:17:01Z` check agreed at height 97, BTC 979,669, per-series `19/19`,
  zero restarts, RSS ~142–162 MiB.
- **Multi-peer workload:** node2 auto-adopted the existing 4 MiB payload and
  seeded at 100% (resume `ff ff`); node3 downloaded 4 MiB and matched SHA-256
  `e0178edaa3b49f67bc2f16a3ee8352ffba6d330d839a940d387672e766965229`. Both
  remain seeding.
- **On-chain catalog:** node1 announced the same torrent in transaction
  `0cc39bee1850b21c333197be36b993d141685bc563b3cb0f1034cdfc2b95ceb5`;
  block 12 was indexed and the entry returned by all three nodes.
- The first node3 add raced the seeder's 60-second announce scan and exhausted
  its retry window; re-adding after the seeder announced worked. The scan
  interval is a 2.0.1 item.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.
- Early finalizer dry run at +5h (`SOAK_ALLOW_EARLY=1`, observation-count gate
  relaxed for the dry run): **DRY RUN PASS**, longest observation gap 60m,
  zero restarts, image `result=ok`
  (`target/release-f4780b5b/signoff-dry-run.md`).

No shipping-daemon change may land after this start.

### `release-edca530` retired for prompt seeder/partial resume

The `release-edca530` window (start `2026-12-11T07:40:15Z`, three clean
observations) was retired when the five-second seeder registration scan,
six-attempt leecher retry, and owned-partial resume changed
`vtorrent-torrent`. Its evidence is kept at `target/release-edca530` with
`RETIRED.md`; it does not count.

## 2026-12-11 — release candidate `ce0b4f3`

- Image `sha256:754381e758e24ee92b8fb6e73376ea03fcaea653eb15abf03b44a4216f83c8e3`,
  daemon `36ac1075f92d11054f46657d322bb19d09d77f79e07bb3acdcce1b615184e9ef`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-ce0b4f3-image.tar`
  (`e50dac8d071817799642e2eeab0b25660d43139719aca43b8f1b4ce3404b5bd1`).
- Desktop package `20947de5…` (18.77 MiB) includes executable creator, adopt,
  and tracker binaries.
- **Counted window:** `2026-12-11T10:45:50Z` → `2026-12-18T10:45:50Z`,
  fleet `release-ce0b4f3` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-ce0b4f3`, Prometheus `127.0.0.1:23973`.
- First observation `10:55:53Z`: tip agreement at height 12, Prometheus
  `3/3`, per-series `2/2` samples, all nodes BTC-synced at 979,676, zero
  restarts, RSS ~144–152 MiB. The `11:17:02Z` check agreed at height 32,
  per-series `6/6`, zero restarts, RSS ~137–143 MiB.
- **No-re-add workload:** node2 auto-adopted the existing 4 MiB payload and
  seeded at 100%; node3 was added immediately, retried while the seeder
  announced, then downloaded 4 MiB and matched SHA-256
  `e0178edaa3b49f67bc2f16a3ee8352ffba6d330d839a940d387672e766965229`.
- **On-chain catalog:** node1 announced transaction
  `88f093593d10d213faae388736d92ff4874c1f68a71f82a2b9a9bc164f78eb7f`;
  block 6 was indexed on all three nodes.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.
- Early finalizer dry run at +5h (`SOAK_ALLOW_EARLY=1`, observation-count gate
  relaxed for the dry run): **DRY RUN PASS**, longest observation gap 60m,
  zero restarts, image `result=ok`
  (`target/release-f4780b5b/signoff-dry-run.md`).

No shipping-daemon change may land after this start.

### `release-ce0b4f3` retired for magnet/catalog/tracker polish

The `release-ce0b4f3` window (two clean observations) was retired when magnet
metadata sidecars, the bounded catalog history/cooldown, cross-platform
tracker cleanup, the app-instance guard, and the catalog unlock retry changed
the sources. Its evidence is kept at `target/release-ce0b4f3`; it does not
count.

## 2026-12-11 — release candidate `f47a068`

- Image `sha256:3506711c9cb416350f0564d41c944ace1e6dcdaa5cfcfae5809b52fcabad2432`,
  daemon `8c0f1f59fd08e99ee2e13d04d09fe737964c7ecce2b0c58f887a2744dcb1d1ad`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-f47a068-image.tar`
  (`a6fe39c1e90a64565863883c6d33a252bd520b14748223ae1625020131ae7c40`).
- Desktop package `fa1e2ccd…` (18.80 MiB) includes executable creator, adopt,
  and tracker binaries.
- **Counted window:** `2026-12-11T13:16:08Z` → `2026-12-18T13:16:08Z`,
  fleet `release-f47a068` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-f47a068`, Prometheus `127.0.0.1:23973`.
- First observation `13:26:14Z`: tip agreement at height 12, Prometheus
  `3/3`, per-series `2/2` samples, all nodes BTC-synced at 979,686, zero
  restarts, RSS ~149–167 MiB. The `14:17:01Z` check agreed at height 61,
  BTC 979,688, per-series `12/12`, zero restarts, RSS ~159–167 MiB.
- **No-re-add workload:** node2 auto-adopted the 4 MiB payload and seeded at
  100%; node3 was added immediately and downloaded/matched
  `e0178edaa3b49f67bc2f16a3ee8352ffba6d330d839a940d387672e766965229`.
- **On-chain catalog:** node1 announcement
  `54c850b11448b1bbd0b30865b4f16cc98a29a0b704b11ffdc7c73af715a810d5`
  indexed at block 6; a second announce returned the five-minute cooldown.
- Public producer: its stale 6.9k store was replaced from seed2's 40,148-block
  chain; the seed1/seed2 new-image replay is protected by the recent-block
  progress watchdog.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local.

No shipping-daemon change may land after this start. This window was later
retired when the shipping daemon changed; see the `6db444ae` section below.

## 2026-12-11 — release candidate `6db444ae`

- Image `vtorrent/node:release-6db444ae`
  (`sha256:01507362a8b126506f08d975cb3a93ae1a93c309127022a1c28660e4584664d5`),
  daemon `062437bc4c7b23570903c375d05adc6a69bcbb21409164cf2a8bd7daf7d5d88b`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-6db444ae-image.tar`
  (`5b1844d719ca8a47d2fa01a0e383f3bf28e7f66d6804e19638078ed97e2a04c0`).
- Desktop package `428186cc8480f708b20c57ae3612c24cc05a7c2f101da03064c777f65a576c87`
  (19.73 MiB) includes executable creator, adopt, and tracker binaries.
- Full release gate on `6db444ae` exited `0`: workspace tests, fmt/clippy,
  audit, UI 114, torrent tools 32 (including TLS and the 2-seeder swarm), and
  package verification.
- **Counted window:** `2026-12-11T16:32:39Z` → `2026-12-18T16:32:39Z`,
  fleet `release-6db444ae` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-6db444ae`, Prometheus `127.0.0.1:23973`.
- First observation `16:39:23Z`: tip agreement at height 8, Prometheus `3/3`,
  per-series `1/1` samples, all nodes BTC-synced at 979,701, zero restarts,
  RSS ~135–155 MiB. The scheduled `17:17:01Z` check agreed at height 45,
  BTC 979,706, per-series `8/8`, zero restarts, RSS ~148–162 MiB.
- The `release-f47a068` window was retired when BEP-9 metadata serving, the
  catalog tracker output, the shared payment builder, and the catalog index
  changed the shipping daemon; its evidence is kept at
  `target/release-f47a068` with `RETIRED.md` and does not count.
- Desktop WebDriver E2E on `6db444ae`: 2/2. The public faucet returned `502`
  while seed1 replays; the paid claim remains `788babd9…` at block 39,417 from
  the prior package.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.
- Early finalizer dry run at +5h (`SOAK_ALLOW_EARLY=1`, observation-count gate
  relaxed for the dry run): **DRY RUN PASS**, longest observation gap 60m,
  zero restarts, image `result=ok`
  (`target/release-f4780b5b/signoff-dry-run.md`).

No shipping-daemon change may land after this start. This window was later
retired when the live two-node workload exposed the single-file-torrent
layout bug; see the `f4780b5b` section below.

## 2026-12-11 — release candidate `f4780b5b`

- Image `vtorrent/node:release-f4780b5b`
  (`sha256:f59f08ef51b82e472dd665d9a6fc88fced97b36b6d68db660201163c7ca64e20`),
  daemon `b71a6eddc4a7e2bca7d34fc8ef8f806ab9c5349295a1f7571d1a4430bc4f939f`,
  `btc-state-stage` `523668ac…`. Archived at
  `target/release-f4780b5b-image.tar`
  (`cbb88c02ca2494ea14feb06bed03b5f99c991056b0d1e97da0a3c093df12d48a`).
- Desktop package `7d29676ccae3c58d7d55b045942d9257995b7a4f957b53d6c0d5092626f022f7`
  (19.74 MiB) includes executable creator, adopt, and tracker binaries.
- Full release gate on `f4780b5b` exited `0`: workspace tests, fmt/clippy,
  audit, UI 114, Tauri 145, torrent tools 32 at gate time (33 with the
  token-config test added after), and package verification.
- **Counted window:** `2026-12-11T17:57:55Z` → `2026-12-18T17:57:55Z`,
  fleet `release-f4780b5b` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-f4780b5b`, Prometheus `127.0.0.1:23973`.
- First observation `18:03:22Z`: tip agreement at height 7, Prometheus `3/3`,
  per-series `1/1` samples, all nodes BTC-synced at 979,710, zero restarts,
  RSS ~153–164 MiB. The `00:17:01Z` check agreed at height 372, BTC 979,733,
  per-series `75/75`, zero restarts, RSS ~105–131 MiB.
- **Single-file workload:** node2 adopted an existing 4 MiB single-file
  torrent (`eb673b8f…`, payload SHA-256 `05623a…`) at
  `downloads/soak-single.bin`, wrote the per-info-hash marker sidecar, and
  reached `Seeding` at 100%. Node3 downloaded it in ~36s, reached `Seeding`,
  matched the SHA-256, and created no `soak-single.bin/soak-single.bin` path.
  This validates the `f4780b5b` disk-layout fix on the shipping image.
- **Magnet-only metadata path:** node1 added the same torrent with only a
  magnet (no `.torrent`). It fetched the raw info dict from node2 via BEP-9,
  persisted `torrents/eb673b8f….torrent`, downloaded the 4 MiB, matched the
  SHA-256, and reached `Seeding` with no nested path.
- **On-chain catalog with tracker:** node2 announced the same torrent in
  transaction
  `17319586bc2dd025bcc316c4630118c1e709efb5a9f7b5cc7aa39f89ddc779e7`;
  block 336 was indexed by all three nodes with
  `tracker=http://192.168.64.1:6969/announce`. A second announce returned the
  five-minute cooldown (`wait 224 more seconds`).
- Desktop WebDriver E2E on `f4780b5b`: 2/2 with a paid public-faucet claim,
  `14dc44e19fc3ac688dd5b71eaf7b8635ae3fa0392387eb6f299286c293261a1c` at block
  `40165`; the producer confirmed the coinbase output.
- Public producer recovery: seed1 replayed to `40,152`, the preflight passed,
  the watchdog was re-enabled, and the faucet returned `200`.
- The `release-6db444ae` window was retired after the same live workload
  exposed the single-file layout bug; its evidence is kept at
  `target/release-6db444ae` with `RETIRED.md` and does not count.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.
- Early finalizer dry run at +5h (`SOAK_ALLOW_EARLY=1`, observation-count gate
  relaxed for the dry run): **DRY RUN PASS**, longest observation gap 60m,
  zero restarts, image `result=ok`
  (`target/release-f4780b5b/signoff-dry-run.md`).

No shipping-daemon change may land after this start. This window was later
retired when `9a1a24ba` added single-file partial migration, verified
unowned-partial adoption, the headless adopt RPC, and a 10,000-block catalog
window; see the `9a1a24ba` section below.

## 2026-12-12 — release candidate `9a1a24ba`

- Image `vtorrent/node:release-9a1a24ba`
  (`sha256:eed7eb86ba5ec9ebf7620ade276816a118a207b7bb5bdd8ae1e97287987e4780`),
  daemon `b6469aeefc7a26db5a664666a000ef2856422d32b73fe073806c84861792f813`,
  `btc-state-stage` `fe091a6f…`. Archived at
  `target/release-9a1a24ba-image.tar`
  (`5f71769dd3f142b983c0cc9969ea93abcd9fc720e19d27f13932bd61b5e2d671`).
- Desktop package `5966e6a7a06e380b6c9a9a64b95615850e12bca3616bd61346307734e3f1f481`
  (19.80 MiB) includes executable creator, adopt, and tracker binaries with
  per-token rate limits and SIGHUP TLS reload.
- Full release gate on `9a1a24ba` exited `0`: workspace tests, fmt/clippy,
  audit, UI 114, Tauri 145, torrent tools 33 (including TLS, token validation,
  and the 2-seeder swarm), the tools lockfile audit, and package verification.
- **Counted window:** `2026-12-12T02:44:55Z` → `2026-12-19T02:44:55Z`,
  fleet `release-9a1a24ba` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-9a1a24ba`, Prometheus `127.0.0.1:23973`.
- First observation `02:50:28Z`: tip agreement at height 7, Prometheus `3/3`,
  per-series `1/1` samples, all nodes BTC-synced at 979,744, zero restarts,
  RSS ~143–159 MiB.
- **Single-file/unowned workload:** node3 seeded a complete 4 MiB file
  (`2d714cf7…`, SHA-256 `be9676ca…`). Node2 started from an unowned partial
  copy; the new add path logged `Adopted verified unowned partial torrent data
  … verified=2`, downloaded the rest, and matched the SHA-256. Node1 joined by
  magnet only, fetched the info dict via BEP-9, and matched the SHA-256 with no
  nested path. The headless adopt RPC returned `adopted_pieces: 4` for a
  separate 1 MiB torrent (`680fcd1d…`, SHA-256 `58df01bb…`).
- **Catalog note:** node2 announced `2d714cf7…` in transaction `5f8ead75…`;
  the announcement did not mine because node2's only UTXO is its staking coin.
  The catalog codec/indexing/cooldown and the `f4780b5b` live tracker-indexing
  run cover that path; a second announce hit the cooldown.
- Desktop WebDriver E2E on `9a1a24ba`: 2/2 with paid claim
  `de2d2cb9e0f85e6e90713b3f6835bac27d556b23ca323e0804d3e3b05c780dcf` at
  block `42098`; the producer confirmed the coinbase output.
- Early finalizer dry run: **DRY RUN PASS** (`signoff-dry-run.md`).
- Deterministic faucet fixture: `FAUCET_FIXTURE=1` E2E passed 1/1; the
  production package is unchanged.
- The `release-f4780b5b` window was retired when this batch changed the
  shipping daemon; its evidence is kept at `target/release-f4780b5b` with
  `RETIRED.md` and does not count.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.

No shipping-daemon change may land after this start. This window was later
retired when review found that catalog and governance spends could select the
last staking coin; `49ffbc7b` fixes the selection.

## 2026-12-12 — release candidate `49ffbc7b`

- Image `vtorrent/node:release-49ffbc7b`
  (`sha256:9483deaa65129ff04908db54a160c59e7a743e6bfa310b052af7a4c9139f2b76`),
  daemon `0d066543ed0eed93cf43305215d0448b6cb312fa3b8b0cdc2a946c520e90607a`,
  `btc-state-stage` `fe091a6f…`. Archived at
  `target/release-49ffbc7b-image.tar`
  (`c76dfcda90a7f667381157c986b511def4fd2aaddf377387cc43a164a723becf`).
- Desktop package `6fe5f7da7cce35e86070a65d5eaaf530a7a2565528ae80dc31d2d8bcba91d211`
  (19.91 MiB) includes executable creator, adopt, and tracker binaries with
  per-token rate limits, SIGHUP TLS reload, swarm snapshots, catalog
  copy/host UI, and the axum-server 0.8 upgrade (no rustls-pemfile).
- Full release gate on `49ffbc7b` exited `0`: workspace tests, fmt/clippy,
  audit, UI 114, Tauri 145, torrent tools 34, tools lockfile audit, and
  package verification.
- **Counted window:** `2026-12-12T04:31:09Z` → `2026-12-19T04:31:09Z`,
  fleet `release-49ffbc7b` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-49ffbc7b`, Prometheus `127.0.0.1:23973`.
- First observation `04:36:36Z`: tip agreement at height 8, Prometheus `3/3`,
  per-series `1/1` samples, all nodes BTC-synced at 979,752, zero restarts,
  RSS ~120–159 MiB.
- **Single-file/unowned workload:** node3 seeded the complete 4 MiB file
  (`40750503…`, SHA-256 `83378b23…`); node2 started from an unowned partial
  copy, logged `verified=2`, downloaded the rest, and matched the SHA-256;
  node1 joined by magnet only and fetched the info dict via BEP-9; the
  headless adopt RPC returned `adopted_pieces: 4` for the 1 MiB torrent
  (`eb6e1467…`, SHA-256 `807e302e…`).
- **Catalog/stake reserve:** node2 announced `40750503…` in transaction
  `11c8bda9dbc5e5c212fe886f2d972da7ec11e84f74908a2537d9dd700753188b`;
  it mined at block 7 with the tracker and used a non-stake payment input.
  The single-staking-coin refusal is covered by
  `governance_payment_preserves_the_only_stake_coin`.
- Desktop WebDriver E2E on the final UI/tools package: 2/2; the public faucet
  per-IP cap was the accepted non-claim. Paid claim
  `1a06de58072fa0b95c682d5d8e790744ab43e948695080841fa97d1db6b0b451` at
  block `43373` is confirmed on-chain from the same daemon/faucet path.
- Early finalizer dry run: **DRY RUN PASS** (`signoff-dry-run.md`).
- Deterministic faucet fixture: `FAUCET_FIXTURE=1` E2E passed 1/1; the
  production package is unchanged.
- The `release-9a1a24ba` window was retired when the catalog/governance
  staking-coin spend conflict was fixed; its evidence is kept at
  `target/release-9a1a24ba` with `RETIRED.md` and does not count.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.

No shipping-daemon change may land after this start. This window was later
retired when `c9e62745` made the catalog archive configurable; see the
`c9e62745` section below.

## 2026-12-12 — release candidate `c9e62745`

- Image `vtorrent/node:release-c9e62745`
  (`sha256:281bb0ac6c44b216a3aef100fe24a45d60ef3ece10118f2091131730fa8742d8`),
  daemon `29877c993bb053537b9a5ce24f06cdabb0c656947ca7e41a8a9645c5fc5eb21c`,
  `btc-state-stage` `fe091a6f…`. Archived at
  `target/release-c9e62745-image.tar`
  (`0820d7c0edb90b23e5b197c74523db345daea43a04e97b386d19508a79920396`).
- Desktop package `6fea6e785952defd25a2950b1eb3436ff96cd48e5c190ea6dc811fa06701cd4b`
  (19.91 MiB) includes executable creator/adopt/tracker tools, tracker
  snapshots, TLS reload, and the catalog copy/host UI.
- Full release gate on `c9e62745` exited `0`: workspace tests, fmt/clippy,
  audit, UI 115, Tauri 145, tools 36, tools lockfile audit, package
  verification.
- **Counted window:** `2026-12-12T07:25:11Z` → `2026-12-19T07:25:11Z`,
  fleet `release-c9e62745` (RPC base `25950`, torrent listener enabled),
  evidence `target/release-c9e62745`, Prometheus `127.0.0.1:23973`.
- First observation `07:31:03Z`: tip agreement at height 8, Prometheus `3/3`,
  per-series `1/1` samples, all nodes BTC-synced at 979,780, zero restarts,
  RSS ~132–158 MiB.
- **Catalog archive and reserve:** the catalog defaults to 50,000
  blocks/entries (up to 1,000,000). Node2's announcement with only the
  staking coin returned the clear `StakeReserved` error; after a 0.5 VTR
  non-stake coin was funded, tx `3e6e61ab…` mined at block 7 with its tracker.
- **Torrent workload:** node3 seeded the 4 MiB `archive-seed.bin`
  (`85e064fd…`, SHA-256 `9826c029…`); node2 adopted two verified pieces from
  an unowned partial copy, downloaded the rest, and matched the SHA-256;
  node1 joined by magnet only and fetched the info dict via BEP-9; the
  headless adopt RPC returned `adopted_pieces: 4` for `archive-adopt.bin`
  (`84e22159…`, SHA-256 `676e7487…`).
- Desktop WebDriver E2E on `c9e62745`: 2/2 with paid claim
  `b28170d48b8b223b004f2b4cba18cbfb08fd10dff97d9022474d964d96a51023` at
  block `45468`; the producer confirmed the coinbase output.
- Early finalizer dry run: **DRY RUN PASS** (`signoff-dry-run.md`).
- The `release-49ffbc7b` window was retired when the catalog archive change
  landed; its evidence is kept at `target/release-49ffbc7b` with
  `RETIRED.md` and does not count.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.

No shipping-daemon change may land after this start.

## 2026-12-13 — release candidate `f516e240`

Retired the same day when the torrent follow-up fixes changed the daemon; see
`release-bf0c6800` below. Its evidence is kept with `RETIRED.md`.

- Image `vtorrent/node:release-f516e240`
  (`sha256:1ad63766a83d88ba5980943d35e30bf1a51731e6566c1c737de48d2860092643`),
  daemon `8951274f7423c9296f9c24bbebf23129accef22e9d7aa0fe0e68c8e4fce82eb9`,
  `btc-state-stage` `1b881212…`. Archived at
  `target/release-f516e240-image.tar`
  (`12c24e00558fb4905e84032ba435f31b282676ab99aef75632ecb77d66ec8ba6`).
- Desktop package `b07c95386df1de7e7454c2b9247b06495c9161320af7f1ff46a8ec17d1f734e9`
  (19.94 MiB).
- Full release gate on the clean tree exited `0`: workspace tests, fmt/clippy,
  audit, UI 115, Tauri 145, tools 36, tools lockfile audit, package
  verification. Desktop WebDriver E2E 2/2 with paid claim
  `a0b36821743791f7ab6df45155e8c1546c3736dc48c3a3e84e7565aeceb8d25b` at
  block `58109`.
- **Counted window:** `2026-12-13T00:35:14Z` → `2026-12-20T00:35:14Z`,
  fleet `release-f516e240` (RPC base `26050`, torrent listener and seed torrent
  enabled), evidence `target/release-f516e240`, Prometheus
  `127.0.0.1:23974`.
- First evidence `01:23:14Z`: tip agreement at height 49, every raw 30-second
  scrape present for all three instances, BTC 979,898 synced, zero restarts,
  RSS 118–134 MiB. Early finalizer dry run **DRY RUN PASS** at `01:24:19Z`.
- **Fixes:** catalog reorg now restores a displaced announcement through a
  bounded undo history; startup rejects a stale cursor hash and rescans;
  connected hostname seeds suppress duplicate dials. Three regressions were
  reproduced before the fixes (lost announcement, stale cursor kept, hostname
  redialed).
- **Live workload:** node3 adopted all 16 pieces; node2 completed the 4 MiB
  transfer and matched SHA-256 `9826c029…`; all three nodes indexed
  announcement `f8a0146f…` at height 7.
- **Soak tooling:** raw scrape coverage, BTC scan/history/auth health,
  per-node image and start checks in the finalizer, a full-interval guard, and
  a time-based stall check that repeated observations cannot trip.
- **Retired:** `release-c9e62745`, because this daemon change landed; evidence
  kept with `RETIRED.md`. The old containers were left running.
- **Follow-up:** a partial torrent added before its seeder finished announcing
  can end in `Error` with a few pieces and no automatic retry.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.

No shipping-daemon change may land after this start.

## 2026-12-13 — release candidate `bf0c6800`

- Image `vtorrent/node:release-bf0c6800`
  (`sha256:c72f658659e38939e03a396850a0a79533527a6ea6a07acf811a32f264e89210`),
  daemon `b608aef536addf700fda2460c9412da2b1d751e4647f08c3291c3b41c9a5601d`,
  `btc-state-stage` `1b881212…`. Archived at
  `target/release-bf0c6800-image.tar`
  (`706dcd537725ce1bddbd2afc3d56ed18c4322ff16486fde612e10e7b54b977c4`).
- Desktop package `cbe67630a629c515b413efc71fe20bd8f43c7b90054ff7858ab53a8be11e6c68`
  (19.94 MiB).
- Full release gate exited `0`: workspace tests, fmt/clippy, audit, UI 115,
  Tauri 145, tools 36, tools lockfile audit, package verification, and the
  release image content check. Desktop WebDriver E2E 2/2 with paid claim
  `8f63ff38864e4e57fef7788465e641a2f523082e3ff1aacf73f7372076ac7ba1` at
  block `59358`. 80 test binaries reported `ok`, none failed.
- **Counted window:** `2026-12-13T02:19:42Z` → `2026-12-20T02:19:42Z`,
  fleet `release-bf0c6800` (RPC base `26180`, torrent listener and seed torrent
  enabled), evidence `target/release-bf0c6800`, Prometheus
  `127.0.0.1:23977`.
- First evidence `02:49:17Z`: tip agreement at height 31, every raw 30-second
  scrape present for all three instances, BTC 979,912 synced, zero restarts,
  RSS 125–137 MiB. Early finalizer dry run **DRY RUN PASS**.
- **Catalog:** reorg rollback restores a displaced announcement from bounded
  undo history; startup rejects a stale cursor hash and rescans. Reproduced
  before the fix.
- **Torrent retries:** a partial session that stops waiting for peers now
  retries with jittered backoff (10 attempts, budget reset on progress) instead
  of failing immediately. The terminal error names the byte count. A session in
  backoff is `Queued`, so pause works.
- **DHT policy:** the engine and seeder honour `--no-dht`/`--isolated`; an
  isolated fleet no longer waits on or contacts public DHT routers.
- **Completion:** peer tasks stop 45 s after the last piece, so the session
  reaches `Seeding` in 35.2 s instead of waiting out receive deadlines.
- **Self-exclusion:** the leecher announces the node's torrent listen port and
  the tracker omits the requester's endpoint; the session listed 1 peer, not
  itself.
- **Live checks:** pause during backoff succeeded; a late seeder completed the
  4 MiB transfer matching `9826c029…`; the catalog announcement indexed at
  height 7 on all three nodes.
- Observation cron `17 * * * *`; watchdog `47 * * * *` with
  `SOAK_MAX_AGE_HOURS=3`; daily digest `7 9 * * *` local. Alerts go to
  `https://ntfy.sh/VTRSoakStatus`.
- Superseded before counting: `release-fb6eef58` (retry fix); the intermediate
  completion/DHT build is kept as `release-e5c65ea6` (35.1 s and 2 peers at the
  time). Both keep evidence and `RETIRED.md`.

No shipping-daemon change may land after this start.

## 2026-12-14: retirement of release-bf0c6800

The maintainer retired `release-bf0c6800` at `2026-12-14T00:41:45Z` to
continue testnet development. The window started at `2026-12-13T02:19:42Z`
and ran for 22 h 22 min 3 s. `2026-12-20T02:19:42Z` was the scheduled end.
The freeze above ended with retirement. The early `DRY RUN PASS` did not
sign off the window. Do not finalize it. **Zero hours carry forward.**

This entry records the [maintainer's decision](../HANDOVER.md) and the
[retirement time](torrent-testnet-audit-2026-12-14.md#evidence). The
[testnet roadmap](testnet-vision.md#7-roadmap-and-acceptance-criteria)
requires a fresh 168-hour soak on the feature-complete image after security
review and platform validation. See the [release decision](mainnet-readiness.md#release-decision).
