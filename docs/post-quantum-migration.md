# Post-quantum migration

**Status: in progress. Launch moved until this ships. Stage 4 is done and the
first stage-5 soak was retired on 2026-12-08 to make room for more feature work;
a fresh 168-hour window is required on the final daemon binary.**
Decision taken 2026-12-04: v2.0.0 will launch with native post-quantum
authorisation rather than shipping ECDSA and migrating later. Stage 1, the
desktop wallet, P2PQH hot staking, ML-DSA governance votes, the P2PQCS
cold-stake consensus/producer path, the cold-stake desktop flow, cold-key
governance votes, SPV P2PQCS verification, the PQ VTR swap legs, the RPC
hot-wallet PQ authorisation key, the stage-4 consensus parameters, and the
overlay's hybrid X25519 + ephemeral ML-KEM-768 session exchange are implemented.
Legacy P2PKH/P2CS spending, the BTC swap leg, order-announcement signatures,
and the overlay's X25519 *authentication* remain Shor-broken. The
`review-rc23` window is retained as ECDSA-baseline evidence but no longer
covers the release.

vTorrent is **not** post-quantum ready. Shor-broken paths remain: P2PKH/P2CS
spending, the BTC swap leg, order-announcement signatures, and the overlay's
X25519 authentication. Overlay payload sessions are hybrid X25519 + ephemeral
ML-KEM-768. P2PQH wallet/staking, PQ governance, P2PQCS cold staking, and the
VTR HTLC legs are ML-DSA. This document records the exposure, the measured
cost of replacing it, and a staged plan — so the decision is made with numbers
rather than optimism.

## What is exposed

| Function | Primitive | Where | Quantum status |
|---|---|---|---|
| Transaction authorization (legacy) | ECDSA | `vtorrent-script` `OP_CHECKSIG` | Broken by Shor |
| Transaction authorization (PQ) | ML-DSA-65 | `vtorrent-script` `OP_CHECKSIG_PQ` | PQ-safe |
| Addresses | P2PKH, `hash160(pubkey)` | `vtorrent-core/address.rs` | Hides the key only until first spend |
| Staking | P2CS ECDSA; P2PQH/P2PQCS ML-DSA | `vtorrent-node/chain` | Legacy P2CS broken; PQ paths PQ-safe |
| Governance votes | recoverable ECDSA (legacy); ML-DSA PQ votes | `vtorrent-node/governance.rs` | Legacy broken; PQ votes PQ-safe |
| Cold stake (P2CS) | ECDSA scripts | `vtorrent-script` | Broken |
| Atomic swap HTLCs | ECDSA (BTC) / ML-DSA (VTR) | `vtorrent-script` | BTC inherits Bitcoin's exposure; VTR leg PQ-safe |
| Overlay key exchange | X25519 + ephemeral ML-KEM-768 | `vtorrent-overlay/holepunch.rs` | Confidentiality PQ-safe (hybrid); authentication still X25519 |
| Overlay payload | ChaCha20-Poly1305 | `vtorrent-overlay` | Fine; Grover halves the margin |
| Block/tx/merkle hashing | SHA-256 | `vtorrent-node` | Fine (~128-bit effective) |
| Torrent piece integrity | SHA-1 | `vtorrent-torrent` | Already collision-weak; non-consensus |

The worst case is **staking**: the public key sits on-chain in the coinstake
input, and the key must stay hot to keep staking. A quantum adversary could
derive it and produce blocks as that staker.

## Measured cost of the replacement

`vtorrent-pq` now holds working ML-DSA-65 (FIPS 204) primitives, tested. The
numbers below are measured on this workspace, not quoted:

| | ML-DSA-65 | secp256k1 today | Factor |
|---|---:|---:|---:|
| Public key | 1,952 B | 33 B | 59x |
| Signature | 3,309 B | 71-72 B | 46x |
| Secret seed | 32 B | 32 B | — |
| Verify | ~101 µs | ~50 µs | 2x |

Those sizes collide with two hard consensus constants:

- **`MAX_PUSH_SIZE = 520`** (`vtorrent-script/script.rs`). A 3,309-byte
  signature cannot be pushed into a script. A PQ script type alone is not
  enough; the transaction needs somewhere to carry it.
- **`MAX_BLOCK_SIZE = 2,000,000`** (stage 4). At ~5.3 KB per PQ input (signature
  + public key), a block holds roughly 380 inputs instead of ~8,800. The
  genesis block is larger (~3.09 MB) and is exempt because it is never relayed.

## Wire format (stage 1, frozen)

