# Separate-client BTC funding handoff design

Status: proposed for approval. Swap RPC/Tauri/UI change only. No consensus, wallet-format, HTLC-script, SPV-verification, or P2P-wire changes.

## Intent

Make the VTR/BTC atomic swap complete when the taker funds the BTC HTLC on a separate node from the maker. Today the taker's `POST /api/v1/swap/btc-fund` updates only the taker's `SwapState` (`btc_funding_txid`, `taker_btc_refund_address`). The maker node keeps its own `SwapState` from `POST /api/v1/dex/match`, never learns those BTC funding terms, and therefore `POST /api/v1/swap/btc-claim` fails with `BTC claim window is too close to refund eligibility to reveal the secret safely` (its `btc_expiry` is still 0).

The fix adds a validated maker-side import of the taker's BTC funding details, mirroring the existing cross-node `import-match` flow, plus copy/import UI in the swap workspace.

## Goals

- Add a protected maker RPC/desktop action to import `{order_id, btc_funding_txid, btc_refund_address}`.
- Authenticate the maker (passphrase/TOTP) and prove the wallet controls the order's maker address; only maker orders holding the local preimage are eligible.
- Re-derive the exact BTC HTLC from the maker order terms + supplied refund address, verify the funding transaction using the existing BTC SPV funding verifier (exact script, six confirmations, unspent, valid tip), then record the BTC terms in the maker `SwapState` and encrypted recovery journal.
- Be idempotent for repeated imports of identical terms and reject conflicting terms without changing state.
- Expose the recorded BTC funding details in swap status so the UI can show copyable taker details and let the maker transition to **Claim BTC**.
- Complete the independent-client swap field journey and add regression coverage.

## Non-goals

- Automatic P2P funding announcements, new wire messages, or changing deployed seed nodes.
- Changing HTLC scripts/timing policy, confirmation thresholds, SPV verification rules, wallet formats, or consensus.
- Sending private keys, seeds, or wallet passphrases to the counterparty.
- Changing single-node `btc-fund` behavior or the taker's `import-match`/automatic claim flow.
- Replacing manual copy/paste with a coordinator service.

## Constraints

- No new dependencies; reuse existing `swap_policy::verify_vtr_swap_funding`, `BtcHtlc::build_script`, `BtcWallet::verify_swap_funding`, `resolve_btc_peers`, and `swap_recovery::persist`.
- Route lives in the existing protected RPC router (`/api/v1/swap/import-btc-funding`), requiring the API key when configured and wallet auth (passphrase + optional TOTP); it never accepts an arbitrary WIF.
- The imported funding transaction must already match the order's `hash_lock`, maker BTC recipient address, target amount, policy-bound BTC expiry, and network, and must pass the existing six-confirmation SPV funding verification before state is recorded. Reject mismatch/unconfirmed/absent/spent transactions with a clear 400 and leave `SwapState`/journal untouched.
- Maker ownership check: local order exists, has a preimage (maker side), and `order.maker_address` equals the unlocked wallet's derived `V…` address; `order.funding_txid`, `hash_lock`, and `maker_btc_address` are present; swap state exists for the order.
- Idempotency: if the maker swap already has BTC funding terms, identical txid + refund address returns success without mutation; a different txid or refund address returns 400 without mutation.
- Persist the updated `SwapState` atomically through the encrypted swap recovery journal before/with returning success; failure must not report success.
- Existing swap status response remains backward compatible; new `btc_funding` field is optional serde-defaulted.
- UI copy/import text and errors are plain escaped React text. Copy/paste JSON contains only public order/funding fields (no passphrase, preimage, or key material).

## Approaches considered

1. **Validated BTC-funding import RPC + desktop copy/paste (chosen).** Mirrors the existing `import-match` flow: taker gets copyable funding details, maker pastes them; the maker verifies the exact on-chain funding transaction before recording terms. No P2P/seed/wire changes and works with the already-deployed public testnet. Trade-off is one manual copy/paste step.
2. **Automatic P2P funding announcement.** Better UX but requires a new signed/authenticated P2P message, relay/version handling, and upgrading/interoperating with deployed seeds that currently drop unknown messages. Rejected for this fix.
3. **Maker chain discovery from match-time taker refund address.** Still requires communicating the taker's refund address out of band for an independent taker and adds a broader chain-scanning problem. Rejected as larger and less explicit than validated import.

