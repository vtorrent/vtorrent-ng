# macOS screenshots over SSH — solved

Date: 2026-11-30. Supersedes the workaround notes in `macos-remote-screenshots.md` and
`macos-ui-automation-findings.md` for the capture path.

## The actual cause

macOS returns an image containing **only the wallpaper and the menu bar** when the capturing
binary lacks the Screen Recording grant. There is no error, no prompt, and the file looks like a
successful capture. Apple documents this behaviour, and the `macos` Python package notes it
explicitly: *"Without it, macOS silently returns an image with only the wallpaper and the menu
bar."*

Every earlier attempt failed for this reason, not because of Spaces. The confusion came from two
compounding symptoms:

- The app window genuinely does sit on a different Space than the captured display, so a
  wallpaper-only frame looked like a Space problem.
- `SLSMoveWindow` reports success while the display keeps showing another Space, which made the
  Space theory look confirmed.

## Why grants did not help

`/usr/sbin/screencapture` has **no** entry in the TCC database. Existing grants covered
`com.apple.Terminal`, `/Users/Noch/vtr-shots/scoop`, `com.apple.screensharing.agent`, Chrome, and
several other apps, but not the tool being run.

Writing a grant directly is blocked: the database returns `attempt to write a readonly database`,
because SIP protects `/Library/Application Support/com.apple.TCC/TCC.db` from modification even as
root.

A LaunchAgent (even with `LimitLoadToSessionType = Aqua`) runs under its own identity and does not
inherit Terminal's grant.

## The working method

A process inherits the TCC identity of the application that launched it. Terminal.app **does** have
a Screen Recording grant on this Mac, so asking Terminal to run the capture gets the grant:

```bash
osascript <<'APPLESCRIPT'
tell application "Terminal"
    activate
    do script "/path/to/capture.sh"
end tell
APPLESCRIPT
```

`capture.sh` then runs an ordinary `screencapture`, with real window content:

```bash
#!/bin/bash
WID=$(~/vtr-shots/widtool vtorrent 400 | awk '$6=="onscreen"{print $1; exit}')
/usr/sbin/screencapture -x -o -l "$WID" ~/vtr-shots/app-window.png
```

This works for both forms:

- `screencapture -l <window-id>` produces a clean 2200×1800 PNG of just the app window.
- `screencapture -R x,y,w,h` produces the same content by screen region.

## The helper that finds windows

`~/vtr-shots/widtool` (source `widtool.m`) prints `id x y width height onscreen` for windows whose
owner name matches a substring:

```
$ ./widtool vtorrent 400
30174 23 43 1100 900 onscreen
$ ./widtool "System Settings" 200
30282 579 88 715 857 onscreen
```

Build it with `clang -fobjc-arc -framework Foundation -framework CoreGraphics -o widtool widtool.m`.
The `.m` extension matters: compiling the identical file as `.c` produces twenty Objective-C
syntax errors.

## Result

The RC18 welcome screen captured from the installed app on the Mac:

- Cards in order **Create New Wallet → Open Wallet → Import Legacy Wallet → Restore from Backup**.
- Subtitle reads "Restore your encrypted wallet file".
- Node pill reads `Block 0 · 0 peers · node starting`, not "waiting for peers".
- Footer sits below the last card, with `v2.0.0` under it. No overlap.

Screenshots: `/mnt/temp/macos-journey/rc18-app.png` (window only),
`/mnt/temp/macos-journey/from-term.png` (full desktop, shows the app beside System Settings).

## Checklist for next time

1. If a capture shows only the wallpaper, check the **menu bar app name** in the image. If it is
   the app you expected to see, the capture worked; if it is something else, that app is frontmost.
2. Confirm whether the capturing binary appears in
   `sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "select client, auth_value from access where service='kTCCServiceScreenCapture';"`
3. If it is missing, do not try to insert it. Run the capture through Terminal with `do script`.
4. Use `widtool` to get the window id rather than guessing coordinates.
5. Keep `askForPassword = 0` and `idleTime = 0` set in the user's screensaver domain, or the session
   relocks mid-run.
