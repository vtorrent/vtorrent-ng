# Outbound Chat Relay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Allow chat to fall back to best-effort outbound relay through up to three directly connected overlay peers when a direct route is unavailable, without changing chat wire/store/delivery semantics or trusting relays with plaintext.

**Architecture:** Add chat-scoped raw relay tags in `vtorrent-overlay` (`REQUEST`/`FORWARD`/`DECLINE`) that forward opaque inner chat frames between two peers each directly connected to the relay. Add a `RelayedChat` overlay event routed directly into node chat ingress, a `ChatTransport::send_relayed` hook, and runtime fallback after direct connect/send failure. Direct delivery remains preferred; only the recipient's chat Ack marks `Delivered`.

**Tech Stack:** Rust (edition 2021), tokio UDP/timers, `vtorrent-overlay`, `vtorrent-node`, `vtorrent-chat-runtime`, existing chat/runtime tests, Vitest unchanged.

**Spec:** [2026-12-17-chat-relay-design.md](../specs/2026-12-17-chat-relay-design.md)

## Global Constraints

- Work only on `feat/chat-relay-sending`; keep v2.0.0 frozen; do not push or merge without the user's choice.
- No new external dependencies; use workspace/path deps only. Do not add `vtorrent-torrent` to `vtorrent-chat`.
- Do not change chat wire format, store v3, message/thread/magnet validation, RPC routes, or existing direct chat delivery semantics. Existing legacy overlay relay tags `0x10`–`0x12` remain unchanged.
- New tags exactly: `TAG_CHAT_RELAY_REQUEST = 0x13`, `TAG_CHAT_RELAY_FORWARD = 0x14`, `TAG_CHAT_RELAY_DECLINE = 0x15`; frame `1..=1,131` bytes; packet max `1 + 32 + 1,131 = 1,164` bytes; no relay fragmentation/retransmission or `NetMessage` envelope.
- Relay forwarding only between peers with active direct overlay sessions to the relay: resolve source by active session address, target only from active sessions, never registry/dialing. Target accepts forwarded chat only from an active relay session. Relay forwarding runs whenever overlay runs, independent of local chat enabled/lock.
- Candidate fan-out: up to three total connected relays, learned reply route first, then round-robin sorted connected peers excluding target/self/duplicates. Send one REQUEST per candidate; return `Sent` if at least one datagram accepted, `Unavailable` otherwise. Duplicates are handled by chat reassembly/dedupe/ack.
- Relay and target ingress quotas: 2,000 frames / 4 MiB per source/relay per 60s and 8,000 frames / 16 MiB globally per 60s, bounded maps. Relay quota/target-missing declines connected requester with 33-byte DECLINE; malformed/unknown-source drops silently; target ingress quota drops silently. Route cache TTL 10 min, max 1,024 entries; decline removes only route matching target+declining relay.
- Runtime direct path first; relay fallback only after direct connect/send failure, after existing endpoint-confirmation gate. Unconfirmed local endpoints must never relay. Relay never changes Pending/Delivered/Unconfirmed transitions; only recipient chat Ack marks Delivered. Lock/disable/eligibility/overlay loss drops engine/work.
- Relay sees only encrypted chat frames and metadata (source/target overlay IDs, timing, sizes); no plaintext/contact/token/thread/magnet content in relay payloads/logs/errors. No new user-visible delivery/relay status field.
- Use TMPDIR/TMP/TEMP under `$PWD/target/test-tmp` for cargo (mkdir -p first; `/tmp` nearly full). Format/clippy clean; comments minimal/public doc comments only.

## Review Focus

