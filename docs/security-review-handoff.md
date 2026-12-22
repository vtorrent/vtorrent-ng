# Security review handoff

Use this checklist when sending the review package. The scope, threat model,
and deliverables are in `docs/security-review-brief.md`.

## Package

| Item | Value |
| --- | --- |
| Pinned commit | `70ea7b9dfb3c65dcfb30cb03ec8c168c5d3cbffd` |
| Post-review fixes | `1901bb9`, `513efde`, `c465d1b` (BTC SPV peer agreement and failover; five-peer headroom and in-cycle retry); `7ec3b2f` (BTC SPV health metrics and stale-scan alert); `2c381fa` (persistent compact-filter peer cache); `aeb103a` (four fresh-review BTC findings); `8639a7f` (restart lineage); `c3b3847` (hide restored outputs); `287a505` (stuck-scan alert); `c3a79fa` (partial-scan and restart lock); `5f4c788` (canonical txid); `8ba6331` (whole-project remediation); `9a22bcd` (release lockfile); `c292fc4` (taker-side external VTR claim RPC); `dd98176` (four-peer target and 256 MiB steady RSS policy) |
| Brief | Latest `docs/security-review-brief.md` from `main`; it pins the candidate |
| Request | `docs/security-review-request-2026-10-27.md` lists the exact hashes and verification commands |
| Toolchain | Rust 1.90.0 (`rust-toolchain.toml`) |
| Dependency lock | Archive the `Cargo.lock` used for the build; it is gitignored |
| Fleet image | Core soak: `vtorrent/node:batch-e7691fb`; release build: rebuild from `70ea7b9` |
| Soak window | 2026-10-21T02:47:54Z to 2026-10-28T02:47:54Z |

`70ea7b9` is `bab2456` plus the Playwright browser E2E setup, the live
cold-stake browser test, the Vite dev-origin CORS allowance, the Tauri path
capability fix, the durable cold-stake registry persistence fix, the desktop
restart/persistence parity fixes, the wallet-path confinement, import
overwrite guard, version bump, IPC error surfacing, and staking ownership
warnings, and the live desktop journey, restart, and BTC discovery evidence.
The frontier-model review's ten findings and three follow-up concerns are addressed across `61f4be4`, `cb765ce`, `f272e64`, `3975693`, `6f82b63`, `07a6881`, `326ce27`, `39da204`, `afe5974`, and `2287026`; verified 2FA enrollment, the torrent control availability, the reviewed send quote, verified encrypted backup and restore, the guided swap workspace, the staking readiness assistant, the activity and recovery center, the cold-stake delegation wizard, node settings and diagnostics, torrent controls and reward accounting, and navigation grouping and accessibility improvements, the external review remediation, the activity journal, and the icon-label audit are in `70ea7b9`. The external review should verify them. `1901bb9`, `513efde`, and `c465d1b` are post-review mainnet BTC SPV fixes: they authenticate filter headers across independent compact-filter peers, separate authentication from the filter download, try the configured peer first, fail over on errors, keep five-peer headroom, and retry failed scans in-cycle. `7ec3b2f` adds BTC SPV health metrics and a stale-scan alert; `2c381fa` persists compact-filter peers and tries them before DNS seeds. A fresh internal model review then validated four BTC SPV findings, published in `docs/2026-10-26_security-vtorrent-report.md`; `aeb103a` repairs them and `8639a7f` repairs a restart-lineage gap found by real Bitcoin Core testing. Review these deltas with the candidate. The internal review does not replace the independent third-party gate.

Verify the commit resolves before sending:

```bash
git clone https://github.com/vtorrent/vtorrent-ng
git -C vtorrent-ng checkout 70ea7b9dfb3c65dcfb30cb03ec8c168c5d3cbffd
git -C vtorrent-ng rev-parse HEAD
```

The source tree at the pinned commit contains the implementation and evidence.
The brief, this checklist, and the release notes are supplied from `main` so
the reviewer sees the corrected references; they do not change the
implementation.

## Evidence to include

- `docs/security-review-brief.md` and this checklist.
- `docs/security-review-internal-2026-10-09.md` and the fix-status documents.
- `docs/governance-step3-self-review-2026-10-11.md` and
  `docs/governance-preactivation-validation-2026-10-12.md`.
- `docs/governance-reorg-load-test.md`, `docs/governance-pos-fork-proof-test.md`,
  and `docs/governance-interrupted-reorg-test.md`.
