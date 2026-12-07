# Overlay Hybrid ML-KEM Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the overlay's X25519-only session-key agreement with a hybrid X25519 + ephemeral ML-KEM-768 handshake, keeping node IDs, `overlay.key`, and ChaCha20-Poly1305 unchanged.

**Architecture:** Generate a fresh ML-KEM-768 keypair for each PUNCH_V2. The responder puts the encapsulation key in ACK_V2 and stores the 64-byte seed in a pending handshake. The initiator encapsulates and sends the ciphertext in CONFIRM_V2. `mac1`/`mac2` bind the KEM key/ciphertext into the existing X25519 transcript, and the session key mixes the three DH outputs with the ML-KEM shared secret. New handshake tags make this a hard cut; old peers fail cleanly.

**Tech Stack:** Rust 2021, `ml-kem = 0.3.4` (RustCrypto, FIPS 203), `x25519-dalek`, `chacha20poly1305`, tokio UDP tests, `cargo-fuzz` not required for this slice.

**Spec:** `docs/superpowers/specs/2026-12-08-overlay-mlkem-design.md`

## Global Constraints

- Node ID remains `hex(x25519_public)`; `overlay.key` remains a 32-byte X25519 secret.
- ML-KEM-768: seed 64 bytes, encapsulation key 1184 bytes, ciphertext 1088 bytes, shared secret 32 bytes.
- New tags: PUNCH_V2 `0x05`, PUNCH_ACK_V2 `0x06`, PUNCH_CONFIRM_V2 `0x07`; `TAG_DATA` stays `0x03`.
- PUNCH_V2 65 bytes; ACK_V2 1249 bytes; CONFIRM_V2 1185 bytes; all under 1500 bytes.
- ACK_V2 carries a fresh ephemeral ML-KEM key; the seed lives only in the pending handshake.
- Pending handshakes are keyed by `(initiator_static, initiator_ephemeral)`; duplicate PUNCHes resend the first ACK.
- CONFIRM is retransmitted up to 3 times at 100 ms intervals.
- No PQ peer authentication: X25519 MACs/identity remain, and the docs must state this.
- No mixed-version fallback; all nodes must run V2.
- Use `TMPDIR=/tmp/opencode` for Rust tests.
- Commit after each task; `cargo fmt --check` and clippy `-D warnings` before each commit.

## Review Focus

1. A lost or duplicated PUNCH leaves the initiator with a session the responder never establishes — Task 2.
2. A tampered ML-KEM key or ciphertext passes authentication or produces different session keys — Task 2.
3. The 1249-byte ACK crosses a real UDP path and the handshake silently stalls — Task 2 and Task 3.
4. The overlay hard cut leaves some nodes unable to handshake but running healthy — Task 3.
5. The docs still claim the overlay is entirely Shor-broken after the hybrid lands — Task 3.

---

### Task 1: ML-KEM primitive and dependency

**Files:**
- Modify: `Cargo.toml` (`[workspace.dependencies]`)
- Modify: `vtorrent-overlay/Cargo.toml`
- Modify: `vtorrent-overlay/src/crypto.rs`
- Modify: `release/Cargo.lock` (tracked release lock; the Dockerfile builds `--locked`)
- Test: `vtorrent-overlay/src/crypto.rs` tests

**Interfaces:**
- Produces:
  - `pub struct MlKemEphemeral` with `generate() -> Self`, `from_seed(seed: [u8; 64]) -> Self`, `seed_bytes(&self) -> [u8; 64]`, `public_bytes(&self) -> Vec<u8>` (1184), `decapsulate(&self, ciphertext: &[u8]) -> Result<[u8; 32]>`.
  - `pub fn mlkem_encapsulate(encapsulation_key: &[u8]) -> Result<(Vec<u8>, [u8; 32])>` (ciphertext 1088, shared secret 32).
  - `pub fn derive_session_key_v2(dh_ee: [u8; 32], dh_es: [u8; 32], dh_se: [u8; 32], mlkem_ss: [u8; 32]) -> [u8; 32]`.
