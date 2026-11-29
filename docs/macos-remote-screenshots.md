# macOS screenshots over SSH — what works and what blocks us

Date: 2026-11-29
Host: `10.0.2.82`, macOS 15.7.4 (24G517), Intel x86_64, three active displays
(1680×1050 main at 0,0 and two 1920×1080 at negative x).

## Why plain SSH cannot capture

TCC binds privacy authority to a **logged-in Aqua session**. An SSH login has none, so:

| Attempt | Result |
|---|---|
| `screencapture -x file.png` from SSH | Writes a 7.5 MB PNG — but of the login session's desktop only when an Aqua session exists; with no session it fails or captures nothing. |
| `screencapture -l <window>` from SSH | `could not create image from window` |
| ScreenCaptureKit from SSH | `The user declined TCCs for application, window, display capture` |
| `launchctl asuser 501 …` | `Could not switch to audit session 0x186a2: Operation not permitted` |
| Granting Screen Recording to `sshd-keygen-wrapper` | Prompt appears per session; the grant does not stick |

## The method that works: a LaunchAgent inside Aqua

A LaunchAgent with `LimitLoadToSessionType = Aqua` runs *inside* the GUI session, so TCC
evaluates it as a GUI app and a single local approval makes capture work.

### Helper: `~/vtr-shots/cap.sh`

```bash
#!/bin/bash
OUT="$HOME/vtr-shots"
if [ -f "$OUT/cmd" ]; then
  mv "$OUT/cmd" "$OUT/cmd.run"
  perl -e 'alarm 90; exec @ARGV' /bin/bash "$OUT/cmd.run" < /dev/null > "$OUT/cmd.out" 2>&1
  echo "$?" > "$OUT/cmd.rc"
  rm -f "$OUT/cmd.run"
fi
```

macOS has no GNU `timeout`; `perl -e 'alarm 90; exec @ARGV'` is the bounded runner. A stray
`timeout` call fails with `command not found` and leaves the queue file stuck forever, which
silently disables every later command.

### Agent: `~/Library/LaunchAgents/io.vtorrent.capture.plist`

```xml
<key>ProgramArguments</key>
<array>
  <string>/bin/bash</string>
  <string>-c</string>
  <string>while true; do "$HOME/vtr-shots/cap.sh"; sleep 1; done</string>
</array>
<key>RunAtLoad</key><true/>
<key>LimitLoadToSessionType</key><string>Aqua</string>
```

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.vtorrent.capture.plist
```

### Driving it from SSH

```bash
printf '#!/bin/bash\nexec %s\n' "$HOME/vtr-shots/probe.sh" > ~/vtr-shots/cmd
sleep 3
cat ~/vtr-shots/cmd.rc ~/vtr-shots/cmd.out
```

This also runs AppleScript `activate`, `open`, `defaults`, and any other session-bound tool.

## What works and what does not, measured

| Capture | Result |
|---|---|
| `screencapture -x` from the agent | **Works.** 7.5 MB PNG of the 3360×2100 Retina surface. Menu bar and desktop visible. |
| `screencapture -D 1/2/3` from the agent | **Works** per display. |
| `screencapture -R x,y,w,h` at the window bounds | **Works**, but shows wallpaper when the window is on another Space. |
| `screencapture -l <window-id>` | **Unreliable.** Succeeded once (captured the welcome screen), then `could not create image from window` on every later attempt. |
| ScreenCaptureKit single-window from the agent | `user declined TCCs` — the agent process is not the Azure grant holder for that API path. |

## The real blocker for UI journeys

The vTorrent window reports `onscreen=yes`, `layer=0`, `alpha=1`, `1200×901 at 240,71`, but it
does not appear in a capture of display 0. Moving it with SkyLight worked:

```objc
extern int SLSMainConnectionID(void);
extern int SLSGetActiveSpace(int);
extern void SLSMoveWindow(int, CGWindowID, int);
```

`SLSGetActiveSpace` returned 5 and `SLSMoveWindow` moved both windows into it, which confirms the
window lives on a Space that display 0 is not showing. Each display carries its own active Space,
so a capture of display 0 can miss a window that is "on screen" on another Space. Forcing the
display to that Space needs either Mission Control keystrokes (blocked without Accessibility
permission) or physical/VNC interaction.

## Recommendation

For the installed-app journeys, use **Screen Sharing (VNC)** rather than screenshots over SSH.
The journeys need clicking through unlock, send, torrent, and swap anyway, and a VNC session is a
real Aqua session where capture, clicks, and AppleScript all work without workarounds. The
LaunchAgent helper remains useful for unattended evidence capture and for probing window state.

If only stills are needed: the LaunchAgent plus `screencapture -x` (full display) or `-D n`
per display is dependable, and `-R` at the window bounds works when the window is on the active
Space.

## VNC was tried and does not work here

Screen Sharing listens on 5900 and answers `RFB 003.889`, so a tunnel is possible:

```bash
ssh -N -L 15905:127.0.0.1:5900 Noch@10.0.2.82
VNCPASS='…' vncdo -s 127.0.0.1::15905 -u Noch -p "$VNCPASS" capture out.png
```

It fails at authentication:

- `vncdo` selects Apple Remote Desktop auth (`ardRequestCredentials`) and needs both a username and
  a password. Supplying both returns `Authentication or authorization failure`.
- The account is a member of `com.apple.access_screensharing-disabled`, and the group
  `com.apple.access_screensharing` does not exist on this Mac. That is macOS's "only these users"
  restriction with an empty allow list.
- Enabling access needs `sudo`, which this SSH login cannot obtain non-interactively
  (`sudo -n` fails), and `defaults write /Library/Preferences/com.apple.RemoteManagement` requires
  root.

So neither the LaunchAgent stills (Space problem) nor VNC (auth disabled) gives a scripted UI
journey today. What unblocks it, in order of least effort:

1. A person at the machine enables **System Settings → General → Sharing → Screen Sharing** and adds
   the account, then the VNC path above works.
2. Or a person grants Accessibility to the SSH/agent process, which lets AppleScript drive the UI
   and Mission Control directly.
3. Or the app window is kept on the main display (launch it locally and leave it there), after which
   `screencapture -x` or `-R` at the window bounds captures it reliably with no extra permission.