- `docs/governance-proof-request-cost.md`,
  `docs/governance-proof-snapshot-reconstruction.md`,
  `docs/governance-proof-reconstruction-budget.md`,
  `docs/governance-proof-retries.md`, and
  `docs/governance-proof-quota-recovery.md`.
- `docs/btc-spv-multinode-reorg-test.md`.
- `scripts/verify-genesis.py` and the recorded verifier output.
- The soak observations for the window, once complete.

## Verification commands

Run these at the pinned commit:

```bash
cargo test --workspace --all-features --release
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
python3 scripts/verify-genesis.py
```

The real-bitcoind tests are ignored by default and need the
`vtr-btc-regtest` container with block filters enabled:

```bash
cp release/Cargo.lock Cargo.lock
TMPDIR=/tmp/opencode cargo test --locked -p vtorrent-daemon --release --features test-util \
    --test process_recovery independent_daemons_agree_on_btc_spv_tip_and_reorg \
    -- --ignored
TMPDIR=/tmp/opencode cargo test --locked -p vtorrent-daemon --release --features test-util \
    --test process_recovery multi_node_htlc_swap_settles_across_real_btc_spv \
    -- --ignored
TMPDIR=/tmp/opencode cargo test --locked -p vtorrent-daemon --release --features test-util \
    --test process_recovery btc_spv_drops_a_reorged_out_funding_output \
    -- --ignored
```

The proof quota recovery test also needs the container and takes about three
minutes:

```bash
cp release/Cargo.lock Cargo.lock
TMPDIR=/tmp/opencode cargo test --locked -p vtorrent-daemon --release --features test-util \
    --test recovery_governance daemon_proof_quota_expires_and_automatic_retry_completes \
    -- --ignored
```

## Limitations to disclose

- Governance is inactive; activation is unscheduled.
- SPV PoS header acceptance remains fail-closed.
- The original full swap test uses one VTR daemon; the separate taker node now
  builds and confirms the claim in `taker_claims_vtr_on_a_separate_node`. A
  60-cycle component-level active soak passed; a fleet-level soak remains open.
- BTC SPV has a mainnet-scale header and 100,001-block scan probe. The earlier
  `8639a7f` probe completed its 24 h window with zero scan errors; the exact
  `9a22bcd` probe completed its 24 h window; final source `dd98176` uses four peers and a 256 MiB steady-state alert.
- A real-bitcoind reorged-out claim test is not covered; the settlement-state
  downgrade is unit-tested.
- Cold proof reconstruction is unavailable beyond the retained undo window.
  The retry queue is in memory and resets on restart.
- BTC wallet discovery defaults to the retained header floor. `--btc-birthday`
  sets an explicit creation height for older funds.
- The proof admission budget bounds request counts, not CPU milliseconds.

## Pre-send checks

- [ ] Commit hash resolves on `origin`.
- [ ] Every document referenced by the brief exists at the pinned commit.
- [ ] The full release-mode workspace suite passed at `ff6f472`; the changed
      crate suites and Clippy passed at `669ee36`, which adds the review
      remediation fixes. The BTC birthday flag, desktop commands, desktop
      health fields, shared BTC sync loop, desktop chain persistence, and the
      cold-stake/BTC/compact-block/desktop hardening compile and pass Clippy;
      the full workspace suite passed at the pinned commit.
- [ ] The independent genesis verifier passes.
- [ ] The evidence index and the limitations above are included.
- [ ] Contact, timeline, and confidentiality terms are agreed.
- [ ] The reviewer can build without private credentials or fleet access.

## Cover note template

```text
Subject: vTorrent 2.0.0 security review request

Hello <name>,

We are requesting an independent security review of vTorrent 2.0.0 before
mainnet activation. The scope and deliverables are in the attached brief.

Pinned source: 70ea7b9dfb3c65dcfb30cb03ec8c168c5d3cbffd
Repository: https://github.com/vtorrent/vtorrent-ng

The review focuses on wallet custody, consensus and governance, the stake-proof
service, RPC auth, and the atomic-swap HTLC flow. The package includes the
internal reviews, adversarial test evidence, and reproduction commands.

Please confirm availability, the proposed timeline, and any access or
confidentiality requirements. We will keep the pinned commit unchanged during
the engagement and record any later implementation hash explicitly.

Regards,
<name>
```
