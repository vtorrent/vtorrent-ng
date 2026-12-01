# 2.0.0 release candidate: RC23

**SHA:** `52d1c9d5c7b91868efe5e2604fb642b2a3c0babc`
**Toolchain:** rust `1.92.0` (`rust:1.92-slim`, digest pinned in `docker/Dockerfile`)
**Daemon:** `888ea142d9e38ea8c2372ca539dab0c51ac9c07354fc524951868e59ee211844`
**Image:** `vtorrent/node:rc23`, `sha256:4db81546b9dc5e8f817bad2d40493d6d649efa5f709bda409e15d19a4779eab0`
**Soak:** `review-rc23`, `2026-12-01T17:40:00Z` to `2026-12-08T17:40:00Z`
**Evidence:** `/mnt/temp/vtorrent-ng-evidence/rc23/`

## What changed

`maintain_peers` dialled the hardcoded public bootstrap seeds on every low-peer tick with no
isolation check — the only bootstrap stage missing one. Regtest shares the mainnet magic and the
production port, so an `--isolated` regtest node was calling all three live seeds, which is the
exact accident the flag exists to prevent.

Found by making `scripts/smoke/two-node.sh` hermetic. That test had been passing because both
nodes were also attached to the public seeds; "2 peers" was never proof of the local link.

Three tests now pin the behaviour:

- an isolated node queues no outbound dials;
- an unisolated node still queues them, so the guard cannot be "fixed" by disabling the fallback;
- an isolated node still dials its explicitly configured local seed.

Before the fix the first test reported 3 queued public dials.

Verified after deploy: **zero** public-seed dials across all three soak containers, and the fleet
mesh is unchanged (tip agreement, 3/3 Prometheus targets, staking on two nodes).

## Relative to RC22

- P2P: the isolation check above.
- Test harness: `scripts/smoke/lib.sh` sets `--public-addr`, so a node no longer advertises its
  listen port while binding an ephemeral one.

## Outstanding before publication

1. Complete the `review-rc23` window (ends `2026-12-08T17:40:00Z`) with daily observations.
2. macOS signing decision: the DMG is unsigned and Gatekeeper blocks it.
3. Independent human review remains waived, not passed.
4. Windows installed-app journey not run.
