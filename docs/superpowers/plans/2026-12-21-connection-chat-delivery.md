# Connection recovery and chat delivery implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restore usable peer connections after interruption and keep queued chat sends within the contact's current permissions and delivery deadline.

**Architecture:** The overlay owns authenticated connections. The node accepts a new version for each replacement and publishes balanced peer events. The chat engine owns message clocks and reassembly. Its shared worker owns cancellable dispatch.

**Tech Stack:** Rust 2021, Tokio, existing workspace dependencies, Tauri mock runtime.

**Spec:** [Approved design](../specs/2026-12-21-connection-chat-delivery-design.md)

## Global constraints

- Local branch from `09c7e1f2`. Keep two separate implementation commits. Preserve all reviewed refs, executables, evidence, and release files.
- No new dependencies or changes to wire formats, replay checks, identity verification, rate limits, consensus, storage formats, settlement, or public infrastructure.
- Keep at most four authenticated early packets. Require a fresh compatible version. Support reliable refresh with upgraded peers at both ends.
- Use the original message ID. Only authenticated Ack means Delivered. Preserve the four message retries, independent renewal, sender restart recovery, and direct-first relay. No unlock announcement.
- Run all checks from the workspace root in a loopback-only namespace with temporary state. Set `TMPDIR`, `TMP`, and `TEMP` to `$PWD/target/test-tmp` and set a separate `CARGO_TARGET_DIR`. Use `cargo test --offline --locked --lib --all-features` with the packages and filters below. Skip release automation and field state.

## Review focus

- A delayed losing confirmation or cleanup after a newer dial must leave the winner usable.
- A superseded command bridge must never send a stale version over the replacement.
- A failed desktop start must release the data directory and port without a wallet restart.
- A newly approved endpoint must not revive a frame that was queued before revocation.
- A message joining a shared establishment wait must not extend its deadline or consume another message's retries.

---

### Task 1: Shared connection recovery and desktop readiness

**Files:** `vtorrent-overlay/src/{holepunch,overlay,lib}.rs` own session arbitration, local event identity and delivery. Update event consumers in `vtorrent-overlay/src/relay.rs` and `vtorrent-rpc/src/handlers/chat.rs` if needed. `vtorrent-p2p/src/peer_manager.rs` owns listener binding and virtual registration. `vtorrent-node/src/node/{mod,peering,p2p,chat,chat_integration_tests}.rs` own the handshake, deadline and tests. `vtorrent-tauri/src/commands/{node,node/tests}.rs` own desktop readiness and counts. Check `vtorrent-daemon/src/sync_status.rs` for parity.

**Interfaces:** Keep `Overlay::connect` and `ChatOverlay` calls intact. Use an opaque local `ConnectionId` for the active session. Bind the bridge to `Overlay::send_on(&self, node_id: &str, id: ConnectionId, payload: &[u8]) -> Result<()>` and retire a matching route with `Overlay::disconnect_if_current(&self, node_id: &str, id: ConnectionId) -> bool`. Desktop calls `Node::bind_listener(&mut self) -> Result<()>` before starting services.

- [ ] Add the following failing cases beside the existing UDP, node and desktop tests. Reuse the real two-peer helpers, deterministic confirmation ordering, and temporary profile setup.

```rust
// cancelled_live_replacement_disconnects_and_recovers
assert!(!a.is_connected(&eb.node_id).await);
// delayed_crossed_confirmation_cannot_replace_the_winner
assert!(late_confirmation.is_err());
assert_eq!((received_by_a, received_by_b), (true, true));
// refreshed_peer_requires_one_fresh_version
assert_eq!((before_version, after_version, after_disconnect), (0, 1, 0));
// occupied_listener_never_publishes_a_running_node
assert!(first.is_err() && !status.running && state.node.lock().await.is_none());
```

