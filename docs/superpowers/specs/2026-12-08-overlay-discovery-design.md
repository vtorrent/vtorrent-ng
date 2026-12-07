# Overlay fleet discovery: DHT rendezvous, PEX, and GitHub seeds

**Status: proposed 2026-12-08.** Scope: make the overlay handshake reachable in
a fleet by wiring endpoint publication, discovery, and outgoing punches.

## Intent

The hybrid handshake works, but the node only accepts incoming punches. It
never calls `Overlay::connect`, never publishes its overlay endpoint, and does
not consume the overlay endpoint extension already defined in
`vtorrent-overlay/src/rendezvous.rs`. A fleet therefore never starts an overlay
session.

This slice adds three discovery sources and one connect scheduler:

- **DHT rendezvous:** a dedicated overlay info-hash under BEP-5 `get_peers` /
  `announce_peer`. It returns candidate UDP endpoints; the handshake learns the
  peer's node ID.
- **PEX:** a new `overlayaddr` P2P message carries a bounded list of overlay
  endpoint strings.
- **GitHub seed list:** the existing `bootstrap/peers.txt` parser already
  understands `<ip>:<port>/<node_id_hex>`; the node uses those endpoints at
  startup.

The node deduplicates candidates, rate-limits attempts, backs off failures, and
only emits `PeerConnected` through the existing authenticated overlay event
path.

## Goals

- Publish our overlay endpoint after STUN and send it to peers.
- Learn overlay endpoints from `overlayaddr` and the GitHub seed list.
- Announce the overlay UDP port under a dedicated DHT info-hash and query it
  for candidate endpoints.
- Add the responder's static key to ACK_V2 so a DHT candidate can be punched
  without knowing its node ID in advance.
- Keep known-node handshakes strict: if the endpoint's `node_id` is known, the
  ACK's static key must match it.
- Keep all candidate state bounded and expire stale entries.
- Leave `overlay.key`, ChaCha20-Poly1305, and the hybrid session KDF unchanged.

## Non-goals

- BEP-44 mutable/immutable DHT records. B1b uses BEP-5 rendezvous only; the
  node ID is learned from the handshake, so no signed value store or new
  overlay signing identity is needed.
- Changing the overlay node identity or `overlay.key` format.
- Post-quantum overlay authentication; X25519 still authenticates.
- Full DHT server/routing-table maintenance; the existing bootstrap client is
  reused.
- Relay, torrent DHT, or P2P address-book policy changes.
- The 168-hour soak itself.

## Constraints

- ACK_V2 gains `static_r` (32 bytes):
  `[tag(1) | static_r(32) | eph_r(32) | mlkem_ek(1184) | mac1(32)]` = 1281
  bytes, still under the 1500-byte UDP MTU.
- `mac1` binds `static_r` explicitly. A known `Endpoint.node_id` must equal
  `hex(static_r)`; a DHT candidate has no expected node ID and accepts the
  proven static key as the new node ID.
- The overlay binds UDP **22526** by default (the same number as P2P TCP),
  configurable through the node/overlay config. A fixed port keeps published
  endpoints valid across restarts and makes the GitHub line
  `<ip>:22526/<node_id_hex>` meaningful. If the port is unavailable, overlay
  startup fails and logs it rather than silently binding an ephemeral port.
- The overlay DHT info-hash is `SHA1("vtorrent-overlay-v1")` (20 bytes),
  distinct from the P2P and torrent info-hashes. The overlay UDP port is
  announced with `implied_port=0` so the router records the supplied port, not
  the DHT client's ephemeral source port. The overlay external address must be
  known.
- `overlayaddr` is a new P2P command. Payload:
  `OverlayAddrMsg { endpoints: Vec<String> }`, where each string is
  `Endpoint::to_wire()`. At most 16 endpoints per message; at most 64 learned
  endpoints retained.
- The GitHub seed parser accepts the existing `<ip>:<port>/<node_id_hex>`
  lines and returns an `Endpoint` when the node ID is present.
- The connect scheduler allows at most 8 concurrent punches, retries failures
  with 1 min / 5 min / 30 min backoff, and never punches our own node ID or an
  endpoint already connected. A self-punch must be rejected on both sides:
  `connect_candidate` aborts if the ACK's static key is our own, and
  `handle_punch` rejects a PUNCH whose `static_i` is our own key.
