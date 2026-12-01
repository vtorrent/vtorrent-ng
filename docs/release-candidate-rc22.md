# 2.0.0 release candidate: RC22

**SHA:** `24cabb144b51c5b6cad2ae0a1cccd88405c252d2`
**Toolchain:** rust `1.92.0` (`rust:1.92-slim`, digest pinned in `docker/Dockerfile`)
**Daemon:** `f56bf65acbe29336da52f5a56db52f8cbcaacaedf7ffe98073bbcbe99db21249`
**Image:** `vtorrent/node:rc22`, `sha256:691eff6245f46ae18bbf673e00c5dacbc89152e858982467fcd166eed764488b`
**Soak:** `review-rc22`, `2026-12-01T17:12:00Z` to `2026-12-08T17:12:00Z`
**Evidence:** `/mnt/temp/vtorrent-ng-evidence/rc22/`

RC22 supersedes RC21. It is the first candidate whose daemon differs from RC21's: it adds the
unauthenticated `/health` liveness probe. RC21 ran for three hours and was retired rather than
carried forward, because a window only covers the bytes it ran.

## Why /health changes the daemon

`GET /health` returns `200 {"status":"ok","height":N}` while the server is serving requests. It is
unauthenticated by design (systemd, Docker, and load balancers have no API key) and returns only
two fields, pinned by a test that asserts the response has exactly `status` and `height` so it
cannot drift into leaking version, peers, or paths.

Every previous probe was a poor fit: `/api/v1/info` requires the key on a non-loopback bind, takes
four locks, and computes sync state; `/metrics` is Prometheus-shaped and open-ended.

## Relative to RC21

- RPC: `/health` added (`vtorrent-rpc/src/handlers/health.rs`), documented in `docs/rpc-api.md`
  and the on-call runbook.
- Tests: 1,427 lib tests pass; clippy clean with `-D warnings`; `/health` verified against a live
  daemon with and without an API key.

## Outstanding before publication

1. Complete the `review-rc22` window (ends `2026-12-08T17:12:00Z`) with daily observations.
2. macOS signing decision: the DMG is unsigned and Gatekeeper blocks it until quarantine is
   cleared.
3. Independent human review remains waived, not passed.
4. Windows installed-app journey not run.
