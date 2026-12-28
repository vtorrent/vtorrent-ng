# vTorrent-NG RPC API Reference

Base URL: `http://127.0.0.1:22525`

Normal RPC uses JSON and the `X-Api-Key` header. The separate
[maintenance service](#get-and-post-apiv1adminreindex) requires `X-Admin-Key`.

**Auth scope.** When `--rpc-api-key-file` or `VTORRENT_RPC_API_KEY` is set, every wallet, staking, DEX,
torrent, swap, claim, broadcast, SPV, `/api/v1/admin/rescan`, and `/api/v1/chat` endpoint requires the
key — including the read-only wallet/staking/DEX/chat endpoints, which expose
the hot wallet address, balances, UTXO set, order book, and chat profiles or
local history. Only node-info, blockchain lookups, mempool, fee estimate,
BTC/SPV status, peers, `/metrics` and `/ws` remain open, as does `/health`.
When the key is unset (the loopback default) all endpoints are open; the
daemon refuses to bind a non-loopback address without a key. Chat routes are
served by the same shared runtime as the desktop; requests still require an
unlocked hot wallet and the chat holding policy where applicable.

New hot-wallet imports encrypt the WIF and optional TOTP secret together, so
2FA remains enforced after restart. Older WIF-only files remain readable, but
they contain no saved TOTP configuration: re-import with the original TOTP
secret to persist 2FA. Old binaries cannot unlock the new encrypted payload.
`HotWalletData` version 6 stores per-network encrypted primary chat secrets,
public-only watch-only addresses/xpub accounts, and additional spendable
hot-wallet key entries (`extra_keys`: WIF, optional label, and per-network
`chat_secrets`) alongside the primary WIF, PQ seed, and TOTP state. New
hot-wallet imports always write v6. Any successful authenticated verification
of an existing v1-v5 JSON payload (unlock, import overwrite, or another
authenticated wallet operation such as send, swap, watch-only management, or
address import/remove) upgrades it to v6 and persists the migration; RPC
chat-secret persistence also writes v6. Existing v1-v5 JSON payloads remain
readable by current binaries, but older daemons that only accept v1-v5 cannot
unlock a v6 `wallet.json`. RPC watch-only storage is public-only (addresses and
xpubs); mnemonic/HD-key import is intentionally unsupported over RPC.

---

## Health

### GET /health

Unauthenticated liveness probe for systemd, Docker, and load balancers.
Returns `200` whenever the server can serve a request. It reports only the
status and the current tip height — not sync state, peers, or version — so it
stays cheap enough to poll every few seconds and reveals nothing about the
deployment.

```bash
curl -s http://127.0.0.1:22525/health
# {"height":204,"status":"ok"}
```

Use it for liveness. Use `/api/v1/info` (which needs the API key on a
non-loopback bind) when you need sync state, peer count, or the tip hash.

## Node Info

### GET /api/v1/info

Returns node version, network, block height, peer count.

**Response:**
```json
{
  "version": "0.1.0",
  "network": "mainnet",
  "block_height": 12345,
  "best_block_hash": "...",
  "peer_count": 8,
  "mempool_size": 0,
  "synced": true
}
```

---

## Blockchain

### GET /api/v1/blockchain/height

Returns current chain height.

**Response:** `{ "height": 12345 }`

### GET /api/v1/blockchain/block/:hash

Returns block header and transactions by block hash.

### GET /api/v1/blockchain/block/height/:height

Returns block by height.

### GET /api/v1/blockchain/tx/:txid

Returns transaction details by txid.

### GET /api/v1/blockchain/utxo/:txid/:vout

Returns a single unspent transaction output. 404 if spent or unknown.

**Response:**
```json
{
  "txid": "<64-hex>",
  "vout": 0,
  "value_satoshis": 100000000,
  "script_pubkey": "<hex>",
  "height": 42,
  "coinbase": false
}
```

### POST /api/v1/blockchain/broadcast

Broadcast a signed transaction.

**Request:**
```json
{ "raw_tx": "<hex-encoded signed tx>" }
```

---

## Mempool

### GET /api/v1/mempool

Returns `count`, `size_bytes` (the sum of JSON transaction sizes), and `txids`
in block candidate order. A child can raise its parent's priority under the
[CPFP policy](fee-market-design.md#child-pays-for-parent). The parent appears first.

### GET /api/v1/fee/estimate

Returns `recommended_sat_per_byte`, `minimum_sat_per_byte`, `median_sat_per_byte`,
`mempool_transactions`, and `targets`. Each target has `target_blocks` (1, 2, 3,
or 6) and `sat_per_byte`. Rates use bytes of `bincode` transaction data.
The mempool endpoint measures JSON bytes instead. The advisory targets can
use [local confirmation history](fee-market-design.md#fee-estimates).
`recommended_sat_per_byte` remains independent of history. The CPFP quote
endpoint reports an estimated combined rate.

Example target:

```json
{
  "target_blocks": 2,
  "sat_per_byte": 5,
  "source": "history",
  "confidence": {"samples": 20, "met_target": 18, "distinct_heights": 3}
}
```

Older servers omit `source` and `confidence`. Current responses use:

| `source` | Meaning | `confidence` |
|---|---|---|
| `mempool` | The mempool baseline applies, including ties and relay-floor fallback. | `null` |
| `history` | The observed rate exceeded the baseline for this deadline. | Counts at this exact rate: completed observations, timely confirmations, and distinct completion heights. |
| `monotonic` | A slower target raised this rate. | `null` |

In the example, 18 of 20 observed payments at 5 satoshis per byte confirmed
within two blocks. The counts describe past observations on this node.

---

## Wallet

### GET /api/v1/wallet/balance

Returns the confirmed and unconfirmed balance of all spendable hot-wallet
`V…` and `Q…` addresses (the primary key plus any additional keys), plus the
amount currently at the staking address.

**Response:**
```json
{
  "confirmed": 100000000,
  "unconfirmed": 0,
  "staking": 0,
  "display": "1.000000 VTR",
  "watch_only": 0
}
```

`watch_only` is the confirmed balance of public watch-only addresses/xpub
entries, reported separately and never counted as spendable `confirmed`,
staking, holding-qualified, or unconfirmed funds.

### GET /api/v1/wallet/addresses

Returns the primary hot-wallet `V…` and `Q…` addresses, every additional
spendable key's `V…` and `Q…` addresses, and watched entries from the public
watch-only list, with confirmed balances and labels. Each entry includes
`watch_only` (`false` for spendable `V…`/`Q…` addresses, `true` for watched
addresses). Watched entries remain visible in-process while the wallet is
locked after an unlock/import; after a daemon restart they become visible when
the encrypted hot wallet is unlocked or authenticated by a watch-only mutation.

### Multi-address spendable keys (hot wallet v5)

All mutation endpoints require the hot-wallet `passphrase` (and `otp_code`
when 2FA is enabled), persist changes into encrypted `wallet.json`, and derive
a deterministic `Q…` address for each imported WIF.

- `POST /api/v1/wallet/address/import` — body `{wif, label?, passphrase, otp_code?}`; validates the compressed WIF (uncompressed WIFs are rejected), rejects duplicate keys/addresses (including the primary key), removes matching watch-only entries, and returns `{address, pq_address, label, success: true}`. Import while locked updates the encrypted payload only; extra-key WIFs are loaded into memory only on unlock and are cleared on lock/expiry.
- `POST /api/v1/wallet/address/remove` — body `{address, passphrase, otp_code?}`; removes an additional spendable key (matched by its `V…` or `Q…` address) and returns `{ "removed": true }`. Refuses the primary key, the active or persisted staking-intent address, confirmed UTXOs, or pending mempool outputs for the key's addresses.

Additional keys are included in `/wallet/balance`, `/wallet/addresses`,
`/wallet/send`, both CPFP routes, `/wallet/fund-cold-stake`, `/wallet/consolidation`,
`/wallet/preview`, `/wallet/utxos`, wallet history/activity/statements/earnings,
holding-qualification checks, and staking ownership/start/auto-resume. Sends,
cold-stake funding, consolidation, and preview collect UTXOs across all
spendable addresses and sign with all WIF/PQ keys; `V…` change returns to the
primary `V…` address and `Q…` recipient change to the primary `Q…` address.
`/wallet/preview` accepts `V…` or `Q…` recipients, prices P2PQH inputs and
outputs exactly, and mirrors the send path's staking-reserve selection and
entire-reserve rejection.

Identity-bound flows resolve the owning signing key across the primary and
additional hot-wallet keys: DEX orders/cancellation/match use any owned maker
`V…`/`Q…` key; swaps, claims, refunds, reconciliation and recovery restore the
key matching the recorded maker/taker addresses (all unlocked keys restore
their recovery records); governance propose/vote and `/wallet/sign-message`
accept an optional owned `address` (default primary); torrent add/adopt,
receipt signing, incentive payments and catalog publication use the session or
publisher address key; chat address proofs accept any owned `V…` address. Chat
profiles and per-key chat secrets can be selected per owned `V…` address via
`/api/v1/chat/identity` (see Chat).

### Watch-only addresses and xpubs (hot wallet v4+)

All mutation endpoints require the hot-wallet `passphrase` (and `otp_code`
when 2FA is enabled) and persist changes into the encrypted `wallet.json`.
Watched addresses and xpub-derived addresses are public-only: they can be
queried and listed, but `POST /api/v1/wallet/send` never spends them.

- `POST /api/v1/wallet/watch-only/address` — body `{address, label?, passphrase, otp_code?}`; validates a `V…`/`Q…` address, rejects spendable hot-wallet addresses, and returns an `AddressInfo` with `watch_only: true`.
- `POST /api/v1/wallet/watch-only/address/remove` — body `{address, passphrase, otp_code?}`; returns `{ "removed": bool }`.
- `POST /api/v1/wallet/watch-only/xpub` — body `{xpub, label?, passphrase, otp_code?}`; accepts a standard BIP32 account-level `xpub` (VTR path `m/44'/198'/0'`), validates checksum/version/key, rejects spendable collisions and duplicates update label; returns the stored xpub record.
- `POST /api/v1/wallet/watch-only/xpub/scan` — body `{xpub, gap_limit?, passphrase, otp_code?}`; full-history public derivation and gap-limit scan (default 20, allowed 1-1000, max 10,000). Materializes used addresses as watched entries and returns `{receive_used, change_used, receive_next, change_next}`.
- `POST /api/v1/wallet/watch-only/xpub/address` — body `{xpub, change?, passphrase, otp_code?}`; derives and stores the next watched receive (`/0/i`) or change (`/1/i`) address, returning `AddressInfo` with `watch_only: true`.
- `POST /api/v1/wallet/watch-only/xpub/remove` — body `{xpub, passphrase, otp_code?}`; removes the account and all entries derived from it, returning `{ "removed": bool }`.
- `GET /api/v1/wallet/watch-only/xpubs` — lists stored xpub accounts with labels and next receive/change indices.

### GET /api/v1/wallet/utxos

Returns all confirmed UTXOs for the wallet. The optional `?address=` accepts a
`V…` or `Q…` address; without it, all spendable addresses (primary plus
additional keys, `V…` and `Q…`) are scanned and the response includes both a
representative `address` (primary change when available) and the `addresses`
list used for the query. With explicit `?address=`, behavior is unchanged.

### GET /api/v1/wallet/transactions

Returns wallet transaction history.

### GET /api/v1/wallet/statement

Authenticated read-only wallet period statement over the bounded history scan
(200,000 blocks), using in-memory block bodies with persistent `BlockBodySource`
fallback for pruned chains. Optional query parameters:

- `from`, `to`: inclusive Unix timestamps in seconds; `from > to` returns 400.
- `format`: `json` (default) or `csv`; any other value returns 400.
- `include_notes`: boolean flag (`1`/`true` or `0`/`false`); local notes are
  included only when explicitly opted in.

The JSON response includes `from`, `to`, `as_of_height`, `as_of_timestamp`,
`scan_from_height`, `history_truncated` (true when the bounded scan excludes
older blocks or any block body is unavailable), `opening_balance_sats`,
`closing_balance_sats`, `total_in_sats`, `total_out_sats`, `total_fees_sats`,
wallet-scoped `earnings` (the `/earnings/summary` categories filtered to the
same range), and `transactions` sorted deterministically by
`(block_height, txid)` ascending. Each transaction carries `txid`,
`block_height`, `timestamp`, `date`, `confirmations`, `direction`
(`in`/`out`), `category` (`send`, `receive`, `stake_reward`, `torrent_earned`,
`torrent_paid`, `swap`, `legacy_claim`), `amount_sats`, `amount_vtr` (8 dp),
`fee_sats`, `fee_vtr`, `net_sats`, and optional `counterparty` (contact name
or address) and opt-in `note`.

The accounting identity is `opening_balance_sats + total_in_sats -
total_out_sats - total_fees_sats = closing_balance_sats`. CSV format uses the
header `date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note`
with 8-decimal VTR amounts. Statement responses include `Cache-Control: no-store`.
The desktop UI saves exports through a save dialog and Tauri
`save_wallet_statement_file`, which writes atomically with `0600` permissions;
browser mode downloads backend-rendered text and warns that exports contain the
full financial history. Activity also offers full-history CSV/JSON exports
through the same warning and save flow.

### POST /api/v1/wallet/import

Import a wallet from WIF or wallet.dat.

**Request:**
```json
{
  "wif": "7...",
  "passphrase": "wallet-passphrase"
}
```

**Response:** `{ "address": "V…", "pq_address": "Q…", "success": true }`.
The `Q…` key authorises VTR swap claims/refunds and also controls the hot
wallet's P2PQH outputs. `POST /api/v1/wallet/send` can spend both the `V…` and
`Q…` UTXO sets; a `Q…` recipient receives `Q…` change.

### POST /api/v1/wallet/cpfp/quote

Preview an unsigned payment back to the same V address. Both CPFP routes
require an unlocked wallet and the configured RPC key. A preview creates
an in-memory quote without reserving the output or submitting a transaction.

```json
{"txid":"<64 hex digits>","vout":0,"fee_sats":9000}
```

`vout` is the zero-based index of a spendable P2PKH output. The standard
parent must be pending locally, have confirmed inputs, and have no pending
child on any output. The wallet accepts its primary and additional hot keys.
Watch-only addresses and Q outputs are ineligible.

`allow_confirmed_input` defaults to `false`. Set it to `true` on both requests
to allow one confirmed coin at the same address if the pending amount alone
would leave less than 546 sats. The wallet chooses the smallest sufficient
eligible coin. The preview reserves neither input. A changed selection at
confirmation requires a new quote.

`fee_sats` is the exact child fee. It must cover the 1,000-sat minimum and
the dynamic relay floor, raise the combined fee rate, and leave at least
546 sats. The child rate cannot exceed 10,000 sats per serialized byte.
Preview uses the longest supported signed size for the minimum fee and the
shortest for the ceiling. This can reject a high fee that an older server
would quote. Confirmation checks the actual size and never adjusts the fee.

The response echoes the selection and includes `address`, `input_sats`,
`return_sats`, `parent_fee_sats`, `parent_bytes`, `parent_signals_rbf`,
`max_child_bytes`, `estimated_package_sat_per_byte`, `warning`, `quote_id`,
and `expires_at` (Unix seconds). A replacement can invalidate the child
even if the parent does not signal RBF. Quotes expire after five minutes.
The wallet holds up to 64 active quotes and clears them on lock.

In both preview and receipt, `input_sats` is the pending amount.
`confirmed_input` is `null` or an object with `txid`, `vout`, and `value_sats`.
`total_input_sats` includes both amounts and equals `fee_sats` plus `return_sats`.

The [desktop Activity panel](fee-market-design.md#desktop-activity) uses
native wallet authentication and its own quote store. A desktop quote ID
cannot confirm an HTTP request, and an HTTP quote cannot authorize a
desktop payment. The desktop also bounds the fee for the shortest possible
signed child before offering an output.

### POST /api/v1/wallet/cpfp

Repeat the preview's `txid`, `vout`, `fee_sats`, and `allow_confirmed_input`
(default `false`). If you opted in, send `allow_confirmed_input: true` again
even if the preview used only one input. Include `quote_id`, `confirm: true`,
`passphrase`, and `otp_code` if 2FA is enabled. The server authenticates
the key that owns the output, consumes the quote, and rechecks the pending
parent and competing spends before signing. A failed signing or admission
requires a new preview. A pending sibling on another output also prevents
confirmation. The server never increases the approved fee.

Success returns the payment and parent details with `child_txid`, `child_bytes`,
`package_sat_per_byte`, and `relay_queued`. A false relay flag means the
node admitted the child locally but could not queue network relay. A true
flag does not guarantee propagation or confirmation.

The CLI prompts privately for credentials only on the second command:

```sh
vtorrent-cli accelerate "$TXID" 0 --fee-sats 9000
vtorrent-cli accelerate "$TXID" 0 --fee-sats 9000 --confirm "$QUOTE_ID"
```

For supplemental funding, append `--allow-confirmed-input` to both commands.
Review the extra outpoint, total, return address, amount, fee, and warning before confirmation.
Use `--json` before `accelerate` for the full response.

### POST /api/v1/wallet/send

Send VTR to a `V…` or `Q…` address using the unlocked hot wallet. The wallet
must be imported and unlocked first.

**Request:**
```json
{
  "to_address": "V...",
  "amount_satoshis": 100000000,
  "passphrase": "wallet-passphrase",
  "otp_code": null
}
```

**Response:**
```json
{
  "txid": "...",
  "amount_satoshis": 100000000,
  "fee_satoshis": 12000
}
```

A send that spends a `P2PQH` output carries an ML-DSA auth entry; the ML-DSA
key is derived from the imported WIF and installed on unlock.

### POST /api/v1/wallet/consolidation/quote

Requires an unlocked wallet. Accepts a JSON body
`{fresh_address?, passphrase?, otp_code?}` (all fields optional; `{}` retains
the legacy behavior and quotes to the hot-wallet change address). With
`fresh_address: true`, the RPC path authenticates first and validates that a
dust quote can be prepared before generating/persisting the destination; a
failed preview (bad auth, stopped desktop node, no eligible dust, or invalid
quote) leaves wallet state unchanged. On success, the RPC path requires
`passphrase` (and `otp_code` when 2FA is enabled), adds a new encrypted v5 extra
key labeled `Consolidation`, removes matching watch-only entries, and uses that
key's `V…` address as `destination`. The desktop `quote_consolidation` command
uses the next HD receive address when HD is enabled, otherwise a new random
key, and persists it only after the quote succeeds.

Selects spendable dust UTXOs (at or above the dust threshold and below the
minimum stake amount, capped at 256 inputs) across the hot wallet's `V…` and
`Q…` addresses, excluding mempool-spent and governance vote-locked outputs, and
returns a read-only quote: `destination` (the change address or freshly
generated address), `inputs`, `input_count`, `input_sats`, `fee_sats`,
`fee_rate`, `output_sats`, `min_stake_amount_sats`, `meets_minimum`, `warning`,
and a single-use `quote_id` with `expires_at` (300 seconds). No transaction is
signed or broadcast. If the post-fee output is below the minimum stake amount,
`meets_minimum` is false and confirmation is rejected.

### GET/POST /api/v1/wallet/consolidation/policy

Read or replace the local proposal policy sidecar `consolidation-policy.json`
in the wallet directory (`0600`, atomic rename). Like other wallet routes it is
in the protected API family and requires the configured `X-Api-Key`, but it
does not require an unlocked wallet or passphrase. Policy fields: `enabled`
(default `false`), `min_dust_utxos` (default `2`, valid `1..=256`),
`max_fee_rate` in sat/vbyte (default `10`, valid `1..=10000`), and
`fresh_address` (default `true`; the desktop fresh-address checkbox default).
A missing, corrupt, or invalid sidecar falls back to the disabled defaults.
POST validates and persists the policy and returns it. The policy is
proposal-only: it never signs, broadcasts, or spends automatically; the UI only
surfaces a threshold proposal, a fee-cap warning, and the fresh-address default.

### POST /api/v1/wallet/consolidation

Requires an unlocked wallet, `quote_id` from a fresh quote, and an explicit
`confirm: true`, plus `passphrase` and `otp_code` when 2FA is enabled. The
request carries no destination field; the stored pending quote's destination —
including a freshly generated address — is used for the re-quote, validation,
and build. Re-selects fresh dust UTXOs, rejects an expired, reused, missing, or
mismatched quote (changed inputs or fees), rejects an output below the minimum
stake amount, builds and signs one self-send output to the quoted destination
with no change, verifies the transaction matches the quote, admits it to the
mempool, and relays it. Response: `txid`, `destination`, `input_count`,
`input_sats`, `fee_sats`, `output_sats`. Consolidation is never automatic; the
desktop app exposes `quote_consolidation`, `consolidate_dust`,
`get_consolidation_policy`, and `set_consolidation_policy` with the same
contract.

### POST /api/v1/wallet/unlock

Unlock the wallet with passphrase. Unlocking a v3 hot wallet installs its
per-network chat secrets and a zeroizing in-memory copy of the passphrase so
RPC chat can persist new chat secrets; both are cleared on lock.

**Request:**
```json
{
  "passphrase": "my-secret",
  "timeout_seconds": 300
}
```

### POST /api/v1/wallet/payment-request
Build and persist a local payment request beside the wallet. The response URI
includes the request id. Requests are bounded to 256, default to 24-hour expiry
(clamped 60 seconds to 7 days), reject zero or excessive amounts, and store only
public request terms in a `0600` sidecar.

### GET /api/v1/wallet/payment-requests
List stored requests and refresh their status. Confirmed receive transactions
for the request address within `[created_at, expires_at]` are matched once by
txid; exact amounts become `paid`, lower amounts `underpaid`, higher amounts
`overpaid`, and unmatched requests past expiry become `expired`. An on-time
payment still matches an already-expired unmatched request. Unique unmatched
request addresses are scanned together in one bounded chain pass, with up to
1,000 matching transactions retained per address. A corrupt sidecar is
quarantined to a fresh `0600` file without overwriting an earlier quarantine,
then treated as empty.

### POST /api/v1/wallet/payment-requests/match
Explicitly refresh expiry and confirmed-payment matching, returning the same
list as the GET endpoint.

### POST /api/v1/wallet/payment-uri/parse
Validate and parse a `vtorrent:` payment URI with the shared Rust parser. The
response contains the resolved address plus optional amount, label, message, and
request id fields. Invalid addresses, amounts, or URI syntax return `400 Bad
Request`.

**Request:**
```json
{
  "uri": "vtorrent:VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k?amount=1.5&label=Rent"
}
```

**Response:**
```json
{
  "address": "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k",
  "amount_sats": 150000000,
  "label": "Rent",
  "message": null,
  "req": null
}
```

### POST /api/v1/wallet/change-passphrase

Re-encrypt the hot wallet with a new passphrase using a fresh Argon2id salt and
ChaCha20-Poly1305 nonce. Requires the current passphrase and, when 2FA is
enabled, a fresh TOTP code. Rejects weak or unchanged passphrases, preserves
the wallet keys and address, verifies the new ciphertext, and rolls back the
in-memory ciphertext if persistence fails. The route is protected like other
wallet endpoints.

**Request:**
```json
{
  "current_passphrase": "old-secret",
  "new_passphrase": "new-secret",
  "otp_code": null
}
```

### POST /api/v1/wallet/lock

Lock the wallet immediately. Clears the in-memory chat secrets and unlocked
passphrase, and cancels any unsigned incentive payment preparation (including
on unlock expiry); already persisted payment intents remain for reconciliation.
Chat status then reports `locked` and chat operations return 403.

### POST /api/v1/cold-stake/funding-attestation

Return a node-signed statement that a funding outpoint is confirmed, unspent,
and free of mempool spends. Used by the offline cold-stake signer.

**Request:**
```json
{ "txid": "<64 hex>", "vout": 0 }
```

The response is the attestation JSON, which the offline signer verifies. The
node refuses with 400 and a reason when the transaction is unknown, only in the
mempool, has no such output, is not in the active unspent set, is spent by a
mempool transaction, or has fewer than 6 confirmations; the refusal names the
observed and required confirmation counts. The signed fields are also
cross-checked: the tip must not precede the funding block, `confirmations` must
equal `tip_height - block_height + 1`, and the validity window must not exceed
24 hours. The endpoint requires the API key and does not require an unlocked
wallet.

The signing key lives at `<data-dir>/cold-stake-attestor.key` with mode 0600. It
only signs attestations and cannot move funds. A valid attestation proves what
this node saw at its issue time. It does not prove the node is honest, and a
reorg after signing is not covered.

### GET /api/v1/cold-stake/funding-attestation/pubkey

Return the compressed hex public key to pin on the offline machine.
```json
{ "pubkey": "02…" }
```

---

### GET and POST /api/v1/admin/reindex

Only [maintenance mode](reindex-rescan-design.md#run-a-maintenance-session)
serves this path. Both methods require exactly one `X-Admin-Key` header
containing the 64 hex digits from the private key file. Query parameters
are invalid. The normal RPC key alone grants no access.

`GET` returns `profile`, `replay_mode`, `tip_hash`, `target_height`, and
`state`. The initial state is `idle`. Only the latest job is available.
Its fields include `job_id` (local to this process), `mode`, `from_height`,
`phase`, and `current_height`. A `running` job can report `starting`,
`verify`, `restore`, `replay`, or `stage`. After commit, `state` becomes
`succeeded`, `phase` becomes `committed`, and `replayed` gives the block count.
On failure, `state` becomes `failed`. The last phase and height remain visible.
`error` reports `worker_failed` or `reindex_failed`.

`POST` accepts one `application/json` object up to 4 KiB. The examples use
`<tip_hash>` for the 64 hexadecimal digits returned by GET. Full replay:

```json
{"mode":"full","confirm":true,"expected_tip_hash":"<tip_hash>"}
```

Checkpoint recovery with a checkpoint saved at height 100:

```json
{"mode":"checkpoint","from_height":100,"confirm":true,"expected_tip_hash":"<tip_hash>"}
```

`202` returns the accepted job status. Checkpoint verification happens
after acceptance. A missing or mismatched checkpoint fails the job without
switching to full replay. There is no cancellation endpoint.

| HTTP status | Meaning |
|---|---|
| 400 | Invalid input, extra fields, missing confirmation, or height above the tip |
| 401 | Missing, duplicate, or invalid admin key |
| 405 | Unsupported method |
| 408 | The request handler exceeded 10 seconds. The job has no such time limit. |
| 409 | Stale tip hash or another job running |
| 413 | Body exceeds 4 KiB |
| 429 | Eight requests already in progress |
| 503 | Shutdown has closed job admission |

### POST /api/v1/admin/rescan

This protected endpoint requires an unlocked wallet. It reports confirmed
transactions for spendable V and Q addresses and known cold-stake scripts.
It does not discover keys, rebuild indexes, or change wallet balances.

```json
{"confirm": true, "from_height": 100}
```

`from_height` defaults to zero. The range includes both the start height and
the tip at the start of the scan. The CLI sends confirmation automatically:
`vtorrent-cli rescan --from-height 100`. `vtorrent-cli --json rescan` returns
the full report from genesis. The CLI waits up to one hour. The daemon logs
progress at the start, every 1,000 blocks, and at the final height. The worker
can continue after the client disconnects.

Example response:

```json
{
  "scanned_from": 100, "tip_height": 120,
  "wallet_addresses": 2, "wallet_scripts": 2,
  "matched_transactions": 1, "received_sats": 0, "spent_sats": 10000,
  "first_height": 105, "last_height": 105
}
```

`spent_sats` counts the full value of matching inputs, including outputs
received before `from_height`. `received_sats` includes change. A transaction
matching both sides counts once. Both match heights are `null` if no transaction
matches. The report can omit cold-stake scripts from an unreadable registry.

The handler returns 400 for missing or false confirmation, a start above the tip,
sync in progress, another active scan, or replacement of the pinned tip.
A locked wallet returns 403. Missing block or input history returns 500 without
partial totals. The scan does not independently verify stored Merkle roots.

## VTR Name Service (`.vtr`)

Local resolver for the OP_RETURN name convention (no consensus change). The
resolver scans chain blocks (source-aware for pruned bodies, incremental when
the cached tip extends the chain and fail-closed on unavailable history) and
caches `name → address` records.

- Payload: `VTRN1 | name_len(u8) | name | address(21) | flags(0)`.
- Names normalize to lowercase ASCII `[a-z0-9-]`, 3–32 characters (optional
  `.vtr` suffix stripped), with no leading/trailing or consecutive hyphens;
  non-ASCII and reserved names (`vtr`, `www`, `admin`, `support`, `root`,
  `seed`, `seed1`–`seed3`, `faucet`, `explorer`, `official`) are rejected.
- First registration by block/tx order wins and must spend an input from the
  target P2PKH address; updates must spend an input from the current owner P2PKH
  address and may move to any valid P2PKH target. Invalid/unauthorized
  registrations are ignored by the resolver; coinbase inputs and incomplete
  history never prove ownership.
- Cost is the normal transaction fee with a 1-sat OP_RETURN output (no protocol
  burn or auction).

### GET /api/v1/names

Returns all resolved name records: `name`, `address`, `owner`,
`registered_height`, `updated_height`, `registration_txid`, and `fresh` (true
when updated in the last 144 blocks).

### GET /api/v1/names/resolve/:name

Resolves an optional `.vtr`-suffixed name and returns the record above. Unknown
names return 404.

### POST /api/v1/names/register

Body `{name, address?, passphrase, otp_code?}`. Registers a new name for an
owned target address (default primary V address) by building/admitting a
transaction that spends from that address to a 1-sat OP_RETURN output. Returns
`{txid, accepted, relayed, name, address}`.

### POST /api/v1/names/update

Body `{name, address?, passphrase, otp_code?}`. Updates an existing name by
spending from the current owner address to a new target (default existing
address). Returns the same shape as register.

Contacts may store canonical `.vtr` names, and `POST /api/v1/wallet/send` plus
`/wallet/preview` resolve `.vtr` recipients through this registry. Preview and
send responses include optional `resolved_from`, `name_fresh`, `name_warning`
fields (preview also `resolved_address`) so callers can show the resolved
address and freshness warning; desktop `quote_vtr`/`send_vtr` also resolve
`.vtr` names. The desktop Settings page exposes the same list, resolve,
register/update controls through Tauri commands with an explicit public
on-chain privacy warning.

---

## Chat

Chat is an online, direct, end-to-end encrypted overlay feature. The daemon starts the same shared runtime as the desktop on every profile. Public testnet enables the overlay; mainnet and legacy `--testnet` disable it when `--isolated` is set; regtest is isolated with no overlay route, so it can only list existing local history and disable chat. RPC clients poll status, messages, and thread summaries; there are no chat WebSocket events. All chat routes are protected by the configured API key and follow the daemon's loopback/no-key rules.

**Data handling.** Contact signing keys, QR invitations, aliases, message bodies, message IDs, thread labels, magnet cards, and proof challenges are sent in JSON request bodies, never in URLs. Request/response bodies and sensitive values are not logged; errors return safe messages without echoing payloads, secrets, or whether an unrelated contact exists. Treat a contact QR and message content as private.

### GET/POST /api/v1/chat/identity

Read or select the active RPC chat identity. `GET` returns `{address, primary_address}`; `POST` accepts `{address}` where a null/empty/primary address resets to the primary key and any other address must be an owned `V…` primary or additional hot-wallet key. Requires an unlocked wallet; selection is runtime-only and cleared on wallet lock/expiry (and when the selected extra key is removed). Each identity uses its own encrypted `chat_secrets` profile; switching identity rebuilds the chat worker profile snapshot so contacts, threads, and messages stay per-key.

### GET /api/v1/chat/status

Returns `ChatStatus` without any contact or message content:

```json
{
  "state": "enabled",
  "message": "Chat is enabled.",
  "required_sats": 10000000000,
  "balance_sats": 15000000000,
  "restore_required": false
}
```

`state` is one of `locked`, `offline`, `ineligible`, `disabled`, or `enabled`:

- `locked`: no unlocked hot wallet (or no imported wallet). Other chat routes return 403.
- `offline`: no runtime installed (node not running). Status is still 200; other chat routes return 400 `chat is offline/unavailable`. A running runtime with no overlay route can still report local enabled/disabled status, while enable/network operations return the same 400.
- `ineligible`: unlocked wallet below the configured holding threshold. Status reports the requirement; non-disable chat operations return 400 while `POST /api/v1/chat/disable` remains allowed.
- `disabled`: chat is not enabled for this profile. `restore_required: true` indicates an orphaned chat store for another profile/wallet; restore the matching wallet backup or move the chat directory aside. Mutations other than enable/disable fail with 400.
- `enabled`: chat is active for the active network.

`required_sats` and `balance_sats` are the chat holding requirement and qualifying balance used by the shared policy. Status may report locked or ineligible states without passing the holding check; every chat read and non-disable mutation checks unlock and holding again.

### POST /api/v1/chat/enable

No request body is required. Requires an unlocked, eligible wallet and an active overlay route. Generates and atomically persists this network's chat secrets into `HotWalletData` v3 (rolling back in memory and on disk if the wallet save fails), enables the encrypted store, and returns a `ChatProfile`. Failure returns 403 when locked or 400 when ineligible/offline/disabled-state errors apply.

### POST /api/v1/chat/disable

No request body is required. Requires an unlocked wallet and installed runtime, but not the holding threshold. Disables the local chat store and drops the runtime engine, sessions, handshakes, retries, and queued work. Returns `{ "success": true }`.

### GET /api/v1/chat/profile

Returns the current `ChatProfile` for the unlocked, eligible, enabled profile. Top-level fields are `network`, `signing_key`, `noise_key`, `fingerprint`, `enabled`, optional `qr`/`qr_expires_at` (the active private invitation, never a separate raw token), `overlay_node_id`, `endpoint`, `contacts`, and `blocks` (blocked identities). Contact views (`contacts` entries) include `signing_key`, `noise_key`, `overlay_node_id`, `endpoint`, `endpoint_confirmed`, `alias`, `added_at`, `outgoing_request`, `incoming_request`, `accepted_incoming`, `accepted_outgoing`, `request_id`, `muted`, `presence_enabled`, `last_seen_at`, `verified_address`, and `verified_at`.

### POST /api/v1/chat/invitation/rotate

No request body. Rotates the active private invitation QR and returns the updated `ChatProfile`.

### Contact lifecycle

All contact mutation bodies use either `{ "signing_key": "<hex>" }` or the fields shown. Responses are the updated `ChatProfile` unless noted.

| Method | Path | Request |
|---|---|---|
| POST | `/api/v1/chat/contacts/import` | `{ "qr": "vtrchat1:...", "alias": "optional", "replace": false }` |
| POST | `/api/v1/chat/contacts/confirm-endpoint` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/remove` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/block` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/unblock` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/request` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/accept` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/decline` | `{ "signing_key": "<hex>" }` |
| POST | `/api/v1/chat/contacts/mute` | `{ "signing_key": "<hex>", "muted": true }` |
| POST | `/api/v1/chat/contacts/presence` | `{ "signing_key": "<hex>", "enabled": true }` |

Importing a code saves a preview contact; confirm a local/private endpoint before dialing it, then start a request. Acceptance is explicit, crossed requests require both sides to accept, and declining consumes the invitation. Blocking removes the contact and prevents re-import until unblocked; unblocking does not restore it. Muting suppresses notifications only. Presence is opt-in per accepted contact.

### POST /api/v1/chat/messages/send

**Request:**
```json
{
  "signing_key": "<contact signing key>",
  "body": "hello",
  "thread": { "kind": "torrent", "info_hash": "<40 lowercase hex>", "name": "optional" },
  "magnet": {
    "info_hash": "<40 lowercase hex>",
    "name": "Example",
    "total_size": 12345,
    "magnet": "magnet:?xt=urn:btih:<40 hex>&dn=Example"
  }
}
```

`body` is UTF-8 up to 8 KiB. `thread` and `magnet` are optional; structured messages may carry a torrent/trade thread and/or magnet card (limits: thread `name`/trade `label`/magnet `name` up to 128 UTF-8 bytes without unsafe alias characters, trade reference 1..=64 chars from `[A-Za-z0-9:_.-]`, magnet URI up to 2,048 bytes with matching `xt=urn:btih:<40 hex>`, serialized payload up to 8,192 bytes). A magnet card requires `info_hash`, `name`, and `magnet`; `total_size` is optional. A structured message must include at least one of thread or magnet; empty text is allowed only with a magnet; a torrent thread and magnet must share the same info hash. Plain messages remain unchanged. Invalid structured payloads return 400. Returns a `StoredMessage`:

```json
{
  "message_id": "<32 hex>",
  "contact_signing_key": "<33-byte hex>",
  "direction": "outgoing",
  "body": "hello",
  "timestamp": 1770000000,
  "state": "pending",
  "attempts": 0,
  "next_retry_at": null,
  "created_at": 1770000000,
  "updated_at": 1770000000
}
```

`state` is `pending`, `delivered`, or `unconfirmed`; `thread` and `magnet` appear when present. Outgoing retries happen at 1, 2, 4, and 8 seconds with the same message ID. Sending requires an unlocked, eligible wallet and an active overlay route.

### POST /api/v1/chat/messages/list

**Request:**
```json
{
  "signing_key": "<contact signing key>",
  "limit": 50,
  "before": null,
  "filter": { "scope": "all" }
}
```

`limit` defaults to 50 and is clamped to 1..=1000 (the per-contact history cap). `before` is an optional exclusive timestamp cursor for older messages. `filter` defaults to `{"scope":"all"}`; valid forms are `{"scope":"all"}`, `{"scope":"main"}`, and `{"scope":"thread","thread":{"kind":"torrent","info_hash":"..."}}` or `{"scope":"thread","thread":{"kind":"trade","reference":"..."}}`. Returns `Vec<StoredMessage>`. Local history remains readable when unlocked and eligible even if the overlay is offline.

### POST /api/v1/chat/threads/list

**Request:** `{ "signing_key": "<contact signing key>" }`

Returns `Vec<ThreadSummary>`: `[{ "thread": { "kind": "torrent", "info_hash": "..." }, "last_message_at": 1770000000 }]`. Summaries contain no message bodies and ignore untrusted display labels. Local thread summaries remain readable when unlocked and eligible even if the overlay is offline.

### POST /api/v1/chat/proofs/prepare

**Request:** `{ "contact_signing_key": "<hex>", "address": "<V… address>" }`

Prepares the exact domain-separated address-proof message for an accepted contact and returns `AddressProofPreview` with `challenge_hex` (32 hex chars), `issued_at`, `expires_at`, and `message`. The user/client must display or review that exact message before confirming. The proof proves control of one VTR address inside the conversation and never spends funds or reuses the wallet spending key as a chat key.

### POST /api/v1/chat/proofs/send

**Request:**
```json
{
  "contact_signing_key": "<hex>",
  "address": "<V… address>",
  "challenge_hex": "<32 hex chars>",
  "issued_at": 1770000000,
  "expires_at": 1770000300
}
```

Signs the prepared message only after verifying the unlocked hot wallet owns `address` (primary or additional key), using the wallet message signer (not chat signing keys), and sends it to the accepted contact. Returns `{ "address": "<V…>", "message": "<exact signed message>" }`. A non-owned address returns 400; a locked wallet returns 403. The recipient verifies the signature and expiry and stores the verified address.

### Errors and limits

- 401 when a configured `X-Api-Key` is missing or wrong; 429 when the protected-endpoint concurrency cap is full.
- 403 when the hot wallet is locked (including chat routes other than `status`).
- 400 for validation errors, disabled/offline/ineligible/orphan-store states, wrong contact state, unknown contact, and other chat errors; malformed or schema-invalid chat JSON returns 400 `invalid chat request body` without echoing input. 500 returns a generic internal error without payload content.
- Chat has no download, magnet-fetch, trade, swap, or payment route. A client that wants to download a magnet must separately call the holding-gated torrent add endpoint with explicit user input; receiving a magnet card never adds a torrent.

**Backup and compatibility.** RPC chat secrets live only in the encrypted `HotWalletData` v3 `wallet.json` and the encrypted chat store under `<data-dir>/chat/<network>/<profile-id>/state.enc`. Back up both the wallet file and the chat directory; restoring a seed/WIF alone does not restore chat keys. A 2.0.0 desktop cannot read a v5 desktop wallet with chat secrets, and older daemons that only accept v1/v2 hot-wallet payloads cannot unlock a v3 `wallet.json`. Importing a wallet with overwrite clears in-memory chat secrets/passphrase, drops the runtime engine, and leaves an existing store subject to the fail-closed orphan-profile check.

---

## Staking

### GET /api/v1/staking/status

Returns current staking status.

**Response:**
```json
{
  "staking": true,
  "address": "V...",
  "staked_amount": 100000000,
  "blocks_staked": 5,
  "rewards_earned": 5000000
}
```

### GET /api/v1/staking/health

Read-only wallet stake-health view. Optional `?address=` overrides the
default address, which is the active staking address when set; otherwise the
hot wallet's primary change address for single-address wallets, or the union of
all spendable `V…` addresses for multi-address wallets. UTXOs are classified with the active chain
consensus parameters (`eligible`, `immature`, `expired`, or `dust` below the
minimum stake amount) and include coin age and next-eligible timing for
immature outputs. Headline fields include total staked sats, eligible stake
sats, `effective_stake_weight_sats` (equal to eligible stake weight),
`eligible_fraction`, per-status counts/sats, dust count/sats, next maturity,
and an expected daily reward estimate.

`consolidation` carries read-only guidance: `recommended`,
`dust_can_form_stakeable`, `min_output_sats`, a reason, post-stake timing
guidance (including the coin-age reset warning), fee guidance, and
common-input-ownership privacy guidance. It never sends or signs a
transaction. The desktop app exposes the same read via Tauri
`get_stake_health`.

### POST /api/v1/staking/start

Start staking with the wallet.

**Request:**
```json
{
  "address": "V...",
  "passphrase": "my-secret"
}
```

### POST /api/v1/staking/stop

Stop staking.

### GET /api/v1/staking/rewards?limit=20&address=

Recent PoS block rewards, newest first. `limit` clamped 1–100 (default 20);
optional `address` filters to one staker. Reward = sum of coinstake outputs
(same definition as the `staking_reward` websocket event). Staker address is
best-effort decoded, `null` when undecodable. Reads the active chain, so it
is reorg-safe by construction.

---

## Governance

### GET /api/v1/governance/params

Returns the current governance-changeable consensus parameters.

### GET /api/v1/governance/proposals

Returns accepted governance proposals with authoritative vote tallies and
outcomes. Each record includes `applied`, `activation_failed`, and
`quorum_supply`. No proposals are processed before governance activation.

### GET /api/v1/governance/locks

Returns UTXOs currently locked by governance votes (with remaining block
count until unlock).

---

## DEX

### GET /api/v1/dex/orders

Returns all open DEX orders and locally tracked funded swaps. Each row includes
`match_details` for a funded local match and `btc_claim_recorded` when a BTC
claim transaction was recorded, so a browser reload can suppress duplicate
claims and VTR refunds.

### POST /api/v1/dex/order

Place a new DEX order.

**Request:**
```json
{
  "side": "buy",
  "give_asset": "VTR",
  "give_amount": 100000000,
  "want_asset": "BTC",
  "want_amount": 5000000,
  "maker_btc_address": "tb1...",
  "taker_address": "V..."
}
```

The maker address must belong to the unlocked wallet (primary or additional
hot-wallet key); the returned `maker_pq_address` is derived from that key.

### DELETE /api/v1/dex/order/:id

Cancel a DEX order whose maker address belongs to the unlocked wallet (primary
or additional key).

### POST /api/v1/dex/match

Match an open order as the taker and fund the VTR HTLC.

**Request:**
```json
{
  "order_id": "<64 hex chars>",
  "taker_address": "V...",
  "taker_pq_address": "Q...",
  "passphrase": "wallet-passphrase",
  "otp_code": "123456"
}
```

`taker_pq_address` is the taker's ML-DSA claim key. The maker's refund key is
recorded in the order (`maker_pq_address`). The maker funds from the key owning
the order's `maker_address` (primary or additional hot-wallet key); the
recorded `maker_pq_address` must match that key.

---

## Torrents

### GET /api/v1/torrent/sessions

Returns all active torrent sessions. `catalog_preview` is `null` unless the
session is an active registered complete public seed below the live seed-ratio
limit. For an eligible seed it contains the exact public `name` and `tracker`
(a URL or `null`). Only a plain public HTTP(S) tracker among the first eight
unique tracker URLs can be selected; unsupported, private, and UDP endpoints
are omitted. Review these fields before authorizing an announcement. The local
`trackers` list can contain credentials. Keep it private.

Session catalog previews validate public tracker hostnames concurrently with a
short bounded lookup (750 ms per session) and cache results for 60 seconds, so
repeated polling does not re-resolve unbounded DNS lookups. Catalog
announcements perform a fresh bounded policy check.

Each session also includes incentive totals and payment-failure state:

```json
{
  "vtr_failed_payment_peers": 1,
  "vtr_last_payment_error": "insufficient funds",
  "vtr_next_payment_retry_at": 1796973120
}
```

- `vtr_failed_payment_peers`: number of peers counted as failed (`failures > 0`
  or a stored `last_payment_error`) or awaiting retry (`0` when healthy).
- `vtr_last_payment_error`: latest failure reason, or `null` when none. Newly
  recorded reasons are sanitized and bounded to 256 UTF-8 bytes with whitespace
  and control characters collapsed, and fall back to `"incentive payment
  failed"` when absent or unusable. Legacy failed entries with only a failure
  counter and no stored reason may return `null`.
- `vtr_next_payment_retry_at`: earliest Unix timestamp for the next payment
  retry, or `0` when none is scheduled.

The response merges live session account failures with failed debts from the
configured settlement ledger, joined read-only by the info hash prefix of each
debt key. Live counts and ledger counts are combined with `max` to avoid
double-counting mirrored debts; the live error takes precedence when present,
and the earliest positive retry time wins. Missing, unreadable, or malformed
ledger files and malformed keys are ignored so listing keeps working. Older
responses without these fields deserialize with `0`, `null`, and `0`.

### POST /api/v1/torrent/add

Add a torrent by magnet link or .torrent file.

**Request:**
```json
{
  "source": "<base64 .torrent bytes, or magnet:?xt=...>",
  "source_type": "file",
  "wallet_address": "V..."
}
```

`source_type` is `file` or `magnet`. `wallet_address` is required and must be an
owned VTR address (primary or additional hot-wallet key); it is the address the
engine signs and addresses bandwidth receipts with, and the matching key is
used for session incentive payments and catalog publication. A duplicate live
info-hash is rejected, and a seeding session with a malformed or unowned
address is rejected.

### POST /api/v1/torrent/adopt

Verify existing local data against a `.torrent` and add the resulting session
in one headless call. This is the daemon equivalent of the desktop adopt panel.

**Request:**
```json
{
  "torrent_path": "/absolute/path/payload.torrent",
  "download_dir": "/absolute/downloads",
  "wallet_address": "V..."
}
```

`torrent_path` must be an absolute, regular, non-symlink `.torrent` of at most
4 MiB. `download_dir` is optional and defaults to the node's configured
directory; `wallet_address` is optional and defaults to the unlocked hot
wallet. The handler verifies every complete piece, adopts owned partial data,
or adopts unowned partial data when every existing piece matches and a
multi-file root contains no foreign files. It writes the ownership marker,
resume bitfield, and `.torrent` sidecar before adding the session. It rejects
relative/symlinked paths and data with no verified pieces.

**Response:**
```json
{
  "session_id": "…",
  "info_hash": "…",
  "name": "payload.bin",
  "adopted_pieces": 16
}
```

### DELETE /api/v1/torrent/:id

Remove a torrent session and stop serving it to inbound peers. The daemon
refuses removal while the session has a payable debt, a pending payment,
a reservation, or a payment held for review. For each account, the daemon adds
the unpaid balance and the amount agreed in the latest receipt before checking
the payment minimum. Disabling payments keeps this check active. The daemon
reads saved records without changing them and refuses removal if it cannot
read them. See the on-call runbook for stuck payments.

`DELETE /api/v1/torrent/:id/force` overrides this check. It stops transfers
and preserves the debt. An issued payment can still complete after removal.
The worker credits a confirmed payment to the original account, even if you
add the same torrent again.

### POST /api/v1/torrent/:id/retry-payment

Queue an immediate incentive payment retry for an existing live session. This
route is in the protected router, so it requires the configured `X-Api-Key` when
one is set (401 when missing or wrong); the handler itself does not require or
perform wallet unlock, signing, or payment.

No request body is required.

**Response (200):**

```json
{
  "success": true,
  "message": "payment retry requested"
}
```

The operation is asynchronous. The handler resolves the session id to its info
hash and adds it to a deduplicated retry queue capped at 1,024 info hashes;
duplicate requests for an already queued session return success without adding
another entry. The desktop and daemon settlement workers on their next
5-second pass drain the queue at the start of the pass, before due-payment
selection:

- For matching live sessions, it clears failure count, backoff, error, and
  failure timestamp on each account via `retry_payment_now`, bumps the state
  version, and journal-upserts the account.
- For matching ledger debts (same info-hash prefix), it clears `last_error`,
  `failures`, and `next_attempt` while preserving unpaid, in-flight, and pending
  transaction fields, then saves the ledger.

Normal due-payment selection still runs afterwards, so the retry only clears
failure backoff/error; it does not bypass wallet unlock, settlement budget,
per-payment cap, holding policy, pending-transaction, or session-removal rules.
Manual retries skip payments held for review.
If the wallet is locked or funds are insufficient, the next attempt fails and
records a fresh reason and backoff.

**Errors:**

- `404` with `{"error":true,"message":"torrent session not found","code":404}`
  for an unknown session id.
- `400` with `{"error":true,"message":"retry queue is full","code":400}` when
  the queue is at capacity.
- `400` when the operator disabled torrent incentive payments. The daemon does
  not queue a request in this case.
- `400` when the settlement worker has stopped. The node reports no scheduled
  retries until restart. The startup settings and recorded failures remain visible.

The desktop app exposes the same action through Tauri command
`retry_torrent_incentive_payment` (`torrentId` argument).

### GET /api/v1/torrent/settings

Returns the download directory, rate limits, seed-ratio target, whether this
node accepts inbound connections (`seeding`), how many completed torrents it
serves (`seeded_torrents`), the peer encryption policy, and the automatic port
mapping status (`port_mapping`: enabled, mapped, internal/external port,
external address, and error). Inbound seeding is off by default. With
`--torrent-listen`, the daemon requests a UPnP mapping unless you specify
`--regtest`, `--testnet`, `--torrent-port-mapping off`, or an announce port
that differs from the listening port. When `mapped` is true, the seeder
advertises `external_port` to HTTP trackers. A lost lease clears
`external_address` and restores the listening port. See [inbound
seeding](torrent-seeding.md) for manual forwarding.

The daemon reports its read-only startup settings on both GET and POST:

| Field | Startup option | Default |
|---|---|---|
| `incentive_payments_enabled` | `--torrent-incentive-payments` | `true` |
| `incentive_budget_sats` | `--torrent-incentive-budget-sats` | `1000000000` |
| `incentive_payment_cap_sats` | `--torrent-incentive-payment-cap-sats` | `100000000` |

Use `--torrent-incentive-payments=false` to disable the worker and skip replay
of saved payment intents. The budget counts principal across restarts, including
pending payments and reservations. Fees are separate. Older daemons may omit
these fields. Treat missing limits as unavailable.

`settlement_ledger_unavailable` is true if the node cannot read or decode the
active network's ledger. A missing file means no recorded debts. When the
ledger is available, `settlement_review_required` counts payments held for
review. Their charges still count against the budget. `settlement_failed_debts`
counts other failed payments. `settlement_last_error` gives the latest sanitized
failure and `settlement_next_attempt_at` gives the earliest retry in Unix
seconds, or `0` if none is scheduled.

### POST /api/v1/torrent/settings

Send `download_dir`, `download_limit_bytes_per_sec`, `upload_limit_bytes_per_sec`,
`seed_ratio_target`, and optionally `torrent_encryption`. The response has the
same fields as GET. The daemon ignores attempts to change the startup settings
through this endpoint. The desktop app saves its own limits for the next node start.

The node saves sessions and transfer settings in `<data-dir>/torrents.json`; `.torrent`
sources are stored under `<data-dir>/torrents/`. Sessions restored while the
wallet is locked stay `Paused` and resume on unlock. Each session includes
`sequential`, the piece-selection order described below.

### POST /api/v1/torrent/:id/sequential

Change a paused, stopped, or errored torrent's piece order. The engine reads
the flag when the session resumes; a running session is rejected.

**Request:**
```json
{ "sequential": true }
```

`true` requests pieces in ascending index order; `false` restores
rarest-first.

### POST /api/v1/torrent/:id/move

Move a paused, stopped, or errored torrent's payload to another directory. The
destination must be absolute and must not already contain the payload. The
handler verifies every piece at the destination; a same-filesystem rename is
rolled back if verification fails, and a copy is deleted from the source only
after verification.

**Request:**
```json
{ "download_dir": "/absolute/new/parent" }
```

The torrent's name is created under the given directory. The session's
per-session download directory and persisted source are updated; resume the
session to seed from the new location.

### GET /api/v1/torrent/catalog

Returns the indexed on-chain catalog entries:

```json
[
  {
    "info_hash": "b69545d2b4fd16cac4b5a0aa45b05786843869ca",
    "name": "payload.bin",
    "total_size": 4194304,
    "tracker": "http://tracker.example:6969/announce",
    "txid": "76a5ba73...",
    "block_height": 3,
    "block_hash": "a7947597...",
    "announced_at": 1796972992
  }
]
```

### POST /api/v1/torrent/catalog/announce

Publish a complete, verified public torrent in `Seeding` state. The transaction
permanently links the publishing wallet to the torrent's name, info hash, size,
category, and any included tracker. It costs 1 sat per OP_RETURN output plus
the normal network fee.

**Request:**
```json
{
  "info_hash": "40 hex characters",
  "name": "payload.bin",
  "total_size": 4194304,
  "category": "software",
  "passphrase": "wallet passphrase",
  "otp_code": "123456",
  "selection": {
    "session_id": "<session id from GET /api/v1/torrent/sessions>",
    "tracker": "https://tracker.example/announce"
  }
}
```

Use the session's `info_hash`, original `name` and full size in bytes, and copy
`selection` from the reviewed preview (`tracker` may be `null` for a trackerless
listing). The node rejects standalone hashes, mismatched fields, private
torrents, unresolved magnets, partial selections, unregistered or paused seeds,
ratio-limited seeds and changed or mismatched selections with HTTP 400 before
signing. `category` defaults to `other`. Supply `otp_code` if the wallet has 2FA
enabled.

The node uses the first eligible URL among the first eight unique trackers for
a second output. It accepts only plain public `http://` and `https://`
endpoints up to 74 bytes with an empty path, `/` or `/announce`. It skips user
information, queries, fragments, custom paths, non-public addresses (including
resolved hostnames), UDP trackers and later trackers. If no URL qualifies, the listing costs 1 sat
plus the fee and downloaders may have trouble finding peers. Public testnet
disables DHT. Check the preview for identifying information in the name and
host.

The response includes `txid`, `info_hash`, `total_size`, the published `name`
(trimmed and cut at a UTF-8 boundary within 43 bytes), `tracker` (URL or
`null`), `fee_satoshis`, and `relayed`. Local mempool admission is reported
separately from relay queuing; the entry appears in the catalog only after the
node indexes the mined block. A fresh `data-dir` scans the most recent 50,000
blocks. Each wallet has a five-minute cooldown for admitted listings; failed
mempool admission releases the reservation. Never resubmit automatically.

---

## Earnings

### GET /api/v1/earnings/summary

Authenticated, read-only rolled-up earnings view across staking, torrent
incentives, and swaps. Optional `?window=24h|7d|30d|all` (default `30d`; an
unknown value is treated as all time). All monetary fields are satoshis.

**Response:**

```json
{
  "window": "30d",
  "staking": { "rewards_sats": 0, "blocks": 0 },
  "torrents": {
    "earned_sats": 0,
    "paid_sats": 0,
    "sessions": 1,
    "uploaded_bytes": 0,
    "downloaded_bytes": 0,
    "failed_sessions": 1
  },
  "swaps": { "completed": 0, "open": 0 },
  "total_earned_sats": 0,
  "as_of_height": 31372
}
```

`torrents.failed_sessions` counts live sessions whose merged payment-failure
state has failed peers or an error, including ledger-only failures mapped by
info hash as described for `GET /api/v1/torrent/sessions`. A missing ledger is
ignored. `total_earned_sats` is staking rewards plus torrent net earnings
(`earned_sats - paid_sats`); swaps expose counts only. Staking scanning is
bounded to the most recent 200,000 blocks.

---

## Atomic Swap

Swap operations resolve the signing key from the recorded maker/taker `V…`/`Q…`
addresses across the primary and additional hot-wallet keys. Recovery records
are encrypted per owning key and all unlocked keys are restored on unlock or
restart.

### POST /api/v1/swap/import-btc-funding

Import the taker's confirmed BTC funding terms on the maker's separate node.
Protected by the configured API key and maker wallet authentication (passphrase
plus optional TOTP). The local order must exist, hold the maker preimage, and
belong to a `V…` address owned by the unlocked wallet (primary or additional
key).

**Request:**
```json
{
  "order_id": "<64 hex chars>",
  "btc_funding_txid": "<Bitcoin display-order txid>",
  "btc_refund_address": "bcrt1...",
  "btc_expiry": 1800151200,
  "passphrase": "wallet-passphrase",
  "otp_code": "123456"
}
```

`btc_funding_txid` is accepted in Bitcoin display order (the same order used by
`btc-fund`, `btc.funding.txid`, and block explorers). `btc_expiry` is the
taker's actual funded expiry; it must leave more than the minimum claim window
(`now + MIN_BTC_SWAP_WINDOW`) and satisfy the VTR claim safety margin
(`btc_expiry + SWAP_CLAIM_SAFETY_MARGIN <= order.expiry`).

The handler rebuilds the exact BTC HTLC from the maker order terms, supplied
refund address, and expiry, then verifies the confirmed funding transaction
through the existing BTC SPV funding verifier (exact script/amount, six
confirmations, unspent, valid tip). Only after verification does it record
`btc_funding_txid`, `taker_btc_refund_address`, `btc_amount`, and `btc_expiry`
in the maker `SwapState` and encrypted recovery journal. Identical retries are
idempotent; conflicting terms return `400` without mutation; persistence
failure returns an error and leaves memory unchanged.

**Response:**
```json
{
  "order_id": "<64 hex chars>",
  "btc_funding": {
    "txid": "<Bitcoin display-order txid>",
    "refund_address": "bcrt1...",
    "amount_satoshis": 50000,
    "expiry": 1800151200
  },
  "status": "BtcFunded"
}
```

`GET /api/v1/swap/{order_id}/status` and `POST /api/v1/swap/reconcile` include
the optional same `btc_funding` object whenever BTC funding terms are recorded
(including for the taker after `btc-fund`), so either side can display or copy
them. `POST /api/v1/swap/btc-claim` remains independently verified and performs
a fresh SPV check before revealing the preimage.

### POST /api/v1/swap/btc-fund

Fund the BTC side after the exact VTR contract has six local confirmations.
BTC refund eligibility is at least six hours before VTR refund eligibility,
with strictly more than one hour remaining to fund BTC or retry a reserved
funding transaction. The refund address must belong to the local BTC wallet.
Retrying a pending attempt reuses its signed transaction.

**Request:**
```json
{
  "order_id": "...",
  "btc_refund_address": "bc1q..."
}
```

### POST /api/v1/swap/import-match

Import a maker's match terms when the taker does not share the maker's order
book. The daemon verifies the confirmed VTR funding output and every term before
creating local swap state.

**Request:**
```json
{
  "order_id": "<64 hex chars>",
  "maker_address": "V...",
  "taker_address": "V...",
  "maker_pq_address": "Q...",
  "taker_pq_address": "Q...",
  "vtr_amount": 100000000,
  "target_asset": "BTC",
  "target_amount": 100000,
  "hash_lock": "<64 hex chars>",
  "expiry": 1800000000,
  "funding_txid": "<64 hex chars>",
  "maker_btc_address": "bc1q...",
  "passphrase": "wallet-passphrase",
  "otp_code": "123456"
}
```

Both `Q…` keys are required and must match the funded HTLC script; the `V…`
addresses remain the claim/refund payouts.

### POST /api/v1/swap/vtr-claim

Claim VTR by revealing the preimage (taker action).

**Request:**
```json
{
  "order_id": "...",
  "preimage": "<64 hex chars>",
  "taker_wif": "7..."
}
```

### POST /api/v1/swap/vtr-claim-external

Claim a VTR HTLC from its exact funding terms when the taker node does not hold
the maker's order book. The daemon verifies the funding UTXO, amount, HTLC
script, preimage, taker address, and signing key before broadcasting.

**Request:**
```json
{
  "order_id": "optional; defaults to the funding txid",
  "hash_lock": "<64 hex chars>",
  "taker_address": "V...",
  "taker_pq_address": "Q...",
  "maker_address": "V...",
  "maker_pq_address": "Q...",
  "expiry": 1800000000,
  "vtr_amount": 100000000,
  "funding_txid": "<64 hex chars>",
  "preimage": "<64 hex chars>",
  "taker_wif": "7..."
}
```

`taker_pq_address` and `maker_pq_address` are required ML-DSA `Q…` keys; the
`V…` addresses remain the claim/refund payout addresses. Use `passphrase` and
optional `otp_code` instead of `taker_wif` when the daemon's imported wallet
should sign.

### GET /api/v1/swap/{order_id}/status

Authenticated, read-only VTR settlement view. Reports `order_id`, `vtr` (state,
tip hash/height, funding/spend txids and confirmation anchors, pending competing
spend ID, and `reorg_count`), `btc_claim_recorded` for a locally recorded BTC
claim, and `btc_reconciled: false`.

States distinguish `funding_prepared`, `funding_pending`, `funding_confirming`,
`funded`, `claim_prepared`, `claim_pending`, `claim_confirming`, `claimed`,
and the equivalent refund states. Other states include `not_funded`,
`funding_missing`, `invalid_funding`, `competing_spend_pending`,
`spent_elsewhere`, and `spend_unknown`. Six active-chain confirmations are
required for `funded`, `claimed`, and `refunded`; these are not irreversible
finality guarantees. Expiry alone cannot produce a refund status.
For a counterparty VTR refund, the client checks the confirmed spend of
the contract output, the refund branch, lock time, and payment to the maker.
An unrecorded mempool spend remains `competing_spend_pending` until mined.

### POST /api/v1/swap/reconcile

Accepts `{"order_id":"..."}` and returns the same response, saving changed
VTR observations to the encrypted journal. Persistence requires an unlocked
wallet when enabled. A 30-second daemon/desktop worker does the same while
unlocked. No transaction is signed, rebroadcast, replaced, or deleted.
`reorg_count` records invalidated local confirmation anchors (including local
resync), while the original signed recovery transactions remain available.
BTC settlement is not freshly reconciled by these endpoints. The optional `btc`
field is the last cached BTC observation, with its original `observed_at` time.

### POST /api/v1/swap/btc-reconcile

Accepts `{"order_id":"..."}`. Requires the configured API key and, when
persistence is enabled, an unlocked wallet. Requests a fresh, isolated BTC
compact-filter scan with a 120-second network timeout; concurrent settlement
scans are rejected. Returns and journals a BTC observation containing `network`,
`observed_at`, `tip_hash`, `tip_height`, `scan_start`, `state`, `funding`, `spend`,
and `reorg_count`. Anchors contain standard Bitcoin display txids/block hashes,
height, and confirmations. Six confirmations are required for `funded`,
`claimed`, and `refunded` (coinbase funding also requires maturity).

Other states: `funding_not_observed`, `invalid_funding`, `funding_immature`,
`funding_confirming`, `claim_confirming`, `refund_confirming`, `spent_elsewhere`.
The scan covers up to 4,032 recent blocks on Bitcoin regtest and 1,008 on all
other networks. `scan_start` and `tip_height` are inclusive. BTC funding imports
and claims retain the 1,008-block limit on every network. The scan excludes the
BTC mempool. Missing funding neither proves a refund nor permits reuse of
reserved inputs. Background reservation release is fail-closed: an expired
reservation and contract are released only when a full-chain scan
(`scan_start: 1`) shows the funding transaction unconfirmed and also proves a
confirmed spend of the reserved input. A truncated scan or observed funding
keeps the reservation and contract for review, even when the reserved input is
spent, because late funding below a truncated scan start cannot be ruled out. A fresh scan can recognize a counterparty refund without a
local refund ID. It checks the transaction template, destination, witness script,
branch selector, key and signature. Unrecognized spends remain `spent_elsewhere`.
Run `btc-reconcile` to refresh an older cached `spent_elsewhere` result. The scan
requires agreement from two compact-filter peer IPs outside regtest (one on
regtest). Stale tips and incomplete/inconsistent scans fail without replacing
the previous snapshot. This is dated SPV evidence, not irreversible finality.
No signing, broadcast, automatic claims, or reservation release occurs.

### POST /api/v1/swap/btc-claim

The maker claims BTC first, revealing the locally held preimage to the taker.
Before signing, the handler performs a fresh BTC SPV contract scan: exact txid,
vout 0, amount, P2WSH script, at least six confirmations, and no confirmed spend
through the scanned tip. Failed or incomplete verification never broadcasts the
preimage. Secret revelation is rejected within one hour of BTC refund eligibility,
including a deadline recheck after the scan and a conservative BTC chain-time check.
Unspent VTR funding is also rechecked before signing.

Browser HTTP clients allow 150 seconds for the 120-second scan plus peer
resolution and response overhead; desktop IPC has no JavaScript timeout and
relies on the backend bounds. A browser timeout is shown as an uncertain claim
outcome until a status read reports `btc_claim_recorded` (or
`btc_claim_recorded: false` clears the warning); the UI does not automatically
retry the claim, and the backend rejects a duplicate recorded claim.

The scan is bounded to 1,008 recent blocks and 120 seconds, requires a tip timestamp
within two hours of the local clock, and requires two distinct compact-filter peer
IPs outside regtest (one in regtest). A configured hostname resolving to only one
non-regtest IP cannot satisfy verification. See [verification limits](atomic-swap-protocol.md#btc-verification-limits).
This does not establish mempool conflict absence or finality against future reorgs.

With daemon persistence enabled, wallet unlock restores encrypted local order and
swap recovery records. VTR funding/claim/refund retries reuse the saved signed
transaction and revalidate it before submission. The order listing includes
locally tracked funded swaps so their IDs remain discoverable after restart.
Persistence or record-authentication failures stop the action; restoration alone
does not broadcast. See [encrypted recovery](atomic-swap-protocol.md#encrypted-maker-and-vtr-journal)
for backup locations and limitations.

**Request:**
```json
{
  "order_id": "..."
}
```

### POST /api/v1/swap/refund

VTR retries use the latest saved fee-approved refund replacement, if any, and
recognize an earlier saved version already confirmed on the active chain.

Refund one chain after that chain's expiry: VTR for the maker, BTC for the
taker. BTC refund is independent of VTR expiry and VTR wallet unlock. If
omitted, `leg` is inferred only when a single unsettled leg is eligible.

**Request:**
```json
{
  "order_id": "...",
  "leg": "btc"
}
```

---

### GET /api/v1/swap/{order_id}/vtr-refund-history

Authenticated, read-only history of prepared VTR refunds. Returns `order_id` and
`versions`, oldest first; each version has `txid`, `replaces_txid` (null for the
original), `total_fee_satoshis`, and `approved_at` (null for the original).
No signed transaction or secret is returned. Preparation is not confirmation.

### POST /api/v1/swap/vtr-refund-bump

Requires the configured API key, an unlocked maker wallet, an encrypted recovery
directory, and a previously prepared VTR refund. No BTC/funding/claim bumping.

```json
{
  "order_id": "...",
  "replaces_txid": "latest prepared VTR refund txid",
  "total_fee_satoshis": 20000,
  "approve": true
}
```

The total fee (not the increment) must equal the chain-verified fee, increase,
and meet current relay/RBF policy, preserving at least 546 satoshis in the refund output. Missing
approval, stale parents, confirmed refunds, competing spends, pending refund
descendants, and invalid contract/key data are rejected. Up to 16 signed
replacements are appended to the encrypted journal before admission/relay.
The original signed transaction and every approved replacement are retained.

Returns `order_id`, `txid`, `replaces_txid`, `total_fee_satoshis`, and
`status: "VtrRefundRecordedOrSubmitted"`; check chain status for confirmations.
An identical parent/fee retry reuses the latest saved replacement. Superseded
requests are rejected. After ambiguous delivery, ordinary `swap/refund` on the
VTR leg retries the latest saved version without increasing its fee. Persistence
failure prevents admission; relay failure leaves the saved transaction intact.

`POST /api/v1/swap/btc-claim-bump` uses the same explicit approval, encrypted
recovery and chain-safe expiry checks for the recorded BTC claim. `txid` and
`replaces_txid` use standard Bitcoin display order. Requests accept display
order and remain compatible with raw-order txids returned by older clients.
An identical parent/fee retry reuses the latest saved replacement.

---

## Legacy Claims

### POST /api/v1/claim/check

Check eligibility for a legacy UTXO claim.

**Request:**
```json
{
  "address": "V...",
  "signature": "..."
}
```

### POST /api/v1/claim/submit

Submit a legacy UTXO claim transaction.

### POST /api/v1/blockchain/bootstrap

Mine the height-1 bootstrap claim block. Genesis has no stakeable UTXO, so no
coinstake can be produced and staking can never start; this endpoint builds a
signed legacy claim and mines it directly into a height-1 PoS block, seeding
`total_staked` so normal PoS begins at height 2.

**One-shot:** valid only while the chain is at genesis (`best_height == 0`).
**Permissionless:** the first valid claim wins.

**Request:**
```json
{
  "wif_private_key": "7...",
  "recipient_address": "V..."
}
```

**Response:**
```json
{
  "txid": "...",
  "block_hash": "...",
  "block_height": 1,
  "claimed_satoshis": 50000000000,
  "recipient_address": "V..."
}
```

---

## BTC Bridge

### GET /api/v1/btc/status

Returns BTC bridge status (connection, balance, UTXOs).

### GET /api/v1/btc/address

Returns a fresh BTC deposit address.

### POST /api/v1/btc/send

Send BTC to an address.

**Request:**
```json
{
  "to_address": "bc1...",
  "amount_satoshis": 500000,
  "fee_satoshis": 1000,
  "passphrase": "…",
  "otp_code": "123456"
}
```

If the broadcast result is uncertain, the response is an error that names the
transaction id. The signed transaction is retained and its inputs stay
unavailable; retry with `/api/v1/btc/rebroadcast`.

### GET /api/v1/btc/pending-sends

Lists sends whose confirming spend has not been observed. Each entry reports
the transaction id, whether the signed bytes are retained, and the inputs held
unavailable.

An entry whose `txid` is all zeros comes from a wallet file written before
schema version 2. That version did not record which confirmed removal was a
local send, so the loader holds those inputs and marks them unknown. Such an
entry has `has_raw_tx: false` and cannot be rebroadcast. A scan retires it when
it observes a spend of the outpoint.

### POST /api/v1/btc/rebroadcast

Retries a retained send. Requires an unlocked wallet.

**Request:**
```json
{
  "txid": "…",
  "passphrase": "…",
  "otp_code": "123456"
}
```

A successful response means the transaction was submitted without an observed
rejection. It does not prove acceptance, relay, or confirmation. The pending
record is retired only when a scan observes the spend.

---

## SPV

### GET /api/v1/spv/status

Returns SPV header chain sync status.

### GET /api/v1/spv/proof/:hash

Retrieve a cached `StakeProof` for a PoS header hash. The header may be in the
full-node chain or the SPV header chain. Returns 404 if neither chain has the
header. Returns 200 with `proof: null` if the header exists but no proof is
cached. This endpoint does not reconstruct cold proofs; the P2P `getproof`
service does, subject to the reconstruction budget. A cached proof for an SPV
fork header is returned as stored; the P2P service is canonical-only.

### POST /api/v1/spv/headers

Submit compact block headers for SPV sync.

The daemon's SPV view is local-chain-authoritative: it is rebuilt from the full
node's canonical headers at startup and periodically, and after a reorg or a
failed header insertion. Headers submitted here are transient and are replaced
when that rebuild runs. Use this endpoint for isolated PoW/regtest testing, not
as durable mainnet SPV sync.

---

## Peers

### GET /api/v1/peers

Returns connected peers with score, ban status, and protocol version.

### POST /api/v1/peers/unban (auth)

Removes a ban for an IP (operator recourse for false positives).
Body: `{"ip": "10.0.0.9"}`. Returns `{"success": true, "ip": ...}`.

---

## Faucet (Testnet)

### POST /api/v1/faucet

Mint regtest VTR to an address (regtest only). Rate-limited to one claim
per address every 10 seconds.

**Request:**
```json
{
  "address": "V...",
  "amount_satoshis": 10000000000
}
```

**Response:**
```json
{
  "address": "V...",
  "amount_satoshis": 10000000000,
  "txid": "<64-hex>",
  "block_height": 1
}
```

### GET /api/v1/testnet/faucet

Public status for the VTRP testnet faucet. Returns the fixed drip, cooldowns,
and remaining global claims without minting. Available only when the node runs
`--public-testnet --testnet-faucet`; otherwise 403.

### POST /api/v1/testnet/faucet

Claim the fixed public-testnet drip. The request is `{"address":"V..."}`; the
amount is fixed at 100 VTR. Only mainnet `V...` P2PKH addresses are accepted.
Address cooldown is 6 hours, the per-IP limit is 3 claims/24 hours behind a
trusted proxy (`--testnet-faucet-trust-proxy`), and the global cap is 200
claims/24 hours. The route is public; it does not require the RPC API key.

**Response:**
```json
{
  "address": "V...",
  "amount_satoshis": 10000000000,
  "txid": "<64-hex>",
  "block_height": 2,
  "cooldown_secs": 21600
}
```

---

## Debug

### POST /api/v1/debug/mocktime

Set the regtest mock clock with `{"timestamp": <integer>}`. The value must be
between 0 and `u32::MAX`; `null` resets the clock. Invalid values return 400
without changing it. Requires the configured API key.

### GET /api/v1/debug/order/:id/preimage

Return an order's secret preimage for regtest testing. Requires the configured
API key. Both debug endpoints return 403 outside regtest after authentication.

---

## WebSocket

### GET /ws

Upgrade to WebSocket for real-time events (new blocks, mempool txs, peer events).

When an API key is configured, `POST /api/v1/ws-token` with the `X-API-Key`
header to obtain a single-use token valid for 60 seconds, then connect to
`/ws?token=<token>`. The API key itself is not accepted in the URL or a
WebSocket header.

---

## Metrics

### GET /metrics

Prometheus-compatible metrics endpoint.

| Metric | Type | Description |
|---|---|---|
| `vtorrent_block_height` | Gauge | Current best chain height |
| `vtorrent_peer_count` | Gauge | Connected P2P peers |
| `vtorrent_mempool_size` | Gauge | Unconfirmed transactions |
| `vtorrent_mempool_bytes` | Gauge | Mempool size in bytes |
| `vtorrent_staking_enabled` | Gauge | 1 when staking is active |
| `vtorrent_blocks_staked_total` | Gauge | Blocks staked by this process |
| `vtorrent_uptime_seconds` | Gauge | Seconds since node start |
| `vtorrent_syncing` | Gauge | 1 while the node is syncing |
| `vtorrent_best_peer_height` | Gauge | Highest peer-reported height |
| `vtorrent_btc_best_height` | Gauge | BTC SPV header tip |
| `vtorrent_btc_synced` | Gauge | 1 when BTC SPV is synced |
| `vtorrent_btc_last_scanned_height` | Gauge | Next BIP-158 height to scan |
| `vtorrent_btc_scan_lag_blocks` | Gauge | BTC tip minus last scanned height |
| `vtorrent_btc_peer_groups` | Gauge | Compact-filter peers in distinct network groups |
| `vtorrent_btc_scan_in_progress` | Gauge | 1 while a BIP-158 scan runs |
| `vtorrent_btc_scan_duration_milliseconds` | Gauge | Last scan attempt duration |
| `vtorrent_btc_last_scan_timestamp_seconds` | Gauge | Unix time of the last successful scan |
| `vtorrent_btc_auth_failures_total` | Gauge | Scans rejected for weak peer agreement |
| `vtorrent_btc_scan_errors_total` | Gauge | Failed scan attempts this process |
| `vtorrent_process_rss_bytes` | Gauge | Daemon resident memory |
| `vtorrent_torrent_sessions` | Gauge | Active torrent sessions |
| `vtorrent_dex_orders` | Gauge | Open DEX orders |
| `vtorrent_ws_subscribers` | Gauge | Active WebSocket subscribers |
