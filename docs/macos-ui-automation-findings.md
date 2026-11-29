# macOS UI automation over SSH — findings, 2026-11-29

## Summary

Screen Sharing is enabled for `Noch`, VNC capture works, and **a login with the account password
now succeeds over VNC**. The app launches and renders its welcome screen. Full click-through
journeys are still not scripted, because the session relocks and Mission Control interfered.

### Update: login and launch confirmed

Typing the account password at the login/lock screen over VNC does work. After login:

- The desktop appears with a menu bar and the app running (`pid 19854`).
- `/tmp/wininfo` reports a 1500×950 window at 40,60, `onscreen=yes`, `alpha=1.00`.
- A capture of the session showed the vTorrent window with **"vTorrent 2.0"**, the five goal
  buttons, and the `0 · 0 peers waiting for peers` indicator.

To keep the session alive while driving it:

```bash
sudo defaults write /Library/Preferences/com.apple.loginwindow DisableScreenLock -bool true
sudo launchctl asuser 501 defaults write com.apple.screensaver idleTime -int 0
sudo launchctl asuser 501 defaults write com.apple.screensaver askForPassword -int 0
sudo pmset -a displaysleep 0 sleep 0
caffeinate -d -u -t 7200 &
```

Note that `stat -f%Su /dev/console` may keep reporting `root` even while the desktop is usable;
it is not a reliable liveness signal on this macOS build. Trust the capture and the window list
instead.

### Remaining obstacles to scripted journeys

- **Session relocks.** Without the settings above, the session returns to the lock screen within a
  couple of minutes, which invalidated several capture attempts mid-run.
- **Mission Control.** Sending `key code 53` (Escape) while Mission Control was open left the
  display showing a Space overview, so captures showed wallpaper even though the window was
  `onscreen=yes`.
- **`screencapture -l <window-id>` still fails** for this app even with a live session, while a
  whole-display capture succeeds. Use the full-display capture and crop.
- **VNC coordinates are Retina-doubled.** The framebuffer is 7200×2100 for three displays whose
  logical extents are 1680×1050 and two 1920×1080. A window at AX `40,60` is not at VNC `40,60`;
  compute from the captured frame instead of assuming.

## Original findings (still accurate)

**UI input did not work while the machine sat at the login window** with no Aqua session. The
installed-app journeys therefore remain unverified on macOS.

## What was enabled

Using the account's admin rights:

```bash
sudo /usr/sbin/dseditgroup -o edit -a Noch -t user com.apple.access_screensharing
sudo /bin/launchctl kickstart -k system/com.apple.screensharing
sudo …/ARDAgent.app/Contents/Resources/kickstart -configure \
  -clientopts -setvnclegacy -vnclegacy yes -setvncpw -vncpw <sharing-password>
sudo …/kickstart -configure -allowAccessFor -allUsers -privs -all
```

Verify:

- `com.apple.screensharing` is enabled and `screensharingd` runs.
- `dseditgroup -o checkmember -m Noch com.apple.access_screensharing` → *yes*.
- `defaults read /Library/Preferences/com.apple.RemoteManagement` shows
  `VNCLegacyConnectionsEnabled = 1` and `ARD_AllLocalUsers = 1`.

## VNC capture works

`vncdotool` fails: macOS answers `RFB 003.889`, advertises security types
`[30, 33, 36, 2, 35]`, and vncdotool always picks Apple Remote Desktop auth, which needs an
interactive username prompt. A direct RFB client using **classic VNC DES auth (type 2)** works:

```python
RFB('vtrtest').connect()            # auth ok, desktop 7200x2100 "Noch-Macbook Pro"
r.capture('out.ppm', 1200, 900, x0, y0)
```

Two protocol details matter:

1. `FramebufferUpdateRequest` is `type(1) incremental(1) x(2) y(2) w(2) h(2)`. An earlier version
   packed five values and the server closed the connection.
2. Rects arrive at **absolute coordinates**, not as a linear stream. Appending them corrupts the
   image; each rect must be copied to `((y+row)*w + x)` in a canvas.

The desktop is 7200×2100 because it spans three displays. Display 0 is at `0,0`, display 1 at
`-3840,0`, display 2 at `-1920,0`; in VNC's flattened space they appear left to right. The login
window and clock render around `x = 5400–7200`.

## The blocker: no Aqua session

`stat -f%Su /dev/console` returns **`root`**, and `loginwindow` owns the console. That means the
machine is at the login window, not in a locked user session. Evidence:

- `who` still lists `Noch console Oct 26 09:44`, which is the stale utmp entry, not a live session.
- `launchctl print gui/501` reports `type = login` for parts of the tree, and the vTorrent process
  (`pid 10624`) is orphaned: it has no window on any display.
- `kickstart … -restart -agent -console` restarts `screensharingd` but does not create a session.
- VNC key events (`KeyEvent`) and pointer clicks reach the server but do not surface a password
  field, because the login window is owned by `root` in the system session, and Screen Sharing
  forwards input only to the logged-in user's session.
- `pmset` shows the display awake (`IODisplayWrangler` state 4), so black captures were the lock
  screen, not a sleeping panel.

## What unblocks it

Any one of these:

1. **Type the password at the Mac** (or via a trusted VNC client such as Apple's own Screen
   Sharing app or RealVNC Viewer, which handle the ARD auth path properly). Once a user session
   exists, the LaunchAgent and the RFB client both work and the journeys can run.
2. Enable automatic login for the test account, then reboot the Mac; the Aqua session comes up
   without a human.
3. Grant Accessibility and run the automation from a user-launched process rather than SSH.

## Harness left on the Mac

- `~/vtr-shots/` — helper scripts (`cap.sh`, `probe.sh`, `wininfo.sh`, `region.sh`, `scoop.m`,
  `space.m`).
- `~/Library/LaunchAgents/io.vtorrent.capture.plist` — the Aqua-session command runner.
- Legacy VNC sharing password is set to a known value; change it when finished.
- `ARD_AllLocalUsers = 1` is broader than needed; set `-allowAccessFor -specifiedUsers` when done.
- `~/vtr-test/vTorrent.app` — the RC9 Intel build used for the journey.