The consensus encoding is bincode 1.3 with the defaults used by
`bincode::serialize`: little-endian fixed-width integers, `u64` length prefixes,
a one-byte `Option` tag, and enum variants as `u32`. Struct fields are written
in declaration order with no names, framing, or version-dependent branches.

`Transaction` is encoded as:

| # | Field | Encoding |
|---|---|---|
| 1 | `version: u32` | 4 bytes LE |
| 2 | `tx_type: TxType` | 4 bytes LE |
| 3 | `inputs: Vec<TxInput>` | `u64` count, then each input |
| 4 | `outputs: Vec<TxOutput>` | `u64` count, then each output |
| 5 | `lock_time: u32` | 4 bytes LE |
| 6 | `claim_address: Option<String>` | 1-byte tag; if 1, `u64` length + UTF-8 bytes |
| 7 | `claim_signature: Option<Vec<u8>>` | 1-byte tag; if 1, `u64` length + bytes |
| 8 | `auth: Vec<AuthWitness>` | `u64` count, then each witness |

`TxInput`: `prev_txid: [u8; 32]`, `prev_vout: u32`, `script_sig: Vec<u8>`,
`sequence: u32`.

`TxOutput`: `value: u64`, `script_pubkey: Vec<u8>`.

`AuthWitness`: `public_key: Vec<u8>`, `signature: Vec<u8>`. It is defined once in
`vtorrent-script` and shared by the node and SPV transaction mirrors;
duplicating the struct in another crate is a format drift waiting to happen.

The `auth` field is **always encoded**, including when empty: every transaction
carries its 8-byte zero length prefix. `#[serde(default)]` is kept only for
non-consensus serde formats and does not make the bincode encoding
backward-compatible. `skip_serializing_if` must never be used on a consensus
field: bincode emits no bytes for it, and the decoder then reads the following
bytes (or fails) instead of reconstructing the field.

Signing is not circular. The sighash commits to the witness set with every
`signature` replaced by an empty `Vec`, while the txid commits to the real
signatures. Public keys, their order, and the witness count are signed; the
signatures are not. This mirrors how `scriptSig` is cleared for ECDSA and lets
every input be signed independently of the others.

Consequences, accepted because the chain has not launched:

- every txid changes;
- the genesis hash and every merkle root containing a transaction change;
- every fixture that hardcodes a txid, merkle root or sighash changes;
- pre-PQ chain data cannot be decoded by this build, and no migration path is
  owed because no chain has launched.

The transaction mirror in `vtorrent-spv/src/stake.rs` is part of this format: it
must carry the same `auth` field and append the same bytes in `sighash`, or SPV
stake proofs compute a different txid than the node that produced them.

The live P2P handshake moves from protocol 3 to 4. An old peer would decode the
known prefix, ignore the trailing auth bytes, and compute a different txid;
the exact-version handshake is what stops mixed-format peers from exchanging
blocks at all.

## Invariants

Retained:

- `txid = SHA256d(bincode(tx))`.
- `sighash(i, subscript) = SHA256d(bincode(tx') || SIGHASH_ALL)`, where `tx'` is
  `tx` with every `script_sig` cleared except input `i`, which is set to
  `subscript`, and every `auth[j].signature` replaced by an empty `Vec`.
  Public keys and the witness count remain. The incremental implementation must
  be byte-identical to that bincode reference, including the empty `auth`
  length prefix when there are no witnesses. The reference test stays; the
  pinned golden value changes because the format changed, not because the
  invariant was retired.
- `serialized_size == bincode::serialized_size`.
- Block framing is unchanged.

Not retained:

- byte compatibility with the pre-PQ encoding;
- decoding a pre-PQ transaction from an old stream;
- silent forward compatibility. `bincode::deserialize` allows trailing bytes, so
  a field appended by a newer encoder would be ignored by an older decoder,
  which would then compute a different txid. A future field must bump `version`
  and be rejected by validation when the version is unknown.

### Versioning rule

`Transaction.version` is committed in the txid and sighash, but it is a
semantic marker, not a self-describing envelope: the decoder always expects the
current field list and validation checks the version after decoding. This build
accepts versions `1` (no PQ authorisation) and `2` (ML-DSA authorisation
permitted); a non-empty `auth` requires version 2. A future field is added by
appending it, bumping the version, updating the accepted set, and either
rebuilding genesis (pre-launch) or scheduling a hard fork. `serde` attributes
are not part of that scheme.

## Script opcode (stage 1b, implemented)

`OP_CHECKSIG_PQ` is byte `0xb3`, the first unused opcode after
`OP_CHECKSEQUENCEVERIFY`. It avoids the push limit by reading the witness from
the transaction, not the stack:

```
scriptSig:    <witness index>            (small integer push)
scriptPubKey: <20-byte hash160(pubkey)> OP_CHECKSIG_PQ
```

Execution pops the expected hash, pops the index, reads `tx.auth[index]`, and
requires `hash160(public_key) == expected hash` before verifying `signature`
over the input's sighash with ML-DSA-65. The sighash has all auth signatures
cleared, as defined above. Both encodings must be exactly `PUBLIC_KEY_LEN` and
`SIGNATURE_LEN`; any other length is rejected before the parser runs. The
witness never enters the stack, so `MAX_PUSH_SIZE` stays 520 and ordinary
scripts are unaffected. `ScriptEnv` gains `auth: Arc<Vec<AuthWitness>>`; it
derives `Default`, so constructors built from `ScriptEnv::default()` remain
source-compatible, while explicit struct literals gain the field.

Failure modes that must be tested: index out of range, hash mismatch, wrong
signature length, valid signature over a different input's sighash, and a
witness reused across two inputs. Reuse needs no separate used-index flag: the
signature is bound to one input's sighash, so it cannot authorise a second
input unless the two sighashes collide. The opcode tests live in
`vtorrent-script/src/engine/tests.rs`; the node's apply and mempool paths pass
the auth vector into `ScriptEnv`, and
`test_verify_tx_scripts_accepts_pq_witness` exercises that path.

## Format-change checklist

The format change is one deliberate commit, not a sequence of test fixes.

1. Freeze the field list and encoding (this document).
2. Make the incremental sighash byte-identical to the bincode reference, with
   scriptSigs and auth signatures cleared as specified, and restore
   `test_sighash_matches_bincode_reference` to its pre-PQ form.
3. Update every transaction mirror (`vtorrent-spv/src/stake.rs`) in the same
   change.
4. Recompute `GENESIS_HASH` from `create_genesis_block().hash()` and replace the
   constant, recording the old value.
5. Recompute every hardcoded txid, merkle root, stake-proof fixture, and
   governance/chain expectation from the new format. Relaxing an assertion is
   not a fix.
6. Recompute pinned txid/sighash hex fixtures and record the old values.
7. Run `cargo test -p vtorrent-node --lib`, then the workspace with
   `--all-features`, then clippy.
8. Rebuild the daemon image no-cache and record the digest. The `review-rc23`
   window is ECDSA-baseline evidence only.

## Stage 2 wallet (implemented for the desktop app)

The schema, migration rule, and signing flow are in
`docs/pq-wallet-design.md`. In short: wallet format 3 adds `pq_keys` and
`default_pq_address`; a v1/v2 wallet derives its first PQ seed from its first
ECDSA WIF, so a pre-migration backup reproduces the same Q… address. Later PQ
keys are random and persisted. `TxBuilder` resolves Q outputs, charges P2PQH
inputs their 5,328-byte witness size, appends auth entries, sets transaction
version 2, and signs after the auth set is complete. The Tauri wallet merges V
and Q addresses and passes both key sets to the builder.

The daemon/RPC hot wallet is deliberately out of scope for this stage. It is a
single-WIF wallet with its own `HotWalletData` format; giving it PQ keys is a
separate storage/API change.

## Build evidence (stage 1)

Two independent `docker build --no-cache` runs from a `git archive` of
`cdebe82` (2026-12-04, rust 1.92.0, pinned base images) produced the same
daemon binary:

- Daemon SHA-256:
  `ac19b55dcd3c981c780bbe4f7ff2e2ab4a4d35e49821336fc0a1ffc100fe9c9f`
- Image IDs: `sha256:0acaca854ab4…` and `sha256:466219adac19…`. The image
  config timestamp differs; the daemon binary does not.

The ECDSA baseline was `888ea142d9e3…`. A PQ soak must run on
`ac19b55dcd3c…`; the `review-rc23` window does not cover it. This digest
predates stage 2 (wallet crates changed), so rebuild and record a fresh digest
before the next soak.

## Build evidence (stage 2)

Two independent `docker build --no-cache` runs from `45b0162` produced the same
daemon binary:

- Daemon SHA-256:
  `86ff5c1cce02b174f0f316d3801a1c7a4a395f82a906ad43a9a328642183dcdc`
- Image IDs: `sha256:2f0582d80b49…` and `sha256:24385ce59719…`. The image
  config timestamp differs; the daemon binary does not.

The stage-1 digest `ac19b55dcd3c…` predates the wallet changes and no longer
covers the tree. A soak on the wallet/desktop slice must use `86ff5c1c…`.

## Build evidence (stage 3)