- Consumes: `ml_kem::{MlKem768, DecapsulationKey, EncapsulationKey, Kem, Encapsulate, Decapsulate, KeyExport, Seed}`.

- [ ] **Step 1: Write the failing round-trip test**

```rust
#[test]
fn mlkem_ephemeral_round_trip_and_tamper() {
    let seed = [0x11u8; 64];
    let responder = MlKemEphemeral::from_seed(seed);
    let ek = responder.public_bytes();
    assert_eq!(ek.len(), 1184);

    let (ct, ss_send) = mlkem_encapsulate(&ek).unwrap();
    assert_eq!(ct.len(), 1088);
    assert_eq!(responder.decapsulate(&ct).unwrap(), ss_send);

    let mut tampered = ct.clone();
    tampered[0] ^= 0xff;
    assert_ne!(responder.decapsulate(&tampered).unwrap(), ss_send);

    assert_eq!(
        MlKemEphemeral::from_seed(seed).public_bytes(),
        responder.public_bytes(),
        "the seed must be deterministic"
    );
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib mlkem_ephemeral_round_trip_and_tamper`
Expected: FAIL to compile (`MlKemEphemeral` / `mlkem_encapsulate` not found).

- [ ] **Step 3: Add the dependency and primitive**

Workspace:

```toml
ml-kem = { version = "=0.3.4", features = ["getrandom"] }
```

`vtorrent-overlay/Cargo.toml`:

```toml
ml-kem = { workspace = true }
```

In `crypto.rs`, store the 64-byte seed in a `Zeroizing<[u8; 64]>` inside
`MlKemEphemeral`; derive the `DecapsulationKey<MlKem768>` on use or keep it in
the struct. Use the fixed-size `Seed`, `Key`, and `Ciphertext` arrays from the
crate for conversions; map length/parse failures to
`OverlayError::Crypto`. `derive_session_key_v2` uses
`hash_transcript(&[b"vtorrent-overlay-sess-v3"], &[&dh_ee, &dh_es, &dh_se, &mlkem_ss])`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib mlkem`
Expected: PASS.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-overlay --all-targets -- -D warnings
# The root lockfile is gitignored; the Dockerfile builds from the tracked
# release lock, so refresh it after the dependency change.
cp Cargo.lock release/Cargo.lock
git add Cargo.toml vtorrent-overlay/Cargo.toml vtorrent-overlay/src/crypto.rs release/Cargo.lock
git commit -m "feat(overlay): add the ML-KEM-768 primitive"
```

---

### Task 2: Hybrid handshake V2

**Files:**
- Modify: `vtorrent-overlay/src/holepunch.rs`
- Test: `vtorrent-overlay/src/holepunch.rs` tests

**Interfaces:**
- Consumes: `MlKemEphemeral`, `mlkem_encapsulate`, `derive_session_key_v2` from Task 1; `initiator_handshake_dhs`, `responder_handshake_dhs`, `hash_transcript`, `SharedKey`.
- Produces:
  - `TAG_PUNCH_V2 = 0x05`, `TAG_PUNCH_ACK_V2 = 0x06`, `TAG_PUNCH_CONFIRM_V2 = 0x07`.
  - `PendingHandshake { peer_eph, expected_mac2, dh_ee, dh_es, dh_se, mlkem_seed, ack, peer_addr, created_at }`.
  - `pending: HashMap<([u8; 32], [u8; 32]), PendingHandshake>`.

- [ ] **Step 1: Write the failing handshake tests**

Adapt `test_full_authenticated_handshake_over_udp` to dispatch
`TAG_PUNCH_V2`/`TAG_PUNCH_CONFIRM_V2` and assert both sessions carry the same
key and exchange data. Add:

