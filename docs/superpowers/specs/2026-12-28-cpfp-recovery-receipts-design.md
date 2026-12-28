# Mixed-input CPFP recovery and CLI receipts

## Approaches

The selected sequence closes the recovery and receipt coverage gaps first.
Combining this work with changes to the desktop's 15-second eligibility poll
would make it harder to isolate performance effects. Measure and optimize
polling in a separate increment after this one.

## Recovery

Use signed local fixtures with the confirmed input first and last. Save a
real pool with `save_to`, load it into a fresh pool with `load_saved` and
`readmit`, and check dependency order, exact fees and both reservations.
Also load a child-first file to exercise ordering independently of save order.

Mine the parent alone. Verify that the child survives with its confirmed
funding reserved. Restore the pre-parent chain, pass the disconnected parent
to `handle_reorg`, and verify the pair returns in dependency order without
duplicate fees. Mine both and check the return amount and spent inputs.

## CLI receipts

Exercise the compiled CLI's confirmation path against a loopback fixture.
Use a private test terminal with synthetic responses to credential prompts,
a timeout and cleanup. Keep credentials out of arguments, logs and evidence.
Check the quote ID, consent, exact fee and confirmation request. Verify the
printed pending amount, extra outpoint and amount, total, fee, return address
and amount, child ID, actual combined rate and both relay outcomes. No retry
on relay failure. The terminal fixture may be platform-specific. Keep the
existing preview test portable.

## Boundaries

Prefer tests only. If a test exposes a defect, reproduce it and limit the
fix to the affected path. Preserve authentication, wallet formats, fee
selection, admission policy and consensus. No live wallets or broadcasts.
Use the established independent review, locked validation, evidence seals
and dual-remote code and documentation branches. No merge or deployment.