Two independent `docker build --no-cache` runs from `4760762` produced the same
daemon binary:

- Daemon SHA-256:
  `71ef8567e81f5359ba3b3d5c8cd3ad9a2423da0b6b950448e81698b705eeb0f1`
- Image IDs: `sha256:4b6dffe2f4b0…` and `sha256:584423df906f…`. The image
  config timestamp differs; the daemon binary does not.

The stage-2 digest `86ff5c1cce02…` predates PQ staking and no longer covers
the tree. A soak on the staking slice must use `71ef8567e81f…`.

## Build evidence (stage 3 governance)

A no-cache build from `9dd5cf4` produced:

- Daemon SHA-256:
  `0c3d222be18e8c820102bd3a366f428fe21ca278196e772e1be54d76d41691b9`
- Image ID: `sha256:a7d7cc68d11c…`.

The `71ef8567e81f…` digest predates the governance changes. Reproducibility
was established by the two-build checks in the preceding sections; this image
is the current tree checkpoint before cold-stake and swap work.

## Build evidence (P2PQCS)

A no-cache build from `1760702` produced:

- Daemon SHA-256:
  `419c3f8e65de45e2f571a7038882a1efc8c82ed8e2f328c82805aaea21e81921`
- Image ID: `sha256:fe4f1b68f2d6…`.

The `0c3d222b…` governance digest predates the P2PQCS consensus/producer
changes.

## Proposed architecture

1. **Authorization moves out of the script push.** Add a transaction field
   (`auth: Vec<AuthWitness>`) carrying PQ public keys and signatures, committed
   by `sighash`. Scripts reference it by index (`OP_CHECKSIG_PQ <n>`), so
   `MAX_PUSH_SIZE` keeps its meaning for ordinary scripts.
2. **New address type.** `P2PQH`, version byte **58**, which yields a stable
   `Q…` prefix (verified over 5,000 random hashes, as 70 yields `V…`). Address
   length and Base58Check encoding are unchanged, so QR codes, the UI, and
   input validation keep working.
   The version byte is a **scheme registry**, reserved in `vtorrent-pq`:
   `58` ML-DSA-65 (implemented), `59` ML-DSA-44, `60` Falcon-512, `61`
   SLH-DSA. Reserving them now means a later scheme needs a new script type and
   a soft fork, not an address migration that strands balances.
3. **ECDSA is retained only for `LegacyClaim`.** Old keys cannot be changed, so
   the claim path must keep verifying secp256k1 forever. That is a permanent,
   bounded exposure: the snapshot addresses are hash-only until claimed.
4. **Staking, governance, cold-stake, and the VTR swap leg** sign with the same
   ML-DSA key and the same `auth` field.
5. **Overlay** uses hybrid X25519 + ephemeral ML-KEM-768 for session
   confidentiality; the symmetric layer is unchanged, and peer authentication
   is still X25519. `overlay.key` stays the 32-byte X25519 secret; the V2
   handshake is a hard cut with a one-byte CONFIRM_ACK. When the responder's
   ACK budget is exhausted it adds a stateless HMAC cookie challenge
   (`0x09`/`0x0A`), so an unsolicited 65-byte PUNCH never earns the 1281-byte
   ACK without proving return routability.

Because the chain has **not launched**, genesis can define PQ as native: no
migration window for existing holders, only the legacy-claim path stays ECDSA.

## Dependency choice

`vtorrent-pq` uses `ml-dsa` 0.1.2 (RustCrypto), pinned exactly. The alternatives
were compared on 2026-12-04:

- `fips204` 0.5 is pure Rust and lighter, but it is a smaller, newer
  implementation; switching would require revalidating the primitives.
- `pqcrypto-mldsa` 0.1 binds the PQClean C implementation. That adds a C
  toolchain and a cross-compilation surface to consensus code and to the
  desktop bundles.

The RustCrypto implementation stays: pure Rust, maintained in the same crypto
family as the rest of the workspace, and already measured. The extra `digest`
0.11 and `cpufeatures` copies are build noise, not a behavioural risk. The pin
matters: a 0.1.x update must not change consensus silently.

Integrating the crate into `vtorrent-script` brings that graph into the daemon
binary, so the "inert crate" property ends with this stage. Verify the daemon
digest after the change.

## Effort