1. **Relay security/abuse boundaries** (unknown/spoofed source, non-connected target/relay, oversize/malformed/short/trailing packets, quota exhaustion, route cache poisoning via non-relay forward): only active connected sessions may request/forward; declines never amplify; no registry dialing, no chain/P2P ingress, no payload logging; bounded caches/counters. Tests in Tasks 1–4.
2. **Delivery correctness and no false claims** (direct success no relay; direct failure fallback; relay Unavailable/decline; duplicate fan-out; Ack/retry/restart; unconfirmed after retries): relay attempts never mark Delivered/Unconfirmed early, duplicates don't store twice or double-notify, direct route stays preferred. Tests in Tasks 3–4.
3. **Endpoint/access confirmation gating** (unconfirmed local contact, confirmed local/global/no endpoint, lock/disable/eligibility/overlay loss): unconfirmed local endpoint sends neither direct nor relayed frames; no relay bypasses holding/access or dials a local endpoint from relay node. Tests in Tasks 3–4.
4. **Packet-size and network framing** (max 1,131-byte chat frame, raw no-NetMessage relay envelope, `1+32+1,131=1,164 <= 1,200`, node direct chat NetMessage unchanged): exact max accepted, 1,132/oversize rejected, no fragmentation/retransmission at relay, direct path compatibility preserved. Tests in Tasks 1, 2, 4.
5. **Reply route learning and fallback** (learn only from active relay forward, TTL/cap/eviction, decline removes only matching relay, disconnected/stale route skipped, learned route first then fallback, relay default-on when local chat disabled): replies reach original sender through learned relay and fall back safely when unavailable. Tests in Tasks 1, 3, 4.

---

### Task 1: Overlay chat relay protocol, state, and send API

**Files:**
- Modify: `vtorrent-overlay/src/relay.rs` (chat relay tags/constants, `ChatRelayOutcome`, `ChatRelayState`, parsing/build helpers, quotas/routes/forwarding, tests; preserve legacy tags/engine)
- Modify: `vtorrent-overlay/src/holepunch.rs` (`pub(crate) async fn session_snapshot(&self) -> HashMap<String, SocketAddr>` or equivalent; tests for snapshot)
- Modify: `vtorrent-overlay/src/overlay.rs` (`OverlayEvent::RelayedChat`, `chat_relay` field, new tag handling in receive_loop, `Overlay::send_chat_relay`, maintenance prune, tests)
- Modify: `vtorrent-overlay/src/lib.rs` (export `ChatRelayOutcome` and new constants/tags as needed)
- Test: inline `relay.rs`/`overlay.rs` tests using bound loopback UDP sockets and session snapshot maps

**Interfaces:**
- Consumes: `HolePuncher::session_snapshot`, `Overlay` socket/event channel, existing `RelayEngine`/legacy relay tests, `Overlay::keypair.node_id()`.
- Produces:
```rust
pub const TAG_CHAT_RELAY_REQUEST: u8 = 0x13;
pub const TAG_CHAT_RELAY_FORWARD: u8 = 0x14;
pub const TAG_CHAT_RELAY_DECLINE: u8 = 0x15;
pub const MAX_CHAT_RELAY_FRAME: usize = 1_131;
pub const MAX_CHAT_RELAY_PACKET: usize = 1 + 32 + MAX_CHAT_RELAY_FRAME; // 1_164
pub const CHAT_RELAY_MAX_CANDIDATES: usize = 3;
pub const CHAT_RELAY_ROUTE_TTL_SECS: u64 = 600;
pub const CHAT_RELAY_MAX_ROUTES: usize = 1_024;
pub const CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE: u32 = 2_000;
pub const CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE: u64 = 4 * 1024 * 1024;
pub const CHAT_RELAY_FRAMES_GLOBAL_PER_MINUTE: u32 = 8_000;
pub const CHAT_RELAY_BYTES_GLOBAL_PER_MINUTE: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRelayOutcome { Sent, Unavailable }

// overlay.rs
#[derive(Debug, Clone)]
pub enum OverlayEvent {
    PeerConnected(Endpoint),
    PeerDisconnected(String),
    ExternalAddrDiscovered(SocketAddr),
    DataReceived { from_node_id: String, payload: Vec<u8> },
    RelayedChat { from_node_id: String, payload: Vec<u8> },
}
impl Overlay {
    pub async fn send_chat_relay(
        &self,
        target_node_id: &str,
        chat_frame: &[u8],
    ) -> Result<ChatRelayOutcome>;
}
```
- `HolePuncher` adds `pub(crate) async fn session_snapshot(&self) -> std::collections::HashMap<String, std::net::SocketAddr>` mapping active node ID -> `remote_addr`; no new public API needed outside overlay.
- `ChatRelayState` (crate-internal) owns socket, route cache (`target_id -> (relay_id, expires_at)`), and bounded per-node/global rate windows; helpers operate on a `&HashMap<String, SocketAddr>` snapshot supplied by `Overlay`:
  - `send(sessions, self_id, target_id, frame) -> Result<ChatRelayOutcome>`
  - `handle_request(sessions, self_id, from, data) -> Result<()>`
  - `handle_forward(sessions, self_id, from, data, event_tx) -> Result<()>`
  - `handle_decline(sessions, from, data) -> Result<()>`
  - `prune()`
