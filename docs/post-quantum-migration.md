# Post-quantum migration

**Status: design + primitives. Not activated, not scheduled.**
Written 2026-12-04.

vTorrent is **not** post-quantum ready. Every value-bearing authorisation is
secp256k1 ECDSA, which Shor's algorithm breaks. This document records the
exposure, the measured cost of replacing it, and a staged plan — so the decision
is made with numbers rather than optimism.

## What is exposed

| Function | Primitive | Where | Quantum status |
|---|---|---|---|
| Transaction authorization | ECDSA | `vtorrent-script` `OP_CHECKSIG` | Broken by Shor |
| Addresses | P2PKH, `hash160(pubkey)` | `vtorrent-core/address.rs` | Hides the key only until first spend |
| Staking | ECDSA over the coinstake | `vtorrent-node/chain` | Broken; keys are long-lived and published on-chain |
| Governance votes | recoverable ECDSA | `vtorrent-node/governance.rs` | Broken |
| Cold stake (P2CS) | ECDSA scripts | `vtorrent-script` | Broken |
| Atomic swap HTLCs | ECDSA scripts | `vtorrent-script` | Broken (VTR leg only; the BTC leg inherits Bitcoin's exposure) |
| Overlay key exchange | X25519 | `vtorrent-overlay/crypto.rs` | Broken by Shor |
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
- **`MAX_BLOCK_SIZE = 1,000,000`**. At ~5.3 KB per PQ input (signature +
  public key), a block holds roughly 190 inputs instead of ~4,400. Fees and
  capacity have to be re-derived, not assumed.

## Proposed architecture

1. **Authorization moves out of the script push.** Add a transaction field
   (`auth: Vec<AuthWitness>`) carrying PQ public keys and signatures, committed
   by `sighash`. Scripts reference it by index (`OP_CHECKSIG_PQ <n>`), so
   `MAX_PUSH_SIZE` keeps its meaning for ordinary scripts.
2. **New address type.** `P2PQH`, version byte **58**, which yields a stable
   `Q…` prefix (verified over 5,000 random hashes, as 70 yields `V…`). Address
   length and Base58Check encoding are unchanged, so QR codes, the UI, and
   input validation keep working.
3. **ECDSA is retained only for `LegacyClaim`.** Old keys cannot be changed, so
   the claim path must keep verifying secp256k1 forever. That is a permanent,
   bounded exposure: the snapshot addresses are hash-only until claimed.
4. **Staking, governance, cold-stake, and the VTR swap leg** sign with the same
   ML-DSA key and the same `auth` field.
5. **Overlay** moves to hybrid X25519 + ML-KEM-768; the symmetric layer is
   unchanged.

Because the chain has **not launched**, genesis can define PQ as native: no
migration window for existing holders, only the legacy-claim path stays ECDSA.

## Dependency caveat

`ml-dsa` 0.1 pulls `digest` 0.11 alongside the workspace's 0.10, and a second
`cpufeatures`. In the current inert crate that noise stays out of the daemon
binary (verified: a no-cache rebuild is byte-identical). Before integration,
compare `fips204` (pure Rust, lighter graph) and `pqcrypto-mldsa` (PQClean C
bindings) — the choice affects every crate in the daemon graph.

## Effort

| Stage | Work | Estimate |
|---|---|---|
| 0 | Primitives + address format (done) | — |
| 1 | `auth` field, sighash commit, script opcode, tx versioning | 1-2 weeks |
| 2 | Wallet keys, storage v3, backup/restore, UI | 1-2 weeks |
| 3 | Staking, governance, cold-stake, swap legs | 1-2 weeks |
| 4 | Consensus params (block size, fees, sigops), vectors, adversarial review | 1-2 weeks |
| 5 | Soak on the new image | 168 h |

**Roughly 4-6 weeks of focused work plus a soak** — not a change that fits the
current release window.

## Open decisions

1. **Ship 2.0.0 on ECDSA and make PQ the 2.1 headline, or delay launch by the
   above?** This is the only decision that blocks the others.
2. Scheme: ML-DSA-65 (measured here) versus ML-DSA-44 (2,420 B signatures) or
   Falcon-512 (~666 B, smaller but a harder implementation to get constant-time
   right).
3. Whether to raise `MAX_BLOCK_SIZE` or adopt a weight model, given the 46x
   signature growth.
4. Whether staking keys should be rotated periodically as a stopgap, which
   limits how long an exposed key can be exploited.

## What is true today

- No source or documentation claims post-quantum security.
- `RUSTSEC` tracking is unaffected; this is a design horizon, not a CVE.
- The only shipped code is `vtorrent-pq`, which nothing depends on.
