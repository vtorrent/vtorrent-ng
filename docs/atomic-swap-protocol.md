# vTorrent-NG Atomic Swap Protocol

The maker sells VTR, generates the secret, and claims BTC first. The taker
learns the secret from that BTC claim and uses it to claim VTR.

This implementation is not yet approved for real-value swaps. Automatic
recovery and adversarial multi-node testing remain open in
[the security review](security-review-2026-09-05.md). BTC refunds are
deliberately not fee-replaceable (see "BTC refunds are not fee-replaceable"
below).

## Post-quantum VTR leg

The VTR HTLC is authorised by ML-DSA-65 keys carried in `Transaction.auth`:

```text
OP_IF
  OP_SIZE <32> OP_EQUALVERIFY
  OP_SHA256 <payment_hash> OP_EQUALVERIFY
  <taker_claim_hash20> OP_CHECKSIG_PQ
OP_ELSE
  <expiry> OP_CHECKLOCKTIMEVERIFY OP_DROP
  <maker_refund_hash20> OP_CHECKSIG_PQ
OP_ENDIF
```

- `maker_pq_address` and `taker_pq_address` are `Q…` addresses recorded in the
  order/match/recovery terms. They authorise the refund and claim branches.
- The existing `maker_address`/`taker_address` remain `V…` payout addresses:
  funding change, the claim payout, and the refund payout stay on V. Ordinary
  RPC hot-wallet sends can still spend `Q…` outputs.
- Claim scriptSig is `<auth_index> <preimage> OP_TRUE`; refund is
  `<auth_index> OP_FALSE`.
- The VTR HTLC fee is `VTR_PQ_HTLC_FEE_SATOSHIS` (100,000 sat), shared by
  funding/claim/refund and unchanged in the stage-4 fee pass.
- The RPC hot wallet derives a deterministic ML-DSA authorisation key from its
  WIF; the desktop syncs its default `Q…` key into the same state. External and
  regtest claims/refunds carry both `Q…` addresses; a supplied `taker_wif`
  derives the matching PQ key, otherwise the node uses its wallet key and fails
  closed when the address does not match.
- The BTC HTLC remains Bitcoin's ECDSA contract. Order announcements are still
  signed with the maker's ECDSA `V…` key; that is order authenticity, not a
  value transfer.

## Funding and claim sequence

1. The maker creates an order through `POST /api/v1/dex/order`. The node
   generates the preimage and hash lock. Example fields:

   ```json
   {
     "maker_address": "V...",
     "maker_btc_address": "bc1q...",
     "offer_asset": "VTR",
     "offer_amount_satoshis": 100000000,
     "request_asset": "BTC",
     "request_amount_satoshis": 100000,
     "expiry_secs": 172800,
     "passphrase": "..."
   }
   ```

2. The maker funds VTR through `POST /api/v1/dex/match`, supplying
   `order_id`, `taker_address`, `passphrase`, and `otp_code` when required.
   The output locks the order's exact amount, hash, recipient, refund address,
   and absolute expiry. The maker's wallet must authorize the funding.

3. Wait for at least six confirmations on the local VTR chain. Before BTC
   funding, shared policy verifies the exact unspent funding output at vout 0:
   transaction ID, amount, and full locking script. An in-memory funded flag
   or mempool transaction is insufficient.

4. The taker funds BTC through `POST /api/v1/swap/btc-fund`:

   ```json
   { "order_id": "...", "btc_refund_address": "bc1q..." }
   ```

   The refund address must belong to the local BTC wallet. Funding requires
   one confirmed wallet UTXO large enough for amount plus fee and strictly more
   than one hour remaining before refund eligibility; exact equality is
   rejected, matching claim and import checks. The signing key is selected for
   that UTXO's address, including nonzero address indices.

5. `POST /api/v1/swap/btc-claim` takes `order_id`. Before signing or revealing
   the maker's locally held secret, the shared RPC/desktop handler runs a fresh
   BTC contract scan. It checks the exact funding txid and vout 0, amount,
   P2WSH script (hash, recipient, refund address, expiry), six confirmations,
   and absence of a confirmed spend through the scanned tip. Cached wallet
   UTXOs or a recorded broadcast ID cannot authorize revelation.
   It also checks the secret and terms against the order, rechecks unspent VTR
   funding, and refuses revelation within one hour of BTC refund eligibility
   or after a locally submitted VTR refund. The deadline is rechecked after
   network verification; recent BTC header times also bound the claim window.

