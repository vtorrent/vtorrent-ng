# Fee market and mempool policy

The node estimates fees from the local mempool and observed confirmation delays.
It supports child-pays-for-parent
for a single pair of standard payments. These are local policies. They do not
change block validity or guarantee confirmation.

## Fee estimates

[`GET /api/v1/fee/estimate`](rpc-api.md#get-apiv1feeestimate) reports satoshis
per serialized byte. The targets are advisory. Automatic wallet fees still use
the separate recommended rate. It uses the relay floor below half the mempool
transaction count limit and the 75th percentile otherwise.

For targets of 1, 2, 3, and 6 blocks, the baseline rates are the 90th, 75th,
50th, and 25th percentiles of individual mempool entry rates. Each baseline
is at least the relay floor. An empty pool starts at that floor. Recent
history can raise a target even when the mempool is empty.

### How the node measures confirmation delays

The node tracks up to 256 distinct standard payments per admission height.
It starts with verified live admissions. A transaction first seen in a block
has no measured wait. Confirmation in the next block takes one block.
After six blocks, the node scores each observation against all four deadlines.
For example, confirmation in block three meets the three- and six-block targets.
An unconfirmed payment, eviction, conflict, or replacement counts as a miss.
The replacement can earn its own sample. The node excludes pending CPFP pairs,
including parents whose child first appears in the same block as the parent.
A later CPFP pair cannot erase a prior eviction miss.

For each target, the node chooses the lowest exact rate where at least 90% of
payments met the deadline. A rate needs at least 20 completed observations
across at least three completion heights in the latest 144 blocks. Empty
blocks age the window too. The node takes the higher of this rate and the
baseline. It then raises faster targets as needed so they never cost less
than slower ones. With sparse traffic, all four targets may use the baseline.
These frequencies reflect local traffic and can be biased by bursts or
deliberate activity. They do not predict an individual payment's outcome.

### Restart and reorganization behavior

The daemon saves `fee-history.json` beside `mempool.json` every 60 seconds
and on graceful shutdown. Keep the file private. It contains transaction IDs
for incomplete observations and aggregate counts for completed ones. The
daemon checks the version, checksum, network profile, and exact chain tip.
It rechecks waiting observations against the restored mempool. Missing,
corrupt, oversized (over 4 MiB), or mismatched history causes a cold start.
The checksum detects accidental corruption. The data directory must be trusted.

A reorganization or a gap in the observed chain clears history. While the node
processes blocks below the advertised network height, it discards incomplete
observations. An overstated peer height can delay new estimates. A failed save
can lose observations. Neither condition changes transaction admission.

## Child-pays-for-parent

The parent must already be in the local mempool and spend confirmed outputs.
Both transactions must be standard transfers. The child spends one P2PKH
output of the parent. It may also spend one confirmed coin with the same
P2PKH script. The node accepts either input order, checks each signature,
and subtracts the outputs from the sum of the inputs to calculate the fee.
It rejects a supplemental coin locked by a vote or expired at the next block.
It accepts at most one pending child per
parent and rejects grandchildren. Each transaction must independently pay at
least 1,000 sats and meet the dynamic fee floor at admission.

For block candidates, the node divides the combined fees by the combined
serialized size. A higher combined rate raises the parent's priority. A lower
rate leaves the parent's priority unchanged. The parent always comes first.
For example, with equal sizes, fees of 1,000 and 9,000 sats give the pair
priority over a standalone payment paying 3,000 sats. Block limits still apply.

If the parent confirms alone, the child can remain pending. If the parent
expires, loses an input to a conflicting block, or gets replaced, the child
leaves the pool too. The node considers parents before children on restart
and after a reorg. During a reorg, valid pairs retain their arrival times
and stay together when disconnected payments compete for space. A higher
admission floor alone does not remove an existing child. If a child arrives
before its parent, resubmit the child after the parent arrives.

## Capacity and replacement

The default byte limit is 32 MiB. The pool also enforces a transaction count
limit. When either limit binds, the node ranks each pending pair together
by combined rate and each independent transaction by its own rate. It only
evicts lower-rate candidates. A new child cannot evict its own parent.
If the transaction still cannot fit, the node rejects it without changing
the pool. The expiry threshold is 48 hours.

A replacement must signal RBF. Its integer fee rate must exceed each direct
conflict's rate by at least one sat per byte, and its absolute fee must cover
each direct conflict's fee. The node drops the replaced entry and its
dependents only after the replacement passes admission.

While the parent is pending, a mixed child cannot replace an unrelated
payment spending its extra coin. It can replace a child spending the same
pending outpoint under the rules above. If a block spends the extra coin
elsewhere, the child leaves the pool and a valid parent stays.

## Wallet acceleration

Use `vtorrent-cli accelerate <txid> <vout> --fee-sats N` to preview an
exact-fee child spending a pending wallet output back to the same V address.
Review the fee and return amount, then repeat with `--confirm <quote_id>`
within five minutes. The [RPC reference](rpc-api.md#post-apiv1walletcpfpquote)
lists the fee limits, authentication requirements, and relay outcomes.

If the pending output cannot cover the fee and leave 546 sats, add
`--allow-confirmed-input` to both commands. The wallet chooses the smallest
sufficient unspent confirmed coin at that address, breaking ties by transaction
ID bytes and then output index. It still uses one input whenever possible.
For example, a 1,000-sat pending output plus an 8,546-sat coin pays a 9,000-sat
fee and returns 546 sats. Check the extra outpoint and the total before signing.
The extra coin stays reserved while the child is pending.

### Desktop Activity

Unlock the wallet, then open a **Pending** or **Broadcast** payment in
Activity. The wallet checks the local mempool as soon as you open the
payment, then every 15 seconds while the details stay open. It skips a
refresh if a previous check or a submission is still in progress. If the
check fails, Activity hides the form and retries on the next interval.

If **Accelerate** appears, select it. Choose the output if more than one
qualifies. Both incoming payments and change can qualify. Enter the exact
child fee in whole sats.

The option **Allow one confirmed coin from this address if needed** starts
unchecked. It shows a separate fee range. A small output may qualify only
with this option. Fees between the ranges are unavailable. Choose
**Preview payment**. Check both input amounts when present, the return
address and amount, the combined rate, and the expiry.

The desktop uses the longest supported signed size to calculate the minimum
fee and the shortest to enforce the rate ceiling. This can exclude a fee
that would fit a particular signature. If the range is empty for every
output, the wallet hides the action.

An unchanged result preserves your edits. If the eligible outputs or fee
ranges change, Activity closes the preview and clears permission to add a
confirmed coin. Review the new ranges before you preview again.

Neither a check nor a preview reserves a coin or submits a payment. Even
when the fee range stays the same, the smallest sufficient coin can change.
If confirmation would use a different coin, the wallet rejects the quote
before signing. Preview the payment again and check the new input.

Confirm the fee with your wallet passphrase and any enabled authenticator
code. Editing the output, fee, or funding option requires a fresh preview.
Quotes expire after five minutes. Locking or reopening the wallet, restoring
a backup, or restarting the node invalidates them. Desktop and HTTP quotes
are separate.

The receipt shows the child ID, amounts, combined rate and relay status.
Dismiss it before accelerating another payment. If relay
was unavailable, the child is already in the local mempool. Do not submit
again. If the result is unclear, check Activity before retrying. The wallet
requires a fresh output lookup and preview. The pending self-payment shows
the fee as the net debit. Its returned funds are not additional income.

## Limits and follow-up work

The node accepts individual transactions in dependency order. It does not
negotiate package relay. Older peers may decline mixed children while the
parent is pending. Automatic wallet fees remain independent of history.

See the [mixed-input policy](superpowers/specs/2026-12-28-mixed-input-cpfp-design.md)
and the [RPC reference](rpc-api.md#mempool).

### Local CPFP tests

In a fresh checkout, copy `release/Cargo.lock` to `Cargo.lock` at the workspace
root. The offline commands require the locked dependencies in Cargo's cache.
Run the signed policy tests with
`cargo test --offline --locked -p vtorrent-node --lib cpfp`.
Run `cargo test --offline --locked -p vtorrent-rpc --lib cpfp_poll` to check
the search limits, fee boundary, competing spends, and vote locks. The
[desktop eligibility benchmark](cpfp-eligibility-benchmark.md) gives the
benchmark commands, timings, and reference responses for both chain sizes.

Run `cargo test --offline --locked -p vtorrent-cli --test cpfp` for the
portable preview test. On Linux this command also runs the confirmation
test, which requires Python 3.8 or later and a working pseudo-terminal.

### Proposed wallet fee selection

Default to the two-block estimate and let the user select a target. Show both
the absolute fee and fee rate and warn about unusually high fees. For a stuck
payment, prefer RBF when the wallet can replace the original. Otherwise offer
a child only when the wallet controls an eligible pending output. Require the
user to approve the cost before signing.