| Stage | Work | Estimate |
|---|---|---|
| 0 | Primitives + address format | done |
| 1a | Wire format, `auth` field, unconditional sighash commitment | done |
| 1b | `OP_CHECKSIG_PQ`, P2PQH script type, node verification path | done |
| 2 | Wallet keys, storage v4, backup/restore, desktop Q send/receive | desktop done; RPC hot wallet has a PQ authorisation key but V spending remains ECDSA |
| 3 | Staking, governance, cold-stake, swap legs | P2PQH staking + PQ governance + P2PQCS cold-stake + desktop flow + cold-key governance + SPV + PQ VTR swap legs done; overlay hybrid and RPC hot-wallet PQ spending remain |
| 4 | Consensus params (block size, fees, sigops), vectors, adversarial review | done 2026-12-07; flat 2 MB, 40k sigops, protocol 5, pinned vectors |
| 5 | Soak on the new image | 168 h |

**Roughly 4-6 weeks of focused work plus a soak** — not a change that fits the
current release window.

## Open decisions

1. ~~Ship 2.0.0 on ECDSA or delay~~ **Decided 2026-12-04: delay launch**; v2.0.0
   ships with native PQ authorisation.
2. ~~Scheme choice~~ **Decided 2026-12-04: ML-DSA-65**, NIST category 3, with
   ML-DSA-44, Falcon-512 and SLH-DSA reserved in the version-byte registry.
   Pure PQ, not hybrid: a quantum adversary defeats the ECDSA leg anyway, so
   hybrid would add size without protecting against the threat.
3. ~~Whether to raise `MAX_BLOCK_SIZE` or adopt a weight model~~ **Decided
   2026-12-07: flat `MAX_BLOCK_SIZE = 2,000,000` with `MAX_BLOCK_SIGOPS =
   40,000`, `OP_CHECKSIG_PQ = 2` sigops, and no weight model before launch.**
4. Whether staking keys should be rotated periodically as a stopgap, which
   limits how long an exposed key can be exploited.

## What is true today

- No source or documentation claims post-quantum security.
- `RUSTSEC` tracking is unaffected; this is a design horizon, not a CVE.
- The desktop wallet stores ML-DSA keys (format v4), lists `Q…` addresses, and
  can receive and spend P2PQH outputs, including mixed ECDSA/PQ inputs and Q
  payment URIs. The design is in `docs/pq-wallet-design.md`.
- P2PQH hot staking is implemented: a Q… UTXO produces a version-2 coinstake
  with an ML-DSA auth witness and re-locks to the same P2PQH script. The
  design is in `docs/pq-staking-design.md`.
- ML-DSA governance votes are implemented: the VTRV3 vote payload references an
  `auth` witness that signs the governance digest, and the vote transaction is
  paid by ordinary V… inputs. The design is in `docs/pq-governance-design.md`.
- P2PQCS consensus and producer support is implemented: ML-DSA hot staking and
  cold spending branches with a timelock, coinstake re-locking, and the
  non-coinstake cold-branch rule. Wallet generation/storage, encrypted
  spending-seed export/restore, offline raw/P2SH cold spends, the desktop
  create/import/list/fund/delegate flow, cold-spending-key governance votes, and
  SPV verification of P2PQCS stake proofs are implemented. The script design is
  in `docs/pq-cold-staking-design.md`.
- The stage-4 consensus parameters are implemented: a 2 MB post-genesis block,
  40,000 sigops, `OP_CHECKSIG_PQ` at 2 sigops, protocol version 5, real decode
  length bounds, a per-connection egress budget, full-block fallback for
  compact-block receipt, deterministic ML-DSA/PQ-consensus vectors, and the
  stage-4 adversarial review. The design is in
  `docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`. The
  vectors are regression pins, not independent proof; an ACVP cross-check is a
  follow-up. The default block-body cache is 1,024 bodies (the event-bridge
  minimum); a byte-bounded cache is a follow-up. There is no activation
  height: v2.0.0 starts on these rules, and the stage-5 soak needs a fresh
  image and chain.
- Overlay discovery is wired: UDP 22526 by default, PEX `overlayaddr`
  exchange, a BEP-5 rendezvous under `SHA1("vtorrent-overlay-v1")`, and GitHub
  seed lines. The 168-hour soak remains isolated; discovery is verified by
  unit/two-socket tests and `scripts/smoke/overlay-discovery.sh`, a
  two-container PEX-only run that pins `.2`/`.3` addresses with `--overlay-addr`
  and performs a hybrid handshake without STUN, DHT, or GitHub bootstrap.
- The daemon/RPC hot wallet stores an ML-DSA authorisation key derived from its
  WIF and uses it for VTR swap claims/refunds. Its balance, coin selection,
  send, and change paths remain single-WIF/V; the BTC leg and order-announcement
  signatures remain ECDSA. The overlay session exchange is hybrid X25519 +
  ephemeral ML-KEM-768; peer authentication is still X25519.