```rust
#[tokio::test]
async fn handshake_v2_rejects_a_tampered_mlkem_key() {
    // Responder sends ACK_V2; flip one byte of mlkem_ek_r before ingest.
    // The initiator must fail mac1 and store no session.
}

#[tokio::test]
async fn handshake_v2_rejects_a_tampered_mlkem_ciphertext() {
    // Flip one byte of mlkem_ct in CONFIRM_V2.
    // The responder must fail mac2 and establish no session.
}

#[tokio::test]
async fn handshake_v2_resends_the_same_ack_for_a_duplicate_punch() {
    // Send the same PUNCH_V2 twice with the same eph_i.
    // Assert both ACKs are byte-identical and the handshake still completes.
}

#[tokio::test]
async fn handshake_v2_recovers_from_a_dropped_confirm() {
    // Drop the first CONFIRM_V2; the retransmission must promote the session.
}

#[test]
fn handshake_v2_packets_fit_the_udp_mtu() {
    assert!(1 + 32 + 1184 + 32 < 1500);
    assert!(1 + 32 + 32 + 1088 + 32 < 1500);
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib handshake_v2`
Expected: FAIL (V2 tags/handshake not implemented).

- [ ] **Step 3: Implement the V2 initiator and responder**

**Initiator (`punch_addr`)**

1. Build `PUNCH_V2` with `[0x05 | static_i | eph_i]`, retry every 200 ms.
2. Parse `ACK_V2` (`data.len() == 1249`, tag 0x06):
   `eph_r = data[1..33]`, `mlkem_ek_r = data[33..1217]`, `mac1 = data[1217..1249]`.
3. Compute `(dh_ee, dh_es, dh_se)` with `initiator_handshake_dhs` and verify
   `mac1 = H("vt-overlay-mac1-v2" || dh_es || static_i || eph_i || eph_r || mlkem_ek_r)`.
4. `(ct, mlkem_ss) = mlkem_encapsulate(mlkem_ek_r)`; derive
   `derive_session_key_v2(dh_ee, dh_es, dh_se, mlkem_ss)`; store the session.
5. Build `CONFIRM_V2` with `[0x07 | static_i | eph_i | ct | mac2]`, where
   `mac2 = H("vt-overlay-mac2-v2" || dh_se || static_i || eph_i || eph_r || ct)`.
6. Send CONFIRM three times at 100 ms intervals.

**Responder (`handle_punch`)**

1. Parse `PUNCH_V2` (`data.len() == 65`, tag 0x05); key =
   `(peer_static, peer_eph)`.
2. If a pending entry exists for that key, resend its stored `ack` and return.
3. Generate `eph_r` and an ephemeral ML-KEM key; compute the three DH outputs;
   build `mac1` over the same transcript with `mlkem_ek_r`; send and store
   ACK_V2 (1249 bytes) with the seed, DHs, expected mac2, and peer address.

**Responder (`handle_punch_confirm`)**

1. Parse `CONFIRM_V2` (`data.len() == 1185`, tag 0x07); key =
   `(peer_static, peer_eph)`; remove the pending entry.
2. Verify the peer address/eph and
   `mac2 = H("vt-overlay-mac2-v2" || dh_se || peer_static || peer_eph || eph_r || ct)`.
3. Decapsulate `ct`, derive the session key from the stored DHs and ML-KEM
   secret, and promote the session. A duplicate CONFIRM after promotion finds
   no pending entry and is ignored.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib handshake_v2`
Expected: PASS.
Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib`
Expected: PASS, including the existing wrong-identity/replay/session tests.

- [ ] **Step 5: Format, lint, and commit**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-overlay --all-targets -- -D warnings
git add vtorrent-overlay/src/holepunch.rs
git commit -m "feat(overlay): use hybrid X25519 + ML-KEM handshakes"
```

---

### Task 3: Docs, image, and two-socket UDP verification

**Files:**
- Modify: `docs/post-quantum-migration.md`
- Modify: `docs/mainnet-readiness.md`
- Modify: `docs/soak-log.md` (image/digest handoff)
- Test: existing `vtorrent-overlay` full UDP handshake test (two independent sockets)

**Interfaces:**
- Consumes: the V2 handshake, the hybrid session key, and the image digest.

- [ ] **Step 1: Update the docs**

In `docs/post-quantum-migration.md`:
- Change the overlay exposure row to "hybrid X25519 + ephemeral ML-KEM-768
  (confidentiality); authentication remains X25519."
- Replace "overlay X25519 exchange remains Shor-broken" with the precise
  hybrid-confidentiality / X25519-authentication split.
- Record that `overlay.key` is unchanged and the handshake is a hard cut.

In `docs/mainnet-readiness.md`:
- Update the post-quantum exposure paragraph with the same split. Do not claim
  the overlay is fully post-quantum.

- [ ] **Step 2: Run the two-socket UDP handshake and the full gates**

Run the overlay tests, which use two independent UDP sockets and real
handshake datagrams. The first fleet handshake is the opening check of stage 5;
this slice records the image that the fleet will run.

```bash
TMPDIR=/tmp/opencode cargo test -p vtorrent-overlay --lib test_full_authenticated_handshake_over_udp
TMPDIR=/tmp/opencode cargo test --workspace --all-features
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Expected: all exit 0. If the known `vtorrent-btc` repair-lock flake appears,
rerun with `--test-threads=1` and record it.

