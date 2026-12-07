# Overlay hybrid X25519 + ML-KEM-768

**Status: proposed 2026-12-08.** Scope: replace the overlay's purely X25519
session-key agreement with a hybrid X25519 + ML-KEM-768 handshake. Node
identities, `overlay.key`, and the ChaCha20-Poly1305 payload layer stay
unchanged.

## Intent

The overlay is the last Shor-broken primitive in the release. Its current
Noise-KK-style handshake derives the session key from three X25519 DH outputs.
A passive adversary who records traffic today can recover the X25519 secrets
with a future quantum computer and decrypt the sessions.

This slice adds an **ephemeral** ML-KEM-768 encapsulation to the existing
three-DH handshake. The session key becomes a function of the X25519 DHs and
the ephemeral ML-KEM shared secret, so a quantum break of X25519 alone does not
recover it. ChaCha20-Poly1305, node IDs, the peer table, and the data packet
format do not change.

## Goals

- Keep the X25519 node identity and node ID (`hex(x25519_public)`), so the
  peer table, rendezvous, endpoint registry, and the 32-byte `overlay.key`
  format are unchanged.
- Generate a fresh ML-KEM-768 keypair for each PUNCH_V2. The responder puts
  the encapsulation key in ACK_V2 and keeps the 64-byte seed in
  `PendingHandshake` until CONFIRM_V2. Nothing is persisted.
- Extend the handshake with a new tag set: PUNCH_V2, ACK_V2, CONFIRM_V2.
  - ACK_V2 carries the responder's ephemeral ML-KEM encapsulation key.
  - CONFIRM_V2 carries the initiator's ML-KEM ciphertext.
  - `mac1` and `mac2` bind the KEM key and ciphertext into the authenticated
    X25519 transcript.
- Derive the session key from `(dh_ee, dh_es, dh_se, mlkem_shared)` with a
  domain-separated KDF.
- Make the retry path work with the larger packets: a duplicate PUNCH_V2 for
  the same initiator ephemeral reuses the first ACK_V2, CONFIRM_V2 is
  retransmitted, and the responder sends a one-byte CONFIRM_ACK after
  promotion so the initiator never reports a one-sided session.
- Keep all handshake datagrams under the 1500-byte UDP MTU.

## Non-goals

- Post-quantum peer authentication or ML-DSA node identities. The X25519
  static keys and MACs still authenticate the handshake; a quantum-capable
  active attacker could impersonate a peer. This slice protects session
  confidentiality against passive harvest-now-decrypt-later, not active
  impersonation. That is a separate project (composite identity + ML-DSA
  signatures, >5 KB handshakes).
- Changing `overlay.key`, node IDs, peer storage, ChaCha20-Poly1305, the nonce
  construction, replay counters, session TTLs, or NAT traversal.
- A mixed-version fallback. The overlay is pre-launch; both peers must run the
  new handshake. Old nodes fail the handshake cleanly rather than silently
  negotiating a weaker key.
- Changing wallet, consensus, RPC, or DEX code.
- The 168-hour soak itself. This slice rebuilds the image, records its digest,
  and runs the multi-node handshake test; stage 5 runs the soak.

## Constraints

- Node ID remains `hex(x25519_public)`; no peer-table or rendezvous change.
- The ML-KEM-768 public key is 1184 bytes, the ciphertext 1088 bytes, the
  shared secret 32 bytes, and the seed 64 bytes (FIPS 203).
- ACK_V2 is `1 + 32 + 1184 + 32 = 1249` bytes; CONFIRM_V2 is
  `1 + 32 + 32 + 1088 + 32 = 1185` bytes; CONFIRM_ACK is 1 byte. All fit a
  1500-byte datagram.
- PUNCH_V2 remains 65 bytes. The 19x ACK amplification is accepted for this
  slice: the ACK is only sent through the existing per-IP handshake rate
  limiter (10/s, burst 20), and a stateless cookie challenge is a follow-up if
  measured abuse appears.
- The ephemeral ML-KEM seed and the three pending DH outputs are held in
  `Zeroizing` values. `ml-kem` is built with its `zeroize` feature.
  `MAX_PENDING_HANDSHAKES` is 1024, so the seed table is at most ~64 KB; the
  stored ACK replay buffers add at most ~1.3 MB. A per-IP pending cap (16)
  stops one host from filling the table.
- A pending handshake is keyed by `(initiator_static, initiator_ephemeral)`.
  A duplicate PUNCH_V2 with the same key and source address resends the stored
  ACK_V2 instead of generating a new responder ephemeral; this keeps the
  initiator's first ACK and CONFIRM transcript aligned. A duplicate from a
  different address is ignored.
- `ml-kem` is pinned exactly at `0.3.4` (RustCrypto, FIPS 203), matching the
  existing pinned `ml-dsa` dependency.

## Approaches considered

1. **Hybrid exchange with an ephemeral ML-KEM key (chosen).** Generate a fresh
   ML-KEM keypair per PUNCH_V2, carry its encapsulation key in ACK_V2 and its
   ciphertext in CONFIRM_V2, and mix the shared secret into the three-DH
   session key. It protects recorded sessions against a future X25519 break,
   needs no key-file or identity migration, and keeps packets under 1500 bytes.
