# macOS installed-app journey — 2026-11-29

Host: `10.0.2.82`, macOS 15.7.4 (24G517), **Intel x86_64** — the platform whose `v2.0.0-rc2` job failed for a missing Rust target.
Artifact: `vTorrent_2.0.0_x64.dmg` from draft `v2.0.0-rc9`, SHA-256 `2949172f92a771e0734402d445e1a911fc368414c5cc4892eda07500b600119a`, identical to the digest recorded on the draft. RC16's draft was still building, so this journey used the newest published Intel DMG.

## What passed

- **DMG integrity and mount:** `hdiutil` reported the checksum verified and mounted `/Volumes/vTorrent` read-only.
- **Architecture:** the bundle binary is `Mach-O 64-bit executable x86_64`.
- **Version inside the installed app:** `CFBundleShortVersionString` and `CFBundleVersion` both read `2.0.0`.
- **Launch:** `open -n vTorrent.app` starts the process; it stays resident (RSS ~52 MB) and spawns the WebKit GPU, WebContent, and Networking XPC services. No crash report was written.
- **Window creation:** the app creates a window with bounds `1200×901` at origin `(438, 66)`, layer 0, alpha 1 — matching the configured 1200×900 default.
- **Frontend load:** the web view logged provisional load, commit, finish-document-load, and a same-document navigation, i.e. the bundled `dist` loaded and the router ran.

## What could not be verified, and why

- **Visual confirmation of the rendered UI.** Screen capture is denied to the SSH session: ScreenCaptureKit returns "The user declined TCCs for application, window, display capture", and `screencapture -l <window>` returns "could not create image from window". The blank full-screen captures are that permission denial, not a blank window. Confirming the UI needs either a Screen Recording grant for the SSH/terminal process or a VNC session.
- **Unlock, send, torrent, swap, and staking journeys.** The node starts only after a wallet is unlocked, so no RPC listener exists before that. Driving those flows needs UI interaction, which needs the screen access above (or accessibility permission for `osascript`, which is also denied: error `-25211`).
- **Gatekeeper behaviour is a real finding.** With a quarantine attribute, `spctl -a -t install` rejects the app (`source=no usable signature`) and `open` refuses to launch it. Clearing quarantine with `xattr -dr com.apple.quarantine` makes it launch. Users who download the DMG will hit exactly this block unless the build is signed and notarized, or they are told how to bypass it.

## Reproduction

```bash
hdiutil attach -nobrowse -readonly vTorrent_2.0.0_x64.dmg
cp -R /Volumes/vTorrent/vTorrent.app ~/vtr-test/
xattr -dr com.apple.quarantine ~/vtr-test/vTorrent.app
open -n ~/vtr-test/vTorrent.app
```

## Evidence

`/mnt/temp/macos-journey/` holds the DMG, the two full-display captures (blank by permission), and the window-list output. The window-geometry and TCC results are also recorded above.
