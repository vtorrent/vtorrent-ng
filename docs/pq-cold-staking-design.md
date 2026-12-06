# PQ cold-stake design (stage 3)

**Status: consensus + producer slice implemented 2026-12-05. Wallet key
lifecycle, offline raw/P2SH spend builder, and Tauri/UI create/import/list/fund/
delegate flow implemented 2026-12-06; governance vote ownership and SPV
stake-proof verification remain.**

The ECDSA P2CS script is in `docs/cold-staking-p2cs-design.md`. This document
defines its ML-DSA replacement.

## Script

```text
OP_IF
  <staking_hash20> OP_CHECKSIG_PQ
OP_ELSE
  <locktime> OP_CHECKLOCKTIMEVERIFY OP_DROP
  <spending_hash20> OP_CHECKSIG_PQ
OP_ENDIF
```

- `staking_hash20` is `hash160` of the hot ML-DSA verifying key.
- `spending_hash20` is `hash160` of the cold ML-DSA verifying key.
- ScriptSig hot branch: `<witness index> OP_TRUE`.
- ScriptSig cold branch: `<witness index> OP_FALSE`.
- `OP_CHECKSIG_PQ` reads `Transaction.auth[index]`, checks the public-key hash,
  and verifies the input sighash. The witness never enters the stack.

`ScriptType::P2PQCS { staking_hash, spending_hash, locktime }` is a distinct
classifier shape. It must not be confused with P2CS, P2PQH, or HTLC.

## Validation

- `is_stakeable_with` accepts P2PQCS.
- `get_utxos_for_staking_address(Q…)` returns P2PQH outputs plus P2PQCS outputs
  whose `staking_hash` matches the Q hot address.
- A coinstake spending P2PQCS uses the hot branch and must re-lock all value to
  the same P2PQCS script. The existing P2CS redirect/burn checks are extended
  to P2PQCS.
- A non-coinstake P2PQCS spend must use the cold branch (`OP_FALSE`) and the
  spending witness; the existing `p2cs_cold_spend_authorized` rule is extended
  with a P2PQCS branch-selector check. The script engine already verifies the
  witness itself.
- P2SH-wrapped P2PQCS is recognized by the redeem-script helpers, as P2CS is
  today.

## Staking producer

`StakingEngine` holds the hot `PqKeypair`. For a P2PQCS candidate:

- the staking hash must match the engine's Q address hash;
- the coinstake is version 2 with `auth[0]` for the hot key;
- scriptSig is `<0> OP_TRUE`;
- the stake output re-locks to the same P2PQCS script.

The cold spending key is never held by the staking engine; it is used only by
the wallet's offline cold-spend path.

## Wallet slice

`PqColdStakeKeys` in `vtorrent-wallet` stores the hot staking seed and the
P2PQCS script; the cold spending seed is written only to the encrypted file
produced by `pq_cold_stake_export::export_pq_spending_key`. Restore verifies the
spending seed against the spending address and the rebuilt script, and accepts
an empty hot seed so an imported record is spend-only.

`build_p2pqcs_spend` signs the cold branch for a raw P2PQCS output or a
P2SH-wrapped one. The scriptSig is `<index> OP_FALSE` (plus the redeem script
for P2SH), and the ML-DSA signature commits to the UTXO script, matching the
node's `p2cs_cold_spend_authorized` check. `p2sh_p2pqcs_script_pubkey` wraps a
P2PQCS redeem script in P2SH; the wrapper is spendable but not stakeable.

## Desktop flow

The Staking page defaults to post-quantum and keeps ECDSA behind a legacy
toggle. PQ mode calls `create_pq_cold_stake`, `import_pq_cold_stake`,
`get_pq_cold_stake_contracts`, and `fund_pq_cold_stake`; the owner can list a
stored contract after restart, start staking from its hot seed, fund it, or
re-display the hot-key package. The delegate tab accepts either package kind
and passes a PQ seed through `start_staking`'s `staking_pq_seed`. Funding may
spend both `V…` and `Q…` UTXOs. PQ actions are desktop-only; the web RPC wallet
is ECDSA. A wallet-resolved `Q…` staking address counts as owned in
`get_staking_status`.

## Remaining

- Governance vote ownership for a P2PQCS spending key.
- SPV verification of P2PQCS stake proofs.
