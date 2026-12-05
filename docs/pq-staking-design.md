# PQ staking design (stage 3)

**Status: P2PQH hot staking implemented 2026-12-05.**
Wire format and `OP_CHECKSIG_PQ` are in `docs/post-quantum-migration.md`;
wallet keys and P2PQH sends are in `docs/pq-wallet-design.md`.

## Scope

This stage adds native ML-DSA authorisation to **plain hot staking**: a wallet
whose UTXO is locked to a P2PQH script produces coinstakes signed by its ML-DSA
key. It does not yet cover cold-stake (P2CS), governance votes, or the VTR swap
legs; those still use secp256k1.

## Consensus changes

- `is_stakeable_with` accepts `P2PKH`, `P2PQH`, and `P2CS`. P2PQH is only
  counted toward the staked supply when a staking engine can actually produce a
  valid coinstake for it.
- `Chain::get_utxos_for_staking_address`:
  - `V…` → P2PKH script plus P2CS outputs whose staking hash matches.
  - `Q…` → the exact 22-byte P2PQH script (`<hash160(pubkey)> OP_CHECKSIG_PQ`).
- A P2PQH coinstake is a version-2 transaction with one `AuthWitness`:
  - `scriptSig`: `<0>` (the witness index);
  - `auth[0].public_key`: the ML-DSA verifying key;
  - `auth[0].signature`: ML-DSA signature over the input sighash;
  - output 1 re-locks the staked value plus reward to the **same** P2PQH
    script, so the stake continues.
- The sighash clears auth signatures, so the public key, witness count, and
  order are signed while the signature itself is not. This is the stage-1 rule.

No separate re-lock rule is needed for P2PQH: unlike P2CS, the staking key
owner controls the funds, so there is no hot-key/cold-key split to police.

## Staking engine

`StakingEngine` holds an optional PqKeypair alongside the optional WIF. The
matching rules are:

| UTXO script | Selected when |
|---|---|
| P2PKH (engine address) | exact script match |
| P2PQH (engine address) | exact script match and `pq_key` is present |
| P2CS | engine holds the hot WIF |

`StakingEngine::with_keys(address, wif, pq_key, fast)` constructs any
combination. The runtime command is:

```rust
StakingCommand::Start {
    address: String,
    wif: Option<Zeroizing<String>>,
    pq_key: Option<PqKeypair>,
}
```

The RPC hot wallet is still single-WIF/ECDSA, so it sends `pq_key: None` and
skips Q staking intents. The desktop Tauri command looks up the wallet's
ML-DSA key for a `Q…` address and passes it in. `start_node` re-reads a
persisted Q staking intent after unlock and resumes it with the wallet key; the
RPC auto-resume path deliberately skips Q addresses.

The daemon CLI/`NodeConfig` startup path has no PQ seed yet; it remains
ECDSA/WIF-only until that config surface is added.

## Tests

- `staking::tests::test_pq_staking_signs_a_p2pqh_coinstake`: builds a P2PQH
  coinstake, checks version 2, the auth witness, the `<0>` scriptSig, the
  re-lock output, and verifies the input through the script engine.
- `staking::tests::test_p2pqh_without_a_pq_key_is_not_selected`: an engine
  without the key never selects a P2PQH UTXO.
- `consensus::tests::test_is_stakeable_accepts_p2pkh_p2cs_and_p2pqh`: P2PQH is
  included in the staked-supply denominator; P2SH/P2PK/OP_RETURN/non-standard
  remain excluded.
- `chain::chain_tests::test_pq_coinstake_block_is_accepted`: a PQ coinstake
  block is applied to a regtest chain, the UTXO root matches, and the new
  P2PQH stake output is returned by `get_utxos_for_staking_address`.

## Remaining

- SPV verification of P2PQH/P2PQCS stake proofs (`vtorrent-spv` still verifies
  only the ECDSA/P2CS coinstake signature path).
- P2PQCS cold-stake wallet export/import and UI (consensus + producer are in
  `docs/pq-cold-staking-design.md`).
- VTR HTLC claim/refund legs for atomic swaps.
- Daemon CLI startup PQ staking key (`NodeConfig`).
- RPC hot-wallet PQ storage and staking.

PQ governance votes are implemented separately; see
`docs/pq-governance-design.md`.
