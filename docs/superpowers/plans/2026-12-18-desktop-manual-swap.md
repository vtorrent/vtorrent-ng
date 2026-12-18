# Desktop manual swap implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Settle a test VTR sale between two independent desktop profiles.

**Architecture:** Use the RPC order builder through Tauri and project public match fields from restored orders. Keep credentials out of both copyable handoffs. Drive the embedded UI through WebKitWebDriver.

**Tech Stack:** Rust, Tauri 2, React, TypeScript, Vitest.

**Spec:** `docs/superpowers/specs/2026-12-18-desktop-manual-swap-design.md`

## Global constraints

No new dependencies, consensus, script, SPV, wallet format or wire changes. Use only test coins. Preserve journals through settlement. No push, seed or tag changes.

## Review focus

- Orders with invalid decimals must never submit rounded values.
- Funding must use the taker's pair of addresses and maker authorization.
- The public match must survive restart without exposing credentials or preimages.
- A delayed response for a prior order cannot enable a spend on another order.
- A confirming claim cannot show settled.

### Task 1: Desktop order bridge

- [ ] Test the public projection in `vtorrent-tauri/src/commands/dex.rs`: `assert!(json.get("preimage").is_none())` and check funding ID, recipient, PQ addresses and lowercase status. Run `cargo test -p vtorrent-tauri dex` and observe the gap.
- [ ] Delegate `place_dex_order` to `place_dex_order_with_state` after wallet authorization and synchronization. Return `PlaceOrderResponse`. Include `Option<MatchOrderResponse>` for owned funded orders in `get_dex_orders`, using the existing RPC projection. In `vtorrent-ui/src/hooks/useNode.tsx` align argument names, response casing, status and order ID for cancellation.
- [ ] Rerun Rust and hook tests. Commit the bridge.

### Task 2: Maker and taker controls

- [ ] In `vtorrent-ui/src/pages/TradePage.test.tsx` test 1 VTR for 50,000 sats and reject sub-satoshi totals. In `vtorrent-ui/src/components/SwapWorkspace.test.tsx` test address roles, stale status, copied match, six-confirmation gating and `expect(backend.claimVtr).toHaveBeenCalledWith(expect.objectContaining({ preimage: '' }))` after the BTC claim. Observe failures with `pnpm exec vitest run TradePage SwapWorkspace`.
- [ ] Wire `TradePage.tsx` to authenticated placement with exact decimal arithmetic and remove the duplicate advanced match. In `SwapWorkspace.tsx` collect both recipient addresses on maker side and display public fields for the selected order. Keep status scoped to the selected ID. Show the observed-secret claim only after BTC settlement.
- [ ] Verify the same tests, `pnpm lint`, and `pnpm build`. Commit the controls.

### Task 3: Field evidence

- [ ] Use two private profiles with the packaged release app, independent wallet creation, live testnet faucet clicks, two public JSON transfers and restart. Confirm the spend IDs on both chains with at least six confirmations. Record observed limitations in `docs/public-testnet.md`.
- [ ] Commit evidence and run `RUN_DESKTOP_E2E=1 scripts/release-check.sh` on clean HEAD. Require `result=ok`.
