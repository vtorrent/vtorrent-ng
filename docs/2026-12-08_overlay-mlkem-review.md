# Overlay hybrid ML-KEM review

**Date:** 2026-12-08
**Branch:** `pq-overlay-mlkem` (base `main` at c3ebfb9)
**Spec:** `docs/superpowers/specs/2026-12-08-overlay-mlkem-design.md`
**Plan:** `docs/superpowers/plans/2026-12-08-overlay-mlkem.md`

Two independent read-only reviews ran against the whole overlay diff: one on
cryptography/transcripts/packets and one on state/retry/integration. Findings
are re-graded by effect.

## Critical

### C1. Degenerate X25519 inputs could forge the handshake

An all-zero `static_i`/`eph_i` PUNCH makes all three DH outputs zero. The old
`mac2` was then computable without a static secret, and the attacker's own
ML-KEM ciphertext gave it the session key. This was pre-existing, but the
branch rewrites the handshake and documents X25519 authentication, so it had to
be fixed here.

**Fixed.** `reject_degenerate_dh` rejects any zero `dh_ee`/`dh_es`/`dh_se` in
both `punch_addr` and `handle_punch`. Test:
`handshake_v2_rejects_degenerate_x25519` (all-zero PUNCH leaves no pending
entry).

## Important

### I1. Pending handshake secrets were not zeroized

`PendingHandshake` stored raw `dh_ee/dh_es/dh_se` and a raw ML-KEM seed copy;
`ml-kem` was built without its `zeroize` feature, so the expanded decapsulation
key was not wiped.

**Fixed.** `ml-kem` now enables `zeroize`; the pending DH outputs and seed are
`Zeroizing`; `MlKemEphemeral::seed_bytes()` returns a `Zeroizing` copy. The
tracked `release/Cargo.lock` is refreshed.

### I2. A bad CONFIRM deleted the pending handshake before authentication

`handle_punch_confirm` removed the entry before checking the source/mac2, so
one forged or corrupted CONFIRM destroyed an in-flight handshake and made the
retransmissions useless.

**Fixed.** The entry is looked up, source/eph/mac2 are verified, and only then
is it removed. The tampered-ciphertext test now sends a valid retransmission
after the rejected one and asserts that it promotes the session.

### I3. The initiator aborted on the first ACK-shaped datagram

`punch_addr` accepted the first 1249-byte `0x06` from the peer, then failed on
mac1; a spoofed or stale ACK killed the punch instead of waiting for the
authentic one.

**Fixed.** mac1 is verified inside the wait loop and a mismatch continues until
the PUNCH timeout. `initiator_handshake_dhs` borrows the ephemeral so the loop
can retry.

### I4. A lost CONFIRM left a one-sided session

The initiator stored a session and returned success after sending CONFIRM,
with no confirmation that the responder promoted it. `PeerConnected` could be
emitted for a peer with no session.

**Fixed.** The responder sends a one-byte `CONFIRM_ACK` (tag `0x08`) after
promotion. The initiator waits up to one second; on timeout it removes the
session and fails the punch. The design and packet tags are updated to four
handshake datagrams.

### I5. Duplicate-PUNCH replay and per-IP pending exhaustion

A duplicate PUNCH could replay the cached ACK to any source address, and there
was no per-IP pending cap.

**Mitigated.** Duplicate ACKs are only replayed to the original source, and a
16-entry per-IP pending cap bounds state. The accepted 19x ACK amplification is
documented as a residual reflection risk for public seed nodes; a stateless
cookie challenge remains a follow-up.

### I6. The fleet overlay connect path is not wired

`Overlay::connect` has no production call site and the node only logs its
overlay endpoint instead of publishing it. The V2 handshake is exercised by the
two-socket test, but a fleet handshake cannot start until discovery/connect is
wired.

**Re-scoped, not fixed here.** The soak handoff now says the stage-5 gate
includes wiring the fleet overlay discovery/connect path and running the first
real two-node handshake. This is a pre-existing integration gap outside the
handshake crypto.

## Minor

- The initiator still has no session-count cap; the responder caps sessions.
- There is no dropped-CONFIRM test; the 3x retransmission and CONFIRM_ACK are
  covered by the successful full handshake.
- Per-destination ACK-send throttling / stateless cookies are follow-ups.
- The tampered ML-KEM key case is covered by the transcript-binding test rather
  than a full handshake test.
- The initiator can hold a session during the one-second CONFIRM_ACK window;
  it is removed on timeout.

Fixed during the pass: stale V1 module headers, legacy `sess-v2` KDF removal,
`post-quantum-migration` path/`overlay.key` wording, and the session-key
equality assertion in the full handshake test.

## Verification

- `cargo test -p vtorrent-overlay --lib` → 39 passed.
- Full workspace, UI, fmt, and clippy gates: to be rerun after the final image
  rebuild.
- The stage-5 image must be rebuilt after these fixes; the earlier
  `pq-overlay` image predates the review.

## Verdict

**The hybrid construction is sound and the Critical/Important findings are
fixed or explicitly re-scoped.** Remaining work is the fleet discovery/connect
wiring, a cookie/throttle for the accepted 19x ACK reflection, and the final
image rebuild; none of these are confidentiality or authentication breaks in
the handshake itself.
