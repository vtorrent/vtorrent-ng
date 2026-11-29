# macOS UI automation over SSH — findings, 2026-11-29

## Summary

Screen Sharing is now enabled for `Noch` and VNC capture works. **UI input does not work**, because
the Mac is sitting at the login window and nothing has an Aqua session that accepts HID events.
The installed-app journeys therefore remain unverified on macOS.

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