2. **Hybrid exchange with a static ML-KEM key.** Simpler per-handshake state,
   but requires an `overlay.key` v2 format, a v1 upgrade path, and a stable
   ML-KEM key. A later compromise of that static seed would expose recorded
   sessions, which is exactly the threat this slice addresses. Static keys are
   only compelling if the encapsulation key is published out of band, which
   this overlay does not do.
3. **Hybrid exchange plus PQ authentication.** Replace the node identity with
   a composite X25519 + ML-DSA identity and sign the transcript. This prevents
   active quantum impersonation but changes node IDs, peer storage, key files,
   and handshake size (ML-DSA public key + signature pushes a handshake over
   5 KB), requiring a multi-packet or TCP handshake. A separate project.
4. **Pure ML-KEM + ML-DSA, drop X25519.** Fully post-quantum, but loses the
   mature X25519 path and is the largest identity/key migration. Not needed
   for the documented hybrid design.

Option 1 was selected: it matches the migration plan's
"hybrid X25519 + ML-KEM-768" and targets the actual gap (recorded traffic)
with the least identity and storage churn.

## Handshake v2

### Tags and packets

New tags, leaving `TAG_DATA` (0x03) unchanged:

```text
0x05 PUNCH_V2
0x06 PUNCH_ACK_V2
0x07 PUNCH_CONFIRM_V2
0x08 CONFIRM_ACK
```

```text
PUNCH_V2         [tag | static_i(32) | eph_i(32)]                        65 bytes
PUNCH_ACK_V2     [tag | eph_r(32) | mlkem_ek_r(1184) | mac1(32)]      1249 bytes
PUNCH_CONFIRM_V2 [tag | static_i(32) | eph_i(32) | mlkem_ct(1088) | mac2(32)]
                                                                       1185 bytes
CONFIRM_ACK      [tag]                                                   1 byte
```

The old 0x01/0x02/0x04 tags are removed from the live path. An old node that
receives a V2 tag drops it as an unknown handshake; it does not fall back.

### Transcripts and key

`mac1` proves the responder owns `static_r` and binds its ephemeral ML-KEM key:

```text
k1 = DH(static_r_secret, eph_i)
mac1 = H("vt-overlay-mac1-v2" || k1 || static_i || eph_i || eph_r || mlkem_ek_r)
```

`mac2` proves the initiator owns `static_i` and binds the ciphertext:

```text
k2 = DH(static_i_secret, eph_r)
mac2 = H("vt-overlay-mac2-v2" || k2 || static_i || eph_i || eph_r || mlkem_ct)
```

Session key:

```text
dh_ee = DH(eph_i, eph_r)
dh_es = DH(eph_i, static_r)
dh_se = DH(static_i, eph_r)
(ct, mlkem_ss) = ML-KEM-768.Encapsulate(mlkem_ek_r)
session = H("vtorrent-overlay-sess-v3" ||
            dh_ee || dh_es || dh_se || mlkem_ss)
```

The responder decapsulates `ct` with the pending ephemeral ML-KEM seed on
CONFIRM_V2, then derives the same session key. The responder cannot derive the
key at PUNCH_V2 time; `PendingHandshake` stores the three DH outputs, the
expected mac2, and the ML-KEM seed, not the session key.

### Initiator flow

1. Generate `eph_i`, send `PUNCH_V2`, and retry every 200 ms up to 10 times.
2. On the first valid `PUNCH_ACK_V2`, parse `eph_r`, `mlkem_ek_r`, `mac1`;
   compute the three DH outputs and verify `mac1`.
3. Build `MlKem768::EncapsulationKey` from `mlkem_ek_r`, encapsulate, and
   derive the session key from the DHs and `mlkem_ss`.
4. Store the session, send `CONFIRM_V2` with `mlkem_ct` and `mac2`, and
   retransmit CONFIRM up to 3 times at 100 ms intervals.
5. Wait up to 1 s for the responder's `CONFIRM_ACK`; on timeout, remove the
   session and fail the punch instead of reporting a one-sided session.

### Responder flow

1. On `PUNCH_V2`, look up `(peer_static, peer_eph)`. If a pending entry exists,
   resend its stored ACK_V2 and return. Otherwise generate `eph_r`, an
   ephemeral ML-KEM keypair, compute the three DH outputs, build `mac1`, send
   `PUNCH_ACK_V2`, and store the pending entry with the ACK bytes, ML-KEM seed,
   expected mac2, and peer address.
2. On `PUNCH_CONFIRM_V2`, verify the transcript and `mac2`, decapsulate
   `mlkem_ct`, derive the session key, and promote the pending handshake.
   Duplicate CONFIRMs after promotion find no pending entry and are ignored.

### Duplicate and loss behavior

- The initiator's `eph_i` is generated once per `punch()` call and reused for
  all PUNCH retransmissions.
