# Testing

Two lanes. Use the fast lane while you iterate, the full suite before a push.

## Fast lane — about 4 minutes

```bash
./scripts/test-fast.sh
```

Runs every crate's unit tests plus the cheap integration suites: daemon
`integration`, `btc_legacy_guard`, `btc_state_stage`, the torrent end-to-end
tests, `vtorrent-btc` integration, and the desktop backend.

Measured on 2026-11-30 (rust 1.92, warm build): **3 min 45 s**.

## Full suite — about 27 minutes

```bash
TMPDIR=/mnt/temp/pass15-tests cargo test --workspace --all-features
```

Includes the four recovery scenario binaries:

| Binary | Tests | Time |
|---|---:|---:|
| `recovery_governance` | 4 (+2 ignored) | ~9 min |
| `recovery_reorg` | 5 | ~6 min |
| `recovery_swap` | 1 | ~90 s |
| `recovery_wallet` | 2 | ~30 s |
| `process_recovery` | 12 (+7 ignored) | ~30 s |

## Why the recovery scenarios are excluded from the fast lane

Each scenario boots real daemons, mines blocks, and replays the genesis
snapshot. A single reorg test costs about 25 seconds and the governance
scenarios mine governance forks, so the group is roughly 17 minutes. That is
worth paying once before a push, not on every edit.

The scenarios live in separate binaries so CI can run them as parallel jobs
(`.github/workflows/build.yml`), and so the fast lane can skip them by target
name. Note that **cargo runs test binaries sequentially**, so splitting alone
does not shorten a plain `cargo test -p vtorrent-daemon`; the speed-up comes
from running fewer targets locally and from separate CI jobs.

## Environment

`/tmp` on the development host is a 31 GB tmpfs and has hit its quota during a
full run. Point `TMPDIR` at real disk:

```bash
export TMPDIR=/mnt/temp/pass15-tests
```

`scripts/test-fast.sh` sets this automatically when `TMPDIR` is unset.

## Known flaky

`vtorrent-rpc --lib` failed once on 2026-11-30 and passed on the next two runs
(221 tests). The failing test name was not captured. If it reproduces, record
it in `docs/2026-11-30-test-loop-analysis.md`.
