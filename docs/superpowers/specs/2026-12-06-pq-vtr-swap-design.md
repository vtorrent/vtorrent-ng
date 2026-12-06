# PQ VTR swap legs and RPC hot-wallet keys

**Status: proposed 2026-12-06.** Scope: native ML-DSA authorisation for the
VTR side of atomic swaps, plus PQ key storage in the daemon/RPC hot wallet. The
BTC side remains Bitcoin’s ECDSA.

## Intent

A VTR HTLC currently locks to two secp256k1 `hash160` keys and is claimed or
refunded with a WIF signature. That is the last value-bearing ECDSA path on
vTorrent (legacy claims are intentionally permanent). The daemon/RPC hot wallet
is also still a single-WIF ECDSA wallet, so both the daemon and the desktop
swap flows depend on it.

This slice makes the VTR HTLC PQ-native and gives the RPC hot wallet an ML-DSA
key, so a swap’s VTR leg is authorised the same way as every other value
transfer.

## Goals

- Add a `PqHtlc` script type with a SHA-256 claim branch and a CLTV refund
  branch, both using `OP_CHECKSIG_PQ` and `Transaction.auth`.
- Change the VTR `Htlc` helpers to build/claim/refund the PQ contract.
- Add `maker_pq_address` / `taker_pq_address` to the swap order, match, import,
  recovery, and UI surfaces while keeping the V addresses as funding/identity.
- Store an ML-DSA seed in `HotWalletData` v2, migrate v1 wallets by deriving it
  from the WIF, expose the Q address, and load the key on unlock/lock.
- Use the hot-wallet Q key for maker refunds and, on the desktop, for taker
  claims after syncing the desktop wallet’s Q key into the RPC state. The Q key
  is an HTLC authorisation key; swap value and change stay on V… addresses.
- Replace the fixed 10,000-sat VTR HTLC fee with a fee that covers the ~5.3 KB
  PQ witness.

## Non-goals

- Changing Bitcoin’s HTLC or the BTC claim/refund path.
- Legacy claims (permanent ECDSA).
- Changing hash-lock/preimage semantics, order matching, DEX pricing, or the
  swap deadline policy.
- Stage 4 fee/weight model decisions; this slice uses a conservative fixed fee.
- Removing the `VTRV2`/ECDSA HTLC code from the script crate; it may remain for
  historical tests but is no longer used by VTR swaps.

## Constraints

- The VTR HTLC is a raw scriptPubKey, not P2SH. It stays below `MAX_PUSH_SIZE`
  because keys travel in `auth`, not in pushes.
- Claim scriptSig: `<auth_index> <preimage> OP_TRUE`.
- Refund scriptSig: `<auth_index> OP_FALSE`.
- The claim branch pins the preimage length to 32 bytes with `OP_SIZE` so the
  BTC and VTR legs cannot be satisfied with different encodings.
- The refund branch uses the existing CLTV/sequence rules.
- The hot-wallet PQ seed is derived from the first WIF with
  `SHA256("vtorrent-ng-pq-seed-v1" || wif_bytes)`, matching the desktop
  migration. A v1 hot wallet upgrades on unlock and is re-encrypted as v2.
- The maker’s V address continues to fund the HTLC and pay fees; funding
  change, the claim payout, and the refund payout stay on V… addresses. The
  maker’s `maker_pq_address` and the taker’s `taker_pq_address` are used only
  to authorise the HTLC claim/refund branches.
- The RPC hot wallet does not gain Q… UTXO selection, balance, send, or change
  support in this slice. The Q key is an authorisation key, not a spending key.
- The fixed VTR HTLC fee becomes `VTR_PQ_HTLC_FEE_SATOSHIS = 100_000`, shared
  by funding, claim, and refund. It covers a 5.3 KB PQ input at 10 sat/B with
  margin and is provisional until stage 4.

## Approaches considered

1. **Native `PqHtlc` script + additive PQ address fields (chosen).** Replace
   the VTR HTLC script with a PQ shape and add `maker_pq_address` /
   `taker_pq_address` beside the existing V addresses. One script type, clear
   key roles, additive API/UI changes.
