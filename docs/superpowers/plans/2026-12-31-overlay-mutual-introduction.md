# Overlay mutual introduction implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Download a trackerless catalog torrent through one mutual neighbor in a disposable Linux network namespace.

**Architecture:** Three test-only actors exchange bounded frames through authenticated overlay connections. Only a confirmed TCP endpoint reaches one engine attempt. Test instrumentation checks the connection before every dial.

**Tech Stack:** Rust, Tokio, existing overlay, RPC, torrent engine and Linux network namespaces.

**Spec:** [Approved experiment](../specs/2026-12-30-overlay-mutual-introduction-design.md)

## Global Constraints

Use synthetic wallets, offline locked Cargo, fresh replay directories and a loopback-only namespace. Keep default builds, public activation, chat, DHT policy, release lock, wallet and settlement behavior unchanged. Limit frames to 512 bytes, queue and outstanding work to 128 each, fanout to four, deadline to five seconds, new requests to eight per peer and 64 per node per minute.

## Review Focus

- Duplicate frames must not trigger repeated dials.
- A stale connection must not authorize a payload connection.
- An unknown magnet must not disclose its hash.
- A seed without raw metadata must not confirm.
- Private metadata must not reach disk.

### Task 1: Bound the protocol

Create `vtorrent-rpc/src/server/server_tests/discovery/introduction.rs` and child `protocol.rs`. Use fixed-size identities and transaction IDs. Keep the protocol private to Linux tests.

- [ ] Write `protocol_limits` and `correlation` to check `Frame::decode(&bytes).is_none()` on trailing bytes, replay, wrong identity, replacement and expiry in the exchange state, and exact quota boundaries.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib introduction` and confirm the negative control fails.
- [ ] Implement `Frame::decode(bytes: &[u8]) -> Option<Self>`, bounded queues, correlation and expiry. Separate request forwarding from candidate redemption.
- [ ] Repeat the filter and require all local controls to pass.
- [ ] Commit the protocol tests and adapter.

### Task 2: Exercise the real transports

Extend `vtorrent-overlay/src/overlay.rs` and `holepunch.rs` under `test-util` for bound sockets and generation-checked observed addresses. In `vtorrent-torrent` add an opt-in test utility for a scoped candidate, TCP guard, private metadata rejection and registration checks. Enable it only in RPC dev dependencies. Propagate the scope once in `vtorrent-rpc/src/handlers/torrent.rs` under `cfg(test)`.

- [ ] Add an ignored three-node test to `discovery/introduction.rs` and an isolated launcher in `scripts`. Reuse `discovery.rs` wallet, publish, block, access and seed helpers. Assert `session.state == SessionState::Seeding` and byte equality.
- [ ] Verify failure with forwarding disabled. Also require no peer, file, metadata or charge without an introduction.
- [ ] Implement `introduce(...) -> Option<...>` using request, forward, candidate, challenge and confirmation. Check the active generation, observed IP and fixture socket allowlist. Pass a confirmed peer to one engine attempt before deduplication. Check every dial including reconnects and reject private results before writing.
- [ ] Verify the same test twice with independent initial states. Exercise opt-out, cancellation, missing raw metadata, invalid authorization, quota, stale sessions and hostile metadata. Observe TCP accepts and registration.
- [ ] Commit the harness and document the reproduction command and limits in `docs/torrent-status.md`.

### Task 3: Verify the branch

- [ ] Run scoped overlay, torrent and RPC suites, the original discovery journey, formatting and Clippy on the final revision. Check protected files and refs.
- [ ] Obtain independent review against `8fec499e`, resolve findings and repeat affected checks.
- [ ] Seal evidence, publish only the unmerged experiment branch and verify both receipts.
