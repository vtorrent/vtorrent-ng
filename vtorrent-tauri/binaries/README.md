# Desktop torrent tool binaries

The desktop app runs `vtorrent-create-torrent`, `vtorrent-tracker`, and
`vtorrent-adopt-torrent` from this directory when they are present. The
binaries are **not** committed.

Build and stage them before `tauri build` / `pnpm tauri build`:

```bash
scripts/build-desktop-torrent-tools.sh
```

The script builds the standalone crate in `tools/torrent-tools` (outside the
root workspace, so the daemon image is untouched) and the adopt CLI from the
workspace `vtorrent-torrent` crate, then copies the release binaries here.
`tauri.conf.json` bundles this directory as a resource, so the installed app
finds them under `$RESOURCE/binaries/`.

At runtime the app resolves a tool binary from, in order:

1. `VTORRENT_TORRENT_TOOLS_DIR`
2. `$RESOURCE/binaries/` or `$RESOURCE/`
3. next to the app executable
4. `tools/torrent-tools/target/{release,debug}/` (debug builds only)

Without the staged binaries the creator, adopt tool, and local tracker show an
actionable error instead of failing to launch.