- The responder's pending key is `(initiator_static, initiator_ephemeral)`, so
  duplicate PUNCHes reuse the first ACK and the same `eph_r`/ML-KEM key.
- CONFIRM retransmission covers a lost third datagram; the responder ignores
  duplicates after promotion.
- A new `punch()` call generates a new `eph_i` and therefore a new pending
  entry. Stale entries expire after `PENDING_TTL`.

## Key storage

No change. `overlay.key` remains the 32-byte X25519 secret. The ML-KEM seed is
ephemeral and lives only in `PendingHandshake`; nothing new is persisted.

## Dependencies

Add `ml-kem = { version = "=0.3.4", features = ["getrandom"] }` to
`[workspace.dependencies]` and `vtorrent-overlay`. It is RustCrypto, FIPS 203,
and uses the same `zeroize`/`hybrid-array` family as `ml-dsa`.

## Tests

- Deterministic ML-KEM round trip: fixed 64-byte seed → same encapsulation
  key; encapsulate/decapsulate agree.
- Full UDP handshake over the new tags: both sides derive the same 32-byte
  session key and exchange data.
- Tampered `mlkem_ek_r` fails `mac1`; tampered `mlkem_ct` fails `mac2`.
- A duplicate PUNCH_V2 with the same `eph_i` resends the same ACK and the
  handshake still completes.
- A dropped CONFIRM is recovered by the retransmission.
- A degenerate all-zero PUNCH is rejected without a pending entry.
- A failed CONFIRM leaves the pending entry intact for a valid retransmission.
- Both sides derive the same session key (test-only accessor).
- A `PUNCH_V2`/ACK/CONFIRM packet is below 1500 bytes.
- Existing reject tests (wrong identity, replay, session caps) still pass with
  the V2 tags.
- Data packets (`TAG_DATA`) still decrypt with the hybrid session key and the
  unchanged nonce/replay logic.
- `overlay.key` remains 32 bytes and the node ID is unchanged.

## Rollout and verification

The overlay is pre-launch and has no version negotiation. All nodes must run
the V2 handshake; a mixed fleet fails cleanly. The node identity and
`overlay.key` survive the upgrade, but peer sessions do not; peers re-handshake
after the upgrade.

This slice changes the daemon binary, so it owns the stage-5 image handoff:
rebuild `vtorrent/node:pq-overlay` and record the image and daemon digests. The
automated two-socket real-UDP handshake runs in the workspace; the first
fleet handshake is the opening check of stage 5, which starts from a fresh
chain.

## Risks

- **Active impersonation remains X25519.** A quantum-capable active attacker
  could forge the X25519 MACs. This slice protects recorded-session
  confidentiality only; PQ authentication is explicitly deferred. Both
  `docs/post-quantum-migration.md` and `docs/mainnet-readiness.md` must say
  this precisely.
- **19x ACK amplification.** A 65-byte PUNCH_V2 can elicit a 1249-byte ACK_V2.
  The existing per-IP handshake rate limiter remains, duplicate ACKs are only
  replayed to the original source, and a per-IP pending cap limits state. A
  stateless cookie challenge is a follow-up if measurement shows abuse; public
  seed nodes are reflectors until then.
- **UDP size.** ACK_V2 at 1249 bytes and CONFIRM_V2 at 1185 bytes are below the
  1500-byte MTU but above some tunnel/fragmentation thresholds. Retries and
  CONFIRM retransmission tolerate loss; a peer behind a smaller MTU fails
  cleanly. A multi-packet handshake is a follow-up if measured failures appear.
- **Ephemeral seed memory.** Up to 1024 pending handshakes hold a 64-byte
  seed (~64 KB). Seeds zeroize on drop.
- **Dependency pin.** `ml-kem` 0.3.4 must not update silently; the workspace
  pin and round-trip test guard it.

## Acceptance criteria

- The overlay handshake uses hybrid X25519 + ephemeral ML-KEM-768 and both
  sides derive the same session key.
- `overlay.key`, node IDs, ChaCha20-Poly1305, nonce, replay, TTL, and
  rate-limit behavior are unchanged.
- Duplicate PUNCH and dropped CONFIRM are handled; tampered KEM keys or
  ciphertexts fail the MACs; packet sizes stay under 1500; CONFIRM_ACK
  prevents a one-sided session; degenerate X25519 inputs are rejected.
- `cargo fmt --check`, clippy `-D warnings`, full workspace tests, UI tests,
  lint, and tsc pass.
- `docs/post-quantum-migration.md` and `docs/mainnet-readiness.md` record the
  overlay as hybrid for confidentiality and still X25519-authenticated.
- A fresh stage-5 image and daemon digest are recorded, and the automated
  two-socket real-UDP handshake passes; the fleet handshake is the first step
  of stage 5.

## What is left to the builder

- Exact `ml-kem` type conversions and error mapping.
- The pending-handshake key/state representation and ACK replay buffer.
- Test construction for the full UDP handshake, duplicate PUNCH, and dropped
  CONFIRM.
- Any additional packet-size or retry tuning found in testing.
