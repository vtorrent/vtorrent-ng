# Desktop manual swap handoff

Two independent wallets must be able to exchange test VTR for regtest BTC using only desktop controls. The current order button has no handler. The desktop order builder omits the maker PQ address, the workspace assigns funding to the wrong party, and neither match control exposes the response.

## Approaches

The user chose to repair the manual handoff. A validation-only run would document the gaps but leave users unable to complete a trade. Reuse the existing backend and authentication checks. Keep consensus, HTLC scripts, wallet formats, SPV verification and P2P unchanged.

## Flow

1. The taker shares their public VTR and PQ addresses. The maker enters exact VTR and BTC terms and places a Sell VTR order using their wallet's BTC receive address and PQ refund key. Explain that buyers participate as takers. Do not create an inverted sell order from Buy.
2. Only the maker funds VTR. Show the recipient pair and amounts for review before authorization. Provide the public match JSON for the selected order, recoverable after restart. Remove the advanced path that substitutes the maker's PQ key for the taker's.
3. The taker imports the match, verifies the terms and funds BTC after six VTR confirmations. The maker imports verified BTC details and claims BTC first. The taker reconciles BTC and claims VTR using the observed secret. Never include secrets or credentials in copied data. Keep role, order and status aligned when switching orders.
4. Report settlement only after both legs confirm. Preserve existing refund and recovery controls.

## Verification

Cover amount precision, malformed or mismatched details, authorization, role-specific controls, handoff serialization and confirmation states. Drive isolated Linux desktop profiles through the live testnet faucets, swap and restart. Verify receipts independently and retain recovery data until settlement. Run the full release gate on a clean commit. No push, release tag or seed changes.
