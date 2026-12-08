# Overlay fleet discovery review

**Date:** 2026-12-08
**Branch:** `pq-overlay-discovery` (base `main` at 7ab4632)
**Spec:** `docs/superpowers/specs/2026-12-08-overlay-discovery-design.md`
**Plan:** `docs/superpowers/plans/2026-12-08-overlay-discovery.md`

Two independent read-only reviews ran against the whole discovery diff: one on
the ACK/PEX/DHT/scheduler security surface and one on node lifecycle, port
configuration, integration, and rollout. Findings are re-graded by effect.

## Critical

### C1. Overlay DHT `announce_peer` was malformed bencode

The `ad` dictionary was never closed before the top-level `q`/`t`/`y` fields,
so BEP-5 routers rejected the announce. The overlay info-hash would never
publish an endpoint; the old substring test could not detect it.

**Fixed.** A closing `e` is emitted after the token; the test now checks for
`token` → `e` → `q` ordering.

### C2. Peer/DHT-supplied endpoints directed UDP punches at arbitrary addresses

`Endpoint::from_wire` accepted any `SocketAddr` and any 64-character node ID,
including loopback, private, link-local, multicast, port 0, and uppercase hex.
`lan_addr` was tried first, so a PEX or DHT entry could make the node emit UDP
to internal or arbitrary external addresses.

**Fixed.** `from_wire` requires lowercase 32-byte hex, a non-zero port, and
rejects loopback/unspecified/multicast; `is_public_addr` rejects private and
link-local endpoints. The PEX handler rejects non-public endpoints unless
`testnet`, drops a LAN address that is not in the sender's /24, and DHT/GitHub
feeds apply the same public-address policy. Tests cover loopback, private,
unspecified, uppercase, and zero-port inputs.

### C3. Overlay background tasks survived node stop, so a fixed-port restart lost the overlay

The receive/maintenance/eviction loops, scheduler, DHT loop, GitHub task, and
overlay event bridge had no shutdown path. With UDP 22526 fixed, an in-process
stop/start hit `EADDRINUSE` and left `self.overlay` as `None`.

**Fixed.** `Overlay` carries a shutdown watch and task handles; `Overlay::shutdown`
signals and aborts them. `Node` stores discovery/event task handles and aborts
them in `Drop`. The scheduler is spawned once and stops with the node.

## Important

### I1. Static-key mismatch was swallowed by `punch`

`HolePuncher::punch` returned only `HolePunch("all candidates failed")`, so the
scheduler could not evict a poisoned known endpoint. The string-matching
`static_mismatch` was fragile.

**Fixed.** `OverlayError::StaticKeyMismatch` is a dedicated variant; `punch`
returns it when any candidate saw the expected-address mismatch; the scheduler
evicts on that variant. The wrong-identity test asserts the variant.

### I2. Every PEX endpoint advertised `0.0.0.0:22526` as its LAN address

`our_endpoint` attached the wildcard bind address; candidates tried it first,
costing a 5-second self-punch on every PEX peer.

**Fixed.** `our_endpoint` omits an unspecified/loopback local address, and
`Endpoint::candidates` skips unspecified addresses.

### I3. Unknown (DHT) candidates bypassed self/connected filtering

DHT candidates have no node ID, so the self/connected checks only ran for known
endpoints. Each DHT round could punch our own endpoint or re-punch an existing
session, resetting keys/counters.

**Fixed.** `HolePuncher::is_connected_addr` and `Overlay::is_connected_addr`
were added; the scheduler skips our external/LAN address and any address with
an active session for unknown candidates.

### I4. DHT re-query reset unknown-candidate backoff and TTL

The unknown upsert rebuilt `last_attempt: None, failures: 0, expires_at: now+1h`,
so every 5-minute DHT round reset the 60/300/1800 s ladder.

**Fixed.** Unknown upserts preserve `last_attempt`/`failures` and only extend
the TTL. A regression test pins the backoff across a refresh.

### I5. `--no-dht` did not disable overlay DHT announce/discover

The overlay DHT loop was spawned inside `start_overlay` unconditionally, so a
`--no-dht` node still published its public endpoint and queried routers.

**Fixed.** The overlay DHT loop is spawned only when `config.use_dht`.

### I6. GitHub fallback parsed the first non-empty body before checking it

An overlay-only or comment-only seed file made P2P bootstrap return zero peers
instead of trying the mirrors.

**Fixed.** `fetch_github_peers` takes a parser and falls through until the
parsed list is non-empty for the caller's format.

### I7. Registry source precedence and provenance

The endpoint registry overwrote unconditionally, and every scheduler connect
was labelled `Manual`, so unverified PEX addresses were re-shared as the
highest-ranked entries.

**Fixed.** `EndpointSource` has a rank; `EndpointRegistry::upsert` refuses
lower-ranked overwrites and keeps first-seen within a tier. `Overlay` has
`connect_with_source`/`connect_candidate_with_source`, upserts only after a
successful punch, and the scheduler passes the real source (GitHub/PEX/DHT).

### I8. Candidate eviction ignored source rank and first-seen

Capacity eviction used the lexicographically smallest address, so a PEX peer
could evict GitHub/manual entries. Equal-rank PEX could also hijack a known
node ID.

**Fixed.** Eviction sorts by `(source rank, expires_at, addr)`; equal-rank
known endpoints keep the first-seen address and refresh only the TTL. A test
pins equal-rank first-seen behavior.

## Hardening follow-up

Resolved after the review:

- **ACK reflection.** `PUNCH_ACK_V2` is ~20x its trigger. Responders now spend
  from a per-IP token bucket (burst 8, 2/s) and a global bucket (burst 256,
  128/s) before sending ACK, including ACK retransmissions. Legitimate
  initiators still fit their ten retries in two seconds.
- **`overlayaddr` flood.** A dedicated budget of 8 messages per 60 seconds per
  peer drops excess without banning, and payloads over 4096 bytes are rejected
  before decoding, closing the bincode length-prefix allocation path.
- **GitHub seed freshness.** Overlay seed fetching now repeats every 30
  minutes instead of once at startup, well inside the one-hour candidate TTL.
- **Self-ignore coverage.** The PEX admission policy moved into
  `accept_overlay_addr`, with tests for self, private-on-mainnet,
  private-on-testnet, and foreign LAN hints.
- **Concurrency accounting.** `CandidateBook` already excluded in-flight keys
  from `due`; a regression assertion now pins that an in-flight candidate is
  not spawned again on the next tick.
- **Static-mismatch latency.** A wrong-static ACK now shortens the wait to a
  one-second grace period instead of the five-second punch timeout, while
  still allowing the real peer's ACK to win if the first datagram was spoofed.
  The wrong-identity test is pinned under three seconds.
- **Duplicate `overlay.key`.** A PUNCH or ACK carrying our own static key now
  logs a warning naming the source address, so a fleet that accidentally
  shares a key is visible in the log instead of only appearing as rejected
  handshakes. A test covers the PUNCH path.
- **Stateless ACK cookie.** When the no-cookie ACK budget is exhausted, the
  responder mints a 16-byte HMAC cookie over the source IP and a rotating
  60-second epoch and sends a 17-byte `COOKIE_V2` challenge. The initiator
  echoes it in `PUNCH_COOKIE_V2` (tag `0x0A`); a valid cookie bypasses the
  reflection budget, while an invalid or expired one earns a fresh challenge.
  The four-datagram fast path is unchanged when under budget, so normal
  handshakes add no round trip. Tests cover IP/epoch binding, invalid-cookie
  state, and a full handshake after a forced challenge.

Still deferred:

- The fleet image must not bake a shared `overlay.key`; the warning is a
  detection aid, not a prevention mechanism.
- `decode_for_peer` remains bounded by `MAX_PAYLOAD_SIZE` for all other
  message types.

## Verification

- `cargo test -p vtorrent-overlay --lib` → 51 passed.
- `cargo test -p vtorrent-p2p --lib dht` → 15 passed.
- `cargo test -p vtorrent-node --lib overlay` → 12 passed.
- `cargo test --workspace --all-features` → exit 0.
- UI `pnpm test` → 83 passed; lint and tsc → exit 0.
- `cargo fmt --all -- --check` and workspace clippy `-D warnings` → exit 0.
- Final image `vtorrent/node:pq-overlay`,
  `sha256:5febb532699c5f816370fec947e70a92448edc0f452892e9b4190287c7b68cd1`;
  daemon `9ba1821be07eb29b1965a5ed07202f0714bdcbd0225d68943fdbf53bf732c141`
  from commit `84bf5d5`. The soak remains isolated and unstarted.

## Multi-host smoke (follow-up)

`scripts/smoke/overlay-discovery.sh` runs two daemons on a private bridge
network (`docker/testnet/docker-compose.overlay-smoke.yml`). Each pins its
advertised endpoint with `--overlay-addr`; `node-b` seeds from `node-a` over
P2P and the only overlay candidates come from PEX. The script asserts:

- `Overlay advertised address` on both nodes (STUN bypassed),
- `Received overlayaddr` with an accepted endpoint,
- `Authenticated hole punch established` on the responder,
- `Hole punch succeeded` on the initiator,
- `Overlay: peer connected` twice,
- no GitHub bootstrap and no hardcoded public seed dials.

Result: **PASS**, repeated twice. The first run exposed that
`--no-bootstrap` still dialed the hardcoded seeds and spawned the overlay GitHub
feed; commit `2379888` gates every bootstrap path on `bootstrap_enabled`.
This follow-up also added `--overlay-addr` (advertised endpoint, no STUN) and
`--no-bootstrap`, with an `advertised_addr_bypasses_stun` unit test.

Follow-up image `vtorrent/node:pq-overlay`,
`sha256:0c3db1c06dcf58303f43e40cb77794a3c8234bc510b23f5f8baac96a0dd5b7b6`,
daemon `348f9ad6c93876d7bd513f7010d9545c8c864086c2fdd9cd3da76eadb5487e1a`
from commit `2379888`.

The hardening pass rebuilt and re-ran the smoke:

- image `sha256:0dcf349c9ba4fcf4b1cee4b27f0832f7a74cee15b6e7be537ae0ba1e98adcff1`
- daemon `612de3db195cda89742e260f54b1bdd839e4c30e20c33b8ac50fb4b2a5a64c4f`
- commit `8b9b26c`
- result: **PASS**

The static-mismatch/shared-key follow-up rebuilt and re-ran it once more:

- image `sha256:d77439c05e9284524364e48238b6695f0824c870a2eb52abe9af4749c70582ab`
- daemon `b1676421b6448dfa79fe22ccd4b43c4e4281ec88de24990f2eaa86f1111ad7e9`
- commit `b629bf4`
- result: **PASS**

## Verdict

**The discovery slice is mergeable pre-launch after this fix pass.** The
Critical transport/auth and lifecycle gaps are fixed; the remaining items are
operational hardening (cookie/throttle, periodic GitHub refresh, live
concurrency accounting) that should land before real-value use but do not
invalidate the discovery path.
