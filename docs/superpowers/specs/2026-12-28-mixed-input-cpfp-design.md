# Mixed-input VTR payment acceleration

Today a pending wallet output must cover the entire child fee and leave at
least 546 sats. A small change output can make acceleration impossible even
when the same address has other confirmed funds. The user selected one
additional confirmed input from that address, with a preview of the extra
spend, exact fee, and returned amount before confirmation.

## Approaches

The selected approach keeps one pending parent and one child. Both child
inputs use the same P2PKH script. The existing wallet key can sign both,
and the wallet avoids linking distinct addresses. Allowing multiple inputs
from different addresses could fund more cases but would expose more wallet
relationships, require additional keys, and increase transaction size.

## Scope and safeguards

Extend node policy, the shared Rust acceleration path, RPC, CLI, and desktop
Activity. Preserve the one-input path whenever the pending output can fund
the requested fee and leave 546 sats. Keep historical estimates advisory.
No consensus, wallet format, or wire changes. No package relay negotiation,
multiple pending ancestors, siblings, grandchildren, cross-address funding,
automatic retries, or automatic broadcasts. Older peers may decline a mixed
child while the parent is pending. Local admission cannot guarantee relay
or confirmation.

The following interface and selection rules are proposed implementation choices.

## Wallet and consent

- Add an optional `allow_confirmed_input` boolean, default false, to preview
  and confirmation. The CLI uses `--allow-confirmed-input` on both calls.
  Existing requests cannot silently spend another coin. The desktop offers
  an unchecked option when the wallet can fund a higher fee this way, including
  outputs that have no valid one-input fee range. Keep the current one-input
  flow available without that option. Changing the option invalidates a preview.
- Only use the second coin when the requested fee would otherwise leave less
  than 546 sats. A fee failing the rate rules alone cannot trigger extra
  funding. Never change the requested fee. Show separate valid ranges for
  each input count. Do not offer fees inside a gap between those ranges.
- Select the smallest sufficient confirmed spendable coin with exactly the
  pending output's script. Break ties by transaction ID bytes then output
  index. Exclude mempool spends, the parent's inputs, vote-locked outputs,
  and any coin ineligible under ordinary wallet spend rules. Use the existing
  spendable V-address ownership checks, including supported extra keys.
  Do not accept caller-selected supplemental outpoints or destination scripts.
- The wallet builds the pending input first, then the optional confirmed
  input, with one return output to the original address. Keep `input_sats`
  as the pending amount. Include the selected extra outpoint and value,
  total input value, exact fee, return amount, and package rate in the quote
  and receipt. Show them in CLI and desktop before authentication. Warn that
  replacing the parent can invalidate the child and that the extra coin can
  remain tied up while the child is pending. The wallet exposes no key material.
- Bind the choice, outpoints, values, owner, and fee to the existing five-minute
  single-use quote. On confirmation recheck wallet session, passphrase, enabled
  TOTP, parent, both spends, locks, eligibility, and current fee policy. If the
  selection changes, require a new preview. Never substitute another coin.
  Keep separate desktop and RPC quotes and retain the existing outcome display
  after dismissal. A relay queue failure after admission must report the child
  ID and local admission. Never submit a second child automatically.

## Node policy and accounting

When a standard transfer needs a pending prevout, allow one P2PKH output of
one chain-funded standard parent, plus at most one confirmed input with an
identical script. Resolve the pending input by outpoint regardless of order.
Reject duplicates, missing or conflicting funding, another pending input,
a parent spending the supplemental coin, or an ineligible locked coin.
For mixed children, reject an extra coin already spent in the mempool unless
the spender is the child itself during revalidation or a competing child
spending the exact same pending outpoint. A competing child must still pass
the existing replacement rules. Even a higher-fee replacement cannot displace
an unrelated spender of the extra coin. Reject the entire attempt before
eviction if it conflicts with both a sibling and an unrelated spender. This
restriction applies to mixed children while the parent is pending. Ordinary
fully confirmed transactions continue through the existing validation path.

Use checked sums for both input values and all outputs. Verify both signatures
against their own prevouts. Charge the child fee once. Preserve the existing
node relay floor, package ordering, byte accounting, and atomic family eviction.
The wallet enforces the 1,000 sat minimum, current relay floor, 10,000 sat/byte
ceiling, and strict package rate improvement. Bound signed size for both inputs
when advertising ranges. Check actual size after signing. Reject invalid terms
before admission and relay.

On parent confirmation alone, the child can remain as a normal confirmed-input
spend. On a conflict with the extra coin, drop the child and preserve a valid
parent. On parent loss, release the child's extra reservation. Check both
input orders on restart and reorg. Keep the estimator's CPFP exclusions and
preserve prior eviction misses. Use existing chain then mempool lock order.

## Acceptance and delivery

Use signed local fixtures. Cover both input orders, wrong signatures and scripts,
two pending inputs, duplicate inputs, governance locks, fee overflow, relay
floor changes, parent replacement, conflicting spends, package ordering,
eviction, restart, and reorg. Test replacement of a competing child using
the same extra coin and atomic rejection of an unrelated supplemental
conflict, both alone and alongside a child conflict. Verify block inclusion
and exact wallet debit.
Test existing requests, smallest sufficient selection and ties, a 546-sat
return, insufficient funds, quote drift, authentication, replay, locked wallet,
and relay failure. Exercise CLI parsing, native desktop commands, and Activity
with synthetic IPC, including stale responses and narrow screens.

The builder chooses internal module boundaries, test fixtures, and field names
for additive response details. Follow native TDD, independent review, locked
offline validation, sealed evidence, and dual-remote publication followed by
separate reviewed documentation. No live funds, field retries, deployment,
seed changes, merge, or release tag.