- Wire parsing/builders enforce exact tags/lengths; invalid target ID not 64 lowercase hex/32 bytes, self target, empty/oversize frame, malformed/short/trailing decline/request/forward rejected. No payload parsing/logging.
- `send`: validate target != self; snapshot connected sessions; learned fresh route whose relay is in snapshot first; fill up to 3 total with connected peers excluding target/self/duplicates, round-robin using bounded atomic counter; send `REQUEST` to each candidate's `remote_addr`; return `Sent` if >=1 send_to succeeded else `Unavailable`.
- `handle_request`: resolve source by `sessions` addr == `from` (unknown -> drop silently); resolve target by session map; if missing/self/duplicate -> send `DECLINE` to `from`; check per-source + global frame/byte quota (exceeded -> `DECLINE`, no forward); build `FORWARD` with source ID/frame and send to target active `remote_addr`; send failure -> decline requester if possible; no stored session/content.
- `handle_forward`: require `from` matches active relay session in snapshot else drop; check target ingress per-relay/global quota (exceeded -> silent drop); reject source == self/zero; update route cache source->relay if accepted; emit `RelayedChat` via bounded event channel (try_send/drop when full; update route only if frame accepted); no chain dispatch.
- `handle_decline`: require active relay session at `from`; parse target ID; remove route only if entry target matches and relay_id == decliner; generic debug only.
- receive_loop handles tags before legacy match (or in match) using `puncher.session_snapshot().await`, and maintenance calls `chat_relay.prune()`. Existing legacy `RelayEngine` behavior unchanged; update exhaustive `OverlayEvent` matches in overlay/node tests.

- [ ] **Step 1: Write failing overlay relay tests**
```rust
chat_relay_request_forward_decline_wire_bounds:
  // exact encodings/lengths; max frame 1131 -> 1164 packet; empty/1132/oversize/short/trailing/self/zero/bad-id rejected.
chat_relay_forwards_only_between_active_sessions_and_requires_raw_frame:
  // sessions map A<->R, B<->R; REQUEST from A addr target B => R sends FORWARD to B addr with A id + identical frame;
  // unknown source addr / target not connected / target self => no forward; connected requester target-missing gets 33-byte DECLINE;
  // never dials registry/unknown addresses.
chat_relay_candidate_fanout_and_route_cache:
  // learned route first then up to 3 total sorted round-robin; excludes target/self/duplicates; zero candidates => Unavailable;
  // fan-out sends one REQUEST per candidate; route cache TTL/cap/eviction; decline removes only matching target+relay;
  // stale/disconnected learned route skipped.
chat_relay_quotas_and_forward_acceptance:
  // per-source/global frame+byte limits; over-quota request gets DECLINE/no forward; over-quota forward drops silently;
  // non-active-relay FORWARD source dropped before event; oversize/empty forward dropped; event RelayedChat has source id+opaque payload;
  // route cache updated only on accepted forward; active relay forward with full event channel drops.
chat_relay_default_on_legacy_untouched:
  // ChatRelayState forwarding has no local chat-enabled input; legacy RelayEngine request/session tests remain unchanged;
  // Overlay::send_chat_relay invalid target/frame returns error and performs no send.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-overlay`
Expected: FAIL because new tags/state/method/event do not exist.