2. **Replace `maker_address`/`taker_address` with Q addresses.** Cleaner
   PQ-native identity, but every order, match, import, recovery record, and UI
   form changes; the V funding address needs a new field.
3. **P2SH-wrapped PQ HTLC.** Reuses P2SH, but hides the script from the swap
   validator and requires redeem-script handling in every funding/claim/refund
   path. More moving parts for no benefit.

## RPC hot wallet v2

`HotWalletData` becomes:

```rust
pub struct HotWalletData {
    pub version: u8,                 // 2
    pub wif: Zeroizing<String>,
    #[serde(default)]
    pub pq_seed: Option<Zeroizing<String>>,
    pub otp_secret: Option<Zeroizing<String>>,
    #[serde(default)]
    pub last_totp_step: Option<u64>,
}
```

`verify_wallet_auth` accepts v1 and v2 and keeps returning the WIF, but it also
derives the PQ key and sets `state.wallet_pq_key`/`wallet_pq_address`. A v1
payload derives `pq_seed = SHA256("vtorrent-ng-pq-seed-v1" || wif_bytes)` and
persists v2 after a successful unlock. Swap signing handlers read the verified
key from state, so a stateless HTTP claim after a restart still has a key
without a prior `/wallet/unlock`.

`AppState` gains:

```rust
pub wallet_pq_key: Arc<RwLock<Option<vtorrent_pq::PqKeypair>>>,
pub wallet_pq_address: Arc<RwLock<Option<String>>>,
```

`unlock_with_passphrase` and `verify_wallet_auth` set both; `lock_wallet` clears
them. The address is public; the seed is not. `ImportWalletResponse` adds
`pq_address`; the RPC address listing includes it after unlock. A locked wallet
does not advertise the Q address before the encrypted payload is opened.

There is one active hot-wallet Q key. Every swap handler that signs checks that
the active key’s address equals the order’s recorded `maker_pq_address` or
`taker_pq_address`; a mismatch is a clear error, not an ECDSA fallback.
`sync_swap_wallet` (desktop) writes the desktop wallet’s default Q key and must
refresh it when the default Q address changes even if the WIF is unchanged.

### Order-term authentication

`maker_pq_address` and `taker_pq_address` are authenticated contract terms. Add
them to `SwapOrder`, `OrderAnnouncement`, and `compute_order_id`; the order ID
and wire format change (pre-launch, no live orders). Recovery’s contract-term
guard compares the same fields, so a refund or claim destination cannot change
without tripping the guard.

## PQ HTLC script

```text
OP_IF
  OP_SIZE <32> OP_EQUALVERIFY
  OP_SHA256 <payment_hash> OP_EQUALVERIFY
  <claim_hash20> OP_CHECKSIG_PQ
OP_ELSE
  <expiry> OP_CHECKLOCKTIMEVERIFY OP_DROP
  <refund_hash20> OP_CHECKSIG_PQ
OP_ENDIF
```

`ScriptType::PqHtlc { payment_hash, claim_hash, refund_hash, expiry }` is a new
classifier shape. It is not stakeable.

`Htlc` (VTR side) keeps the existing V… `recipient`/`refund_address` as the
payout destinations and gains `claim_pq_address`/`refund_pq_address` (Q…) for
the branch keys:

- `build_script` emits the PQ shape above using the Q hashes.
- `build_funding_tx` pays the PQ HTLC script and sends change to the maker’s
  V… `refund_address`, exactly as today.
- `build_claim_tx_unsigned` pays the taker’s V… `recipient`.
- `build_refund_tx_unsigned` pays the maker’s V… `refund_address` and sets
  `lock_time = expiry`.

`vtorrent-wallet-service::build_vtr_htlc_claim` and
`build_vtr_htlc_refund` take a `PqKeypair` instead of a WIF, append
`AuthWitness { public_key, signature: [] }`, set the scriptSig to
`<0> <preimage> OP_TRUE` or `<0> OP_FALSE`, then sign
`tx.sighash(0, &htlc_script)` with the taker or maker key and fill `auth[0]`.
The V… payouts keep the RPC hot wallet’s existing send/balance/change model;
only the HTLC authorisation is PQ.

