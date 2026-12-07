# Overlay Fleet Discovery Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the hybrid overlay reachable in a fleet by publishing endpoints, discovering candidates from PEX, a dedicated DHT info-hash, and GitHub seeds, and running a bounded outgoing punch scheduler.

**Architecture:** ACK_V2 gains the responder's static key so a DHT candidate can be punched without knowing its node ID. A new `overlayaddr` P2P command exchanges endpoint strings. The DHT uses BEP-5 `get_peers`/`announce_peer` under a dedicated overlay info-hash with `implied_port=0`. A node-owned scheduler deduplicates candidates by node ID/address, ranks sources, backs off failures, and calls `Overlay::connect` or `Overlay::connect_candidate`.

**Tech Stack:** Rust 2021, `vtorrent-overlay` (X25519 + ML-KEM-768), `vtorrent-p2p` (BEP-5 DHT, PEX), `vtorrent-node` (tokio event loop, virtual peers), reqwest blocking GitHub fetch.

**Spec:** `docs/superpowers/specs/2026-12-08-overlay-discovery-design.md`

## Global Constraints

- Overlay UDP port defaults to **22526** (configurable); P2P TCP may use the same number.
- ACK_V2: `[tag(1) | static_r(32) | eph_r(32) | mlkem_ek(1184) | mac1(32)]` = 1281 bytes.
- `mac1` binds `static_r`; known endpoints must match `Endpoint.node_id`; unknown candidates learn the proven static key.
- Self-punch is rejected on both the initiator and responder sides.
- Source precedence: Manual/GitHub > PEX > DHT. A lower-ranked source cannot overwrite a higher-ranked known mapping; a static-key mismatch evicts the candidate.
- `overlayaddr` carries at most 16 endpoint strings; the scheduler retains at most 64 known and 128 unknown candidates, expiring after 1 hour.
- Scheduler: at most 8 concurrent punches; backoff 60 s / 300 s / 1800 s; 10 s scheduling interval.
- DHT announce uses `implied_port=0` with the advertised overlay port; overlay discovery does not rewrite ports.
- The 168-hour soak remains `--isolated --no-dht`; discovery is verified by unit/two-socket tests plus a separate multi-host smoke.
- Use `TMPDIR=/tmp/opencode` for Rust tests. Run fmt and clippy before each commit.
- Commit after each task; do not squash task commits.

## Review Focus

1. A DHT/PEX candidate causes a self-punch or a phantom session — Task 1.
2. A hostile PEX entry hijacks a known node ID or displaces a GitHub seed — Task 4.
3. ACK_V2's static key is accepted without the known-endpoint check — Task 1.
4. DHT announce publishes the ephemeral client port, so discovery silently finds nothing — Task 3.
5. The scheduler grows, retries forever, or floods punches — Task 4.

---

### Task 1: ACK_V2 static key and unknown-candidate punch

**Files:**
- Modify: `vtorrent-overlay/src/holepunch.rs`
- Modify: `vtorrent-overlay/src/overlay.rs`
- Modify: `vtorrent-overlay/src/crypto.rs` (only if a helper is needed)
- Test: `vtorrent-overlay/src/holepunch.rs` tests

**Interfaces:**
- Produces:
  - `HolePuncher::punch_candidate(&self, addr: SocketAddr) -> Result<Endpoint>` — sends PUNCH_V2 to an address with no expected node ID, verifies mac1 against the ACK's `static_r`, stores the session, and returns the learned endpoint.
  - `Overlay::connect_candidate(&self, addr: SocketAddr) -> Result<Endpoint>` — wraps `punch_candidate`, emits `PeerConnected` with the learned endpoint.
  - `Overlay::is_connected(&self, node_id: &str) -> bool`.
  - `Overlay::known_endpoints(&self) -> Vec<Endpoint>` — fresh registry entries for PEX.
- ACK_V2 is 1281 bytes; `mac1` transcript includes `static_r`.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn ack_v2_learns_the_static_key_for_an_unknown_candidate() {
    // Two real UDP sockets. Initiator calls punch_candidate(responder_addr)
    // without a prior Endpoint; the ACK's static key becomes the node ID,
    // and both sides derive the same session key.
}

#[tokio::test]
async fn known_endpoint_rejects_a_mismatched_static_key() {
    // Punch a known Endpoint whose node_id differs from the responder's key;
    // mac1/identity check fails and no session is stored.
}

