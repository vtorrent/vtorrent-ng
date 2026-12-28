# Fee market and mempool policy

The node estimates fees from the local mempool and supports child-pays-for-parent
for a single pair of standard payments. These are local policies. They do not
change block validity or guarantee confirmation.

## Fee estimates

`GET /api/v1/fee/estimate` reports satoshis per serialized byte. For targets of
1, 2, 3, and 6 blocks, the node uses the 90th, 75th, 50th, and 25th percentiles
of individual entry rates. It clamps each estimate to the current relay floor.
An empty pool returns that floor for all four targets. The separate recommended
rate uses the floor below half the transaction count limit and the 75th
percentile otherwise. Byte usage does not determine that threshold.

## Child-pays-for-parent

The parent must already be in the local mempool and spend confirmed outputs.
Both transactions must be standard transfers. The child must have one input
that spends a P2PKH output of the parent. The node verifies the signature and
computes the fee from that output. It accepts at most one pending child per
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

## Wallet acceleration

Use `vtorrent-cli accelerate <txid> <vout> --fee-sats N` to preview an
exact-fee child spending a pending wallet output back to the same V address.
Review the fee and return amount, then repeat with `--confirm <quote_id>`
within five minutes. The [RPC reference](rpc-api.md#post-apiv1walletcpfpquote)
lists the fee limits, authentication requirements, and relay outcomes.

### Desktop Activity

Unlock the wallet, then open a **Pending** or **Broadcast** payment in
Activity. The wallet checks the local mempool for an eligible output.
If **Accelerate** appears, choose
the output when there is more than one. Both incoming payments and change
can qualify. Enter the exact child fee in whole sats and choose **Preview payment**.
Check the return address, amount, combined rate and expiry.

The desktop uses the longest supported signed size to calculate the minimum
fee and the shortest to enforce the rate ceiling. This can exclude a fee
that would fit a particular signature. If the range is empty for every
output, the wallet hides the action.

Confirm the fee with your wallet passphrase and any enabled authenticator
code. Editing the output or fee requires a fresh preview. Quotes expire
after five minutes. Locking or reopening the wallet, restoring a backup or
restarting the node invalidates them. Desktop and HTTP quotes are separate.

The receipt shows the child ID, combined rate and relay status. If relay
was unavailable, the child is already in the local mempool. Do not submit
again. If the result is unclear, check Activity before retrying. The wallet
requires a fresh output lookup and preview. The pending self-payment shows
the fee as the net debit. Its returned funds are not additional income.

## Limits and follow-up work

The node accepts individual transactions in dependency order. It does not
negotiate package relay. Mixed-input acceleration and fee estimates based
on historical blocks remain separate work.

See the [approved policy](superpowers/specs/2026-12-27-cpfp-node-policy-design.md)
and the [RPC reference](rpc-api.md#mempool). Run the signed policy tests with
`cargo test --offline --locked -p vtorrent-node --lib cpfp`.

### Proposed wallet fee selection

Default to the two-block estimate and let the user select a target. Show both
the absolute fee and fee rate and warn about unusually high fees. For a stuck
payment, prefer RBF when the wallet can replace the original. Otherwise offer
a child only when the wallet controls an eligible pending output. Require the
user to approve the cost before signing.