- [ ] **Step 3: Implement overlay chat relay**
Implement `ChatRelayState` in `relay.rs` with helpers/state/quotas/routes; add `session_snapshot`; wire receive_loop tags and `Overlay::send_chat_relay`; add `RelayedChat` event; export needed types/constants. Use bounded maps with eviction (no unbounded maps); never log payload/contact/chat content; generic debug only. Preserve legacy tags/quotas/sessions.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2. Expected: PASS, existing overlay relay/holepunch tests green.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-overlay/src/relay.rs vtorrent-overlay/src/holepunch.rs vtorrent-overlay/src/overlay.rs vtorrent-overlay/src/lib.rs
git commit -m "feat(overlay): add chat relay forwarding and send API"
```

---

### Task 2: Node relayed-chat ingress routing

**Files:**
- Modify: `vtorrent-node/src/node/chat.rs` (add raw relayed-chat queue helper; expose `ChatOverlay::send_chat_relay` wrapper; reuse bounded queue logic)
- Modify: `vtorrent-node/src/node/mod.rs` (handle `OverlayEvent::RelayedChat` in overlay event bridge; route only to chat ingress)
- Modify: `vtorrent-node/src/node/chat_integration_tests.rs` (direct relayed-chat ingress/routing tests if appropriate)
- Test: inline `node/chat.rs` + `node/mod.rs` tests (or chat_integration_tests)

**Interfaces:**
- Consumes: Task 1 `OverlayEvent::RelayedChat { from_node_id, payload }`, `Overlay::send_chat_relay`, `ChatRelayOutcome`.
- Produces:
```rust
// node/chat.rs
pub(crate) fn queue_relayed_chat(
    from_node_id: String,
    payload: Vec<u8>,
    chat_tx: Option<&mpsc::Sender<OverlayChatDatagram>>,
);
impl ChatOverlay {
    pub async fn send_chat_relay(
        &self,
        node_id: &str,
        frame: &[u8],
    ) -> Result<bool>; // true = Sent, false = Unavailable; errors mapped like other ChatOverlay methods
}
```
- `queue_relayed_chat`: if payload empty or > `MAX_CHAT_FRAME` or chat disabled -> drop (generic debug, no payload); otherwise `try_send(OverlayChatDatagram { from_node_id, payload })` into bounded chat queue; full/closed drops with existing generic debug style; never touches chain/P2P ingress. `route_overlay_message` direct chat path can share the same bounded enqueue helper after `decode_chat_netmessage`/NetMessage max check (keep direct behavior identical).
- Node event bridge in `node/mod.rs`: match `OverlayEvent::RelayedChat { from_node_id, payload }`, call `chat::queue_relayed_chat(from_node_id, payload, chat_tx.as_ref())`, `continue` (no `decode_overlay_message`, no overlay ingress send). Direct `DataReceived` path unchanged.
- `ChatOverlay::send_chat_relay`: call `self.overlay.send_chat_relay(node_id, frame).await`, map `NodeError` like `send`, return bool (`Sent` true / `Unavailable` false). Ensure `ChatRelayOutcome` accessible/re-exported in node (via vtorrent-overlay type or match).
- Tests:
```rust
relayed_chat_routes_only_to_chat_ingress_with_source_id:
  // valid frame with chat_tx => receiver gets OverlayChatDatagram{from_node_id: claimed source, payload identical};
  // chain ingress channel remains empty (no OverlayIngress::Message).
relayed_chat_drops_when_disabled_oversize_empty_or_full:
  // chat_tx None -> drop; payload len 1132/0 -> drop; full queue -> drop without panicking/blocking.
direct_chat_netmessage_routing_still_works:
  // existing direct chat route test remains green; helper doesn't alter direct path.
send_chat_relay_wrapper_maps_outcome_and_errors:
  // invalid frame/nonexistent target behavior maps safely; no payload logging.
```
- [ ] **Step 1: Write failing node ingress tests** (assertions above; existing direct chat tests stay).
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-node chat`
Expected: FAIL because `RelayedChat` variant/helper/wrapper absent.

