# Inbound torrent seeding

vTorrent-NG both **downloads and pays** (`vtorrent-torrent::engine`) and
**serves** (`vtorrent-torrent::seed`). This note covers the serving side.

## Enabling it

Seeding is opt-in and off by default, because publishing a listening port and
making the node reachable by arbitrary clients is an operator decision.

```bash
vtorrent-daemon \
  --torrent-listen \
  --torrent-listen-addr 0.0.0.0:22630 \
  --torrent-max-connections 32

# For a manual forward from public TCP 32022 to local TCP 22630, add:
#   --torrent-port-mapping off --torrent-announce-port 32022
```

On the desktop, open **Torrents**. Choose **Map my port automatically (UPnP)**,
save the settings, then enable inbound seeding. If seeding is already on,
disable and enable it again to apply the change. A saved choice takes
precedence over `VTR_TORRENT_PORT_MAPPING=off`.

The daemon tries UPnP with `--torrent-listen` unless you pass `--testnet`,
`--regtest`, `--torrent-port-mapping off`, or a different announce port.
If the router assigns a different TCP port, the seeder sends that port to
HTTP trackers on its next scan. If the lease lapses, it advertises the
listening port again. Check the endpoint in **Torrents** or [torrent
settings](rpc-api.md#get-apiv1torrentsettings). A router can grant a mapping
even when an upstream NAT or firewall blocks inbound traffic. Test with a
peer outside your network.

HTTP trackers remain the most reliable cross-client discovery path. DHT
`announce_peer` now encodes a valid BEP-5 query with the TCP listening port,
but consumer-router exposure and external DHT peers remain untested. See
[torrent status](torrent-status.md).

Only a fully verified, active seed is registered. Pausing stops serving it.
Finishing a selection of files does not make missing pieces available.
`GET /api/v1/torrent/settings` reports `seeding: true` and `seeded_torrents`.
`DELETE /api/v1/torrent/:id`
removes a session, cancels its open connections, and stops serving it. The RPC
refuses the request while the session has unpaid or in-flight incentive
payments; see the on-call runbook.

On a staking node, keep a second spendable coin. The payment builder refuses to
spend the last staking-eligible UTXO: doing so would stop the node from staking
until the payment confirmed. Fund a small separate amount (or split the stake)
before enabling automatic incentive payments.

Unlock the wallet (`POST /api/v1/wallet/unlock`) before serving. The seeder
needs it to sign `BandwidthReceipt` messages. Each peer account keeps its
cumulative counters and receipt epoch across connections to the same torrent.

## What the seeder enforces

| Limit | Value |
|---|---|
| Concurrent inbound connections | `--torrent-max-connections` (default 32) |
| Concurrent connections per IPv4 address or IPv6 `/64` | 8 |
| Block size | 16 KiB, with a shorter final block when needed |
| Largest inbound frame | 256 KiB |
| Idle connection timeout | 300 s after the last inbound frame |
| Peer receipt verification | at most once per 25 s per connection and per peer address, including reconnects |
| Our receipt cadence | after the first valid `ut_vtr` address on a connection attributes its early uploads, then at least 30 s apart per connection when the total advances |
| HTTP tracker re-announce | every 30 minutes or on a port change, checked every 5 s |

It also applies the shared upload limiter, the session seed-ratio target, and
the same address policy as the downloader (loopback, private, and link-local
targets are refused unless explicitly permitted for local testing).

Requests are handled serially per connection and answered from the requested
byte range. A piece is read and SHA-1 verified in full on its first request;
later blocks read only their own range, so a 16 KiB request cannot force a
whole multi-megabyte piece read. Success is cached for the process; a failure
is cached for 60 s so a corrupt piece cannot be re-read once per request.

## Fail-closed behaviour

- An info-hash that is not registered is refused before any disk read.
- Every piece is SHA-1 verified against the metainfo before its first block is
  sent; a piece that no longer matches is never served. Successful
  verification is cached for the process lifetime, so a file modified after
  verification is not re-checked (protect the download directory); failures
  are retried after 60 s.
- Peers must advertise BEP-10. They can still download without providing a
  payment address through `ut_vtr` or a receipt through `ut_vtr_receipt`.
  Set an upload limit if you need to bound unpaid traffic.
- Bytes sent before a connection's first valid `ut_vtr` address are counted
  once in that connection's signed receipt when the address arrives. A
  connection that stays anonymous, or closes first, keeps only transfer
  statistics. Reusing a peer id on another connection does not claim those
  bytes, and the session total is not increased twice.
- Receipts from the downloading peer are verified (`peer` names our address,
  `signer` is the peer, `info_hash` must match this torrent, windows and
  settlement ids are bounded) and recorded in the same incentive account and
  journal as the download path. Our earnings require a matching signed
  acknowledgment and are recorded for settlement visibility; the downloading
  peer's payment loop is what actually pays them.

## Reading earnings and payments

The rate is 0.5 VTR per GiB. The downloader pays only for verified pieces that
it wrote successfully. Accepted blocks waiting in a piece are tracked against
the peer that sent them. A completed piece releases only its owner's bytes; a
failed hash or write, lost lease, cancellation, or dropped task retires that
attempt without moving its bytes to another peer. Buffered bytes can explain a
receipt's excess above verified bytes, but never increase the payable amount.
On a peer counter reset, useful partial data stays in memory and the completed
piece counts in progress, while only bytes accepted under the new counter can
become payable.

Discarded bytes are deducted before verified bytes. A 1 MiB receipt increase
after 128 KiB was discarded supports 896 KiB and waits for another receipt.
If the two estimates differ by at most 5%, settlement uses the smaller amount.
The worker rechecks the agreement against current verified and buffered bytes
when it runs. A larger difference withholds that payment until a later receipt
agrees, without delaying a separately acknowledged upload.

The first matching receipt can settle on the next worker pass. Later windows
become eligible after five minutes or 10 MiB of unsettled traffic. A payment
requires at least 10,000 base units and enough budget and spendable funds.

The seeder counts only uploads the peer acknowledges in a signed receipt as
settled earnings. Valid acknowledgments settle even when the reciprocal
payment claim is disputed. Other uploads remain pending, including blocks the
peer discarded during an interruption. **Earnings** and **Export CSV** show
settled amounts separately from pending estimates. The seeder's estimate is
not proof of payment. Check the wallet for the actual output. The downloader
counts a payment as paid after six confirmations.

Each side rounds down to whole base units for each settlement. For example,
16 MiB settles for 781,250 units in one window. If a receipt covers 15.5 MiB,
the first window pays 756,835 units. The remaining 0.5 MiB can settle for
24,414 units after a matching receipt and the next five-minute interval.

## Restarting

The daemon and desktop rebuild sessions from `<data-dir>/torrents.json`.
Keep the `torrents/` sidecars, the payload and its resume bitfield together
with the saved configuration. A magnet's sidecar preserves its trackers and
the verified info dictionary. Changing the default download directory leaves
existing sessions at their saved paths.

Restart the daemon with `--torrent-listen` and unlock the wallet. Previously
active torrents resume and verify their data. Manually paused sessions stay
paused. Check `seeded_torrents` before directing peers to this node. Pending
payments recover separately from the live transfer counters.

Both hosts keep a private `<data-dir>/torrent-acknowledgments` file (mode
`0600` on Unix) in the selected network directory, separate from payment
recovery and opened even when automatic payments are disabled. It stores at
most 65,536 verified peer acknowledgment counters keyed by a digest of the
network, local wallet address, torrent, and peer address. It keeps them across
account eviction, session removal, and restart. A newer acknowledgment with
the same count adds nothing; a lower count or older epoch is rejected. Only
new acknowledged bytes, capped by uploads still pending when the receipt
arrived, become payable, and the counter is saved durably before that credit
is shown. A crash between saving the count and showing earnings can leave that
estimate pending, but never credits it twice.

A fresh profile can credit the first matching acknowledgment up to its actual
upload. If the history file is missing beside an earlier `torrents.json`,
incentive journal, or ledger, the profile is marked incomplete and the first
count for an unknown peer is only a baseline; a genuine first upload can stay
pending. At the capacity limit, existing entries update and new keys withhold
earnings. If the file is corrupt, unsupported, locked by another writer, or a
durable write fails, the host preserves the file, warns without naming the
peer, withholds uncertain earnings, and keeps transfers and payment recovery
running. Live partial buffers are discarded on restart. Removing the file does
not reset history to a fresh profile when earlier torrent or incentive state
still exists.

## Verification

`vtorrent-daemon/tests/torrent_seeder_e2e.rs` is an ignored, manual test that
runs the exact candidate binary with `--torrent-listen` in a network namespace,
places a completed torrent in its download directory, and dials it from an
independent client. It asserts that all pieces verify, that the daemon credits
exactly the uploaded byte count, that it signs a receipt covering those bytes,
and that an unknown info-hash is refused.

`vtorrent-daemon/tests/torrent_incentive_e2e.rs` covers the other direction:
the daemon downloads from a test seeder that accepts the default encrypted
handshake and immediately announces its bitfield. The test checks that the
daemon restores the completed torrent and the same pending payment after a
restart, with one transaction in the mempool and one budget charge.

Both isolated regtest fixtures fund a new wallet with 200 VTR. They pass
`--vtr-min-holding-age-secs 0` to test transfers immediately. The default
100 VTR threshold still applies.

Both tests **require** the candidate binary and its digest; they fail rather
than falling back to an old binary:

```bash
VTORRENT_E2E_DAEMON_BIN=/path/to/vtorrent-daemon \
VTORRENT_E2E_DAEMON_SHA256=<sha256> \
unshare -rn sh -c '
  ip link set lo up
  ip addr add 8.8.8.8/32 dev lo
  exec target/debug/deps/torrent_seeder_e2e-<hash> --ignored --nocapture
'
```


### Two fleet nodes, real transfer

1. Start the fleet with `SEED_TORRENT=1`; every node listens on container port
   22630.
2. Place the complete payload in the first node's download directory. For a
   single file, use `/tmp/vtr-release-fleet/downloads/<name>`; for a multi-file
   torrent, place the files under `downloads/<name>/` at their relative paths.
   The daemon verifies the pieces and creates the ownership marker and resume
   bitfield when you add the torrent. The paths are container-local.
3. Run an HTTP tracker where the containers can reach it (the Docker host
   gateway or an in-network container) that returns the first node's container
   address and port. A tracker bound only to `127.0.0.1` is unreachable from
   the containers, and 22630 is container-local, not published to the host.
4. `POST /api/v1/torrent/add` on the first node (with
   `-H "X-Api-Key: $(cat <key>)"` when the RPC key is enabled) and poll
   `/api/v1/torrent/settings` until `seeded_torrents` is 1.
5. `POST /api/v1/torrent/add` with the second node's wallet address and poll
   its session until `downloaded_bytes` equals the torrent size. Compare the
   file's SHA-256/SHA-1 with the source.
6. Confirm the first node's `uploaded_bytes` and `vtr_earned_satoshis`, and the
   second node's `vtr_paid_satoshis` once settlement has run. A staking
   downloader needs a second spendable coin to pay.

On 2026-11-22 a single seeder moved 12 MiB in **1 second** with a matching
SHA-1, full upload credit, and a 585,937-sat payment confirmed at height 4 and
final at height 9.

On 2026-11-23 a **two-seeder** run on `ef1d1a1` moved the same torrent in
1 second from both peers: node1 served 4,456,448 bytes and node2 8,126,464
bytes, proving each piece was assembled by one owning task. node2 registered
after 36 s, which is the 35 s final-receipt grace; node3's silent-peer task
finalized **178 s** after its last block, which pass 9 fixes with 10 s receive
slices. node3 paid node2 378,417 sats from a 0.5 VTR non-staking coin while
staking through heights 4–8 on the final chain (the status snapshot counts 5
attempts; one block was orphaned).

On the pass-9 candidate (`22056d4`) the same two-seeder run served the whole
12 MiB from node2; node1 served 0 to node3 and only 16 KiB to a direct probe.
The first task completed before the second peer task requested anything, so the
live run did not reproduce the split. The pass-9 scheduler ownership tests pass
and the pass-8 split remains the live multi-peer proof. A forced split with
complementary half-files was rejected because the engine correctly refuses to
register an incomplete seed session. node3 downloaded 12 MiB in 1 s, finalized
~33 s after the add (the final-receipt grace), paid 585,937 sats (tx
`f3b1bd0a...`, height 4), and staked at height 4 while the payment was in
flight. A second torrent was used to test the rate-limit split; its first
session was manually deleted, which cleared the seeder's unsettled 1,171,875-sat
credit — the documented manual-removal residual. The first torrent is the clean
payment proof. Pass 10 now refuses removal when the durable incentive ledger
still has an outstanding debt for that torrent; the desktop guard retains the
session and its debt instead of discarding it.
On the pass-10 candidate the live removal test returned 400 for 164 DELETE
attempts while the 585,937-sat debt was outstanding, then 200 after
settlement. The live transfer was served by node2 (matching SHA-1); node1 did
not register because its wallet was locked and the empty-address fallback
returned a raw validation error. The pass-8 split remains the multi-peer
proof; add a clear wallet-locked/no-change-address error and a desktop

On the pass-11 candidate (`e091936`) the release lock is updated for the
`cookie` and `url` advisories; `cargo audit` is clean. The exact-image live
transfer was served by node2; node1's locked wallet still returns the raw
empty-address error. The live DELETE was refused 184 times while the
585,937-sat debt was outstanding and succeeded after settlement. The pass-8
split remains the multi-peer proof.

## Suite results

- Workspace: **1,528 passed, 0 failed, 13 ignored** across 56 groups.
- Torrent lib: 145 passed, including the seeder and scheduler regressions.
- RPC: 216 passed. Desktop: 36 passed.
- Both ignored E2Es pass on one release binary: the inbound seeder serves
  6 MiB over 24 verified pieces and signs a receipt covering all of them, and
  the download path still pays a seeder exactly 585,937 satoshis.