- Known-endpoint candidates carry provenance. Manual/GitHub entries outrank
  PEX, which outranks DHT; a lower-ranked source cannot overwrite a higher-ranked
  `node_id → addr` mapping. An ACK `static_r` mismatch for a known endpoint
  evicts that candidate instead of retrying the poisoned address forever.
- All new candidate state is bounded (64 endpoints, 128 unknown addresses) and
  expires after 1 hour without a refresh.
- The P2P `addr` handler's JSON-only bug is fixed separately only as needed for
  `overlayaddr`; this slice uses `encode_for_peer`/`decode_for_peer` for the new
  command and does not change `addr` semantics.

## Approaches considered

1. **BEP-44 signed value store.** Store `node_id@addr` as a mutable DHT item.
   Requires a signing identity, `overlay.key`/node-ID migration, bencode
   put/get, sequence/CAS handling, and a new DHT record review. This is a
   separate project.
2. **BEP-5 overlay rendezvous (chosen).** Announce the overlay UDP port under a
   dedicated info-hash. `get_peers` returns candidate IP:port endpoints. Add
   `static_r` to ACK_V2 so the handshake proves and learns the node ID. This
   still uses DHT + PEX + GitHub, keeps the existing identity, and reuses the
   existing DHT client.
3. **PEX + GitHub only.** Smallest and already enough for a connected fleet,
   but no DHT bootstrap when no P2P link exists. Kept as a fallback source, not
   the whole design.

Option 2 was selected: all three sources, no identity migration, and no BEP-44
implementation.

## Wire changes

### ACK_V2

```text
ACK_V2 [tag(1) | static_r(32) | eph_r(32) | mlkem_ek(1184) | mac1(32)]
       1281 bytes
```

Initiator transcript:

```text
k1 = DH(static_r_secret, eph_i)
mac1 = H("vt-overlay-mac1-v2" || k1 || static_i || eph_i || eph_r ||
         static_r || mlkem_ek_r)
```

Known endpoint: verify `static_r == expected node_id` and `mac1`.
Unknown candidate: verify `mac1`; the proven `static_r` becomes the node ID.

### `overlayaddr`

```text
command: "overlayaddr"
payload: OverlayAddrMsg { endpoints: Vec<String> }  (bincode/JSON per peer)
```

The node sends its own endpoint plus up to 15 fresh known endpoints after a
peer handshake and at most once every 10 minutes per peer. The receiver parses
`Endpoint::from_wire`, ignores its own node ID, and enqueues candidates.

## DHT rendezvous

- `vtorrent-p2p/src/dht.rs` gains a parameterized info-hash:
  - `DhtBootstrap::with_infohash(NodeId)`.
  - `discover_peers_for(infohash) -> Vec<SocketAddr>` (does not rewrite the
    returned ports to `DEFAULT_PORT`; the overlay port is the advertised one).
  - `announce_for(infohash, port)` with `implied_port=0` and the supplied port.
  - The existing `discover_peers()`/`announce()` delegate to the vTorrent P2P
    info-hash for compatibility, with the same `implied_port=0` correction.
- The node announces the overlay external UDP port under the overlay info-hash
  every 30 minutes when `overlay.our_endpoint()` has an external address.
- The node queries the overlay info-hash every 5 minutes and enqueues at most
  8 new candidate addresses per round.
- The DHT returns addresses only; the unknown-ACK path learns the node ID. A
  candidate that never answers or fails `mac1` is backed off and expires.

## GitHub seeds

- Add `discover_overlay_endpoints_via_github() -> Vec<Endpoint>` with its own
  `parse_github_peer_line` path (`discover_peers_via_github` uses
  `parse_peers_txt`, which drops `/node_id` lines and returns on the first
  non-empty URL).
- The node enqueues those endpoints at startup. Lines without a node ID remain
  P2P-only and are not overlay candidates.
- Seed data is an operator step: the fleet writes
  `<public-ip>:22526/<overlay-node-id>` lines after the overlay keys exist.
  The parser and a fixture test are in scope; populating production seed lines
  is not, so an empty list is the expected state until the operator adds them.

## Connect scheduler

