# Chat overlay test sockets implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate UDP port probes in the node and RPC chat tests and report startup errors at their source.

**Architecture:** A test constructor takes ownership of a bound socket before the overlay registers its address. Production and tests share the code that runs the overlay and attaches it to a node. Only the RPC receiver restart waits for an occupied address.

**Tech Stack:** Rust 1.92, Tokio UDP, Tokio test time, Cargo resolver 2.

**Spec:** [UDP socket ownership in chat tests](../specs/2026-12-29-chat-overlay-test-sockets-design.md)

## Global Constraints

- Base `fc688a96`. Use locked offline Cargo with private temporary storage and fresh TOTP state per command. Keep the release lock, dependencies, CI, wallet formats, protocol, and consensus unchanged.
- Bind new fixtures to `127.0.0.1:0`. Use real sessions, temporary keys, and no STUN or external bootstrap. Report operation, address, and underlying error without keys or payloads.
- Preserve normal wildcard binding, pinned addresses, STUN fallback, nonfatal node failures, task ownership, and shutdown even with all features. Keep the existing delivery and timing assertions.

## Review Focus

- An unrelated process can take a port if the fixture closes its first socket.
- The initial event, registry entry, and published chat handle can disagree after a late address change.
- A bad key file must surface its own error. Ordinary node startup must still publish `None` on failure.
- A temporary conflict must preserve the exact receiver address, identity, and original message.
- Persistent contention must end after eight seconds. Errors other than `AddrInUse` must surface immediately.

---

### Task 1: Hand the bound socket to the overlay and node

**Files:** `vtorrent-overlay/Cargo.toml`, `vtorrent-overlay/src/overlay.rs`, `vtorrent-node/Cargo.toml`, `vtorrent-node/src/node/mod.rs`, `vtorrent-node/src/node/chat_integration_tests.rs`.

**Interfaces:** Add `Overlay::start_loopback_for_test(socket: UdpSocket, key_file: PathBuf) -> Result<(Self, mpsc::Receiver<OverlayEvent>)>` as an async method under `cfg(any(test, feature = "test-util"))`. Extract `Node::install_overlay(&mut self, overlay: Overlay, events: mpsc::Receiver<OverlayEvent>)` from the success arm.

- [ ] Add `chat_nodes_bind_their_advertised_addresses`. Start two fixtures together. Require `assert_ne!(a.local_addr, b.local_addr)` and `assert_eq!(overlay.external_addr, Some(overlay.local_addr))` for both. In `chat_fixture_reports_invalid_key`, use an empty `overlay.key` and `#[should_panic(expected = "invalid key file length")]`.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib node::chat_integration_tests::`. Verify the wildcard mismatch and the missing key diagnostic. Commit the failing tests.
- [ ] In `loopback_overlay_keeps_the_socket`, retain a duplicate socket descriptor across startup, then drop the duplicate. Check `assert_eq!(overlay.local_addr, addr)`, the registry's own address, the first address event, and an occupied port. In `loopback_overlay_rejects_wildcard`, require `ErrorKind::InvalidInput` for `0.0.0.0:0`.
- [ ] In `overlay_bind_failure_publishes_none`, hold the requested port through normal startup and require `assert!(rx.has_changed().unwrap() && rx.borrow().is_none())`.
- [ ] Add the empty overlay `test-util` feature and enable it in node dev-dependencies. Share setup after the normal bind. Reject a non-loopback socket in the test constructor. Set the advertised address from the socket before registration.
- [ ] Use the constructor for both node fixtures. Remove the mutex and probes. Install the overlay through the extracted method. Check the watched endpoint against the bound address. Retain normal startup error handling.
- [ ] Run `cargo test --offline --locked -p vtorrent-overlay -p vtorrent-node --lib overlay` and the node chat command above. Require all passes. Commit the fix. Repeat both node contention probes on the clean commit. Require the competing binds to fail while the tests pass.

### Task 2: Start RPC clients and relays on loopback

**Files:** `vtorrent-rpc/Cargo.toml`, `vtorrent-rpc/src/handlers/chat.rs` in `mod tests`.

**Interfaces:** Use Task 1's constructor in `async fn start_chat_overlay(dir: &Path, name: &str, addr: SocketAddr) -> (Overlay, mpsc::Receiver<OverlayEvent>)`.

- [ ] In the three `shared_runtime_` tests, check the direct client, relay client, and relay respectively. Require `assert_eq!(client.chat_overlay.endpoint(), Some(client.overlay.local_addr))` and `assert_eq!(relay.addr, relay.overlay.local_addr)`.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib handlers::chat::tests::shared_runtime_`. Verify three loopback versus wildcard failures. Commit the tests.
- [ ] Enable `test-util` on the overlay dev-dependency. Replace `free_udp_port` and the three overlay configurations with `start_chat_overlay`. Bind the requested socket once. Use its address for relay dials and keep the explicit receiver address in `start_client_at`.
- [ ] Repeat the RPC command. Require all three deliveries to pass. Commit the change. Repeat all three fresh RPC contention probes on the clean commit. Require working deliveries and rejected competing binds.

### Task 3: Keep the receiver's successful bind

**Files:** `vtorrent-rpc/src/handlers/chat.rs` in `mod tests`.

**Interfaces:** Task 2's `start_chat_overlay` calls `async fn bind_chat_socket(addr: SocketAddr) -> std::io::Result<UdpSocket>`.

- [ ] Add `receiver_restart_waits_for_its_address` with paused Tokio time. Start the overlay while another socket holds the address for 40 ms. Require `assert_eq!(overlay.local_addr, addr)`. Run `cargo test --offline --locked -p vtorrent-rpc --lib receiver_restart_`. Verify immediate `AddrInUse` and commit the regression.
- [ ] Add `receiver_restart_reports_busy_address` with a held port and paused time. Bound the check at 8,020 ms. Require `assert_eq!(err.kind(), ErrorKind::AddrInUse)` and at least eight seconds elapsed.
- [ ] Remove the restart release probe. Return the first successful socket. Retry only a nonzero port's `AddrInUse` every 20 ms until the eight-second deadline. Return the last error on expiry. Assert `assert_eq!(b.chat_overlay.endpoint(), Some(endpoint))` after restart.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib handlers::chat::tests::`. Require all passes, including the original delivery test. Privately force a bind permission error and check immediate failure. Trace temporary contention, one retained successful bind, and unchanged delivery. Commit the fix.

## Publication

- [ ] Independently review the entire final range. Verify the exact commit with formatting, strict workspace Clippy, default library and all-feature workspace tests, and frontend build, lint, and tests. Compare named results with the predecessor. Check production feature selection and protected refs. Seal private evidence, publish `fix/chat-overlay-test-sockets`, and verify both remotes.
- [ ] On a separate branch, add local test commands to `docs/chat.md`. Check them in a clean checkout and preserve historical reports. Independently review, validate, seal, publish, and verify both heads. No merge, release tag, deployment, seed or soak activity, live wallets, or broadcasts.