- [ ] **Step 3: Implement node routing/wrapper.**
- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `cargo test -p vtorrent-node` with TMP env. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/node/chat.rs vtorrent-node/src/node/mod.rs vtorrent-node/src/node/chat_integration_tests.rs
git commit -m "feat(chat): route relayed chat frames into node ingress"
```

---

### Task 3: ChatTransport relay hook and runtime fallback

**Files:**
- Modify: `vtorrent-chat-runtime/src/transport.rs` (`ChatTransport::send_relayed` default, `OverlayTransport` implementation)
- Modify: `vtorrent-chat-runtime/src/worker.rs` (dispatch direct-first then relay fallback; endpoint confirmation gate; tests)
- Test: inline runtime transport/worker tests; existing Tauri/RPC runtime tests stay green

**Interfaces:**
- Consumes: Task 2 `ChatOverlay::send_chat_relay`, existing `ChatTransport`/`Worker::dispatch`, `Outbound` fields, `is_global_endpoint`.
- Produces:
```rust
// transport.rs
pub trait ChatTransport: Send + Sync {
    // existing methods unchanged...
    fn send_relayed<'a>(
        &'a self,
        _target_node_id: &'a str,
        _payload: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }
}
impl ChatTransport for OverlayTransport {
    fn send_relayed<'a>(&'a self, target_node_id: &'a str, payload: Vec<u8>)
        -> BoxFuture<'a, std::result::Result<bool, String>>;
    // calls self.overlay.send_chat_relay(target_node_id, &payload) on raw inner chat frame; maps Err to string
}
```
- Worker dispatch behavior:
  - Keep early endpoint-confirmation gate: `endpoint_gate_ok = match outbound.endpoint { Some(ep) => outbound.endpoint_confirmed || is_global_endpoint(ep), None => outbound.endpoint_confirmed }`; if `!endpoint_gate_ok` return before any direct connect/send/relay (preserves unconfirmed local endpoint suppression). Existing known-endpoint local check remains.
  - Try direct path as existing: if already connected or connect/handshake succeeds, call `transport.send` with direct payload (bounded 5s). If direct `send` succeeds, return without relay.
  - If direct connection/send fails and generation unchanged, call `transport.send_relayed(to_node_id, raw_inner_frame)` with 5s timeout. Raw payload is the chat frame bytes from ChatEngine (not NetMessage); ignore false/error for delivery state (retry schedule handles Unconfirmed). Ensure payload preserved for fallback when direct attempt fails.
  - Do not call `send_relayed` if endpoint gate rejected, overlay/transport absent, generation changed, or direct succeeded. No changes to ack/retry/dedupe/rate-limit/store logic or message state transitions.
- Tests:
```rust
direct_send_success_does_not_call_relay:
  // FakeTransport connected true/send Ok; send_relayed call count 0; direct payload is encode_chat_netmessage wrapped.
direct_failure_falls_back_to_relay_with_raw_frame:
  // FakeTransport not connected/connect fails; send_relayed called once with raw chat inner frame (no NetMessage envelope);
  // true result is one attempt; false/error leaves message pending/retry/unconfirmed behavior unchanged.
unconfirmed_local_endpoint_never_connects_or_relays:
  // local endpoint + endpoint_confirmed false => neither connect nor send_relayed called;
  // confirmed local/global/no-endpoint contact allowed to relay after direct failure.
relay_failure_retries_and_unconfirmed:
  // send_relayed false repeatedly; tick retry schedule unchanged (1/2/4/8s), final state Unconfirmed, no fake Delivered.
relayed_ack_still_marks_delivered:
  // inbound Ack path unchanged; sender message becomes Delivered only after Ack.
```
- [ ] **Step 1: Write failing runtime transport/worker tests** (assertions above; preserve existing worker tests and FakeTransport default direct-only).
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat-runtime`
Expected: FAIL because `send_relayed`/fallback/OverlayTransport impl missing.

- [ ] **Step 3: Implement transport hook and worker dispatch fallback.**
- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2, plus `cargo test -p vtorrent-chat-runtime` and `cargo test -p vtorrent-tauri chat_runtime::tests commands::chat::tests` with TMP env. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-chat-runtime/src/transport.rs vtorrent-chat-runtime/src/worker.rs
git commit -m "feat(chat): fall back to relay when direct chat send fails"
```

---

### Task 4: Real-overlay three-node integration and direct-priority proof

**Files:**
- Modify: `vtorrent-rpc/Cargo.toml` (if needed dev-deps; `vtorrent-overlay` already dev-dep from Phase 2B-2; use existing)
- Test: add three-node relay integration test in `vtorrent-rpc/src/handlers/chat.rs` tests (reuse existing real-overlay test helpers/temp data/RpcChatHost/runtime setup; add a `DirectBlockedTransport` test wrapper or equivalent)
- Test: extend `vtorrent-node/src/node/chat_integration_tests.rs` or keep existing direct real-overlay engine test green; add focused overlay relay three-node test if needed for direct capture

**Interfaces:**
- Consumes: Task 1 `Overlay::send_chat_relay`/`RelayedChat`, Task 2 `ChatOverlay::send_chat_relay`/node ingress behavior (test can bridge `OverlayEvent::RelayedChat` to runtime `chat_rx` similarly to existing `DataReceived` forwarding), Task 3 `ChatTransport::send_relayed`/worker fallback.
- Produces: no production API beyond Task 1–3; test harness may add a test-only `ChatTransport` wrapper implementing direct-block and delegating relay to real `OverlayTransport`, plus event forwarding for `OverlayEvent::RelayedChat`.

- [ ] **Step 1: Write failing three-node real-overlay test**
```rust
shared_runtime_two_clients_relay_structured_thread_through_third_overlay:
  // Start 3 real Overlays A, R, B (temp keyfiles, ephemeral loopback UDP).
  // Connect A<->R and R<->B direct overlay sessions; leave A and B not directly connected.
  // Start RpcChatHost runtimes A and B with DirectBlockedTransport wrappers blocking direct ops to each other
  // while delegating send_relayed to their real OverlayTransport; forward OverlayEvent::DataReceived and RelayedChat
  // to runtime chat_rx with correct from_node_id; relay R runs its real Overlay receive loop (default-on forwarding).
  // Enable A/B, import B QR into A/confirm local endpoint/request/accept; send structured torrent thread + magnet + body
  // from A; assert B receives matching body/thread/magnet in filtered thread list, A becomes Delivered after Ack;
  // send reply B->A and assert learned relay route works; assert captured relayed frame bytes do not contain plaintext
  // body/thread/magnet strings (opaque Noise bytes), no duplicate stored messages; direct-block wrapper proves fallback.
  // Relay unavailable/decline: remove/disconnect R or use a transport wrapper returning false; send another message from A
  // and assert it stays Pending/does not become Delivered (bounded observation; no false delivery).
