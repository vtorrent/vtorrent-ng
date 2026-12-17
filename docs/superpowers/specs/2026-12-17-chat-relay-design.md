# Outbound chat relay sending

Status: proposed for approval. Phase 2B-3, the final chat feature. No HTTP RPC route changes, daemon session changes, or chat wire/store changes.

## Intent

Let an online chat client send its existing encrypted chat frames through a third overlay peer when a direct overlay session to the contact cannot be established. Relaying stays best-effort and peer-to-peer: a third node forwards opaque chat frames between two peers that are each directly connected to it. It does not become a relay server, store-and-forward service, or a new delivery state.

The existing chat delivery contract is unchanged: `Pending` until the recipient's chat Ack arrives, then `Delivered`; after retries, `Unconfirmed`. A relay never sends an Ack or claims delivery.

## Scope

In scope:

- A chat-specific relay frame type in `vtorrent-overlay`, distinct from the existing legacy `RELAY_REQUEST`/`RELAY_FORWARD`/`RELAY_DECLINE` tags.
- Relay forwarding between two peers that both have direct active overlay sessions to the relay node.
- Outbound relay send API on `Overlay`/`ChatOverlay` with candidate selection and reply-route learning.
- Runtime/transport fallback after direct connection/send failure, while preserving endpoint-confirmation and access gates.
- Direct routing of validated relayed chat frames into the node's chat ingress.
- Relay rate limits, bounded route state, packet-size enforcement, and security tests.
- Documentation and the full release gate.

Not in scope:

- General relay support for non-chat overlay/P2P traffic, blockchain messages, or discovery. Existing legacy relay tags remain unchanged.
- A central/public relay service, static relay list, P2P TCP relay, or relay discovery protocol.
- Store-and-forward, offline delivery, delayed delivery, or delivery to an offline peer.
- New chat wire frames, store schema, message limits, thread/magnet fields, or RPC routes.
- A user-visible "delivered via relay" state or relay-availability field. Relay use is an implementation detail of the transport; only the recipient's chat Ack proves delivery.
- Anonymity. A relay learns source/target overlay node IDs, timing, and frame sizes. Tor/I2P remain separate transports.
- Changing the existing legacy relay protocol or using legacy relay frames for chat.

## Current limitations found

- `vtorrent-overlay/src/relay.rs` only handles inbound legacy relay packets and has no outbound send API.
- Existing `RELAY_FORWARD` handling decrypts with an established overlay session to the original sender. That session does not exist when hole punching failed, so the legacy path cannot carry chat in the case relay is needed.
- The legacy relay resolves the requester through the endpoint registry by UDP source address and forwards to a registry address. A strict symmetric NAT can use a different source port per destination, and the target must be actively reachable; this is not reliable for chat.
- The direct chat path fills the 1,200-byte overlay UDP budget: a 1,131-byte chat frame plus the `NetMessage` envelope and overlay DATA framing. A relayed packet must carry the raw inner chat frame without the 16-byte `NetMessage` envelope and add a 32-byte node ID: `1 + 32 + 1,131 = 1,164` bytes, which fits. Reusing the direct envelope would exceed the cap.

## Approach selected: chat-scoped relay through connected mutual peers

The relay node must have an active direct overlay session to both the sender and the target. The sender already has the relay's active session address; the relay resolves the sender from that active session address and resolves the target from its own active sessions. It forwards the opaque chat frame as raw UDP to the target's active session address, and the target accepts it only from a peer that is itself an active overlay session. This matches the existing overlay design principle that any connected peer can act as a relay without making one reachable peer dial arbitrary addresses.

Alternatives considered:

- **Overlay-native relayed sessions:** establish a relayed overlay session/handshake and make `Overlay::send` fall back transparently. Broader future value but a much larger overlay protocol/security change (relayed handshake, session migration, path loss, relay state) with higher regression risk for non-chat traffic. Rejected for this phase.
- **Dedicated/static relay servers or P2P TCP relay:** central infrastructure/trust concentration or identity mismatch. Rejected.

## Relay wire protocol

Add three overlay UDP tags alongside the existing tags (0x10–0x12 remain unchanged):

```
TAG_CHAT_RELAY_REQUEST  = 0x13
TAG_CHAT_RELAY_FORWARD  = 0x14
TAG_CHAT_RELAY_DECLINE  = 0x15
```

Wire formats:

```
REQUEST:  [0x13 | target_node_id(32) | chat_frame(1..=1131)]
FORWARD:  [0x14 | source_node_id(32) | chat_frame(1..=1131)]
DECLINE:  [0x15 | target_node_id(32)]
```

- `chat_frame` is the existing inner chat `OuterFrame` bytes (Noise handshake or Noise-encrypted transport frame), not a `NetMessage` envelope.
- `MAX_CHAT_RELAY_FRAME = 1_131` bytes, matching the chat wire `MAX_CHAT_FRAME`. Maximum RELAY_REQUEST/FORWARD packet is 1,164 bytes; maximum DECLINE is 33 bytes. Oversize, zero-length, wrong-tag, short/trailing, and zero or malformed node IDs are treated as malformed and dropped silently (no DECLINE). No relay-level fragmentation or retransmission; chat fragmentation/retries remain the only retry mechanism.
- Node IDs are raw 32-byte overlay public keys; hex encoding is only for event/log strings. A structurally valid REQUEST with a missing, self, or duplicate (target equals requester) target is declined to the connected requester; self-forwarding and zero/malformed targets are malformed and dropped silently.
- A relay never parses or modifies `chat_frame`; it forwards the bytes unchanged.
- Old clients ignore unknown overlay tags (existing unknown-tag behavior); direct chat remains unchanged. No chat wire version or `TransportFrame` change.

### Relay state, forwarding, and rate limits

`ChatRelayState` lives in `vtorrent-overlay/src/relay.rs` (or a focused submodule) and is shared by all `Overlay` clones for one node:

1. **Source validation (REQUEST):** resolve the sender only by matching the UDP source address to an active `HolePuncher` session. If no active session matches, drop silently (no decline to avoid reflection). Source node ID is the session's authenticated peer ID; the registry/address book is not used. Structural validation follows source validation; malformed packets (including zero target IDs) are dropped silently and consume no quota.
2. **Quota and target validation (REQUEST):** charge the per-source/global request quota immediately after source authentication and structural validation, before target resolution or any decline emission, so absent-target/self/duplicate requests consume request budget. Resolve `target_node_id` only from active `HolePuncher` sessions. If the target is not directly connected, or is the requester/self, send `CHAT_RELAY_DECLINE` to the connected requester and drop. Never dial or look up a registry endpoint for chat relay.
3. **Forwarding:** build `CHAT_RELAY_FORWARD` with the resolved source ID and unchanged `chat_frame`, send it raw to the target session's `remote_addr`, and send nothing else. No relay session record, content storage, or delivery receipt is kept. Send failure drops (or declines to requester when possible) without retrying at the relay; chat retries handle loss.
4. **Forward acceptance (target):** accept `CHAT_RELAY_FORWARD` only if the UDP source address matches an active overlay session (the relay). Validate length and frame size, rate-limit before queueing, derive `source_node_id`, update reply-route cache, and emit `OverlayEvent::RelayedChat { from_node_id: source_hex, payload: chat_frame }`. Unknown relay source, oversize, malformed, or rate-limited frames are dropped.
5. **Decline handling (requester):** accept `CHAT_RELAY_DECLINE` only from an active relay session; remove a matching learned route for that target if present; log a generic debug reason without payload/contact data. Chat message state is not changed by a decline.
6. **Rate limits:** per-source/requester frame and byte quotas plus relay-global quotas, using bounded per-node counters (e.g., 2,000 frames / 4 MiB per source per 60 seconds, 8,000 frames / 16 MiB globally per 60 seconds; counters bounded/evicted like existing relay quota maps). Relay quota exhaustion sends `CHAT_RELAY_DECLINE` to a connected requester (33 bytes, no amplification) and forwards nothing; malformed packets and unknown/non-connected sources are dropped silently. Target-side relayed-chat ingress enforces equivalent per-relay/global frame and byte limits in the overlay receive path before emitting `OverlayEvent::RelayedChat`; target-side quota drops are silent (no response per data frame). No payload is logged.
7. **Route cache:** target learns `source_node_id -> relay_node_id` when accepting a valid `CHAT_RELAY_FORWARD` from a connected relay. Cache TTL 10 minutes, maximum 1,024 entries, bounded eviction of expired/oldest entries. Only a connected relay route is usable; stale/disconnected routes are skipped. A decline removes a learned route only when both the target and the declining relay match that entry. Cache never stores chat content.

### Outbound API and candidate selection

Extend `HolePuncher` with narrow read-only session helpers used by the overlay relay layer: list connected `(node_id, remote_addr)`, look up a session address by node ID, look up a connected peer by socket address, and send a raw UDP datagram to an active session address. No registry lookup is added to the chat relay path.