A single node-owned scheduler keeps candidate state and spawns punches:

```text
CandidateKey = Known(node_id) | Unknown(SocketAddr)
Candidate { endpoint: Option<Endpoint>, addr: SocketAddr, last_attempt,
            failures, expires_at }
```

- On a new candidate, upsert by node ID (known) or address (unknown).
- Every 10 seconds, pick up to 8 candidates whose backoff has elapsed, skip
  self/already-connected/in-flight entries, and spawn a punch task.
- Known candidates call `Overlay::connect`; unknown candidates call a new
  `Overlay::connect_candidate(addr)` that uses the static key from ACK_V2 and
  returns the learned `Endpoint`.
- On success, the overlay event path already emits `PeerConnected`; the
  scheduler removes the candidate. On failure, increment failures and set the
  next backoff.
- Candidates with no refresh for 1 hour are dropped. Known endpoints from PEX
  refresh the TTL; DHT addresses are refreshed by re-query.

## Tests

- ACK_V2 static key: known endpoint mismatch is rejected; unknown candidate
  learns the node ID and both sides derive the same session key.
- `overlayaddr` round-trip, size cap, self-ignore, duplicate dedupe.
- GitHub parser returns an `Endpoint` only for lines with a node ID.
- DHT info-hash derivation is distinct from P2P/torrent; query/announce builders
  use the overlay info-hash.
- Scheduler: backoff, concurrency cap, self-skip, connected-skip, expiry.
- Two-socket UDP: unknown-candidate punch succeeds and emits `PeerConnected`.
- Existing overlay handshake/tamper/degenerate tests still pass.

## Rollout

All nodes need the new `overlayaddr` command and ACK_V2 layout; this is a hard
cut with the already-hard-cut V2 handshake. The fleet image is rebuilt and the
digest recorded.

The 168-hour stage-5 soak remains **isolated** (`--isolated --no-dht`) and does
not exercise DHT/PEX/GitHub discovery. Discovery is verified by the unit and
two-socket tests plus a separate multi-host smoke run outside the isolated
soak fleet; the soak evidence stays isolated as before. PEX works as soon as
one P2P peer is connected in the smoke run.

## Risks

- **DHT poisoning / reflection.** Anyone can announce an overlay port under the
  info-hash. The scheduler caps candidates and attempts; the handshake learns
  and authenticates the static key, but an unknown peer is accepted as itself.
  A malicious candidate can waste one punch (65 bytes) and a short timeout.
- **Open peer pool.** DHT-discovered peers are not tied to a known identity.
  The node may connect to arbitrary overlay nodes; P2P validation still gates
  every message. Operators can disable DHT/PEX discovery if needed.
- **ACK size.** 1281 bytes is under the MTU but adds 32 bytes over the reviewed
  V2 ACK; retry and CONFIRM_ACK behavior is unchanged.
- **PEX spam.** Endpoints are bounded per message and retained; a peer cannot
  grow the candidate map without bound.
- **DHT availability.** Public routers may drop custom info-hashes; GitHub and
  PEX remain fallbacks.

## Acceptance criteria

- A fresh node publishes its overlay endpoint, learns endpoints from PEX and
  the overlay DHT, and uses GitHub seed lines when the operator has published
  them; it initiates a handshake from each source.
- Known-endpoint handshakes verify the ACK's static key; unknown DHT candidates
  learn it and complete.
- The scheduler is bounded, deduplicated, backoff-aware, and never punches
  itself or an already-connected peer; a self ACK is rejected on both sides.
- The overlay UDP port is fixed at 22526 (configurable); DHT announce uses the
  supplied port (`implied_port=0`); GitHub seed lines use that port.
- Known-endpoint provenance prevents PEX/DHT from overwriting a higher-ranked
  mapping; a static-key mismatch evicts the poisoned candidate.
- ACK_V2 is 1281 bytes and all changed parsers are exact-length bounded.
- Full workspace, UI, fmt, and clippy gates pass.
- A rebuilt stage-5 image and digest are recorded.

## What is left to the builder

- The exact `OverlayAddrMsg` placement and node-event-loop plumbing.
- The DHT parameterization and seed parser reuse.
- The connect scheduler task/channel shape.
- Test construction for the unknown-candidate handshake and scheduler.