```
- [ ] **Step 2: Run focused test to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc shared_runtime_two_clients_relay_structured_thread_through_third_overlay -- --nocapture`
Expected: FAIL before relay wiring works (no relay event/frames).

- [ ] **Step 3: Implement test harness/forwarding; fix any integration wiring issue found (production only if required by spec, no behavior expansion).**
- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `cargo test -p vtorrent-node chat_integration_tests` and existing Phase 2B-2 RPC real-overlay tests with TMP env. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/handlers/chat.rs vtorrent-node/src/node/chat_integration_tests.rs
git commit -m "test(chat): exercise three-node relay over real overlay"
```

---

### Task 5: Documentation and full release gate

**Files:**
- Modify: `docs/chat.md`
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`
- Modify: `docs/superpowers/specs/2026-12-15-chat-design.md` (status note only)
- Modify: `docs/superpowers/specs/2026-12-16-chat-wire-design.md` only if documenting overlay relay tags/link is needed (no chat wire changes)

- [ ] **Step 1: Update docs**
  - `docs/chat.md`: mark Phase 2B-3 relay implemented; document direct-first, connected mutual relay peer requirement, up to 3 fan-out, reply route learning, raw chat frame size 1,164 bytes/1,200 cap, relay sees encrypted frames+metadata (no anonymity; can drop/delay/correlate), best-effort/no store-and-forward, relay forwarding default-on whenever overlay runs, relay/target quotas, no new delivery state, endpoint confirmation/access gates unchanged, manual test with three nodes/forced direct block and relay unavailable/unconfirmed behavior; update "What is not available" to remove automatic outbound relay sending (keep groups/offline/attachments/etc); update related links.
  - `docs/torrent-testnet-audit-2026-12-14.md`: Messaging/Encrypted direct messages/Contact/Threads rows and Phase 2B summaries reflect Phase 2B-3 landed; only public internet/NAT field evidence remains for chat (outbound relay sending landed); note relay limits/metadata.
  - `docs/superpowers/specs/2026-12-15-chat-design.md`: status line says Phase 2B-3 implemented; do not rewrite history.
- [ ] **Step 2: Commit docs**

```bash
git add docs/chat.md docs/torrent-testnet-audit-2026-12-14.md docs/superpowers/specs/2026-12-15-chat-design.md docs/superpowers/specs/2026-12-16-chat-wire-design.md
git commit -m "docs(chat): document outbound relay sending"
```

- [ ] **Step 3: Run full release gate on clean tree**

```bash
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Expected: `result=ok`, fmt/clippy clean, audit consumer `x25519-dalek v2` only, workspace tests, frontend 206+, torrent-tools, desktop E2E 2/2, `.deb` verified. Rebuild frontend dist first if stale. Record exact commit/size/SHA-256/limitations honestly; if code failure, report BLOCKED for fix routing.
- [ ] **Step 4: Final review handoff**

Whole-branch review against spec+plan; fix load-bearing findings in one wave + scoped re-review; re-run full gate if code changed. Do not push/merge without user choice.
