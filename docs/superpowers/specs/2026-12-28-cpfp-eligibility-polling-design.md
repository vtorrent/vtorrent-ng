# Desktop CPFP eligibility polling

The [recovery and receipt design](2026-12-28-cpfp-recovery-receipts-design.md)
separates polling performance from recovery coverage. Keep Activity's immediate
lookup and 15-second refresh. Shorten the time `cpfp_outputs` holds the node,
chain, mempool, and wallet selection locks. Return the same outputs in the
same order, with the same single-input and mixed-input fee ranges.

## Measurement

At `82db7b78`, even a pending payment with no wallet output makes
`eligible_outputs` check every UTXO against the wallet's scripts. A release
probe on a signed regtest fixture counted 59,376 genesis entries among
59,385 UTXOs. Timing that loop separately accounted for nearly all the cost
of a split payment lookup. The second fixture adds 10,240 unrelated payment
outputs and a block reward.

Measure the helper and the Tauri command through JSON serialization on both
fixtures. Include large, small, foreign, unused-address, split, and absent
payments. Check returned data on every call and compare it across builds.
Alternate at least five runs per build. Report medians and ranges. These
measurements exclude webview transport, rendering, and waits for other users
of the locks.

## Approaches

Use the existing ordered UTXO map. Genesis contains a message and legacy
claim markers. Neither can match a payment script. All outputs of one
transaction share a height and occupy adjacent keys. On a genesis entry,
seek past that transaction's last possible output index. Preserve every
later payment, including payments ordered before the genesis transactions.

Defer the search until an owned output can have a mixed fee range under the
existing fee limits. Share at most one search within a call. Check live
reservations, vote locks, and next-block expiry each time. No lookup result
survives the call. A shared cache would need invalidation across wallet,
chain, and mempool changes. A new chain index would also affect block and
rollback processing. The local lookup keeps those paths unchanged.

## Constraints

Keep the public interface, lock order, wallet format, authentication, quotes,
coin selection, signing, automatic fees, admission, and consensus unchanged.
Use in-memory synthetic wallets and local regtest blocks only. Keep timing
thresholds out of CI. Verify work counts and fee boundaries with deterministic
tests. Use the existing review, validation, evidence, and publication process.