## Swap flow

The order and match records keep `maker_address` / `taker_address` (V…) and
gain:

```rust
pub maker_pq_address: Option<String>,
pub taker_pq_address: Option<String>,
```

- Order creation records the maker’s default Q address as `maker_pq_address`.
- Match requires a taker Q address and validates both with `PqAddress::parse`.
- The HTLC claim key is `taker_pq_address`; the refund key is
  `maker_pq_address`. The V… `taker_address`/`maker_address` remain the payout
  destinations.
- Funding still uses the maker’s V UTXOs and WIF for the input; the HTLC output
  is PQ and change stays at the maker’s V address.
- The maker refunds with the hot-wallet/desktop Q key; the taker claims with
  the taker Q key. Each handler checks the active Q key matches the order’s
  recorded Q address.
- The import-match/recovery records carry both PQ addresses and the auth-bearing
  claim/refund transactions. The external/regtest raw-key path replaces
  `taker_wif` with an optional `taker_pq_seed` (or the local wallet Q key) and
  requires it to reproduce `taker_pq_address`.
- VTR refund/claim fee bumps must thread the PQ key and make the replacement
  lineage check auth-aware; if a bump cannot preserve `auth`, the endpoint
  fails closed rather than replacing a valid PQ transaction with an invalid
  one.

The VTR claim/refund fee is `VTR_PQ_HTLC_FEE_SATOSHIS` (100,000), replacing
`VTR_HTLC_FEE_SATOSHIS` for VTR legs. The BTC fee constants are unchanged.

## Tests

RPC hot wallet:

- v1 encrypted wallet unlocks, derives the deterministic Q key, and upgrades
  the persisted payload to v2;
- lock clears `wallet_pq_key`; unlock restores it;
- import response reports the Q address, not the seed;
- existing v1 hot-wallet tests remain green.

Script/node:

- `PqHtlc` classifies and is not stakeable;
- claim with a valid preimage and taker PQ witness verifies;
- refund with the maker PQ witness after expiry verifies;
- wrong preimage, wrong key, missing auth, final sequence, and premature refund
  are rejected;
- the existing ECDSA HTLC tests remain green if the old builder is retained.

Wallet-service/swap:

- funding a PQ HTLC creates the exact script and V… change;
- claim/refund sign with the PQ key and verify through the script engine;
- claim/refund payouts remain V… and are spendable by the existing hot-wallet
  send/balance path;
- the fee covers the serialized PQ witness and relay floor;
- the existing BTC HTLC tests are unchanged;
- swap handlers accept V… payout addresses and Q… HTLC keys, and reject the
  wrong scheme in either field;
- import-match and recovery round-trip the PQ fields and auth transactions;
- refund/claim fee bumps preserve or fail closed on the PQ auth witness.

UI:

- order/match forms accept and display the maker/taker Q addresses;
- claim/refund errors distinguish missing Q key, wrong key, wrong preimage, and
  premature refund;
- existing BTC and ECDSA-legacy views stay functional.

## Documentation

Update `docs/atomic-swap-protocol.md`, `docs/post-quantum-migration.md`,
`docs/mainnet-readiness.md`, and `docs/pq-wallet-design.md`; note that the BTC
leg remains ECDSA and that the VTR fee is provisional until stage 4.

## Risks

- The fixed 100,000-sat VTR HTLC fee is conservative and may need stage-4
  revision; it is shared by both parties so they cannot disagree.
- Adding PQ address fields touches every swap record; a missing field fails
  closed at match/import validation.
- The Q key is an authorisation key, not a spending key. Swap value and change
  stay on V… outputs so the RPC hot wallet keeps its existing send/balance
  model; a Q output would be invisible to that model.
- The desktop must sync its Q key into the RPC state before a swap command; a
  missing or mismatched key is a clear “no matching PQ key” error, not an ECDSA
  fallback. Changing the default Q address while swaps are live fails closed
  until the recorded contract key is restored.
- The RPC hot wallet’s derived PQ key is only as safe as its WIF; the seed is
  held in the same encrypted payload and cleared on lock.
