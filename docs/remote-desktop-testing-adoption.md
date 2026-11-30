# Remote desktop debugging — adoption attempt and why it is blocked

Date: 2026-11-30. Follow-up to `remote-desktop-testing-options.md`.

## What was tried

Wired the recommended embedded WebDriver plugin behind a `webdriver` Cargo feature:

```toml
# vtorrent-tauri/Cargo.toml
[dependencies]
tauri-plugin-webdriver = { version = "0.2", optional = true }

[features]
webdriver = ["dep:tauri-plugin-webdriver"]
```

```rust
// vtorrent-tauri/src/main.rs
#[cfg(feature = "webdriver")]
let builder = builder.plugin(tauri_plugin_webdriver::init());
```

Both edits were reverted; the tree is unchanged.

## Why it fails here

The toolchain is **rustc 1.90.0** (pinned by `docker/Dockerfile` and CI). Every macOS-capable
WebDriver option needs a newer compiler or a conflicting GTK stack:

| Crate | Problem |
|---|---|
| `tauri-plugin-webdriver` 0.2.4 | Pulls `glib`/`gio-sys`/`gobject-sys` **0.22**, which require rustc **1.92**. This workspace pins `glib 0.18.5` through Tauri 2.12, so both stacks would coexist. |
| `tauri-plugin-wdio-webdriver` 2.0.0-next.0 | Uses `glib 0.18`, so the GTK stack matches, but it resolves `tauri 2.11.6` and `tauri-utils 2.11.0`, and **tauri-utils 2.11 requires rustc 1.92**. |
| `tauri-plugin-webdriver-automation` 0.1.3 | Also pulls `glib 0.22`. |
| `tauri-webdriver` 0.2.0 | Same `glib 0.22` dependency tree. |

Pinning `tauri-utils` down to a 1.90-compatible version is not possible: the required version is not
compatible with `tauri 2.11.6`, which the plugin itself selects.

So adopting any of these requires **upgrading the Rust toolchain to 1.92** across the container
image and CI, plus re-resolving `release/Cargo.lock`. That is a build-infrastructure change with
consensus risk: the lockfile is the audited dependency graph for the release image, and re-resolving
it would need the full suite, `cargo audit`, and the reproducible-build check re-run.

## Options, in order of cost

1. **Bump the toolchain to 1.92 first, separately from any feature work.** Change
   `docker/Dockerfile` (`rust:1.90-slim` → `rust:1.92-slim`), the CI toolchain, then regenerate
   `release/Cargo.lock`, rebuild, and confirm the daemon binary is still byte-identical on a
   re-run. Do this on its own so a dependency surprise cannot be confused with a feature change.
2. **Keep the current toolchain and skip in-app WebDriver.** Use the coordinate-click harness that
   already works (`docs/testing/`), or add a **test-only route in the app** that exposes the few
   actions the journeys need (create wallet with a fixed passphrase, report node state), gated
   behind a `test-util` feature. That reaches the dashboard and post-unlock screens without any new
   dependency, at the cost of testing through a purpose-built backdoor rather than the real UI.
3. **Use Appium Mac2.** It runs outside the app, so no Cargo dependency and no toolchain change. It
   drives the accessibility tree, which for a webview may expose little. Worth a trial only if
   option 2 is rejected.

## Recommendation

Option 2 now, option 1 before the next release cycle. A purpose-built test surface is a small,
reviewable amount of Rust behind an existing feature flag, and it unblocks the post-unlock screens
today. The toolchain bump is the right long-term move but deserves its own commit and its own
reproducibility evidence, not a ride on a UI task.

## Guardrails for whichever option is chosen

- Any automation surface must be behind a Cargo feature that release builds do not enable, and must
  bind to loopback only.
- A test-only backdoor must never accept a wallet path or passphrase from outside the app data
  directory, and must be compiled out of release artefacts.
- Re-verify that the release daemon binary is unchanged after any dependency or toolchain change.
