# Public metadata batches implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Verify public status locally before a trackerless Discover introduction.

**Architecture:** Add a separate lab frame stream to the three authenticated nodes. Each receiver validates exact metadata and active catalog membership. Only a live cache entry may supply the downloader ticket.

**Tech Stack:** Rust, Tokio, existing Linux RPC fixture, overlay and torrent engine.

**Spec:** [Approved experiment](../specs/2026-12-31-public-metadata-batches-design.md)

## Global Constraints

Linux tests only, synthetic wallets, namespace with only lo. Offline locked Cargo with a fresh replay directory per command. No production protocol or catalog changes. One sender and batch per minute per receiver, five seconds per assembly. At most 16 records, 64 KiB each, 256 KiB aggregate, 320 frames of 1,200 bytes, 128 queued frames, 256 cache entries for ten minutes.

## Review Focus

- Unknown fields can contain credentials. Reject the whole dictionary.
- Reconnects must not renew frame budgets.
- Replacement under the same info hash must invalidate queued work.
- A cache miss must not alter subsequent transmissions.
- Withdrawing consent cannot recall remote evidence.

Paths below are relative to `vtorrent-rpc/src/server/server_tests/discovery/introduction/transport/` unless stated otherwise.

### Task 1: Verify and assemble records

- [ ] Create `batches.rs`, `batches/verify.rs` and `batches/wire.rs`, register under `../transport.rs`. Test `assert!(public(&duplicate).is_none())` and `assert!(public(&extension).is_none())` alongside valid single and multi-file cases. Test reordered chunks, replay, loss, changed links, malformed headers, timeouts and exact limits.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib batches` and observe failure.
- [ ] Implement `public(raw: &[u8]) -> Option<Metainfo>` by comparing exact bytes with a canonical allowlisted encoding. Implement `Receiver` with one generation-bound round, bounded record slots and fixed chunk offsets.
- [ ] Repeat the filter and require green. Commit the boundary tests and implementation.

### Task 2: Gate the real journey

- [ ] Add `batches/cache.rs` and a `--batches` mode in `scripts/test-torrent-discovery.sh`. Test `assert!(cache.select(None, now).is_none())`, expiry despite renewal, eviction, rollback, opt-out and network changes. Require two real catalog listings, no introduction on cold miss, and two fresh successful transfers. Run the launcher and observe the missing evidence failure.
- [ ] Implement local canonical catalog snapshots, deterministic ticks, paced authenticated sends, independent validation at both hops, cache selection and dispatch checks in `batches.rs` and `batches/cache.rs`. Reuse `discovery.rs` publisher and `introduction.rs` transfer assertions. Count bytes and frames separately from introductions. Feed hostile records directly to receivers and exercise consent withdrawal.
- [ ] Run the filter and `scripts/test-torrent-discovery.sh --batches`. Require byte equality, metadata and registration. Document reproduction and limits in `docs/torrent-status.md` and commit.

### Task 3: Validate and publish

- [ ] Independently review from `67837b2c` and resolve findings.
- [ ] Verify exact commit with native suites, all three journeys, formatting, Clippy, locks, protected refs and checkouts.
- [ ] Seal private evidence and verify the unmerged branch and receipts on both remotes.
