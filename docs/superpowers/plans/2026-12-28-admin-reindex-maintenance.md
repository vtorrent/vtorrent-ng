# Admin reindex maintenance implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Offer authenticated, atomic reindex jobs in a dedicated offline daemon.

**Architecture:** A store session owns the database and verified tip metadata. A separate HTTP router admits one job and serves progress from memory. Dispatch before normal startup.

**Tech Stack:** Rust, redb, Axum 0.7, Tokio, clap, serde, subtle and zeroize.

**Spec:** [Maintenance design](../specs/2026-12-28-admin-reindex-maintenance-design.md)

## Global constraints

- Base `8c9169d8`. Native TDD. Use locked offline Cargo with isolated temporary and TOTP state.
- Numeric loopback only. Require a separate private file with 64 hex digits and optional final newline. Never log credentials or return raw errors.
- Only GET and POST at `/api/v1/admin/reindex`. Limit JSON to 4096 bytes. No startup repair, wallet or live node services. No changes to consensus or rescan.

## Review focus

- Full replay must preserve the offline checkpoint and reject corrupt history without truncation.
- A busy or missing database must prevent serving and must never trigger initialization.
- Duplicate credentials and malformed bodies must fail before work starts.
- A disconnected client must not release the job slot. Shutdown must drain accepted work.
- A worker panic must leave a terminal status without leaking details.

---

### Task 1: Own the offline store for the session

**Files:** `vtorrent-store/src/store/checkpoint.rs` and `vtorrent-store/src/store/checkpoint/tests.rs`.

**Interfaces:** `MaintenanceStore::open(path: &Path, mode: ReplayMode) -> Result<Self>`, `tip(&self) -> (u32,[u8;32])`, `reindex(&self, from_height: Option<u32>, progress: impl FnMut(&str,u32)) -> Result<Report>`. None requests full replay. Keep the CLI entry point.

- [ ] Add `maintenance_store_replays_both_modes` with an existing height-1 checkpoint and a height-2 suffix. Assert `assert_eq!(full.replayed, 2)` and `assert_eq!(partial.replayed, 1)` and compare all logical tables. Check exclusive idle ownership, missing store, failed checkpoint, corrupt body and atomic abort.
- [ ] Run `cargo test --offline --locked -p vtorrent-store --lib maintenance_store`. Expect the missing session API.
- [ ] Share metadata checks, locked replay, staging and commit. Bind the tip to the final verified hash. Keep checkpoint creation CLI-only. Use a private full operation for atomic row replacement without saving a checkpoint.
- [ ] Run `cargo test --offline --locked -p vtorrent-store --lib` and require all tests green.
- [ ] Commit the store and tests.

### Task 2: Serve isolated authenticated jobs

**Files:** `vtorrent-daemon/src/{main,config,maintenance}.rs`, `vtorrent-daemon/src/maintenance/tests.rs`, `vtorrent-daemon/tests/maintenance.rs`, workspace and daemon Cargo manifests and `release/Cargo.lock`.

**Interfaces:** `maintenance::serve(cli: &Cli) -> anyhow::Result<()>` consumes Task 1. Require `--maintenance --data-dir DIR --admin-key-file FILE`. Use `--rpc-addr`. Strict tagged bodies use `mode`, `confirm`, `expected_tip_hash` and checkpoint-only `from_height`.

- [ ] Add compiled loopback tests `maintenance_round_trip` and `maintenance_refuses_unsafe_startup`. Expect 401 without admin credentials, 404 for wallet routes, 405 for HEAD, 202 for confirmed work, 409 for stale tips and 400 for invalid requests. Verify both modes, profile, key permissions, locked and missing stores, wrong bind, wallet isolation and release on shutdown.
- [ ] Run `cargo test --offline --locked -p vtorrent-daemon --test maintenance`. Expect unrecognized maintenance flags.
- [ ] Add router and worker tests for invalid and duplicate headers, body limit, conflicting fields, status reads during blocked work, concurrent submissions, dropped response, failed jobs, panic and graceful drain. Run `cargo test --offline --locked -p vtorrent-daemon --bin vtorrent-daemon maintenance` and expect missing implementation.
- [ ] Dispatch before ordinary secrets and initialization. Validate profile and private key, use constant-time comparison before body parsing, bound concurrency and return safe errors. Reserve the job slot synchronously. Supervise blocking replay outside the request and retain only the latest status. Close admission before draining the worker.
- [ ] Repeat both test commands and require green results. Verify normal router isolation and existing rescan tests.
- [ ] Commit the daemon, dependencies and tests.

## Publication

- [ ] Independently review the entire branch. Reproduce and correct blockers before sealing.
- [ ] Capture locked all-feature workspace tests, strict all-target Clippy, formatting, diff, frontend tests, lint and build. Check protected refs and previous seal. Seal private evidence and verify code on both remotes.
- [ ] Publish independently reviewed and sealed instructions, roadmap and test totals on a separate documentation branch. Verify both remote heads.
