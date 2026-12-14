# File selection and per-file priorities

Date: 2026-12-14
Status: implemented 2026-12-14. The scheduler, session model, RPC, persistence,
and desktop panel are implemented and covered by the tests listed below.
Scope: `vtorrent-torrent`, `vtorrent-rpc`, `vtorrent-tauri`, `vtorrent-ui`

## Intent

Let a user choose which files in a multi-file torrent to download and set each
file to Skip, Low, Normal, or High priority. This closes the largest remaining
client-parity gap in the torrent feature.

## Goals

- Select files before or after adding a torrent, while it is paused.
- Download only pieces that overlap at least one selected file.
- Prefer High pieces, then Normal, then Low; use rarest-first within a priority.
- Report progress against selected bytes, not the full torrent.
- Persist priorities across restarts.
- Keep the existing single-file torrent behavior unchanged when all files are selected.

## Non-goals

- Sequential download.
- Changing priorities while a download is running.
- Sparse files or deleting unselected bytes from pieces that overlap selected files.
- A file picker before metadata is available for a magnet.

## Decisions

### Piece mask, not a filtered metainfo

A filtered metainfo would change piece boundaries or hashes. Instead, the engine
builds a per-piece mask from the file layout. A piece is wanted when any byte of
it belongs to a selected file. This preserves the torrent identity and piece
verification.

### Whole pieces are written

When a wanted piece overlaps a skipped file, the engine writes the whole piece,
including the skipped file's bytes. This keeps SHA-1 verification and resume
checks simple. The UI labels the file Skipped and does not count its bytes toward
progress. Unselected files may contain partial data; they are never reported as
complete.

### Priorities apply on the next engine start

Changing priorities requires the session to be Paused, Stopped, or in Error. The
file update rebuilds the resume-derived progress and persists the selection. The
user resumes to apply it. This avoids racing piece writes and scheduler leases.

### Progress uses selected bytes

Each piece has a selected-byte count: the bytes of that piece that belong to
selected files. `selected_total` is the sum over the selected files.
`selected_done` is the sum of selected bytes for pieces already verified in the
resume bitfield or completed in this run. The session progress is
`selected_done / selected_total`. The full torrent size remains available for
display and seeding decisions.

If every file is skipped, the update is rejected. At least one file must remain
selected.

## Data model

```rust
pub enum FilePriority { Skip, Low, Normal, High }

pub struct TorrentSession {
    // ... existing fields
    pub file_priorities: Vec<FilePriority>,
    pub selected_bytes_total: u64,
    pub selected_bytes_done: u64,
}
```

`file_priorities` has one entry per `metainfo.files` entry. Loading a session
without the field defaults to Normal for every file, so old state files keep
working.

`TorrentSessionResponse` adds:

- `files`: index, path, length, priority.
- `selected_bytes_total`, `selected_bytes_done`.
- `size_bytes` and `downloaded_bytes` report the selected totals for UI progress.

## API

`PUT /api/v1/torrent/:id/files`

```json
{ "priorities": ["high", "skip", "normal"] }
```

The array length must equal `metainfo.files.len()`. The session must be Paused,
Stopped, or Error. The response returns the updated session file list and totals.
The Tauri command is `set_torrent_file_priorities`.

## Scheduler

`SchedulerState` gains an optional `PieceSelection`:

- `wanted: Vec<bool>`
- `priority: Vec<u8>` where Skip=0, Low=1, Normal=2, High=3
- `selected_bytes: Vec<u64>`
- `selected_total: u64`

`select_piece` ignores unwanted pieces. Among candidates it chooses the highest
priority first, then the lowest peer count, then the lowest index. `all_wanted_complete`
replaces the total-piece completion check for downloads. `selected_bytes_done`
reports progress. The tracker `left` value and the disk-space precheck use the
selected remaining bytes.

## Tests

- File layout maps pieces to selected files, including boundary pieces.
- A skipped file's pieces are not requested; a boundary piece shared with a
  selected file is requested.
- High priority wins over a rarer Normal piece.
- Completion is true when all wanted pieces are present even if skipped pieces
  are absent.
- Priorities round-trip through the state file.
- The RPC rejects a short array, an all-Skip selection, and an active session.
- The UI edits priorities only while paused and refreshes the session.
