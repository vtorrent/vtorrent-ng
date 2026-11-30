# Faster test loop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut the developer feedback loop from 27 minutes to a few minutes without weakening coverage.

**Architecture:** Split `process_recovery` — currently 41 test binaries' worth of serialised scenarios in one binary — into per-scenario integration binaries so Cargo runs them in parallel, and add a fast lane that excludes the slow scenario group. Each binary keeps its own `RECOVERY_SCENARIO` mutex, so serialisation happens only within a scenario.

**Tech Stack:** Cargo test harness, Rust integration tests, `tokio`.

**Spec:** [docs/2026-11-30-test-loop-analysis.md](../2026-11-30-test-loop-analysis.md)

## Global Constraints

- No production code changes. Test harness and CI only.
- Every existing test must still run in the default `cargo test --workspace --all-features` invocation.
- The daemon binary and image digest must not change; verify against the `26a0bcd7…` daemon built by the rust 1.92 image from RC20 (`39900f5e…` is the older 1.90/RC15 image and is not the comparison point for this branch).
- Use `TMPDIR=/mnt/temp/pass15-tests` for every run; `/tmp` is a 31 GB tmpfs that already hit quota once.

## Review Focus

- A test that only passes because it ran alone in its own binary, when the default invocation must still run everything together. Pin by running the full workspace suite at the end.
- A module that loses its serialisation mutex and now races the node registry or a port. Each binary must keep one.
- `cfg(feature = "test-util")` gating on the split modules, matching the current per-module attributes so the no-feature build still compiles.

---

### Task 1: Record the baseline

**Files:** Create `docs/2026-11-30-test-loop-analysis.md`

- [x] **Step 1: Write the measured baseline**

Record these numbers, already measured on 2026-11-30 with `TMPDIR=/mnt/temp/pass15-tests`:

| Suite | Wall time |
|---|---|
| Full workspace `--all-features` | 26 min 40 s |
| `process_recovery` alone | 17 min 59 s |
| `process_recovery governance_reorg::` | 630 s (6 tests) |
| `process_recovery interrupted_reorg::` | 313 s (3 tests) |
| `process_recovery swap_recovery::` | 90 s (1 test) |
| `process_recovery cold_stake::` | 29.6 s |
| `process_recovery wallet_restart::` | 19.9 s |
| `process_recovery sync_status::` | 20.6 s |
| `process_recovery rpc_polling::` | 1.05 s |
| `vtorrent-rpc --lib` | 85–94 s (221 tests) |
| `vtorrent-node --lib` | 41.8 s |
| `vtorrent-store --lib` | 19.3 s |

Also record that `vtorrent-rpc --lib` failed once and passed on rerun, and that the failing test was not identified — note it as flaky until Task 5 reproduces it.

- [x] **Step 2: Commit**

```bash
git add docs/2026-11-30-test-loop-analysis.md
git commit -m "docs: record the current test timings"
```

### Task 2: Split the slow scenarios into separate binaries

**Files:**
- Create: `vtorrent-daemon/tests/recovery_governance.rs`, `recovery_reorg.rs`, `recovery_swap.rs`, `recovery_wallet.rs`
- Modify: `vtorrent-daemon/tests/process_recovery.rs` (keep: `rpc_polling`, `sync_status`, shared helpers)
- Create: `vtorrent-daemon/tests/common/mod.rs` (shared `Daemon`, `RECOVERY_SCENARIO`, timeouts)

**Interfaces:**
- Consumes: the existing `Daemon` struct, `STARTUP_TIMEOUT`, `MUTATION_TIMEOUT`, and `RECOVERY_SCENARIO` from `process_recovery.rs:40-52`.
- Produces: `vtorrent_daemon::test_support` is **not** created; instead each test binary declares `mod common;` and uses the same helper names it uses today.

- [x] **Step 1: Move shared helpers into `tests/common/mod.rs`**

Move the `Daemon` struct and its `start`, `start_with_activation`, `start_configured`, `rpc`, `logs`, `kill` methods, the two timeout constants, and `RECOVERY_SCENARIO`. Mark the module `#![allow(dead_code)]` because not every binary uses every helper.

- [x] **Step 2: Create the four scenario binaries**

Each is a thin file:

```rust
mod common;
#[path = "interrupted_reorg/mod.rs"]
mod interrupted_reorg;
```

with the same `#[cfg(all(target_os = "linux", feature = "test-util"))]` attributes the modules carry today, and each declaring its own `static RECOVERY_SCENARIO`.

- [x] **Step 3: Verify each binary passes alone and the count is unchanged**

```bash
for t in recovery_governance recovery_reorg recovery_swap recovery_wallet; do
  TMPDIR=/mnt/temp/pass15-tests cargo test -p vtorrent-daemon --features test-util --test "$t" 2>&1 | tail -2
done
```

