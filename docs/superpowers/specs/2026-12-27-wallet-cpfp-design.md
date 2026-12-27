# Exact-fee wallet acceleration

An operator can accelerate a pending standard payment by spending one
wallet-owned P2PKH output back to the same V address. The operator selects
the parent transaction ID, output index, and exact child fee in sats. No
other inputs or destination addresses are allowed.

## Approaches

The selected exact fee fixes the amount at preview time. The combined rate
is an estimate until signing determines the serialized size. A target rate
with a fee cap would require additional rounding and fee selection rules.
Defer automatic rate selection, RBF construction, and desktop controls.

## Proposed behavior

- `vtorrent-cli accelerate <txid> <vout> --fee-sats N` requests an unsigned
  preview from `POST /api/v1/wallet/cpfp/quote`. Return a short-lived quote
  ID, exact input, return address, value returned, parent fee and size,
  child fee, and conservative package rate. Report the parent's RBF signal.
  Warn that even an unsignalled parent can be replaced under node policy.
- Require an unlocked wallet and the existing protected RPC routes. Accept
  primary and additional hot keys. Reject watch-only, foreign, nonstandard,
  already spent, unsupported, or missing outputs. The standard parent must
  spend confirmed inputs and have no pending child on any output. Check
  these conditions at both preview and confirmation. Require both relay floors,
  an improved package rate, and at least 546 sats returned. Reject rates
  above 10,000 sats per child byte as a guard against unit mistakes.
- `vtorrent-cli accelerate <txid> <vout> --fee-sats N --confirm <quote-id>`
  uses hidden passphrase and optional OTP prompts. `POST /api/v1/wallet/cpfp`
  requires explicit confirmation of the quoted input and exact fee. Check
  the wallet passphrase and any enabled TOTP. Use bounded single-use quotes
  in memory, valid for five minutes, following consolidation policy. Require
  `confirm: true` and matching txid, vout, and fee. Authenticate the address
  derived from the parent script with `verify_wallet_auth_key_for_address`.
  Atomically consume the quote after authentication and before signing. A
  failed signing or admission attempt requires a fresh quote.
- Construct one non-RBF input and one output copying the original script.
  Bound the preview size conservatively for both compressed and uncompressed
  keys. Use `sign_custom_transaction` and exact integer comparisons to check
  the actual signed rate, relay floors, fee ceiling, and strict improvement.
- Recheck ownership and eligibility before submission. Hold the chain lock
  then the mempool lock through the final parent and conflict checks and
  admission. Reject a confirmed or replaced parent even if the child would
  still qualify as an ordinary payment.
  Sign only in Rust. Reject stale or changed quotes and never increase the
  fee. Report the actual fee, signed size, combined rate, child transaction
  ID, and whether the node queued network relay. Queue acceptance does not
  guarantee propagation. Never return key material.
- Test preview without signing or pool mutation, credential and quote errors,
  exact fees and destination, competing spends, expiry, replay, and admission
  through the node. Use isolated regtest fixtures only.
