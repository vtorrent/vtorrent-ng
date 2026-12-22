# Testing

Two lanes. Use the fast lane while you iterate, the full suite before a push.

## Fast lane — about 4 minutes

```bash
./scripts/test-fast.sh
```

Runs every crate's unit tests — lib targets and binary targets (`vtorrent-daemon`,
`vtorrent-cli`) — plus the cheap integration suites: `process_recovery`, daemon
`integration`, `btc_legacy_guard`, `btc_state_stage`, the torrent end-to-end tests,
and `vtorrent-btc` integration.

Measured on 2026-11-30 (rust 1.90, warm build): **4 min**.

## Full suite — about 27 minutes

```bash
TMPDIR=/mnt/temp/pass15-tests cargo test --workspace --all-features
```

Includes the recovery scenario binaries and the remaining daemon integration suites:

| Binary | Tests | Time |
|---|---:|---:|
| `recovery_governance` | 4 (+2 ignored) | ~9 min |
| `recovery_reorg` | 5 | ~6 min |
| `recovery_swap` | 1 | ~90 s |
| `recovery_wallet` | 2 | ~30 s |
| `process_recovery` | 12 (+7 ignored) | ~30 s |

## Why the recovery scenarios are excluded from the fast lane

The four heavy binaries (`recovery_governance`, `recovery_reorg`, `recovery_swap`,
`recovery_wallet`) are excluded. The lighter `process_recovery` binary — helper
retry/deadline tests plus `cold_stake` — is included and costs about 30 seconds.

Each scenario boots real daemons, mines blocks, and replays the genesis
snapshot. A single reorg test costs about 25 seconds and the governance
scenarios mine governance forks, so the group is roughly 17 minutes. That is
worth paying once before a push, not on every edit.

The scenarios live in separate binaries so CI can run them as parallel jobs
(`.github/workflows/build.yml`), and so the fast lane can skip them by target
name. The `default-features` CI lane runs the unit tests and a compile-only
`--all-targets` pass rather than the whole workspace, so it proves the no-feature
build without re-running the recovery suites. Note that **cargo runs test binaries sequentially**, so splitting alone
does not shorten a plain `cargo test -p vtorrent-daemon`; the speed-up comes
from running fewer targets locally and from separate CI jobs.

## UI suites — about 45 seconds

```bash
cd vtorrent-ui && pnpm exec playwright test
```

Eight Playwright suites, mostly against the browser mock; the live cold-stake
case skips when no daemon is running. They run in the CI `frontend` job on every
push.

| Suite | Checks |
|---|---|
| `smoke.spec.ts` | Loads the welcome screen without page errors |
| `journey.spec.ts` | Creates a wallet, walks all eleven screens by sidebar click, captures each |
| `a11y.spec.ts` | Every button and link has an accessible name; every image has alt text |
| `axe.spec.ts` | axe-core WCAG 2.1 AA scan, **both themes**, public and protected screens |
| `labels.spec.ts` | Every form control has a name that survives typing (not just a placeholder) |
| `states.spec.ts` | Hover-state contrast and keyboard focus rings, **both themes** |
| `layout.spec.ts` | No horizontal overflow at 375px exploratory and 900/1200px desktop widths, **both themes** |
| `cold-stake.spec.ts` | Live cold-staking browser flow; skips without a live daemon |

`axe` and `labels` exist because passing the first two was not enough: axe
accepts a placeholder as a fallback name, and it only examines the resting DOM,
so hover states and the opt-in modern palette both went unmeasured.

Screenshots from the journey land in `vtorrent-ui/e2e/screenshots/` (gitignored).
See `docs/testing/screens/README.md`.

## Coverage

`cargo llvm-cov` works, but treating its output as a precise score is a trap:

```bash
rustup component add llvm-tools --toolchain 1.92.0
cargo install cargo-llvm-cov --locked --version 0.6.19
cargo llvm-cov -p vtorrent-core --lib --summary-only
```

Two reasons not to publish a table from it:

- **Test code is in the denominator.** Inline `#[cfg(test)]` modules are counted
  with the production lines they sit beside, while a crate that keeps tests in
  `tests/` files gets those excluded. Two crates measured "the same way" are not
  comparable.
- **`-p <crate>` builds the crate's dependencies too.** Their files appear at 0%
  because their tests did not run, which drags the `TOTAL` row down. A crate's
  own `TOTAL` is only meaningful when the report holds just that crate.

Per-file numbers for a single crate are the useful signal. Spot checks on
2026-12-02: `vtorrent-core` 91.5% lines, and every file in `vtorrent-wallet`
between 74% and 97%.

**Known limitation:** `cargo llvm-cov --workspace` currently fails on
`commands::wallet::tests::staged_2fa_enrollment_persists_only_after_confirmation`
in `vtorrent-tauri`, which asserts a TOTP replay is rejected with one specific
error and can hit a step rollover when instrumentation slows the work. Five
other wall-clock assumptions were fixed this way (see the commit log); this one
needs a test-only clock injection to be deterministic.

## Dependency audit — about 10 seconds

```bash
./scripts/audit-deps.sh
```

Scans the reviewed release lockfile and then re-checks the one ignored advisory
(`RUSTSEC-2026-0620`) to confirm it is still justified. CI runs the same script.

## CI wall time

The Rust test job was a single 75-minute serial run. Split into parallel lanes it
is bounded by the slowest lane, and the whole pipeline (including benchmark,
audit, Docker, and frontend jobs) completes in about **34 minutes**.

Almost all of that is compilation, not test execution: the debug profile is
unoptimised, so `vtorrent-store` alone spends about 65 s in Argon2 and
`vtorrent-tauri` about 120 s. Switching CI to a `cargo nextest` runner or enabling
optimisation for the test profile are the next levers, both larger changes than
lane splitting.

## Frontend build preflight — under a second

```bash
./scripts/check-frontend-dist.sh
```

Fails if `vtorrent-ui/dist` is missing, older than any source file, or contains
sourcemaps. The desktop bundle embeds `dist` verbatim and `beforeBuildCommand`
is empty, so a stale directory would otherwise ship silently. The desktop CI job
runs it after building the frontend.

## Environment

`/tmp` on the development host is a 31 GB tmpfs and has hit its quota during a
full run. Point `TMPDIR` at real disk:

```bash
export TMPDIR=/mnt/temp/pass15-tests
```

`scripts/test-fast.sh` uses `/mnt/temp/pass15-tests` when it exists and `TMPDIR`
is unset; otherwise it makes a temporary directory, so the lane also works on
macOS and CI.

## Known flaky

`vtorrent-rpc --lib` failed once on 2026-11-30 and passed on the next two runs
(221 tests). The failing test name was not captured. If it reproduces, record
it in `docs/2026-11-30-test-loop-analysis.md`.