6. The taker obtains the preimage from the BTC claim and calls
   `POST /api/v1/swap/vtr-claim` with `order_id` and `preimage`; the local
   wallet passphrase signs the claim. VTR claim/refund admission verifies
   input scripts and fees against the local chain. Transaction submission is
   not confirmation.

### A taker on a separate node

The maker's node is the only node that holds the full `SwapState` created by
`/dex/match`. A separate taker can either import the match or claim externally.

**Import the match (automation path).** Call
`POST /api/v1/swap/import-match` with the maker's match response plus the
taker's own wallet passphrase (or use the desktop "Import a match" form). The
handler derives the taker address from the unlocked wallet, rebuilds the exact
VTR HTLC from the supplied terms, requires the confirmed funding output to
match it with six confirmations, and creates local `SwapState`. After that,
`btc-fund`, the BTC-claim observation, and the automatic VTR claim work on the
taker's node.

**Hand the BTC funding to the maker.** Once the taker's `btc-fund` broadcasts
the BTC HTLC, the maker's separate node still needs the BTC funding terms to
claim. Read the taker's swap status `btc_funding` object (or use the desktop
"Copy BTC funding details" block) and give the maker this JSON:

```json
{
  "order_id": "<order id>",
  "btc_funding_txid": "<Bitcoin display-order txid>",
  "btc_refund_address": "bcrt1...",
  "btc_expiry": 1800151200
}
```

The maker calls `POST /api/v1/swap/import-btc-funding` with its wallet
passphrase (or pastes the JSON into the desktop **Import BTC funding**
control). The handler authenticates the maker wallet, requires a local maker
order holding the preimage, validates the supplied expiry against the order's
claim-safety window, rebuilds the exact BTC HTLC from the order terms and
refund address, verifies the confirmed funding transaction through the existing
BTC SPV verifier (exact script/amount, six confirmations, unspent, valid tip),
and durably records the BTC terms in the maker's `SwapState` and encrypted
journal. Identical retries are idempotent; conflicting terms are rejected
without changing state. The maker can then call `POST /api/v1/swap/btc-claim`,
which still performs a fresh SPV verification before revealing the preimage.

All JSON txids use Bitcoin display order; `btc_expiry` is the taker's actual
funded expiry (which may be capped by the 48-hour funding-time limit) and is
bound into the HTLC script, so a substituted value fails verification.

**Claim externally (no local swap state).** A taker who does not want to
import can claim VTR directly:

1. Take the maker's match response (`order_id`, `maker_address`,
   `vtr_amount`, `target_amount`, `hash_lock`, `expiry`, `funding_txid`) and
   the public order's maker BTC address.
2. Fund BTC with the taker's own wallet. The refund address must belong to
   that wallet.
3. Observe the maker's BTC claim and obtain the 32-byte preimage, or receive
   it out of band.
4. Call `POST /api/v1/swap/vtr-claim-external` from the taker's own node with
   the terms, preimage, taker address, and the taker's WIF. The handler
   re-derives the exact HTLC script from those terms and the confirmed VTR
   funding output, and pays only the script-bound taker address.

Run this call against a loopback RPC with the API key enabled. The WIF is
accepted only on this authenticated endpoint; it is not the normal wallet
passphrase path. The automatic `vtr_claim` after a local BTC observation is a
single-node convenience: it needs the local `SwapState`, so it is not
available to a taker who only has the maker's match response.

## Timing policy

| Rule | Value |
|---|---|
| Minimum VTR funding confirmations | 6 |
| Minimum BTC funding confirmations before revelation | 6 |
| Gap before maker VTR refund eligibility | 6 hours |
| Minimum BTC window at funding | 1 hour |
| Maximum BTC window at funding | 48 hours |
| BTC refund eligibility | min(now + 48h, VTR expiry - 6h) |
| Default VTR order duration | 48 hours |
| Preimage length | Exactly 32 bytes |

A newly funded default-duration VTR order therefore gives BTC approximately
42 hours, less time elapsed before BTC funding. Orders with fewer than seven
hours remaining cannot fund BTC.

These are wallet policy limits, not changes to consensus. CLTV specifies when
a refund becomes valid; it does not disable the preimage claim branch after
that time. Safety depends on confirmation, monitoring, and timely action.
Bitcoin time-based locktime uses its chain's median-time-past, so advancing a
local debug clock does not make a transaction valid on Bitcoin.

### BTC refunds are not fee-replaceable

The BTC claim and refund spend the same HTLC output, and the claim is the
transaction that reveals the preimage. The refund is built with a non-RBF
sequence (`ENABLE_LOCKTIME_NO_RBF`) on purpose: if it signalled RBF, a taker
could replace a pending claim with a refund, recover BTC, and then claim VTR
with the now-public preimage — costing the maker both legs. The claim, by
contrast, is RBF-signalling so a stalled claim can be bumped; it is the
terminal action and has no competing spend to race.

