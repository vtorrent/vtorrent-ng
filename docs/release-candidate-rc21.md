# 2.0.0 release candidate: RC21

**SHA:** `fa2339a37910f74f911b9e2eec476f754abc9fad`
**Toolchain:** rust `1.92.0` (`rust:1.92-slim`, digest pinned in `docker/Dockerfile`)
**Daemon:** `26a0bcd7856fed3be9a62d652097c0b6761b528e6138633cf71d0eff7efacc78`
**Image:** `vtorrent/node:rc21`, `sha256:51f6fab875041cf11c1145ffa4bb4dd6ccfa1a2e48975d3bd4e3b666132e81ec`
**Soak:** `review-rc21`, `2026-12-01T13:34:12Z` to `2026-12-08T13:34:12Z`
**Evidence:** `/mnt/temp/vtorrent-ng-evidence/rc21/`

RC21 supersedes RC18 as the release candidate because the build image moved from rust 1.90 to
1.92. RC18's window was running the 1.90 daemon (`39900f5e…`), which is a different binary from
the 1.92 image for identical source, so it could not cover the shipped artefact. The maintainer
chose to keep the 1.92 image and start a fresh exact-image window rather than record an
equivalence waiver.

## Why this window is exact-image

The fleet runs `vtorrent/node:rc21`, built from the SHA above by `docker/Dockerfile`, and the
daemon digest inside the image was recorded at deploy time in `deployment.txt`. No component is
carried forward from an earlier window.

Work that does not change the daemon can continue during the window under the
byte-identical-component rule: the digest is checked before each daily observation, and any
change to it invalidates the window and restarts it.

## What changed relative to RC18

Daemon source: **nothing.** The digest difference against RC18 is the compiler only. Relative to
RC18's source tree the changes are tests, CI, documentation, and desktop UI:

- Recovery scenarios split into parallel CI lanes; fast lane added (`scripts/test-fast.sh`).
- Fixed a real flake: `SystemTime::now()` returned duplicate values across concurrent test
  threads, letting two adoption tests share a scratch directory. Replaced with an atomic counter
  and pinned by `vtorrent-torrent/tests/temp_root_uniqueness.rs`.
- `cargo audit` ignore for `RUSTSEC-2026-0620` made self-invalidating in
  `scripts/audit-deps.sh`.
- Desktop UI: sidebar reachable at the configured minimum window size, dashboard staking status
  no longer hardcoded to "Active", missing page gutters fixed; 11-screen Playwright journey and
  captures in `docs/testing/screens/`.
- Toolchain pins made consistent and guarded by `scripts/check-toolchain-consistency.sh`.

## Outstanding before publication

1. Complete the `review-rc21` window (ends `2026-12-08T13:34:12Z`) with daily observations.
2. ~~Cold-stake funding-attestation end-to-end verification~~ — done 2026-12-01,
   `vtorrent-cli/tests/cold_stake_attestation_e2e.rs`, passing in CI.
3. macOS signing decision: the DMG is unsigned and Gatekeeper blocks it until quarantine is
   cleared.
4. Independent human review remains waived, not passed.
5. Windows installed-app journey not run.
