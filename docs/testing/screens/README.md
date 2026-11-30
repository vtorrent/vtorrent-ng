# Desktop screen walkthrough

Eleven screens captured in one automated run, 2026-12-01, at the configured
minimum window size (1280x720 viewport, the app ships 1200x900 with a 900x900
minimum).

These are **browser-mock captures**, not native-app captures. The UI's dev bridge
(`vtorrent-ui/src/hooks/useWallet.tsx`) supplies a mock backend when
`window.__TAURI_INTERNALS__` is absent, so the navigation, layout, empty states
and error states are all real, while balances, addresses and transactions are
mocked. Anything that depends on the Rust backend — real staking status, order
book, proposals — renders its "node offline" state, which is itself the state
worth reviewing on a cold wallet.

For native captures on macOS, see `docs/macos-screenshots-solved.md`.

## Reproduce

```bash
cd vtorrent-ui
pnpm exec playwright test e2e/journey.spec.ts
# PNGs land in vtorrent-ui/e2e/screenshots/ (gitignored)
```

The spec creates a wallet through the welcome screen, then walks the sidebar and
asserts on each screen: no redirect back to the welcome page, a visible `main`
region, more than 20 characters of rendered text, and zero page errors. It
deliberately navigates by clicking rather than `page.goto`, because the wallet
state is memory-only and a reload would be bounced by the route guard.

## What the walkthrough found

Three defects, all fixed in `ee33606`:

1. **Sidebar clipped at the minimum window height.** The nav overflowed its
   column by ~130px with no way to scroll the last items into view, so P2P Trade,
   Governance, Security and Settings were unreachable. Cause: a flex child with
   `overflow-y-auto` but no `min-h-0` never shrinks, so the scroll container was
   taller than the space available.
2. **Dashboard claimed staking was active on a cold, offline wallet**, from a
   hardcoded string.
3. **Governance, Earnings and Notifications had no left gutter**, rendering
   flush against the sidebar.

## Screens

| Screen | File |
|---|---|
| Dashboard | `00-dashboard.png` |
| Activity | `02-activity.png` |
| Bitcoin | `03-bitcoin.png` |
| Claim VTR | `04-claim-vtr.png` |
| Staking | `05-staking.png` |
| Torrents | `06-torrents.png` |
| Earnings | `07-earnings.png` |
| P2P Trade | `08-p2p-trade.png` |
| Governance | `09-governance.png` |
| Security | `10-security.png` |
| Settings | `11-settings.png` |

The last number is the sidebar position, so `01` (Dashboard) is captured before
the loop starts and is saved as `00-dashboard.png`; there is no `01` file.