This asymmetry is a safety property, not a missing feature. It cannot be
removed by giving the claim branch an upper-bound deadline: `OP_CLTV` (BIP-65)
is a lower bound only and Bitcoin has no "not after" timelock opcode, so the
preimage branch stays valid after expiry. A mempool probe is also insufficient
— a claim can be withheld or sit in an unqueried peer's mempool, and the SPV
scan is confirmed-only. The VTR refund is fee-replaceable because the node can
inspect its own mempool for conflicting spends; BTC refunds have no equivalent.

### BTC verification limits

The claim scan uses the existing anchored header verifier and BIP-157/158
filter validation, downloads matching blocks, and checks their transaction
commitments. Filters must agree across at least two distinct **network groups**
(IPv4 /16, IPv6 /32) outside regtest (one configured peer suffices on regtest).
Two addresses in the same /16 are treated as one operator, so a sybil cannot
satisfy the agreement requirement by holding several nearby IPs. With a
configured peer, only that hostname's resolved addresses are used; a single
non-regtest group fails closed. Without a configured peer, DNS discovery is
mainnet-only.

Each verification scans at most the latest 1,008 blocks, requires a tip timestamp
within two hours of the local clock, and has a 120-second network-verification
timeout. Missing older funding, incomplete scans, changed tips, insufficient
peer agreement, and immature coinbase funding are rejected. Headers should
already be synced; a cold mainnet sync can exceed the verification timeout.

These are SPV observations, not full-node validation or proof against eclipsing
all queried peers. The scan detects confirmed spends, not mempool conflicts,
and cannot prevent a reorg after verification. Continued monitoring, durable
recovery, and independent-node adversarial validation remain release requirements.

## Independent refunds

Select the chain explicitly:

```json
POST /api/v1/swap/refund
{ "order_id": "...", "leg": "btc" }
```

Use `"leg": "vtr"` for the maker's VTR refund. The desktop exposes separate
Refund BTC and Refund VTR buttons. If `leg` is omitted, the server selects a
single eligible unsettled leg; ambiguous selection returns an error.

BTC refund does not wait for VTR expiry or require an unlocked VTR wallet.
A failure on one leg does not prevent requesting the other. Opposing actions
on the same leg are rejected after an action is recorded. VTR refunds also
require the local chain timestamp to satisfy the script; the debug clock alone
cannot override that check.

Responses use `VtrClaimSubmitted`, `BtcClaimSubmitted`,
`VtrRefundSubmitted`, and `BtcRefundSubmitted`. These describe local
submission, not on-chain confirmation or completion of both sides.

## Reservations and restart recovery

Funding serializes the swap check and broadcast attempt. Before broadcasting,
the BTC wallet reserves its input and records the signed funding transaction
and public contract terms. The reservation survives a rescan: the old input
cannot become spendable merely because its original block is scanned again.

An ambiguous broadcast failure retains the reservation. A same-process retry
uses the same signed transaction, and refuses a changed refund address or a
funding window that is no longer strictly more than one hour. Concurrent orders
cannot reuse the reserved input.

An expired reservation and contract are released only when a full-chain fresh
scan (`scan_start` 1) reports the funding transaction unconfirmed and a
confirmed spend of the reserved input is proven. A truncated scan keeps the
contract and reservation recoverable for review even when the input is spent,
because late funding below the scan start cannot be ruled out; an already
recorded confirmed spend still counts as proof on a later full scan.

With BTC persistence enabled, contract terms and signed refunds survive
restart. The BTC refund endpoint can reconstruct its leg without the original
in-memory VTR order and retry the same refund after a lost acknowledgement.
The daemon now uses `<data-dir>/btc_utxos.json`; desktop uses its configured
wallet UTXO file. Both fail on unreadable/corrupt state instead of starting an
empty wallet. Keep the BTC seed, network, and state file together when restoring.

### Encrypted maker and VTR journal

The daemon stores per-wallet/per-network records under `<data-dir>/swaps/`;
desktop uses the wallet path with its extension replaced by `.swaps` (or
`./swaps` if the node was started without a configured wallet path). Back up
that entire directory alongside the wallet and the BTC state file.

The existing Argon2id + ChaCha20-Poly1305 wallet format encrypts each record
with a domain-separated password incorporating the VTR wallet's WIF and the
wallet/network namespace. No user passphrase is retained for journal writes.
Recovering requires the same VTR private key and networks; changing only the
wallet passphrase does not invalidate the journal. Possession of the WIF also
allows decryption of its journal, so protect key backups accordingly.