Expected: the same test counts as the module runs above (6, 3, 1, 1), all passing.

- [x] **Step 4: Verify the default invocation still runs everything**

```bash
TMPDIR=/mnt/temp/pass15-tests cargo test -p vtorrent-daemon --features test-util 2>&1 | grep 'test result' | awk -F'[ ;]' '{s+=$4} END {print s}'
```

Expected: at least the previous total. The binaries now run in parallel, so wall time drops.

- [x] **Step 5: Commit**

```bash
git add vtorrent-daemon/tests
git commit -m "test: split the slow recovery scenarios into parallel binaries"
```

### Task 3: Add the fast lane

**Files:**
- Create: `scripts/test-fast.sh`
- Modify: `docs/testing/README.md` (create if absent)

- [x] **Step 1: Write the script**

`scripts/test-fast.sh` runs everything except the four slow binaries:

```bash
#!/usr/bin/env bash
# Fast feedback: unit tests and the cheap integration suites.
# Excludes the recovery scenarios, which take minutes. Run those before a push.
set -euo pipefail
export TMPDIR=${TMPDIR:-/mnt/temp/pass15-tests}
cargo test --workspace --all-features --lib
cargo test -p vtorrent-daemon --features test-util --test integration
cargo test -p vtorrent-daemon --features test-util --test btc_legacy_guard
cargo test -p vtorrent-daemon --features test-util --test btc_state_stage
cargo test -p vtorrent-btc --tests
cargo test -p vtorrent-tauri --features test-util
```

- [x] **Step 2: Measure it**

```bash
time scripts/test-fast.sh
```

Expected: the RPC suite plus the other lib suites, a few minutes. Record the number in `docs/testing/README.md`.

- [x] **Step 3: Document the two lanes**

One short section: `test-fast.sh` for the inner loop, `cargo test --workspace --all-features` before a push, and why the recovery scenarios are excluded from the fast lane.

- [x] **Step 4: Commit**

```bash
git add scripts/test-fast.sh docs/testing/README.md
git commit -m "test: add a fast test lane for the development loop"
```

### Task 4: Run the slow suites in parallel in CI

**Files:** Modify `.github/workflows/build.yml`

- [x] **Step 1: Replace the single Rust Tests job with a matrix**

Keep the existing `test` job name so branch protection still matches, but add `strategy.matrix.suite` with: `libs`, `recovery`, `integration`. `libs` runs `cargo test --workspace --all-features --lib`; `recovery` runs the four recovery binaries; `integration` runs the remaining daemon and crate integration tests.

- [x] **Step 2: Verify the workflow parses**

```bash
python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/build.yml')); print('ok')"
```

- [x] **Step 3: Commit and push**

```bash
git add .github/workflows/build.yml
git commit -m "ci: run the slow recovery suites as a parallel matrix"
```

Expected on the next run: total wall time bounded by the slowest lane (recovery, about 10 minutes) instead of the sum.

### Task 5: Investigate the flaky RPC test

**Files:** `docs/2026-11-30-test-loop-analysis.md` (append findings)

- [x] **Step 1: Reproduce it**

Run the RPC lib suite ten times and count failures:

```bash
for i in $(seq 1 10); do
  TMPDIR=/mnt/temp/pass15-tests cargo test -p vtorrent-rpc --lib 2>&1 | grep -c 'test result: FAILED'
done
```

- [ ] **Step 2: If it reproduces, capture the failing name**

Record it in the analysis document with the failure output. If it does not reproduce in ten runs, record that and move on; do not spend more time.

- [x] **Step 3: Commit**

```bash
git add docs/2026-11-30-test-loop-analysis.md
git commit -m "docs: record the flaky RPC test investigation"
```

### Task 6: Confirm the release image is untouched

**Files:** none

- [x] **Step 1: Rebuild and compare the daemon hash**

```bash
W=/mnt/temp/opencode-builds
rm -rf "$W/verify" && mkdir -p "$W/verify"
tar -cf - --exclude=target --exclude=.git --exclude=graft --exclude=research . | tar -xf - -C "$W/verify"
tar -cf "$W/verify.tar" -C "$W/verify" .
docker build --no-cache -f docker/Dockerfile -t vtorrent/node:verify - < "$W/verify.tar"
docker run --rm --network none --entrypoint sha256sum vtorrent/node:verify /usr/local/bin/vtorrent-daemon
rm -f "$W/verify.tar"
```

Expected: `26a0bcd7…` — the rust 1.92 daemon from RC20. Any other value means a non-test file changed.

- [x] **Step 2: Report**

State the measured fast-lane and full-suite times, and confirm the daemon hash is unchanged.
