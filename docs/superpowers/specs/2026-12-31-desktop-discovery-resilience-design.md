# Desktop discovery resilience acceptance design

## Intent

Extend the packaged Linux desktop discovery acceptance with failure and recovery journeys through the real UI. Keep all synthetic behavior behind the private `e2e-discovery-fixture` feature and loopback-only namespace.

## Goals

- Per-seed withdrawal stops further metadata disclosure, cancels a pending round and leaves no addable evidence.
- Missing, replaced and expired evidence leaves Discover in the waiting state; clicking Add opens tracker review without sending a lookup or creating a session.
- A same-session local HTTP tracker override completes after discovery evidence is absent.
- A one-slot queue keeps a second verified add waiting without bytes or a lookup; locking the wallet and restarting restores both sessions as paused without automatic retry.
- Hard-killing the app mid-transfer restores the paused Discover session with its chain tip and partial file preserved and no automatic overlay retry.
- Discovery traffic choices accept 1, 8 and 32 KiB/s, are reported as effective rates and are capped by lower finite torrent limits.

## Approaches

1. **Scenario-selected in-process fixture with new packaged UI specs (selected).** Reuse the existing verified fixture and add explicit scenario modes and status fields. This covers user-visible recovery in the packaged app without changing production discovery behavior.
2. **New distributed fixture protocol.** Too large for this increment and not required to test these UI failure paths.
3. **Extend only Rust/RPC tests.** Faster, but would not prove the installed WebView and Tauri command recovery paths.

## Constraints

- Ordinary builds and all-feature builds without a valid private fixture remain inactive.
- Preserve public endpoint validation; the local tracker uses literal `9.9.9.9`, which is a public address under the existing plain HTTP tracker policy.
- No test command injects lookup authorization. Clearing evidence and cancelling consent only remove authority.
- No public networking, bootstrap, DHT, deployment, merge, tag or soak.
