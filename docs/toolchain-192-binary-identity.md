# Toolchain 1.92 upgrade — binary identity investigation

Date: 2026-11-30. Companion to `remote-desktop-testing-adoption.md`.

## Question

Adopting the embedded WebDriver plugin needs rustc 1.92 (1.90 is pinned today). Would bumping the
compiler change the shipped daemon binary?

## Method

Built three images with `docker build --no-cache` from a clean tar context, then hashed the daemon
inside each image.

| Build | Source | Toolchain | Daemon SHA-256 |
|---|---|---|---|
| Baseline (RC15, running soak) | `4372f46` | rust 1.90 | `39900f5e…` |
| Source unchanged, newer compiler | `4372f46` | rust 1.92 | `26a0bcd7…` |
| Working tree with the plugin and test helpers | uncommitted | rust 1.92 | `26a0bcd7…` |

The middle and last rows are **identical**, which isolates the cause: the WebDriver plugin and the
test-only commands do not affect the daemon at all, because the daemon build does not compile
`vtorrent-tauri`. The compiler version alone changes the output bytes.

## Why the binary differs

Rust 1.92 emits different code than 1.90. Nothing in the source changed; the difference is codegen,
symbol layout, and inlining decisions. The dependency graph for the daemon is also unchanged — the
plugin is optional and unreachable from `vtorrent-daemon`, confirmed with `cargo tree -e normal`.

## What this means for the soak gate

The running `review-rc15` window covers a daemon built by rust 1.90. A 1.92 build is a **different
binary** with the same source. Under the existing provenance policy, which names the exact image
digest, the current window does not cover it.

That does not mean the 1.92 build is worse. It means the evidence chain needs one of:

1. **A fresh 168-hour window on the 1.92 image.** The correct choice if 1.92 ships. Cost: one week.
2. **A recorded maintainer decision** to treat a toolchain-only change as equivalent evidence, on
   the grounds that the source, dependency graph, and test results are identical. This weakens the
   "exact image" claim, so it should be written down explicitly rather than assumed.
3. **Stay on 1.90** and do not adopt in-app WebDriver at all, using only the test-only command
   surface (which needs no dependency change and no compiler change).

## Cost of the upgrade, measured

- Dockerfile base image change: one line, digest pinned.
- `release/Cargo.lock`: regenerated because the optional plugin adds 16 packages. The daemon graph is
  unaffected, verified with `cargo tree`.
- Tests: **1,597 passed** on rust 1.93, identical to 1.90.
- Clippy with `-D warnings` and `cargo fmt --check`: clean on 1.93.
- WebDriver feature: `cargo check -p vtorrent-tauri --features webdriver` succeeds on 1.93, and
  `cargo tree -p vtorrent-tauri` shows the plugin is absent without the feature.

## Recommendation

Do not bump the toolchain for this release. The plugin is a testing convenience; it is not worth
invalidating six days of soak or adding a week, and it is certainly not worth silently weakening the
exact-image claim.

Ship on 1.90 with the test-only command surface, which reached the post-unlock screens without any
dependency risk. Schedule the 1.92 bump for the next release cycle, where it can start its own
168-hour window from day one instead of colliding with a launch.

## Artefacts

`/mnt/temp/vtorrent-ng-evidence/toolchain-192/` holds all three build logs, image ids, and daemon
hashes.
