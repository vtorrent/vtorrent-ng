# Fault-injection pass — RC16 daemon

Date: 2026-11-29
Image: `vtorrent/node:rc16` (daemon `39900f5ef12c8acdb9cc979a2b2d627813ee54d0010601b2a4b8c371e4af9479`)
Fleet: throwaway `faultinject`, RPC 24951–24953, separate from the `review-rc15` soak window.

## What ran

| Fault | Method | Result |
|---|---|---|
| Node restart | `docker restart faultinject-2` | Chain replayed from the store; all three tips stayed at height 4 and advanced to 4→6 afterwards. Restart count returned to 0. |
| Network partition | `docker network disconnect` on node3, 30 s, then reconnect | Node3 was unreachable during the cut (its RPC is bound to the container), then rejoined and converged. After reconnect all three agreed at height 5 on the same hash. |
| Hard process kill | `docker kill --signal=KILL` on node1, then start | Node1 restarted, replayed, and converged to height 6 in step with the other two on the same tip hash. No store corruption, no manual repair. |

## What did not run

- **Disk-full / write-failure path** was not exercised. The attempt made the data directory read-only and called `torrent/add`, but that request was rejected with 500 because the wallet was locked, before any piece write. The new pause behavior therefore remains covered by unit tests only, not by a live fault.
- **Clock skew** was not injected. `MAX_FUTURE_BLOCK_DRIFT` is covered by consensus unit tests.
- **Peer flood / inbound exhaustion** was not exercised. The `InboundSlot` guard and `MAX_INBOUND` are covered by unit tests.

## Observations

- `docker restart` resets `RestartCount`, so a clean restart is indistinguishable from a never-restarted container in `docker inspect`. The soak observer relies on that counter; a host-level restart outside Docker's control would show as a new container ID, not as a count. The window check records container identity separately.
- A BTC wallet whose recorded birthday predates the retained header floor logs a clear refusal: "BTC wallet history before retained floor 878079 is unavailable; restart with sufficient header retention before scanning". That is the documented retained-history blocker, not a new defect.
- IPv6 Bitcoin peers are unreachable on this host and log a warning each retry. Harmless but noisy.

## Evidence

`/mnt/temp/vtorrent-ng-evidence/fault-injection/` holds `start.log` and `restart.log` with the height and hash snapshots at each step. The throwaway fleet was removed after the pass; the `review-rc15` soak fleet was not touched.
