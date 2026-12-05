# PQ governance design (stage 3)

**Status: ML-DSA governance votes implemented 2026-12-05.**
Staking is in `docs/pq-staking-design.md`; the wire format and wallet are in
`docs/post-quantum-migration.md` and `docs/pq-wallet-design.md`.

## Scope

This stage gives a `Q…` stake a vote whose authorisation is ML-DSA. It does
not change proposal deposits, tally thresholds, vote locking, or the ECDSA
vote path. The RPC hot wallet remains WIF/ECDSA; the desktop wallet casts PQ
votes when it holds a mature P2PQH stake.

## Vote format

`VTRV3` is a 54-byte OP_RETURN payload:

```
"VTRV3" | proposal_id (8) | choice (1) | outpoint txid (32) | vout (4) | auth_index (4)
```

The ML-DSA signature does **not** travel in the OP_RETURN. It lives in
`Transaction.auth[auth_index]`, alongside the public key. This avoids a
5.2 KB script push and keeps the vote payload constant-size.

The digest is:

```
SHA256d("vTorrent governance vote v3\0" || genesis || VTRV3 payload)
```

It commits to the proposal, choice, voting outpoint, genesis, and auth index.
The vote transaction's own inputs are authorised separately; the voter's
P2PQH UTXO is referenced but not spent, so it remains locked by the governance
lock and can be re-locked by a coinstake.

`PqSignedVote::owner` verifies:

- the auth index is in range;
- the witness public key hash matches the P2PQH stake script;
- the ML-DSA signature verifies over the vote digest.

`VTRV2` ECDSA votes remain accepted. `VTRV1` unsigned votes are still rejected.

## Building and submission

- `TxBuilder::auth_witness` attaches an authorisation that is not tied to an
  input. Extra witnesses are placed before input witnesses so the vote auth
  index is deterministically 0; their serialized bytes are included in fee
  estimation.
- `vtorrent_wallet_service::build_governance_payment_with_auth` builds the
  vote transaction from ordinary V… payer UTXOs and the vote witness.
- The Tauri `submit_governance_vote` command:
  1. reads the wallet's public Q… scripts and checks the chain for a mature
     P2PQH stake created before the proposal;
  2. if one exists, verifies the passphrase/2FA, signs the governance digest
     with the wallet's ML-DSA key, builds the vote transaction with V… payer
     inputs, attaches `auth[0]`, and admits/broadcasts it;
  3. otherwise falls back to the existing ECDSA RPC vote path.
- One-satoshi OP_RETURN outputs are allowed below the dust floor; other raw
  scripts remain subject to the dust check.

## Tests

- `governance::pq_vote_tests::pq_vote_records_a_p2pqh_stake`
- `governance::pq_vote_tests::tampered_pq_vote_signature_is_rejected`
- `governance::pq_vote_tests::pq_vote_against_a_non_p2pqh_stake_is_rejected`
- `tx_builder::tests::extra_auth_is_placed_first_and_sets_version_two`
- `tx_builder::tests::extra_auth_fee_covers_the_real_serialized_size`
- `tx_builder::tests::op_return_script_recipient_can_carry_one_satoshi`

The existing ECDSA governance tests are unchanged and remain the regression
baseline.

## Remaining

- The governance UI auto-selects the largest mature Q… stake; a per-proposal
  voter selector is still a UI follow-up.
- PQ cold-stake and VTR swap legs.
- The RPC hot wallet still cannot hold an ML-DSA voting key.