#[tokio::test]
async fn self_punch_is_rejected() {
    // handle_punch with static_i == our node ID returns Err and stores no
    // pending entry; punch_candidate returning our own static is rejected.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib ack_v2_learns_the_static_key_for_an_unknown_candidate`
Expected: FAIL (`punch_candidate` / 1281-byte ACK not implemented).

- [ ] **Step 3: Implement the ACK layout and unknown path**

- `handle_punch` ACK becomes
  `[TAG_PUNCH_ACK_V2 | static_r | eph_r | mlkem_ek | mac1]`; `static_r` is
  `*self.local_keypair.public.as_bytes()`.
- `mac1_v2` takes `static_r` and includes it in the transcript.
- `punch_addr` for a known endpoint parses `static_r`, checks it equals the
  expected node ID, then verifies `mac1`.
- Add `punch_candidate(addr)`: parse the ACK without a known static, verify
  `mac1` against the received `static_r`, reject if it equals our own node ID,
  and store the session under the learned node ID.
- `connect_candidate` wraps it and emits `PeerConnected`.
- `handle_punch` rejects a PUNCH whose `static_i` equals our own public key.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib ack_v2`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib`
Expected: PASS, including the existing full handshake and tamper tests.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-overlay --all-targets -- -D warnings
git add vtorrent-overlay/src/holepunch.rs vtorrent-overlay/src/overlay.rs vtorrent-overlay/src/crypto.rs
git commit -m "feat(overlay): learn the static key for unknown candidates"
```

---

### Task 2: `overlayaddr` PEX message

**Files:**
- Modify: `vtorrent-p2p/src/message.rs`
- Modify: `vtorrent-node/src/node/handler.rs`
- Modify: `vtorrent-node/src/node/peering.rs`
- Test: `vtorrent-p2p/src/message.rs` tests; `vtorrent-node/src/node/handler.rs` tests

**Interfaces:**
- Produces:
  - `OverlayAddrMsg { endpoints: Vec<String> }` with `Serialize`/`Deserialize`.
  - `PeerManager` stays unchanged; the node sends `NetMessage::new("overlayaddr", encode_for_peer(&msg, peer_version))`.
  - `Node::send_overlay_addrs(peer_addr)` sends our endpoint plus up to 15 `Overlay::known_endpoints()`.
- Consumes: `Endpoint::to_wire`/`from_wire`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn overlay_addr_msg_round_trips_through_the_wire_codec() {
    let msg = OverlayAddrMsg { endpoints: vec!["a".repeat(64) + "@127.0.0.1:22526"] };
    let encoded = encode_for_peer(&msg, PROTOCOL_VERSION);
    let decoded: OverlayAddrMsg = decode_for_peer(&encoded, PROTOCOL_VERSION).unwrap();
    assert_eq!(decoded.endpoints, msg.endpoints);
}

#[tokio::test]
async fn overlayaddr_enqueues_remote_candidates_and_ignores_self() {
    // dispatch an "overlayaddr" message containing our node ID and a remote
    // endpoint; only the remote endpoint reaches the candidate sender.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib overlay_addr_msg`
Expected: FAIL to compile (`OverlayAddrMsg` not found).

- [ ] **Step 3: Add the message and node handler**

- Define `OverlayAddrMsg` in `message.rs`; cap `endpoints` at 16 on both
  build and receive.
- Add `"overlayaddr"` to `KNOWN_COMMANDS`.
- In `handle_message`, decode with `decode_for_peer`; parse each string with
  `Endpoint::from_wire`, drop our own node ID, validate the node ID/address,
  and send the endpoint to the overlay candidate sender.
- In `handle_peer_event` after `HandshakeComplete`, call
  `send_overlay_addrs(peer_addr)` when `overlay.our_endpoint()` is `Some`.
  Include up to 15 fresh known endpoints from the overlay registry; do not
  block the event loop.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib overlay_addr_msg`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib overlayaddr`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-p2p -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-p2p/src/message.rs vtorrent-node/src/node/handler.rs vtorrent-node/src/node/peering.rs
git commit -m "feat(p2p): exchange overlay endpoints with peers"
```

---

### Task 3: DHT overlay info-hash and GitHub seeds

**Files:**
- Modify: `vtorrent-p2p/src/dht.rs`
- Modify: `vtorrent-node/src/node/bootstrap.rs`
- Test: `vtorrent-p2p/src/dht.rs` tests

**Interfaces:**
- Produces:
  - `NodeId::overlay_infohash() -> NodeId` (SHA1("vtorrent-overlay-v1")).
  - `DhtBootstrap::with_infohash(infohash: NodeId) -> Self`.
  - `DhtBootstrap::discover_peers_for(&self, infohash: &NodeId) -> Vec<SocketAddr>`.
  - `DhtBootstrap::announce_for(&self, infohash: &NodeId, port: u16)`.
  - `discover_overlay_endpoints_via_github() -> Vec<Endpoint>`.
- `build_announce_peer` uses `implied_port=0` and the supplied port.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn dht_announce_peer_sets_implied_port_zero() {
    let msg = build_announce_peer(&NodeId::random(), &NodeId::overlay_infohash(), 22526, b"tok", &[0, 1]);
    assert!(msg.windows(15).any(|w| w == b"12:implied_porti0e"));
    assert!(msg.windows(9).any(|w| w == b"4:porti22526e"));
}

#[test]
fn overlay_infohash_is_distinct_and_stable() {
    assert_eq!(NodeId::overlay_infohash(), NodeId::overlay_infohash());
    assert_ne!(NodeId::overlay_infohash(), NodeId::vtorrent_infohash());
}

#[test]
fn github_overlay_lines_parse_into_endpoints() {
    // A fixture line "<ip>:22526/<64-hex>" yields an Endpoint; a plain line
    // yields no overlay endpoint.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib dht_announce_peer_sets_implied_port_zero`
Expected: FAIL (`implied_port=1` in the builder / overlay infohash missing).

- [ ] **Step 3: Implement the parameterized DHT and parser**

- Add `NodeId::overlay_infohash()` using SHA1 of the literal.
- Add `DhtBootstrap::with_infohash`; keep `new()` delegating to the P2P
  infohash.
- Refactor `discover_peers`/`announce` to call `discover_peers_for`/
  `announce_for` with `self.infohash`; the overlay variants pass the overlay
  infohash. Do not rewrite returned ports to `DEFAULT_PORT` in the overlay
  path.
- Set `implied_port=0` in `build_announce_peer` and include the supplied port.
- Add `discover_overlay_endpoints_via_github` using `parse_github_peer_line`;
  keep `discover_peers_via_github`'s `parse_peers_txt` unchanged.
- In `bootstrap.rs`, add a separate overlay DHT task that announces the overlay
  external port every 30 minutes and queries candidates every 5 minutes,
  feeding the candidate sender. It is a no-op when `overlay` is disabled or no
  external endpoint exists.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-p2p --lib dht`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib bootstrap`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-p2p -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-p2p/src/dht.rs vtorrent-node/src/node/bootstrap.rs
git commit -m "feat(dht): add the overlay rendezvous info-hash"
```

---

### Task 4: Candidate scheduler and node wiring

**Files:**
- Create: `vtorrent-node/src/node/overlay_discovery.rs`
- Modify: `vtorrent-node/src/node/mod.rs`
- Modify: `vtorrent-node/src/node/peering.rs` (candidate feed if not already)
- Test: `vtorrent-node/src/node/overlay_discovery.rs` tests

**Interfaces:**
- Produces:
  - `pub(crate) enum OverlayCandidateSource { Manual, Github, Pex, Dht }`
  - `pub(crate) struct OverlayCandidate { pub endpoint: Option<Endpoint>, pub addr: SocketAddr, pub source: OverlayCandidateSource }`
  - `pub(crate) fn spawn_discovery(overlay: Overlay) -> mpsc::Sender<OverlayCandidate>`.
- Consumes: `Overlay::connect`, `Overlay::connect_candidate`, `Overlay::is_connected`, `Overlay::our_endpoint`.

- [ ] **Step 1: Write the failing scheduler tests**

```rust
#[tokio::test]
async fn scheduler_deduplicates_and_ranks_sources() {
    // Manual/GitHub > PEX > DHT; a lower-ranked endpoint cannot overwrite a
    // higher-ranked known mapping.
}

#[tokio::test]
async fn scheduler_backs_off_failures_and_skips_self_and_connected() {
    // Failures advance 60s/300s/1800s; self and already-connected candidates
    // are skipped; the 8-concurrency cap is respected.
}

#[tokio::test]
async fn scheduler_expires_unrefreshed_candidates() {
    // A candidate older than 1 hour is dropped.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib overlay_discovery`
Expected: FAIL to compile (`overlay_discovery` / `spawn_discovery` not found).

- [ ] **Step 3: Implement the scheduler**

- Candidate map keyed by node ID for known endpoints and `SocketAddr` for
  unknown; track `source`, `last_attempt`, `failures`, `expires_at`.
- `upsert` applies source precedence; equal-rank refreshes the TTL and address.
- A 10-second tick selects up to 8 eligible candidates; spawn known
  `overlay.connect` or unknown `overlay.connect_candidate`.
- On success remove; on failure advance backoff and refresh the retry time; on
  a static-key mismatch remove the candidate.
- Skip our own node ID, already-connected IDs, and candidates already in flight.
- Cap known/unknown maps at 64/128 and drop entries older than 1 hour.
- In `start_overlay`, spawn the scheduler with an `Overlay` clone, store the
  sender in `Node`, and feed it from PEX/GitHub/DHT.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib overlay_discovery`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib overlay`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-node --all-targets -- -D warnings
git add vtorrent-node/src/node/overlay_discovery.rs vtorrent-node/src/node/mod.rs vtorrent-node/src/node/peering.rs
git commit -m "feat(overlay): schedule fleet discovery punches"
```

---

### Task 5: Fixed overlay port, docs, and image

**Files:**
- Modify: `vtorrent-overlay/src/overlay.rs` (`OverlayConfig::default`)
- Modify: `vtorrent-node/src/node/mod.rs` (`NodeConfig`, `start_overlay`)
- Modify: `vtorrent-daemon/src/config.rs` and `vtorrent-daemon/src/main.rs` (CLI/config)
- Modify: `docs/post-quantum-migration.md` and `docs/soak-log.md`
- Test: `vtorrent-node` config/start tests

**Interfaces:**
- Produces: `NodeConfig.overlay_port: u16 = 22526`; `OverlayConfig.listen_port` default 22526; `--overlay-port` daemon flag.
- Consumes: the discovery scheduler and DHT/GitHub/PEX feeds.

- [ ] **Step 1: Write the failing port test**

```rust
#[test]
fn overlay_port_defaults_to_22526_and_is_configurable() {
    assert_eq!(NodeConfig::default().overlay_port, 22526);
    let cfg = OverlayConfig::default();
    assert_eq!(cfg.listen_port, 22526);
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib overlay_port_defaults`
Expected: FAIL (`overlay_port` not found / default 0).

- [ ] **Step 3: Implement the port and integration**

- Add `overlay_port` to `NodeConfig` with default 22526 and to the daemon CLI
  (`--overlay-port`).
- Set `OverlayConfig.listen_port` from it; do not silently fall back to 0 when
  the bind fails. Update the existing `OverlayConfig::default` test that
  currently expects 0.
- Start the candidate scheduler from `start_overlay`; feed PEX/GitHub/DHT.
- Add the `overlayaddr` send after handshake and a 10-minute periodic resend
  to handshaken peers.
- Update the docs: DHT/PEX/GitHub discovery, fixed 22526, self/source
  precedence, isolated soak, out-of-band smoke.
- Rebuild `vtorrent/node:pq-overlay` and record image/daemon digests in
  `docs/soak-log.md`. The 168-hour soak remains isolated and unstarted.

- [ ] **Step 4: Run the tests and gates**

```bash
TMPDIR=/tmp/opencode cargo test --workspace --all-features
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Expected: all exit 0.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-overlay/src/overlay.rs vtorrent-node/src/node/mod.rs vtorrent-daemon/src/config.rs vtorrent-daemon/src/main.rs docs/post-quantum-migration.md docs/soak-log.md
git commit -m "feat(overlay): publish and discover fleet endpoints"
```

---

### Task 6: Adversarial review and final gates

**Files:**
- Create: `docs/2026-12-08_overlay-discovery-review.md`
- Modify: source files named by findings

- [ ] **Step 1: Dispatch one or two fresh reviewers**

Review the whole discovery diff plus the ACK/self/source/backoff paths. Check
DHT query construction (`implied_port=0`), PEX bounds, self-punch, source
precedence, candidate eviction, scheduler concurrency, and the isolated-soak
scope.

- [ ] **Step 2: Record findings and fix Critical/Important**

Write `docs/2026-12-08_overlay-discovery-review.md` with file-level findings,
severity, and the smallest fix. Add a failing regression test for each
Critical/Important finding before fixing it. Defer Minors with a reason.

- [ ] **Step 3: Run the final gates**

Rerun the Task 5 commands. Expected: all exit 0.

- [ ] **Step 4: Commit**

```bash
git add docs/2026-12-08_overlay-discovery-review.md
git add <fixed source files>
git commit -m "docs(overlay): record the discovery review"
```

---

## Self-Review

- **Spec coverage:** Task 1 covers ACK_V2/static key/unknown/self. Task 2 covers `overlayaddr`/PEX. Task 3 covers DHT/GitHub/implied_port. Task 4 covers scheduler/precedence/backoff. Task 5 covers fixed port/docs/image. Task 6 covers review/gates.
- **Step scan:** Each task starts with a failing test, then implementation, verification, and a commit.
- **Type consistency:** `punch_candidate`, `connect_candidate`, `OverlayAddrMsg`, `overlay_infohash`, `discover_peers_for`, `announce_for`, `OverlayCandidate`, `OverlayCandidateSource`, `spawn_discovery`, and `overlay_port` are defined once and reused.
- **Review Focus:** The five failure modes each have a named test in Tasks 1–4.
- **Proportion:** The plan pins packet layouts, constants, and assertions; exact event-loop plumbing and test construction are left to the builder as the design says.