## Design

### Data models

In `vtorrent-rpc/src/models.rs`:

```rust
#[derive(Debug, Serialize, Deserialize)]
pub struct ImportBtcFundingRequest {
    pub order_id: String,
    pub btc_funding_txid: String,
    pub btc_refund_address: String,
    pub btc_expiry: u32,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BtcFundingInfo {
    pub txid: String,
    pub refund_address: String,
    pub amount_satoshis: u64,
    pub expiry: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImportBtcFundingResponse {
    pub order_id: String,
    pub btc_funding: BtcFundingInfo,
    pub status: String,
}
```

The existing `MatchOrderResponse` stays unchanged. `BtcFundingInfo` carries only public chain/order terms (txid, refund address, amount, expiry).

**Txid byte order:** all JSON fields (`btc_funding_txid`, `BtcFundingInfo.txid`, status `btc_funding.txid`, and UI copy blocks) use Bitcoin display order, matching existing `btc_fund`/`btc.funding.txid` responses. The handler parses the request with `bitcoin::Txid::from_str` and stores `txid.to_byte_array()` in `SwapState`; responses format with `bitcoin::Txid::from_byte_array(txid).to_string()`. Tests must assert the taker copy JSON round-trips into the maker import/status without reinterpretation.

**BTC expiry:** the taker's BTC expiry can depend on the taker's funding time when the order is longer than 48 hours (`btc_swap_expiry` caps at `now + 48h`), so the taker supplies `btc_expiry` in the copy JSON/import request and it becomes `BtcFundingInfo.expiry`. The maker validates the supplied value against the order policy (`btc_expiry > now + MIN_BTC_SWAP_WINDOW` and `btc_expiry + SWAP_CLAIM_SAFETY_MARGIN <= order.expiry`), uses that exact value to build the BTC HTLC script, and verifies the on-chain funding transaction against it. The taker's status `btc_funding.expiry` is the source for the copy block.

### RPC handler

Add `POST /api/v1/swap/import-btc-funding` in the protected router, implemented in `vtorrent-rpc/src/handlers/swap.rs`:

- `import_btc_funding(State, Json<ImportBtcFundingRequest>)`: uses `verify_wallet_auth` to authenticate/unlock the wallet (passphrase + optional OTP), derives the caller WIF, and calls a shared `import_btc_funding_with_wif(state, req, wif)` used by Tauri too (same pattern as `import_match` / `import_match_with_wif`).
- Validation order:
  1. Parse `order_id` as 32-byte hex via existing `parse_hash32`/canonical helper. Parse `btc_funding_txid` as a Bitcoin display-order txid with `bitcoin::Txid::from_str` and convert `to_byte_array()` for internal storage. Trim and validate `btc_refund_address` with `bitcoin::Address<NetworkUnchecked>` then `require_network(*state.btc_network)`; reject empty/invalid/wrong-network addresses.
  2. Derive local maker address from the supplied WIF (same derivation as `import_match_with_wif`) and load the local order. Require order exists, `order.preimage.is_some()` (maker-side secret), `order.maker_address == local_maker`, `order.target_asset == "BTC"`, `order.target_amount > 0`, `order.hash_lock`, `order.funding_txid`, and `order.maker_btc_address` present; else 400/Unauthorized/NotFound as appropriate.
  3. Load the maker `SwapState` for the order; require it exists. If `swap.btc_funding_txid` / `swap.taker_btc_refund_address` are already set: if both equal the request txid/refund address and stored `btc_amount`/`btc_expiry` equal `order.target_amount`/`req.btc_expiry`, return success with the stored info; otherwise return 400 "BTC funding details conflict with recorded swap terms" without mutation.
  4. Compute `now = now_secs_mock(state)` and VTR terms via `vtorrent_wallet_service::swap_policy::verify_vtr_swap_funding(&chain, &order, now)` (existing six-confirmation VTR funding check and order policy). Validate the supplied `btc_expiry`: it must satisfy `btc_expiry > now + MIN_BTC_SWAP_WINDOW` and `btc_expiry.checked_add(SWAP_CLAIM_SAFETY_MARGIN) <= Some(order.expiry)` (and the policy check must have succeeded); reject 400 otherwise. Build the exact `BtcHtlc` with `hash_lock`, `recipient = order.maker_btc_address`, `refund_address`, `expiry = req.btc_expiry`, `amount = order.target_amount`, network from `state.btc_network`; call `build_script()` to reject malformed terms.
  5. Resolve BTC peers with `resolve_btc_peers(state, network)` and verify the confirmed funding transaction with the existing `BtcWallet::verify_swap_funding(&htlc, funding_txid, &peers, now)` (requires exact output script/amount, six confirmations, unspent, valid tip). Map failures to 400 with a bounded reason; do not record anything on failure.
  6. Under `state.swaps.write()`, build a candidate updated clone and re-check the swap still has no conflicting funding fields; persist the candidate through `swap_recovery::persist` (maker encrypted journal, `expected_wif`/wallet identity bound as appropriate) while holding the write lock, and only after persistence succeeds replace the in-memory `SwapState` with the candidate. A persistence failure returns an error and leaves memory unchanged; holding the lock prevents `btc_claim`/reconcile from observing non-durable terms. Set:
     - `btc_funding_txid = Some(txid)` (internal byte order from display input)
     - `maker_btc_address = order.maker_btc_address`
     - `taker_btc_refund_address = Some(refund_address)`
     - `btc_amount = order.target_amount`
     - `btc_expiry = req.btc_expiry`
     - `btc_funding_raw = None` (maker does not hold the taker's raw funding tx)
     - `status = SwapStatus::BtcFunded` (or `refresh_status()` equivalent)
     Return `ImportBtcFundingResponse` with display-order txid and `status: "BtcFunded"`. Do not touch preimage/claim/refund fields.
- `btc_claim` remains unchanged and continues to run a fresh SPV verification before revealing the preimage.

### Swap status exposure

Extend `SwapStatusResponse` (`vtorrent-rpc/src/swap_reconciliation.rs`) with an optional serde-defaulted field:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub btc_funding: Option<crate::models::BtcFundingInfo>,
```

Populate it in `get_swap_status` and `reconcile_swap` from the local `SwapState` when `btc_funding_txid`, `taker_btc_refund_address`, `btc_amount`, and `btc_expiry` are present (display-order txid using `bitcoin::Txid::from_byte_array(txid).to_string()`, refund address, amount, expiry). This lets both roles reload and display the funding details, and lets the maker UI see that funding is recorded before a BTC observation exists. Older clients ignoring the extra field remain compatible.

### Tauri and frontend API

- `vtorrent-tauri/src/commands/dex.rs`: add `ImportSwapBtcFundingArgs` (`orderId`, `btcFundingTxid`, `btcRefundAddress`, `btcExpiry`, `passphrase`, `otpCode`) and `#[tauri::command] pub async fn import_swap_btc_funding(state, args)` modeled on `import_swap_match`: get node handle, `authorize_wallet`, `sync_swap_wallet`, clone `wallet_wif`, call `vtorrent_rpc::handlers::swap::import_btc_funding_with_wif`, return `ImportBtcFundingResponse`; map errors via existing `TauriError`. Register the command in `vtorrent-tauri/src/main.rs`.
- `vtorrent-ui/src/hooks/useNode.tsx`:
  - Add `BtcFundingInfo` / `ImportSwapBtcFundingRequest` / `ImportSwapBtcFundingResult` TypeScript types and `importSwapBtcFunding(req)` using Tauri `import_swap_btc_funding` (`{ args: req }`) or RPC POST `/api/v1/swap/import-btc-funding` with snake_case fields, following `importSwapMatch`.
  - Add optional `btcFunding?: { txid: string; refundAddress: string; amountSatoshis: number; expiry: number } | null` to `SwapChainStatus` and update camel mapping/fixtures. Existing fixtures default absent/null.

### Swap workspace UI

In `vtorrent-ui/src/components/SwapWorkspace.tsx`:

- **Taker funding details:** after a successful `btcFund` or whenever `status?.btcFunding` is present, show a compact copyable JSON block (e.g. `data-testid="btc-funding-details"`):
  ```json
  {"order_id":"<id>","btc_funding_txid":"<txid>","btc_refund_address":"<refund>","btc_expiry":1797620000}
  ```
  using status `btcFunding.expiry` (display-order txid), with a copy action (clipboard) so the taker can send it to the maker. No passphrase/preimage/keys in the block.
- **Maker import:** when the selected order is a matched maker order with VTR funded and `status?.btcFunding` absent, keep the waiting state but add an expandable/visible "Import BTC funding from the taker" control: JSON textarea (same shape as above), wallet passphrase, optional 2FA code, and **Import BTC funding** button (`data-testid="import-btc-funding"`). Parse the JSON client-side (`order_id`, `btc_funding_txid`, `btc_refund_address`, `btc_expiry`), call `importSwapBtcFunding` with the selected order id, show errors inline, show success message, then `loadStatus`/`onRefresh`.
- Treat `btcFunded` progression as true when `status?.btcFunding` is present as well as when `status?.btc?.funding` is present, so the maker moves from the import/waiting state to the existing **Claim BTC** action after import; the claim action still requires the passphrase and runs the fresh SPV check.
- Keep taker automatic flow and existing single-node flow working; existing copy/import match controls remain unchanged.

### Testing

- **RPC handler tests** (`vtorrent-rpc/src/handlers/swap/tests.rs`, using existing BTC/SPV fixture patterns):
  - valid maker order + confirmed matching BTC funding: import records `btc_funding_txid`/`taker_btc_refund_address`/amount/expiry/status, persists journal, returns info, and `btc-claim` can proceed (or reaches its verification stage instead of missing-window error);
  - idempotent duplicate import succeeds; conflicting txid/refund rejects without changing state;
  - unauthenticated/locked/wrong-wallet/non-maker-imported order rejects; wrong maker address/taker-owned order rejects;
  - txid display-order round trip: the exact JSON copy block (display txid) imports and reads back with the same txid in status/response;
  - expiry bounds: expiry too close to `now + MIN_BTC_SWAP_WINDOW` or beyond `order.expiry - SWAP_CLAIM_SAFETY_MARGIN`, or inconsistent with the funded HTLC script, rejects without state change; a valid long-order expiry (taker-funded `now + 48h` cap, imported later) is accepted;
  - persistence failure leaves in-memory swap unchanged and returns an error;
  - malformed txid/refund/wrong network, missing/unconfirmed/spent/wrong-script/wrong-amount funding rejects with no state or journal change;
  - status response includes `btc_funding` once recorded and old payloads without it deserialize.
- **Tauri tests**: command authorizes wallet and delegates to handler; maps handler errors; node not running/offline error.
- **Frontend tests** (`SwapWorkspace.test.tsx` and any hook tests): taker sees copyable funding details JSON (including expiry and display txid) after `btcFund`/from status; maker import control validates JSON, calls `importSwapBtcFunding` with selected order and expiry, displays error/success, refreshes status; maker transitions to Claim BTC when `btcFunded`/`btcFunding` is present; existing tests updated for optional `btcFunding`.
- **Field verification**: rebuild release clients from this branch, repeat the two-client public-testnet journey (maker match → VTR 6 confirmations → taker import-match → taker btc-fund → BTC 6 confirmations → maker import-btc-funding → maker btc-claim → taker observes claim/preimage and vtr-claim → six confirmations), record txids/heights and update `docs/public-testnet.md`, `docs/testnet-vision.md`, and the torrent testnet audit with the completed independent-client swap evidence. The live environment already has the deployed public seeds/faucets; no wire/seed upgrade is required.

## Security and failure modes

- An attacker without the maker wallet passphrase/API access cannot import funding terms; even with API access, ownership of the order's maker address is proven through authenticated wallet authorization.
- Imported terms are untrusted until the exact HTLC script is rebuilt from maker-owned order terms and the funding tx passes the existing SPV verification (including six confirmations and no spend). Mismatches are rejected before any state mutation; `btc-claim` re-verifies fresh before revealing the secret.
- Refund address and BTC expiry are supplied by the taker and only stored after policy-bound checks and exact script/funding verification; maker never signs or sends funds to the refund address. The expiry is bound into the HTLC script, so substitution fails SPV verification.
- Idempotent retries with identical terms return success; conflicting attempts cannot overwrite an existing funding record. Journal persistence failure returns an error rather than claiming success.
- No private key/passphrase/preimage crosses the RPC boundary or appears in UI copy blocks or logs. Status `btc_funding` contains only public chain data.

## Delivery outline

1. RPC models, handler, protected route, status `btc_funding` exposure, Rust tests.
2. Tauri command + frontend API types/functions + tests.
3. SwapWorkspace copy/import UI + tests.
4. Docs update, focused/full gates, then rebuild release clients and repeat the live independent-client swap field journey; record evidence and update audit docs.
