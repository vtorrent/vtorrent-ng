# PQ governance design (stage 3)

**Status: ML-DSA governance votes implemented 2026-12-05; P2PQCS
cold-spending-key votes and the desktop cold-vote card implemented 2026-12-06.**
Staking is in `docs/pq-staking-design.md`; the wire format and wallet are in
`docs/post-quantum-migration.md` and `docs/pq-wallet-design.md`.

## Scope

This stage gives a `Q…` stake a vote whose authorisation is ML-DSA. It does
not change proposal deposits, tally thresholds, vote locking, or the ECDSA
vote path. The RPC hot wallet remains WIF/ECDSA; the desktop wallet casts PQ
votes when it holds a mature P2PQH stake, or when the owner supplies a P2PQCS
spending-key file.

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

## P2PQCS cold-spending-key ownership

A P2PQCS contract's **cold spending key** owns the vote. The hot staking key
cannot vote for the contract.

`PqSignedVote::owner` now classifies the referenced UTXO:

- `P2PQH`: the witness must hash to the stake script hash;
- `P2PQCS { spending_hash, .. }`: the witness must hash to `spending_hash`;
  a witness matching `staking_hash` is rejected.

The returned owner is the cold `Q…` address, so the vote is attributed to the
cold key rather than the staking operator.

The desktop command is separate from the P2PQH/ECDSA path:

```text
submit_pqcs_governance_vote(proposal_id, choice, wallet_passphrase, otp_code,
                            spending_key_path, spending_key_passphrase)
```

It loads the encrypted spending-key file, rebuilds that export's exact P2PQCS
script, and uses `chain.get_utxos_for_script` rather than scanning by spending
hash. A cold key that backs two contracts therefore votes with the contract
named by the file.

A vote-locked coinstake successor keeps its `voting_origin` and
`voting_origin_height`; the command resolves them from
`governance.locked_utxos` at the vote height, matching `record_vote`. It
rejects an origin already in `record.voted_outpoints` or in a pending mempool
vote before building. The payer V… inputs still require
the wallet passphrase and 2FA; the spending seed is decrypted only for the
signature and is not stored.

The Governance page has a separate “Cold-stake vote” card for the file,
choices, wallet credentials, and 2FA. Web mode reports that the desktop app is
required.

## Tests

- `governance::pq_vote_tests::pq_vote_records_a_p2pqh_stake`
- `governance::pq_vote_tests::pq_vote_records_a_p2pqcs_cold_key`
- `governance::pq_vote_tests::pq_vote_rejects_the_p2pqcs_hot_key`
- `governance::pq_vote_tests::tampered_pq_vote_signature_is_rejected`
- `governance::pq_vote_tests::pq_vote_rejects_a_tampered_p2pqcs_cold_signature`
- `governance::pq_vote_tests::pq_vote_against_a_non_p2pqh_stake_is_rejected`
- `governance::pqcs_vote_selection_tests::locked_successor_uses_the_preserved_origin`
- `tx_builder::tests::extra_auth_is_placed_first_and_sets_version_two`
- `tx_builder::tests::extra_auth_fee_covers_the_real_serialized_size`
- `tx_builder::tests::op_return_script_recipient_can_carry_one_satoshi`

The existing ECDSA governance tests are unchanged and remain the regression
baseline.

## Remaining

- The governance UI auto-selects the largest mature Q… stake for the P2PQH
  path; a per-proposal voter selector is still a UI follow-up.
- VTR swap legs.
- The RPC hot wallet still cannot hold an ML-DSA voting key.
