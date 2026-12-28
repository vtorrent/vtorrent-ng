# Desktop payment acceleration

## Intent and approaches

The user selected the Activity page. A wallet owner can accelerate a pending
VTR payment without entering a transaction ID or output index. A separate
tool could show older payments outside the recent activity list but would
duplicate transaction navigation. Manual entry would require the operator
to find and copy the outpoint.

## Proposed interaction

When a `pending` or `broadcast` transaction's details open, ask Rust for
eligible outputs. The journal can label a local send `broadcast` even when
it is pending. Require a live local mempool entry and an unlocked wallet.
Exclude outputs for which no fee can satisfy the conservative preview
checks and minimum return. Include change and incoming payments. Show
the index, address and value. Select a sole output automatically and require
an explicit choice among multiple outputs. Accept an exact whole number of
sats for the child fee. Reject unsafe integers and fractional inputs.

Preview shows the parent fee, estimated combined rate, exact fee, return
address and amount, expiry, and replacement warning. Require a separate
confirmation with passphrase and enabled TOTP. Clear credentials on submit
or dismissal. Editing any selection requires another preview. Ignore late
responses after a selection change. Disable duplicate submission and clear
the review on expiry, lock, or loss of eligibility. After admission show
the child ID, actual combined rate and relay queue outcome, then refresh
Activity. If the queue was unavailable, explain that local admission succeeded.
Keep the receipt visible even if the selected row disappears. On an ambiguous
IPC failure, require a completed fresh output lookup and a new preview before
retrying. Activity polling can skip overlapping requests and retain stale
results. Never submit automatically.

For pending Activity amounts and fees, resolve inputs against confirmed
UTXOs and then pending parent outputs. A same-address child should show
the fee as the net debit, with that fee in the fee field. Do not count the
return as new income or deduct the fee twice. Preserve confirmed history.

## Rust boundary

My proposal is to share eligibility, quote terms, signing checks and atomic
admission with the existing RPC implementation. Preserve the HTTP contract.
Use Tauri commands for output lookup, preview and confirmation. The native
wallet uses `verify_wallet_credentials` and `wif_for_address` for the
Rust-derived address, including non-default keys. Keep all private keys in
Rust. Use separate desktop quotes bound to a wallet generation and node
instance. Invalidate on lock, wallet replacement (including reopening the
same path), and node restart. Reject cross-use with HTTP quotes. Serialize
revocation and final admission so a revoked generation cannot spend. Check
the generation again after awaiting locks. The wallet path and access token
alone do not identify a session.

Keep five-minute, single-use quotes, a 64-quote limit, 546 sats minimum
return, both relay floors, strict rate improvement and the 10,000 sat/byte
ceiling. Consume after authentication and before signing. Recheck wallet
session and pending eligibility through admission under chain then mempool
locks. Never hold a synchronous wallet guard across an await. Copy the exact
P2PKH script into the sole return output. No RBF construction, automatic fee
selection, BTC operations, package relay or consensus changes.

## Verification

Use isolated signed regtest commands to test multiple outputs, key ownership,
lock and wallet changes, quote separation, TOTP, stale parents, siblings,
fee limits, same-path reopen, node restart and unavailable relay. Verify
pending debit and fee accounting before and after parent confirmation.
Retain RPC and CLI regression coverage.
Exercise Activity selection, edits, expiry, late responses, double clicks,
errors and success in frontend tests. Verify the running UI with fixtures.
Require independent review, validation, sealed evidence and publication of
code and documentation in sequence.
