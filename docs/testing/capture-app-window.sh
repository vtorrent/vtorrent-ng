#!/bin/bash
# Capture the vTorrent window alone through Terminal (which holds the Screen
# Recording grant) and crop it to the window bounds.
set -u
OUT="$HOME/vtr-shots"

WID=$(/Users/Noch/vtr-shots/widtool vtorrent 400 | awk '$6=="onscreen"{print $1; exit}')
BOUNDS=$(/Users/Noch/vtr-shots/widtool vtorrent 400 | awk '$6=="onscreen"{print $2","$3","$4","$5; exit}')
echo "wid=$WID bounds=$BOUNDS" > "$OUT/app-cap.log"

cat > /tmp/cap-app.sh <<INNER
#!/bin/bash
WID=$WID
BOUNDS="$BOUNDS"
/usr/sbin/screencapture -x -o -l "\$WID" "$OUT/app-window.png" 2>>"$OUT/app-cap.log"
echo "byid=\$(stat -f%z "$OUT/app-window.png" 2>/dev/null || echo 0)" >> "$OUT/app-cap.log"
/usr/sbin/screencapture -x -R "\$BOUNDS" "$OUT/app-region.png" 2>>"$OUT/app-cap.log"
echo "region=\$(stat -f%z "$OUT/app-region.png" 2>/dev/null || echo 0)" >> "$OUT/app-cap.log"
INNER
chmod +x /tmp/cap-app.sh
rm -f "$OUT/app-window.png" "$OUT/app-region.png"

osascript <<'APPLESCRIPT'
tell application "Terminal"
    activate
    do script "/tmp/cap-app.sh"
end tell
APPLESCRIPT

sleep 5
cat "$OUT/app-cap.log"
