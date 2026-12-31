# Isolated discovery implementation

Follow the [approved design](../specs/2026-12-31-opt-in-torrent-discovery-design.md). Keep every transport behind `discovery-lab` and a Rust fixture. Use synthetic data in a loopback-only namespace. For each task run the named tests before implementation, verify the missing behavior, then implement and rerun until green.

- [ ] 1. RPC `discovery.rs`: test unavailable defaults, independent consent and rate accounting at 1, 8 and 32 KiB/s. Attach one service to `AppState`. Test with `cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib discovery`.
- [ ] 2. Node dispatcher: test unsupported and stale connections, saturated queues and shutdown. Route enrolled frames separately from chat. Run node discovery tests.
- [ ] 3. Torrent engine: test explicit single-use peer and cancellation before each dial. Thread the source through metadata and payload tasks. Run torrent discovery tests.
- [ ] 4. RPC service: reuse verified batch, introduction and catalog logic. Exercise scheduling, rollback, withdrawal, hostile input and expiry in namespace journeys.
- [ ] 5. RPC torrent handler: test queue admission, paused recovery and fallback. Bind one lookup to the session, invalidate on cancellation and require explicit retry.
- [ ] 6. Wire authenticated daemon and Tauri operations and lifecycle. Test parity, stale status and disabled builds. In `DiscoverPage.tsx` test verified clicks, consent and fallback with simulated IPC, then run frontend tests and lint.
- [ ] 7. Exercise both directions with real engine transfers and a separate tracker fallback fixture. Run all three previous journeys, formatting, Clippy, host suites and ordinary builds. Review the full diff independently, validate the exact commit and seal evidence before publishing unmerged.
