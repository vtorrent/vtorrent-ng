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

The spec creates a fresh testnet wallet, waits for the dashboard testnet card,
clicks the real faucet button, and waits for either the claim result or a
faucet error. A live claim looks like:

```
desktop faucet result: Claimed 100 VTR · txid b59df86a… · block 12201
```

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
