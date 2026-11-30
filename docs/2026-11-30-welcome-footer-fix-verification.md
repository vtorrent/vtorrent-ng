# Welcome screen: the footer overlap is fixed in source, not in your installed build

Date: 2026-11-30

## The screenshot

The overlap in the screenshot is real, but it comes from an **older build**. It shows:

- Cards in the order Open, Import, Restore, Create — the pre-RC14 order.
- The footer "Built-in 2FA · Earn by Seeding · P2P Trading" sitting on top of the last card.

The fix landed in `4372f46` (RC18) and changed all three things: card order, footer placement, and
the version label.

## Verified on the fixed source

Rendered the built UI in Chromium at three viewport sizes and measured the geometry:

| Viewport | Footer top | Last card bottom | Overlap |
|---|---:|---:|---|
| 900×600 | 512 px | 488 px | **no** |
| 1000×700 | below the card list | — | no |
| 1500×900 | below the card list | — | no |

At 900×600 the footer begins 24 px below the last card. At the earlier build's window height the
overlap occurred because the footer was `absolute bottom-5`; it now sits in normal flow.

Card order and the footer both render as intended:

- Create New Wallet, Open Wallet, Import Legacy Wallet, Restore from Backup.
- "Restore your encrypted wallet file" replaces the ambiguous old subtitle.
- Footer centred under the cards with `v2.0.0` beneath it.

Screenshots: `/tmp/opencode/welcome-900x600.png`, `welcome-1000x700.png`,
`welcome-1500x900.png`, `welcome-bottom-900x600.png`.

## What blocked verifying it on the Mac

The RC18 Intel DMG (`9b955e4a…`) was downloaded from the RC18 draft, verified, installed over the
RC9 build, and confirmed on disk:

- Binary SHA-256 `16ca3f3d97181ec1637b912b171ab3019132604abd5a3d59ff46a3cd491c7717`.
- `CFBundleShortVersionString` = `2.0.0`.
- Window reports `1100x900 at 0,30`, `onscreen=yes`, `alpha=1.00`.

Every capture still showed the desktop wallpaper, because the window lives on a Space that the
captured display is not showing. `SLSGetActiveSpace` returns 5 and `SLSMoveWindow` reports success,
but the display keeps showing a different Space. This is the same Space/display mismatch documented
in `macos-ui-automation-findings.md`, not an app defect.

## How to confirm on the Mac in one step

With the app open, take a manual screenshot (Command-Shift-4, then Space, then click the window) and
compare it with `/tmp/opencode/welcome-900x600.png`. If the card order matches and the footer is
below the last card, the installed build contains the fix.

Alternatively, delete `~/vtr-test/vTorrent.app` and reinstall from the RC18 draft; the installed copy
is already correct, so a stale app is the only remaining explanation if the overlap persists.
