# Multi-process discovery resilience implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Check withdrawal, interrupted transfers, and explicit recovery across two packaged Linux desktops.

**Architecture:** Bind the fixture's checks to each approval. Rebuild only the middle node from the existing three blocks on recovery. Drive the real apps through WebDriver and verify the traffic and files from the isolated launcher.

**Tech Stack:** Rust, Tokio, Tauri, WebdriverIO, Python 3, Bash, and Linux namespaces.

**Spec:** [Withdrawal and recovery](../specs/2027-01-01-multiprocess-discovery-resilience-design.md)

## Global constraints

Base `8aa8e671`. Use `discovery-lab` and `e2e-discovery-fixture` only in the private Linux fixture. Use `--offline --locked`, a separate TOTP directory per run, and synthetic wallets. Preserve the wallet, node, and incentive policies, the current release lock, and protected refs. Use native TDD, independent review, sealed evidence, and unmerged publication.

## Review focus

- Withdrawal and immediate re-sharing must invalidate only the affected approval.
- A signal racing agent shutdown must leave no live listener or undrained requests.
- A hard kill may leave an owned partial file without a resume bitfield. Corrupt pieces must be downloaded again.
- Divergent chains or a changed listing must fail recovery before any retry.
- A stale status file, wrong PID, missed connection, or duplicate payment must fail the proof.

### Task 1: Bind consent to its activation

**Files:** `vtorrent-rpc/src/discovery.rs`, `vtorrent-rpc/src/discovery/{agent,batches,fixture,coordinator}.rs`, `vtorrent-tauri/src/discovery_fixture.rs`.

**Interfaces:** Carry a private consent reference in publisher record and consent replies. Compare the captured reference at each subsequent check.

- [ ] Test `renewed_consent_cannot_revalidate_an_old_round` against the same session and key. Keep an unrelated approval active.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib discovery`. Observe stale acceptance.
- [ ] Implement per-activation checks and retain the cancellation token for local calls.
- [ ] Repeat the discovery tests and commit after they pass.

### Task 2: Shut down the desktop agent once

**Files:** `vtorrent-tauri/src/discovery_fixture.rs`.

**Interfaces:** The agent listener owns the request tasks until cancellation or listener exit.

- [ ] Exercise early completion and cancellation with an outstanding request in `discovery_fixture::tests`.
- [ ] Reproduce the listener task being polled twice.
- [ ] Drain pending requests before closing the attachment and removing the socket.
- [ ] Run `cargo test --offline --locked -p vtorrent-tauri --features e2e-discovery-fixture --lib discovery_fixture` and commit.

### Task 3: Recover partial downloads after a crash

**Files:** `vtorrent-torrent/src/engine.rs`, `vtorrent-torrent/src/engine/discovery_tests.rs`.

**Interfaces:** Use owned-piece verification after validating fresh BEP-9 metadata for a Discover magnet.

- [ ] Exercise a missing bitfield with a valid owned piece and a damaged piece.
- [ ] Reproduce loss of valid progress with `cargo test --offline --locked -p vtorrent-torrent --features discovery-lab --lib discovery`.
- [ ] Reuse the disk verifier and keep unrelated and malformed data out of the scheduler.
- [ ] Repeat the tests and commit.

### Task 4: Exercise consent and interruption boundaries

**Files:** `vtorrent-rpc/src/discovery/{agent,coordinator}.rs`, `vtorrent-tauri/src/discovery_fixture.rs`, `scripts/desktop-discovery-multiprocess.sh`, `scripts/discovery_resilience.py`, `vtorrent-ui/e2e/desktop-discovery-multiprocess-*.js`.

**Interfaces:** Add `--resilience` to the launcher. Use the existing agent snapshots, private coordinator, and two WebDriver instances. Use fresh stage directories and reuse only the app profiles on recovery.

- [ ] Write the WebDriver actions and independent checks for withdrawal, publisher loss, receiver crash, wallet lock, and coordinator loss. Check exact file, traffic, identities, and payment totals.
- [ ] Run the new cases against the original fixture behavior and identify the missing observations. Add native tests for mismatched tips and block bounds.
- [ ] Implement bounded dial waits, counters, and replay of heights 1 through 3. Check restored wallets, listing, and paused progress before explicit retry.
- [ ] Run `scripts/desktop-discovery-multiprocess.sh --resilience`. Require all five cases to pass. Commit the code and update `docs/torrent-status.md` with the scope.

### Task 5: Verify the exact revision

**Files:** Private evidence under `target/test-tmp/`.

**Interfaces:** Check the new cases and both original proof stages on the reviewed commit.

- [ ] Verify formatting, Clippy, ordinary builds, Rust and frontend tests, lint, type checks, isolated host journeys, packaged acceptance, and cleanup.
- [ ] Obtain independent approval of the exact head and tree. Check prior seals and protected refs.
- [ ] Seal evidence with SHA-256, set files to mode 0400 inside a 0700 directory, and verify it.
- [ ] Publish the new branch without tags only if absent on each remote. Verify both remote heads and receipts.
