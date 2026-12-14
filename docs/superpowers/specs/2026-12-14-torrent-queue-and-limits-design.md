# Download queue, per-torrent limits, ETA, and diagnostics

Date: 2026-12-14
Status: implemented
Scope: `vtorrent-torrent`, `vtorrent-rpc`, `vtorrent-tauri`, `vtorrent-ui`

## Intent

Bound how many downloads run at once, let each torrent override the global speed
limits, and show the information a user needs to understand a transfer: ETA,
peers, and trackers. This is the next client-parity slice after file selection.

## Goals

- A configurable number of active downloads, default 3.
- Waiting sessions are visible and start in order when a slot frees.
- Per-torrent download and upload limits override the global limiter. Zero means
  inherit the global value.
- ETA based on selected bytes and the current download speed.
- Peer and tracker diagnostics in the session response and desktop UI.
- Queue order and limits persist across restarts.

## Non-goals

- Priority queues, scheduling windows, or automatic bandwidth adaptation.
- Per-torrent disk quotas.
- Changing the global settlement or seeding policy.

## Queue model

Add `SessionState::Waiting`. It is distinct from `Queued`, which the engine uses
for a retry with a live slot.

`AppState` gains:

```rust
pub max_active_downloads: usize,             // default 3
pub torrent_queue: Arc<Mutex<VecDeque<String>>>,
```

A session is active for the queue when its state is `Connecting` or
`Downloading`. `Seeding` does not hold a download slot; the engine has already
finished. `Waiting` sessions do not hold a slot.

The add, resume, and restore paths call one helper:

```rust
async fn start_or_queue_torrent(state, id, download_dir) {
    if active_downloads(state).await < state.max_active_downloads {
        set Queued; spawn engine
    } else {
        set Waiting; push id to torrent_queue; save
    }
}
```

A pump runs after an engine finishes, a session pauses or errors, a session is
removed, or a waiting session is added. It removes stale ids, starts the first
waiting session, and repeats until a slot is free or the queue is empty.

Restoring a `Waiting` session restores it as `Waiting` and pumps after the
wallet unlock or node start. A restored `paused` session stays paused and is not
queued.

## Per-torrent limits

`TorrentSession` gains:

```rust
pub download_limit_bytes_per_sec: u64, // 0 = global
pub upload_limit_bytes_per_sec: u64,   // 0 = global
```

The engine uses a limiter chosen once per `spawn_torrent_engine` call:

- If both overrides are zero, use the shared global `torrent_limits`.
- Otherwise create a per-session `TorrentRateLimiter` with the overrides and keep
  it in `AppState.torrent_session_limiters` so a live change updates the engine.

`PUT /api/v1/torrent/:id/limits` with `{download_bytes_per_sec,
upload_bytes_per_sec}` updates the session and the live limiter. The desktop
Torrents page exposes the two fields per session. A zero value clears the
override.

The settings are persisted with the session. The global settings panel remains
the fallback for sessions without overrides.

## ETA

`TorrentSession::eta_secs()` returns:

- `None` when the selected download is complete.
- `None` when the current download speed is zero.
- Otherwise `ceil(remaining_selected_bytes / download_speed)`.

`TorrentSessionResponse` adds `eta_secs: Option<u64>`. The UI shows `—` when it is
unknown, and a short `12m 30s` style value otherwise.

## Diagnostics

`TorrentSessionResponse` adds:

```rust
pub peers: Vec<TorrentPeerResponse>, // ip, port, peer_id
pub trackers: Vec<String>,
```

Peers come from the bounded session peer list. Trackers come from
`metainfo.all_trackers()`. The UI shows a peer count with an expandable address
list and the tracker host list. No peer payloads or keys are exposed.

## Tests

- Queue: with `max_active_downloads = 1`, adding three torrents starts one and
  waits two. Pausing the active session starts the next.
- Seeding does not hold a slot.
- A restored waiting session is queued; a restored paused session stays paused.
- Per-torrent limits: an override creates a session limiter; zero falls back to
  the global limiter; changing the override updates the live limiter.
- ETA: known remaining bytes and speed, zero speed, and complete.
- Response includes peers and trackers.
- UI: waiting badge, ETA, peer list, tracker list, and per-session limit fields.

## Open decisions

- Default queue size: 3 is the proposal.
- Whether queue order should be FIFO or user-sortable. FIFO for this slice.
- Whether seeding should have a separate connection cap. Later.
- Whether per-torrent limits should be set while running. Yes, through the live
  limiter; the UI can update without pausing.
