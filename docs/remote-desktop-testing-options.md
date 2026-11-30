# Remote debugging the desktop app on macOS — open-source options

Date: 2026-11-30. Research for driving the Tauri app end to end on the Mac we test on.

## The core limitation

Tauri's own WebDriver path, `tauri-driver`, **does not support macOS**. The Tauri docs state that
driving `tauri-driver` directly only covers Windows and Linux, "as macOS has no WKWebView driver
tool available". WKWebView exposes no CDP endpoint, so Playwright's Electron-style automation does
not apply either.

So anything that works on macOS either:

1. embeds its own server inside the app, or
2. drives the native accessibility tree through XCTest.

## Candidates, best first

### 1. `@wdio/tauri-service` with the embedded WebDriver plugin — best fit

WebdriverIO maintains a Tauri service that supports **Windows, Linux, and macOS**. On macOS it uses
an **embedded WebDriver server inside the app** rather than an external driver:

```
[dependencies]
tauri-plugin-wdio-webdriver = "1"
```

```rust
tauri::Builder::default()
    .plugin(tauri_plugin_wdio_webdriver::init())
```

```ts
// wdio.conf.ts
services: [['tauri', { appBinaryPath: './.../vtorrent-tauri', driverProvider: 'embedded' }]]
```

Why it suits us:

- It is the same WebDriver protocol across all three platforms, so one suite covers Linux, Windows,
  and macOS — which directly closes the "Windows journey never run" gap.
- An optional `tauri-plugin-wdio` adds `browser.tauri.execute()` for invoking IPC commands, IPC
  mocking, and Rust/frontend log capture. That would let the suite create a wallet and reach the
  dashboard screens, which is exactly what blocked the UI review.
- Selecting elements by DOM beats coordinate clicks, so it does not depend on Spaces, window
  position, or Retina scaling.
- It runs headlessly from SSH; no VNC, no TCC screenshot dance.

Cost: two crates and one npm package, plus a `wdio.conf.ts`, and the app must be built with the
plugin present. That plugin should be a **debug-only dependency** so release builds do not open a
WebDriver port.

### 2. `tauri-plugin-webdriver` (Choochmeque) — single-crate alternative

An open-source Tauri plugin that embeds a WebDriver server directly in the plugin, cross-platform.
Functionally similar to option 1 but one crate instead of a service plus two plugins. If the
WebdriverIO service proves awkward with our Tauri version, this is the fallback.

### 3. `tauri-playwright` (srsholmes) — socket bridge to the real webview

A Tauri plugin that embeds a socket server so Playwright talks to the webview directly, with no
WebDriver or CDP. Supports macOS, Windows, and Linux, plus a headless mode with mocked IPC. Attractive
because our frontend tests are already Playwright; the trade-off is a newer, less-established
project.

### 4. Appium Mac2 driver — native accessibility, not DOM

`appium driver install mac2` plus `appium-mac2-driver` drives the app through Apple's accessibility
tree via XCTest. It supports window screenshots per display (`macos: screenshots`), deep links, and
native clicks.

Suits native UI, but this app is a webview: the accessibility tree may expose little beyond one
opaque element, so DOM-level assertions are unavailable. Heavier setup too — Appium, Xcode, and
Accessibility permission for the runner.

### 5. `fsq-mac` — agent-friendly wrapper over Appium Mac2

`pip install fsq-mac` gives a `mac` CLI with `mac doctor`, element inspection, clicks by role and
name, screenshot capture, and trace/codegen. It is explicitly designed for agent use with structured
output. Worth trying only if we go the Appium route; it inherits the same webview limitation.

### 6. `cliclick` / `CGEvent` posting — what we do now

Coordinate clicks plus `screencapture` through Terminal. It works but is the most brittle option:
it depends on window position, Spaces, display scaling, and TCC grants. Keep it as a fallback for
screenshot evidence, not as the test harness.

## Recommendation

**Adopt option 1 for the functional journeys, and keep the screenshot harness only for marketing
and review evidence.**

Concretely:

1. Add `tauri-plugin-wdio-webdriver` behind a `webdriver` Cargo feature so release builds exclude
   it.
2. Add `@wdio/tauri-service` and a `wdio.conf.ts` in `vtorrent-ui`.
3. Write one spec that creates a wallet, checks the dashboard, opens torrents, staking, trade, and
   governance, and asserts on the new screens. That produces the UI evidence we are missing and can
   run on Linux in CI immediately.
4. Reuse the same spec on the Mac and on Windows, which closes the platform gap.

Two guards: the plugin must not be in release artefacts, and the WebDriver port must bind to
loopback only.

## Sources

- Tauri WebDriver docs: <https://v2.tauri.app/develop/tests/webdriver/>
- WebdriverIO Tauri service: <https://webdriver.io/docs/desktop-testing/tauri>
- `tauri-plugin-webdriver`: <https://github.com/Choochmeque/tauri-plugin-webdriver>
- `tauri-playwright`: <https://github.com/srsholmes/tauri-playwright>
- Appium Mac2 driver: <https://appium.github.io/appium-mac2-driver/>
- `fsq-mac`: <https://github.com/houlianpi/fsq-mac>
- Tauri issue on macOS support: <https://github.com/tauri-apps/tauri/issues/7068>