- [ ] **Step 3: Rebuild the stage-5 image and record the digest**

The overlay changes the daemon binary, so the previous stage-4 image no longer
matches:

```bash
git archive HEAD | docker build --no-cache -f docker/Dockerfile -t vtorrent/node:pq-overlay -
docker run --rm --entrypoint sha256sum vtorrent/node:pq-overlay /usr/local/bin/vtorrent-daemon
docker image inspect vtorrent/node:pq-overlay --format '{{.Id}}'
```

Write the image tag, image ID, daemon SHA, commit, and the fresh-chain
requirement into `docs/soak-log.md`. Do not start the 168-hour soak.

- [ ] **Step 4: Commit**

```bash
git add docs/post-quantum-migration.md docs/mainnet-readiness.md docs/soak-log.md
git commit -m "docs(overlay): record the hybrid handshake and image"
```

---

### Task 4: Adversarial review and final gates

**Files:**
- Create: `docs/2026-12-08_overlay-mlkem-review.md`
- Modify: source files named by the findings

**Interfaces:**
- Consumes: the design checklist in `docs/superpowers/specs/2026-12-08-overlay-mlkem-design.md`.

- [ ] **Step 1: Dispatch one or two fresh reviewers**

Review the whole overlay diff plus `holepunch.rs`, `crypto.rs`, and the key
file path. Checklist: transcript binding, KEM key/ciphertext tamper, duplicate
PUNCH, dropped CONFIRM, pending-state exhaustion, packet sizes/amplification,
node-ID stability, and no accidental X25519-only fallback.

- [ ] **Step 2: Record findings and fix Critical/Important**

Write `docs/2026-12-08_overlay-mlkem-review.md` with file-level findings,
severity, and the smallest fix. Add a failing regression test for each
Critical/Important finding before fixing it. Defer Minors with a written reason.

- [ ] **Step 3: Run the final gates**

Rerun the Task 3 commands. Expected: all exit 0.

- [ ] **Step 4: Commit**

```bash
git add docs/2026-12-08_overlay-mlkem-review.md
git add <fixed source files>
git commit -m "docs(overlay): record the hybrid handshake review"
```

---

## Self-Review

- **Spec coverage:** Task 1 covers the ML-KEM primitive and dependency. Task 2 covers tags, packets, transcripts, session key, pending state, duplicate PUNCH, CONFIRM retransmission, tamper tests, and MTU. Task 3 covers docs, image rebuild/digest, and the two-socket UDP verification. Task 4 covers the adversarial review and final gates.
- **Step scan:** Each task starts with a failing test or a concrete doc/edit, then implementation, a passing run, and a commit.
- **Type consistency:** `MlKemEphemeral`, `mlkem_encapsulate`, `derive_session_key_v2`, `TAG_PUNCH_V2`, `TAG_PUNCH_ACK_V2`, `TAG_PUNCH_CONFIRM_V2`, and the pending key `(initiator_static, initiator_ephemeral)` are defined once and reused.
- **Review Focus:** The five failure modes each have a named test in Tasks 2 and 3.
- **Proportion:** The plan pins packet layouts, transcript domains, sizes, and test assertions; the exact `ml-kem` array conversions and pending-state representation are left to the builder as the design says.