Order creation saves the maker's secret before returning success. VTR funding,
claims, and refunds retain the exact signed transaction before mempool admission
or relay. Invalid signatures fail before a recovery action is reserved. Writes
use private temporary files, file sync, atomic replacement, and directory sync
on Unix. Corrupt records and attempts to overwrite existing contract terms or
prepared transaction IDs are rejected.

Wallet unlock authenticates all records before restoring order and swap state;
corruption fails the unlock rather than silently dropping recovery data. Desktop
node start/open also restores records, and desktop lock clears the shared hot
signing key. The order view includes locally tracked funded swaps after recovery.
Restoration does not automatically transmit transactions. Retry matching with
the same taker, or retry the appropriate VTR claim/refund endpoint, to revalidate
and submit the identical saved transaction. A transaction already in the local
chain or mempool is recognized. An expired, conflicting, or otherwise invalid
transaction is not blindly rebroadcast.

Automatic BTC settlement monitoring and release of unused reservations are
implemented. Fee-bumped recovery covers the VTR refund and the BTC claim; the
BTC refund is deliberately not replaceable (see "BTC refunds are not
fee-replaceable"). Protection against rollback to an older authentic journal
remains open. Locking does not yet wipe every in-memory preimage copy. Existing
swaps do not gain secrets lost before journaling. Do not delete recovery
records to retry an ambiguous broadcast.

Daemon crash/restart tests cover prepared VTR funding, VTR claims, and VTR
refunds across `SIGKILL`, one-confirmation states, and six-confirmation
settled states. Restart retries reuse the exact saved transaction, preserve
confirmation anchors and status, and do not add already-confirmed transactions
back to the mempool. These local tests do not replace adversarial multi-node
validation.

### VTR settlement observations

`GET /api/v1/swap/{order_id}/status` recomputes VTR state from the active local
chain and current mempool. `POST /api/v1/swap/reconcile` with `{"order_id":"..."}`
also journals changed observations. Both endpoints require the configured RPC
API key. Neither returns secrets, signs transactions, or broadcasts anything.
The desktop swap panel exposes the same read-only check.

Daemon and desktop refresh VTR observations every 30 seconds while the wallet
is unlocked. Journal writes occur on state/anchor changes, not every increase
in confirmation count. Prepared transactions, mempool submissions, shallow
confirmations, and six-confirmation claims/refunds are separate states. A spend
whose ID is not a locally recorded claim/refund is reported as `spent_elsewhere`,
not automatically classified as a successful local settlement. Pending competing
spends are reported separately. Expiry never marks a swap refunded.

Each response identifies the local tip and the funding/spending block anchors.
If an old anchor is absent from the current active chain, its confirmation is
discarded and `reorg_count` increases. This is a conservative local reorg/resync
warning, not proof that the wider network reorganized. Signed recovery transactions
and their original IDs remain intact for revalidation/retry. Cached observations
loaded after restart are never used as fresh confirmation evidence by the status
endpoint. A six-confirmation status can still change after a later reorg.

The response sets `btc_reconciled: false`: this request does not perform a fresh
BTC scan. Its optional `btc` field is a cached, timestamped snapshot, never proof
of current BTC settlement or completion of the entire swap.

### BTC settlement observations

`POST /api/v1/swap/btc-reconcile` with `{"order_id":"..."}` and the configured
API key requests a fresh BTC scan; the desktop exposes the same action. The
network phase is bounded to 120 seconds, with one settlement scan at a time.
Browser HTTP clients wait up to 150 seconds for verification requests so the
120-second scan and pre-scan peer resolution can both finish; desktop IPC has
no JavaScript timer and relies on the backend bounds.
It reuses anchored header validation and compact-filter agreement (two distinct
network groups outside regtest, one on regtest), but uses an isolated scan tracker,
not the wallet's persisted UTXO cache. Downloaded blocks must match their header,
transaction Merkle root, and witness commitment. It checks the exact funding
txid, output zero, amount, and contract script, and retains confirmed spends.

The result identifies the network, observation time, scan range, tip, confirmation
anchors, and reorg/resync count. Six confirmations distinguish `claimed` and
`refunded` from their confirming states; unknown spend IDs are `spent_elsewhere`.
Expired contracts can be scanned, but expiry alone is never settlement evidence.
Headers are followed by parent height with ancestor locators so a higher-work
competing branch can invalidate old anchors. Changed wallet/contract metadata
or failed scans cannot replace the previous journaled observation.

Settlement scans cover up to 4,032 recent blocks on Bitcoin regtest and 1,008
on other networks. The shared public testnet can mine more than 1,008 regtest
blocks before the BTC refund deadline. Funding imports and BTC claims still
require fresh verification within the latest 1,008 blocks on every network.
The scan includes the tip and excludes genesis. If the wallet has pruned part
of the required range, the scan fails.

This SPV snapshot excludes the BTC mempool. `funding_not_observed` can mean
the funding is unconfirmed, outside the scan window, or absent from the observed
branch. It does not prove a failed broadcast or make an input safe to reuse.
Results depend on the selected peers and remain subject to eclipse attacks
and later reorgs. Observations persist in the encrypted
recovery journal when enabled. No secrets/witnesses are returned; no transaction
is signed, rebroadcast, fee-bumped, deleted, or automatically claimed, and no
input reservation is released. BTC claim replacement lineage is tracked; BTC refunds are not replaceable by design.

### Fee-approved VTR refund replacement

Only an already-prepared VTR refund can currently be fee-bumped. Funding
transactions and all BTC transactions are unchanged. In particular, changing an
HTLC funding txid would require counterparty coordination; this endpoint never
changes the funding outpoint, refund destination, or timelock. BTC claims are
also fee-bumpable (`POST /api/v1/swap/btc-claim-bump`); BTC refunds are not, by
design (see "BTC refunds are not fee-replaceable"). BTC claim bump request and
response txids use Bitcoin display order, while old raw-order parent ids remain
accepted for compatibility; internal claim storage remains unchanged.

Read `GET /api/v1/swap/{order_id}/vtr-refund-history` for the original refund and
its replacements (txids, parent IDs, total fees, approval times; no signed data).
`POST /api/v1/swap/vtr-refund-bump` requires the order ID, the latest prepared
refund ID as `replaces_txid`, an exact `total_fee_satoshis`, and `approve: true`.
The fee is the total VTR fee, not an increment. The desktop presents the current
fee and additional deduction, and requires a checkbox approval reset whenever
the fee or order changes. An unlocked maker wallet and encrypted recovery path
are required. No automated task raises fees or sends refund replacements.

The builder signs the same refund with an RBF sequence and a smaller refund
output. Dust/overflow, non-increasing total fee or insufficient fee-rate increase,
stale parent IDs, conflicting mempool spends, pending refund descendants, and
already-confirmed refunds are rejected. Admission is first checked against a
copy of the current mempool, then rechecked after persistence before actual
admission. Chain or mempool changes can still stop submission after preparation.

The encrypted journal keeps the original signed refund and an append-only chain
of up to 16 signed replacements, including their fee approvals. Existing txids
are not overwritten. Writes reject truncation or changes to existing entries;
restoration rejects broken links and conflicting in-memory history. An exact
repeated parent/fee request reuses the saved latest
transaction; a superseded request is rejected. Ordinary VTR refund retries use
the latest approved transaction, or recognize an earlier version that won on
the active chain. Reconciliation recognizes every saved refund version across
confirmation changes and reorgs. An unavailable relay leaves the transaction
saved and admitted locally, with an error instructing an identical retry.

Local tests cover explicit approval, fee bounds, wrong keys, concurrent requests,
conflicting spends/descendants, failed persistence, relay failure, encrypted
restart, original-versus-replacement confirmation, and reorg downgrades. These
are not a substitute for adversarial multi-node validation. Restoring an older
authentic journal remains outside the anti-rollback guarantees.

## Implementation

- `vtorrent-wallet-service/src/swap_policy.rs`: VTR contract verification and timing
- `vtorrent-wallet-service/src/lib.rs`: shared transaction builders
- `vtorrent-rpc/src/handlers/swap.rs`: shared RPC and desktop orchestration
- `vtorrent-rpc/src/swap_recovery.rs`: encrypted order/secret and signed VTR journal
- `vtorrent-rpc/src/swap_reconciliation.rs`: live VTR confirmation/spend observations
- `vtorrent-rpc/src/btc_reconciliation.rs`: explicit BTC scan and encrypted observations
- `vtorrent-rpc/src/refund_bump.rs`, `refund_lineage.rs`: approved VTR refund replacements
- `vtorrent-btc/src/sync/swap_observation.rs`: bounded confirmed funding/spend tracker
- `vtorrent-btc/src/wallet.rs`, `utxo.rs`: BTC reservation and recovery records
- `vtorrent-rpc/src/handlers/swap/tests.rs`: concurrency, failure, and restart regressions
