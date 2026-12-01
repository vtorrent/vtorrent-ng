# 2.0.0 release candidate: RC18

**SHA:** `4372f46ef6f81390370e4008d4245ea6649b0bcd` (tag `v2.0.0-rc18`)
**Daemon (1.90):** `39900f5ef12c8acdb9cc979a2b2d627813ee54d0010601b2a4b8c371e4af9479`, byte-identical to the RC15 and RC16 images
**Daemon (1.92, after the toolchain bump):** `26a0bcd7856fed3be9a62d652097c0b6761b528e6138633cf71d0eff7efacc78`
**Soak:** `review-rc15`, `2026-11-29T13:38:13Z` to `2026-12-06T13:38:13Z`
**Launch floor:** `2026-12-06T00:00:00Z` in `vtorrent-node/src/consensus.rs`

RC18 is the feature-complete candidate. Relative to RC14 it adds governance activation, gated
state-rent expiry, governance propose and vote over RPC and desktop, eclipse resistance, durable
SPV scan progress, `stop_node` with cooperative shutdown, the 2FA restore guard, cold-stake export
and import, authenticated and broadcast DEX orders, the torrent disk-failure pause, the slow-loris
hard deadline, PEX `addr` rate limiting, and the welcome-screen layout and accessibility fixes.

## Why the window carries forward

`vtorrent/node:rc18` was rebuilt from this SHA **on rust 1.90** and the daemon digest equals the
RC15/RC16 image byte for byte, so the running `review-rc15` window covers it under the
byte-identical-component rule. The desktop changed; its evidence is the RC18 tag CI run.

**Correction (2026-12-01).** The release image was then moved to rust 1.92 for the WebDriver
plugin. That compiler emits different bytes for identical source, so the 1.92 daemon
(`26a0bcd7…`) is **not** covered by the `review-rc15` window, which is running the 1.90 image.
The maintainer chose to bump and continue the soak rather than wait. As a result the window is
evidence for the source, not for the shipped image, and the release must either document that
explicitly or run its own window on the 1.92 image. See `docs/toolchain-192-binary-identity.md`.

## Evidence

- Workspace suite: **1,597 passed, 0 failed**; formatting and Clippy clean.
- UI: **56 tests**, lint and TypeScript clean.
- Real-bitcoind suite on this daemon: 7/7, including the multi-node HTLC swap and the separate-node
  taker claim.
- Fuzz: 50,000 iterations across four targets, no crash.
- Fault injection on a throwaway fleet: restart, network partition, and `SIGKILL` all converged.
- Desktop: Intel macOS installed-app journey launches and renders; click-through is blocked by the
  test host's login-window state, documented in `docs/macos-ui-automation-findings.md`.

## Outstanding before publication

1. Final `v2.0.0` tag must resolve to this SHA and pass its own draft inventory check.
2. macOS signing decision: the DMG is unsigned and Gatekeeper blocks it until quarantine is cleared.
3. Independent human review remains waived, not passed.
4. Windows installed-app journey not run.