`Overlay` exposes:

```rust
pub enum ChatRelayOutcome {
    Sent,
    Unavailable,
}

impl Overlay {
    pub async fn send_chat_relay(
        &self,
        target_node_id: &str,
        chat_frame: &[u8],
    ) -> Result<ChatRelayOutcome>;
}
```

- Validate `target_node_id` is a 32-byte lowercase-hex ID, not self, and `chat_frame.len()` is `1..=MAX_CHAT_RELAY_FRAME` (error for invalid input; no network send).
- Build candidates, capped at three total:
  1. A fresh learned route for the target whose relay is still connected, first.
  2. Fill remaining slots (up to three total) from connected overlay peers excluding the target, self, and duplicate relay, selected round-robin from a bounded atomic counter over the sorted connected peer IDs so load is spread.
- Fan out the same `CHAT_RELAY_REQUEST` to all selected candidates (one datagram each) using the target ID and raw chat frame, sent raw to each relay session's `remote_addr`. Return `Sent` if at least one datagram is accepted by the socket; return `Unavailable` if no candidate exists or all sends fail. Receiving peers may see duplicate chat frames through multiple relays; existing chat reassembly/dedupe/ack handles duplicates without duplicate storage or delivery claims. No per-relay ack is defined; chat Ack remains authoritative.
- A direct overlay session is never required between source and target; both only need an active session with at least one selected relay. Each relay receives at most one copy of a given send attempt; the target-side ingress quotas bound the resulting up-to-three-copy fan-out.
- Relay forwarding is enabled whenever the overlay is running, matching the existing default-on legacy relay behavior. It does not depend on whether the local chat profile is enabled or unlocked: a relay node forwards only opaque chat frames for other peers and does not need local chat keys. If a target's chat ingress is disabled, its node drops relayed chat frames.

`ChatOverlay` exposes a matching `send_chat_relay(target_node_id, chat_frame)` wrapper, and `OverlayTransport` implements a new `ChatTransport` method using the raw inner chat frame. Direct sends keep the existing `encode_chat_netmessage` envelope and direct `Overlay::send`.

## Runtime fallback behavior

Add to `ChatTransport`:

```rust
fn send_relayed<'a>(
    &'a self,
    target_node_id: &'a str,
    payload: Vec<u8>,
) -> BoxFuture<'a, std::result::Result<bool, String>>;
```

Default implementation returns `Ok(false)` so existing/test transports remain direct-only. `OverlayTransport::send_relayed` returns `true` when `send_chat_relay` reports `Sent`, `false` for `Unavailable`, and an error for invalid input/transport failure.

In the runtime dispatch task:

1. **Endpoint confirmation first:** preserve the existing local-endpoint gate. An outbound target with an unconfirmed local endpoint is dropped before any direct connect or relay send attempt. Relay must never bypass endpoint confirmation.
2. **Direct path first:** keep current connect (`endpoint` then known endpoint) and direct `send` behavior. If direct send succeeds, do not relay.
3. **Relay fallback:** if direct connection cannot be established or direct `send` fails, and the generation/access state is still current, call `transport.send_relayed(to_node_id, inner_frame)` with a bounded timeout (same 5-second timeout). A `true` result is one best-effort send attempt; a `false` result means no relay candidate and leaves the existing retry schedule intact. Relay attempts count as normal sends against chat frame/byte budgets; they do not change message IDs, retry delays, dedupe, Ack, rate-limit, or delivery state logic.
4. **Replies:** the relayed `OverlayEvent` enters chat ingress with the claimed source overlay ID; the chat engine authenticates the chat Noise handshake/transport and uses the normal route/contact binding. Replies use the learned relay route learned from the incoming relayed frame first, then fallback candidate selection.
5. **No false delivery:** relay `Sent`/`Unavailable` and `CHAT_RELAY_DECLINE` never mark a message `Delivered` or `Unconfirmed`. The recipient's chat Ack still marks `Delivered`; retries still end in `Unconfirmed`.
6. **Access/lifecycle:** lock, disable, eligibility loss, wallet switch, and overlay loss continue to drop the engine/sessions/retries and leave no relay work; local history/offline behavior is unchanged.

## Node ingress integration

Add a new overlay event variant (e.g. `OverlayEvent::RelayedChat { from_node_id: String, payload: Vec<u8> }`). In `vtorrent-node`:

- `OverlayEvent::RelayedChat` is routed only to the optional chat ingress channel, never to the P2P/chain handler and never through `decode_overlay_message`/`route_overlay_message`. Validate `payload.len() <= chat::MAX_CHAT_FRAME`, use `try_send` into the existing bounded chat queue, and drop with a generic debug message when disabled/full/oversize.
- Direct overlay `"chat"` NetMessage routing (`OverlayEvent::DataReceived` -> `decode_overlay_message` -> `route_overlay_message`) is unchanged for backward compatibility.
- The resulting `OverlayChatDatagram` uses `from_node_id` = claimed source overlay ID from `CHAT_RELAY_FORWARD`; chat Noise authenticates this binding. The relay node ID is not exposed to chat logic except through the overlay route cache.

## Security and privacy

- Relays see source/target overlay node IDs, frame sizes, timing, and encrypted chat bytes; they cannot read contacts, invitation tokens, thread/magnet labels, or message bodies because the chat Noise handshake/transport protects them. Relays can drop, delay, duplicate, or correlate traffic and are not trusted for availability; this is not anonymity.
- A relay cannot forge a sender or delivery: chat Noise IK verifies identity keys and replay windows, chat dedupe/retry handles duplicates, and only a recipient chat Ack marks `Delivered`.
- Relay forwarding accepts only active overlay session peers on both sides; it never dials registry/global endpoints, stores messages, or forwards non-chat payloads. Target ingress requires the sender relay to be an active overlay session and bounds/rate-limits before queueing.
- Relay requests are raw UDP and source identity is established by the active session address match, not a new signature; source spoofing can at most inject junk that chat Noise rejects or consume bounded relay quota. No new relay trust in chat keys or wallet data.
- No new chat metadata/payload logs; debug logs may include only generic outcomes and sizes/peer overlay IDs, never chat frame content, contact keys, invitation tokens, message bodies, thread labels, or magnet URIs.
- All existing holding/access gates, endpoint confirmation, local-only card rendering, and explicit Download rules remain unchanged.

## Tests

- **Overlay unit/wire tests:** exact REQUEST/FORWARD/DECLINE encodings and length limits (`1..=1131` payload, max 1,164 bytes); rejects short/oversize/self/zero/malformed IDs (zero/malformed requests and declines dropped silently without declines); request source must match an active session; absent/self/duplicate targets consume quota then decline; forwards opaque bytes unchanged to target active address; never dials registry; decline only to connected source; route cache learn/TTL/cap/expire/decline removal; candidate selection excludes target/self, learned route first, max three, round-robin spread, unavailable when none; per-source/global frame/byte quotas and bounded counters; forward acceptance only from active relay session; malformed/oversize/rate-limited forwards dropped; existing legacy relay tests unchanged.
- **Node ingress tests:** `RelayedChat` reaches chat ingress with claimed source when enabled and within max, drops oversize/disabled/full queue, never enters chain/P2P ingress; direct chat NetMessage path unchanged.
- **Runtime/transport tests:** direct success never calls relay; direct connect failure calls `send_relayed` with raw inner frame; relay `false`/error leaves message pending then unconfirmed; unconfirmed local endpoint calls neither direct connect nor relay; relay Ack marks Delivered; retry/restart/dedupe via relay; reply uses learned route then fallback; lock/disable/eligibility/overlay loss prevents relay sends. Fake transports verify call counts/arguments.
- **Real-overlay three-node integration:** three overlays A, relay R, target B with A-R and R-B direct sessions and no A-B direct session; chat request/accept, plain and structured magnet/thread message, Ack/Delivered, thread filtering, and reply all traverse R; capture relay-side frames to confirm opaque chat bytes and no plaintext/contact/body leakage; test decline/disconnect fallback and learned reply route; direct A-B connection still takes priority and does not relay. Keep existing Phase 2A/2B-1/2B-2 direct overlay tests green.
- **Regression:** all existing overlay/node/chat/runtime/Tauri/RPC tests and frontend tests stay green.

## Delivery

1. Overlay chat relay wire types, state/rate limits/route cache, session helpers, send API, and unit tests.
2. Node `RelayedChat` event ingress/routing and tests.
3. `ChatTransport`/`OverlayTransport` runtime fallback and tests.
4. Three-node real-overlay integration, docs updates (`docs/chat.md`, audit/docs), and full release gate.

After this phase, outbound relay sending is complete; remaining release work is the P0/testnet environment and soak items.