- [ ] Run `-p vtorrent-overlay -p vtorrent-node -p vtorrent-tauri` with each new name. Record the old connection remaining live, the late confirmation accepted, stale counts or missing handshakes, and false desktop readiness.
- [ ] In `holepunch.rs`, retire the old route only after the first successful confirmation send to its socket. On failed completion or cancellation, notify the node without spawning another dial. Arbitrate crossed confirmations and invalidate overlapping losing handshakes on activation. Keep separate-socket and pre-confirm cancellation controls.
- [ ] In `overlay.rs`, publish the winner before staged packets. Associate lifecycle events with the local connection. Ignore old evictions and stale bridge sends. Exercise blocked publication, an interrupted first connection, later redial, and early packets `0..6` with `assert_eq!(staged, [0, 1, 2, 3]);`.
- [ ] In `peer_manager.rs` and `peering.rs`, register an unverified peer as connecting. Send version on the matching connection. Promote only on a valid version. Replace the same eligible identity after keepalive expiry. Balance events and retain rate state. In `mod.rs`, expire still-incomplete registrations at 30 seconds. Test bans, collisions, wrong versions, and `assert!(!overlay.disconnect_if_current(peer, old_id).await);` after a new connection.
- [ ] Reserve the actual socket in `PeerManager::bind_listener(&mut self) -> Result<()>`. Consume it in `start`, and release it on stop or failed startup. Call the node wrapper before worker launch. Track desktop peer heights by address and check host counts after repeated events. Retry after releasing the port, require a real protocol-5 handshake, lock and rebind.
- [ ] Run the four shared library suites with `-p vtorrent-overlay -p vtorrent-p2p -p vtorrent-node -p vtorrent-tauri`. Require zero failures. Exercise the daemon count tests and both mixed call directions. Record fresh version receipt independently of any cached flag.
- [ ] Commit only shared connection, host and related test paths as `Fix overlay replacement, version readiness and desktop listener startup`.

### Task 2: Chat authorization, establishment, and reassembly

**Files:** `vtorrent-chat/src/{engine,service,reassembly}.rs` own route identity, shared waits and fragments. `vtorrent-chat-runtime/src/{worker,transport}.rs` own authorized dispatch and the fake transport. Update `docs/chat.md` for the user-visible behavior.

**Interfaces:** Consume Task 1 through the existing `ChatTransport` direct dial and raw-frame relay. `ChatEngine::peer_endpoint_info(&self, overlay_node_id: &str) -> Option<ChatPeerEndpoint>` must resolve exactly one contact. Use `ChatEngine::active_establishment(&self, node_id: &str) -> Option<ChatRenewal<'_>>` for worker scheduling alongside `active_renewal`. Preserve `ChatService::has_pending_delivery` and `Reassembler::push`.

- [ ] Add regressions using the existing gated fake transport, `stale_pair`, `establish_pair`, and a full 8 KiB message. Keep one old fragment, renew at second 10, and deliver the final retry in reverse fragment order at second 15.

```rust
// queued_frames_stop_on_contact_revocation
assert_eq!((new_direct, new_relay), (0, 0));
// expired_session_has_one_shared_establishment_window
assert_eq!(requests, [0, 1, 3, 7]);
assert_eq!(failed_refreshes, [1, 7]);
assert_eq!((message.state, message.attempts), (DeliveryState::Unconfirmed, 0));
// renewed_final_retry_ignores_incomplete_original
assert_eq!((stored_copies, sender_state), (1, DeliveryState::Delivered));
```

- [ ] Run `-p vtorrent-chat -p vtorrent-chat-runtime` with each new name. Expect an extra send, a restarted wait, and zero complete copies respectively.
- [ ] Key partials by `(session_id, message_id)` within each peer. Test delayed old fragments, count and byte caps across sessions, expiry, in-session conflict, lost Ack, and deduplication across restart.
- [ ] Bind outbound frames to the current contact, identity, and endpoint. Cancel and drain affected tasks before acknowledging revocation. Revalidate after waits and before each network operation. Refuse ambiguous contact routes. Dial only a checked address. Preserve unrelated work, existing authenticated replies and fallback after direct failure.
- [ ] Bound the contact's establishment wait independently of session renewal. Share the original deadline with staggered messages. Reject an expired response before tick. End waiting messages at second 30. Keep the 1, 3, 7, 15 message schedule and the 3, 4, 6, 10 renewal schedule. Refresh cached connections for at most two seconds per eligible repeat.
- [ ] Test blocked and removed contacts, identity and endpoint changes, renewed consent, a different discovered LAN port, missing and duplicate routes, full handshake tables, stalled dials, late responses, sender restart and both relay outcomes. Require `assert_eq!(sent_after_reapproval, 0);` for old queued work and `assert_eq!(unrelated_deliveries, 1);`.
- [ ] Update the chat guide. Run both chat suites and the receiver-only unlock controls. Require one original-ID copy and an authenticated Ack. Verify exhausted history stays quiet on receiver unlock.
- [ ] Commit only the chat paths and guide as `Cancel revoked chat sends and bound session recovery across fragmented retries`.

### Final checks

- [ ] Run `cargo --offline --locked fmt --all -- --check`, `cargo clippy --offline --locked --workspace --all-targets --all-features -- -D warnings`, and `cargo test --offline --locked --workspace --all-features --no-fail-fast`. Require zero failures and account for ignored cases.
- [ ] Verify protected refs, lockfiles, committed paths and baseline evidence. Record any gaps. Keep the release check and packaged journeys for a clean final candidate. Obtain independent review before any integration decision.
