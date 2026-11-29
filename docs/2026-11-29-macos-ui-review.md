# macOS UI review — welcome screen (RC9 Intel build)

Captured from the running app on macOS 15.7.4, 1500×900 logical window (2400×1802 px
Retina). This is the first screen a new user sees.

## What works

- Identity is clear: VTR mark, "vTorrent 2.0", and a one-sentence value proposition.
- Four wallet entry points are visually consistent, each with an icon, title, and one-line
  description.
- The Mainnet/Testnet switch is visible and the selected side is highlighted.
- Colour and weight hierarchy is calm and legible at a glance.

## Defects worth fixing

### 1. The footer overlaps the last card (high)

The feature strip ("Built-in 2FA · Earn by Seeding · P2P Trading") is `absolute bottom-5` while
the card list is in normal flow. At a 900 px window height the "Create New Wallet" card and the
footer collide, and the card's bottom edge is clipped. `WelcomePage.tsx:261-272`.

Fix: make the page a column flex layout with the card list in a scrollable middle section and the
footer in normal flow (`mt-auto`), instead of absolutely positioning the footer.

### 2. The version label reads `beta` but the build is 2.0.0 (high)

The bottom-left shows `v2.0.0-beta.3` in the RC9 build; RC12 onward fixed this in `Layout.tsx` and
`WelcomePage.tsx`, but any build before that shows a version that contradicts the installer. Confirm
the final candidate renders `v2.0.0` here.

### 3. "Recover an encrypted wallet" describes restore, not recovery data (medium)

After the wallet-only backup change, this subtitle is accurate for the wallet file but a user may
read "recovery state" as swap and cold-stake data, which is no longer included. Reword to
"Restore your encrypted wallet file" and add one line on the backup screen about preserving
recovery files.

### 4. The node status pill is inert (medium)

`Block 0 · 0 peers waiting for peers` is shown before a wallet is unlocked. Because the node only
starts after unlock, this reads like a fault rather than a pre-start state. Better copy:
"Node starts when you open a wallet" with a neutral dot, or hide the pill entirely until the node
runs.

### 5. The goal chips do nothing (medium)

"Recover old VTR / Send or receive VTR / Stake VTR / Trade for BTC / Seed torrents" look like
actions but only preselect a goal; clicking "Recover old VTR" does not scroll to or highlight
"Import Legacy Wallet". Either make the chip navigate to the matching card, or restyle them as
plain labels so they do not look clickable.

### 6. The card order does not match the chips (low)

Chips list recovery first, then send, stake, trade, seed; the cards order Open, Import, Restore,
Create. A user following the chips has to re-scan. Order the cards by expected first use
(Create, Open, Import, Restore) or group them under headings.

### 7. The empty horizontal gutter is large (low)

At 1500 px wide the content column stays narrow, leaving roughly a third of the window empty on
each side while the footer text hugs the window edges. Cap the content at a comfortable measure
(about 640 px) and centre the footer within the same column so the layout reads as one block.

### 8. Contrast on secondary text is borderline (low)

`text-gray-500` on the near-black background is around 4.2:1 at 12 px. Raise it to `text-gray-400`
for body captions and keep `gray-500` for tertiary metadata only.

### 9. No keyboard focus styling on the cards (low, accessibility)

The four cards are `<button>` elements without a visible `:focus-visible` treatment. Add a ring
token consistent with the rest of the app.

## Not reviewed here

Post-unlock screens (dashboard, torrents, trade, staking, governance) were not captured: the app
requires a wallet to be created or unlocked, and every session attempt relocked before that step
completed. Reviewing those needs either a pre-seeded wallet in the test data directory or the
session kept alive long enough to complete the create-wallet flow.
