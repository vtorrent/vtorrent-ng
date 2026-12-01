# Test loop analysis — 2026-11-30

Measured on this host with `TMPDIR=/mnt/temp/pass15-tests`, rust 1.90, debug profile.

## The problem

The full workspace suite takes **26 minutes 40 seconds**. That is the inner loop for every change,
which makes iteration slow and encourages skipping tests. The blocker is not the amount of coverage;
it is that almost all of it runs serially in one test binary.

## Where the time goes

| Suite | Wall time | Share |
|---|---:|---:|
| `process_recovery` (daemon integration) | 17 min 59 s | 67% |
| `vtorrent-rpc --lib` (221 tests) | 85–94 s | 6% |
| `vtorrent-node --lib` | 41.8 s | 3% |
| `vtorrent-store --lib` | 19.3 s | 1% |
| `vtorrent-tauri --lib` | 11.3 s | <1% |
| `vtorrent-btc --lib` | 10.2 s | <1% |
| everything else | under 10 s combined | <1% |
| **Total** | **26 min 40 s** | |

### Inside `process_recovery`

| Module | Tests | Wall time |
|---|---:|---:|
| `governance_reorg` | 6 | **630 s** |
| `interrupted_reorg` | 3 | **313 s** |
| `swap_recovery` | 1 | 90 s |
| `cold_stake` | 1 | 30 s |
| `sync_status` | — | 21 s |
| `wallet_restart` | 1 | 20 s |
| `rpc_polling` | 11 | 1 s |

## Root cause

`process_recovery.rs:48` holds `static RECOVERY_SCENARIO: tokio::sync::Mutex<()>`, and every heavy
scenario acquires it. The comment explains why: each scenario replays the full genesis snapshot, so
they are serialised to avoid starving one another on CI.

That mutex is per-process. Because every scenario lives in the **same** test binary, Cargo has one
process and the mutex serialises all 24 tests. A single reorg test measures 25.9 s; the six
governance scenarios each mine a governance fork and together took 630 s (about 95 s each).

The mutex is still the right tool **per scenario** — concurrent nodes inside one scenario are fine,
separate scenarios are not. The mistake is the scope: one mutex across everything.

## The fix

Split the heavy scenarios into their own integration binaries. Cargo runs integration binaries
concurrently by default, so four binaries with four independent mutexes run in parallel:

- `recovery_governance` — 630 s
- `recovery_reorg` — 313 s
- `recovery_swap` — 90 s
- `recovery_wallet` — 50 s
- `process_recovery` (remaining cheap scenarios) — about 25 s

Expected wall time for the slow group: **bounded by the longest member, about 10.5 minutes**, down
from 18. That is still too slow for an inner loop, so also add:

1. **A fast lane** (`scripts/test-fast.sh`): lib tests plus the cheap integration suites, skipping
   the four recovery binaries. Expected a few minutes.
2. **A CI matrix**: run `libs`, `recovery`, and `integration` as parallel jobs so the pipeline is
   bounded by its slowest lane instead of the sum.

## Flaky test observed

`vtorrent-rpc --lib` reported **1 failure** in one full run, then passed on two reruns (221 passed).
The failing test name was not captured because the output was filtered. It is recorded here as
flaky-unidentified and Task 5 of the plan reproduces it before anyone spends more time on it.

**Reproduction attempt (2026-11-30):** ten consecutive runs of
`cargo test -p vtorrent-rpc --lib` all passed, 221/221, 88.7–103.6 s each. Not reproduced in
ten runs. Left open as an unexplained one-off; if it recurs, capture the test name before
rerunning, because a rerun destroys the evidence.

## What this does not fix

- `governance_reorg` is genuinely expensive: six scenarios that each mine and replay a governance
  fork. Splitting makes it parallel, not cheap. If it must be faster, the scenario setup needs to
  share a snapshot fixture instead of rebuilding the chain per test.
- The Argon2 parameters are the reason wallet and Tauri suites take seconds, not milliseconds. They
  are correct for production and should not be lowered for tests.

## Outcome (2026-11-30, same day)

The split is implemented and measured.

| Suite | Before | After | Notes |
|---|---:|---:|---|
| `process_recovery` | 1,079 s (24 tests) | 29 s (12 tests) | keeps `rpc_polling`, `cold_stake`, `btc_spv` |
| `recovery_governance` | — | 568 s (4 + 2 ignored) | own binary |
| `recovery_reorg` | — | 372 s (5 tests) | own binary, includes the two sigterm/sigkill tests |
| `recovery_swap` | — | 91 s | own binary |
| `recovery_wallet` | — | 29 s | sync_status + wallet_restart |
| fast lane (`scripts/test-fast.sh`) | — | **3 min 45 s** | unit suites + cheap integration |
| `cargo test -p vtorrent-daemon --features test-util` | 17 min 59 s | **17 min 30 s** | binaries still run serially |

**Correction to this document's earlier claim:** cargo does **not** run test binaries
concurrently. Moving scenarios into separate binaries makes each suite individually
runnable and lets CI put them in separate jobs, but a plain `cargo test` still runs the
binaries one after another. The local win is the fast lane; the CI win is the matrix.

## Policy note

The 168-hour soak gates a **release**, not development. Nothing in this analysis touches the running
`review-rc15` window, and none of these changes affect the daemon. The release policy stays as
written: a release candidate needs a completed window on its exact image. Development should not
wait for it, which is why the fast lane matters.
