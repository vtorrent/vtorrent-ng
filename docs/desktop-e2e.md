# Desktop WebDriver E2E

The Linux desktop journey now runs through the DOM with
`tauri-driver` + `WebKitWebDriver` + WebdriverIO. This replaces the flaky
Xvfb/xdotool clicks for the main-content buttons.

## Prerequisites

```bash
sudo apt-get install -y webkitgtk-webdriver
cargo install tauri-driver --locked
```

The Tauri CLI is a dev dependency of `vtorrent-ui` (`@tauri-apps/cli`).

## Run

```bash
scripts/desktop-e2e.sh
```

The script:

1. builds `vtorrent-ui/dist` and the production Tauri binary through the Tauri
   CLI (a plain `cargo build` resolves `devUrl` and tries
   `localhost:3000`);
2. starts Xvfb/openbox and `tauri-driver` on port 4444 with an isolated
   `HOME` under `target/desktop-e2e-home`;
3. runs `pnpm test:desktop`.

The specs create a fresh testnet wallet, wait for the dashboard testnet card,
click the real faucet button, and then launch a second app session that unlocks
the persisted wallet and reaches the dashboard again. A live claim looks like:

```
desktop faucet result: Claimed 100 VTR · txid 788babd9… · block 39417
```

Repeat runs from the same host hit the public faucet's per-IP cap; during an
image upgrade the producer may also be replaying its store and the faucet
returns a temporary `502`. The spec accepts those two environment conditions
as a non-claim and fails on any other error; the card renders the backend
message. The paid success path is evidenced by the on-chain claim
`788babd9…` at block 39,417.

The restart journey first tries a real pointer click on **Open Wallet**. If the
webview is still being mapped under Xvfb the click can be dropped, so the spec
falls back to a DOM click and dumps the page source/screenshot on failure. Ten
isolated restart runs and the full two-journey suite pass with that fallback.
After the dashboard, the restart journey opens **Torrent Tools** and asserts
that the adopt and catalog panels render.

Requires the public testnet to be reachable and host port `22526` to be free.
The app log is at
`target/desktop-e2e-home/.local/share/io.vtorrent.client/vtorrent.log.YYYY-MM-DD` (daily rotation).

## Notes

- `tauri-driver` on Linux uses `WebKitWebDriver`; Windows uses Edge Driver.
  macOS still needs an Appium/WebDriver path, so the macOS app journey remains
  a separate host task.
- The test file is `vtorrent-ui/e2e/desktop.spec.js`; the DataTestIDs for the
  network picker and the faucet are stable selectors.
- CI can run this on a Linux runner with a virtual display and public network
  access; it is not part of the default `pnpm test` suite.
