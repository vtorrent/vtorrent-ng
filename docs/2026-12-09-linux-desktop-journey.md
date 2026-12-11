# Linux desktop journey — v2.0.0

Date: 2026-12-09
Artifact: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`, SHA-256
`7e97f9c22c1e5d3d1667b09187b4f8c76601085a556c7002020264647ddfe647`,
built from `3671a77` with the live `vtorrent-ui/public/testnet.json`.

## Environment

- Extracted package under `/tmp/opencode/tauri-app`; binary
  `usr/bin/vtorrent-tauri`.
- Fresh isolated `HOME`/`XDG_*` under `/tmp/opencode/journey-final/home`, so
  no prior wallet or chain state was reused.
- `Xvfb :101` at 1280x1024, openbox, `GDK_BACKEND=x11`,
  `WEBKIT_DISABLE_COMPOSITING_MODE=1`, `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
- UI driven with `xdotool`; screenshots captured with `xwd`.

## Steps and observations

1. Welcome screen renders and shows `Block 0 · 0 peers · node starting`.
2. Selected **Testnet** on the create page, entered the throwaway passphrase,
   and created the wallet. The dashboard opened with a V address and a PQ
   address.
3. The embedded node connected to the three public-testnet seeds and advanced
   from height 1 to the live tip instead of stalling:
   - height 526, 3 peers shortly after wallet creation;
   - height 2,034 after a few more seconds;
   - height 2,966 and `Fully synced` with 3 peers.
4. Claimed from the live faucet:
   - **Get test VTR** for `VSyfq9CHmNkgTtCwYC6Ee9A3DRZA3TsCik` → 100 VTR, txid
     `c9f78b6edb2cfd32b4789f85afc882d8755d1a0fa4f0c75bff998b2e595de9e2`,
     block 3,008.
   - **Get test PQ VTR** for `QXjnekeFG1gDxGdHxzm8kVXJcf55V9dfkL` → 100 VTR,
     txid `a96a605ae093bab691c3bba03552f64a777a37afee11e241ee1fbdf100437943`,
     block 3,014.
5. Dashboard showed 200 VTR total, both receives in Recent Transactions, and
   height 3,016 with 3 peers and `Fully synced`.

The desktop sync stall from the previous candidate is fixed by `727c979`
(serve pruned block bodies from the store) and `3671a77` (backpressure for
bulk block responses). The same fixes were verified headlessly against the
live seeds before this journey.

## Evidence

Screenshots and logs remain under `/tmp/opencode/journey-final/`:
`welcome.png`, `after-create.png`, `synced.png`, `claim3.png`, `claim-pq.png`,
and `app.log`. The app was closed cleanly after the journey.

## Rebuild `fcebc1f` — windowed P2P sync

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`40d7e3efe18df9aec310ab4436f31d6aab87c6957bea6a5e46e0f8f2d36cb79c`, built
from `fcebc1f` with the live `testnet.json`.

The same isolated-Xvfb journey created a fresh testnet wallet and synced to
the live tip (height 5,146 → 5,268) with three peers; the dashboard showed
`Fully synced`. The Xvfb pointer mapping became unreliable after the initial
navigation, so the faucet buttons were not re-driven in this run. The claim
path is unchanged from the `3671a77` build above, where both V and PQ claims
passed against the same live faucet.

Cross-host checks on the same image:

- Linux headless client: height 1 → live tip 4,986, three peers, zero
  `notfound`, zero rejected blocks, zero orphan messages, zero bans.
- Two macOS Docker nodes (Colima, Intel): both reached the live tip (5,060),
  three peers each, zero bans, zero `exceeded` messages, zero orphans; a
  graceful restart replayed the store and resumed.

## Rebuild `d19ab32` — final sync and logging

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`727f50f11257061952ef27a3d80cbc6bf94469b67135dea295dbd0ab465440c7`, built
from `d19ab32` with the live `testnet.json`.

The same isolated-Xvfb journey created a fresh testnet wallet and synced to
the live tip (height 7,430) with three peers. The app wrote
`<app-data>/vtorrent.log` (for this profile,
`~/.local/share/io.vtorrent.client/vtorrent.log`) and captured every accepted
block plus the sync lines; previously the app log contained only WebKit
warnings.

The faucet buttons were not re-driven in this run because the Xvfb pointer
mapping was unreliable; the claim path is unchanged from the `3671a77` build
above. The same image passed a 1 mbit throttled Linux client (tip 7,333 in
227 s, zero bans) and two macOS Docker nodes (tip 7,474, zero bans).

## WebDriver E2E — DOM-level claim on `d19ab32`

The xdotool click limitation is superseded by
`scripts/desktop-e2e.sh` (Tauri driver + WebKitWebDriver + WebdriverIO). The
spec creates a fresh testnet wallet, waits for the dashboard testnet card,
clicks the real **Get test VTR** button through the DOM, and waits for the
claim result or error.

Result on the `d19ab32` build:

```
desktop faucet result: Claimed 100 VTR · txid 84d4fcca… · block 11567
```

The claim was confirmed on-chain by the public seed RPC (coinbase at height
11,567). The same run also writes `<app-data>/vtorrent.log`; the harness is
documented in `docs/desktop-e2e.md`.

## `c3227f2` — barrier + 500-header rebuild

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`3c105bed636b90d66c2a39f621f6c2e5c0012d4287dff8bf319dc2d7dfab3d91`, built
from `c3227f2` with the live `testnet.json`.

The WebDriver E2E created a fresh testnet wallet and claimed 100 VTR through
the real faucet button:

```
Claimed 100 VTR · txid b59df86a… · block 12201
```

The claim is confirmed on-chain. In the same build, a fast-syncing Linux
client reached 6,932, was stopped gracefully, and restarted with
`Resuming from persisted chain at height 6933`; the store was at the pre-stop
tip. A 256 kbit throttled client reached 9,014 blocks in 600 s with zero bans,
zero `exceeded`, zero orphan messages, and zero qdisc drops (throughput-bound,
not stalled).

## `efe8a63` — stale-height fix rebuild

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`eb6ba93153e5e1f2879b40117d5a549baef7e14a1a266bffb9b33665a2be8329`, built
from `efe8a63`.

The WebDriver E2E created a fresh testnet wallet and claimed 100 VTR through
the real faucet button:

```
Claimed 100 VTR · txid a060c3e1… · block 12943
```

The `efe8a63` change is the unconditional tip poll that closes the
stale-handshake-height gap found on the macOS nodes.

## `5219dea` — dynamic peer heights

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`57d78a08266211b42a82b3c2f4c002d8b3b3b4675ce7686594818da08c61e2a2`, built
from `5219dea`.

The WebDriver E2E created a fresh testnet wallet and claimed 100 VTR through
the real faucet button:

```
Claimed 100 VTR · txid f019ca78… · block 16547
```

A fresh Linux client ratcheted peer heights forward and synced to 16,520 with
zero bans, zero `exceeded`, and zero orphan messages.

## `612cf5d` — pre-decode guard, daily log, restart journey

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`b118e543d0468fdc527645ee455ea980f8cf07c7cba98456e294164f8f47dbbd`, built
from `612cf5d`.

The WebDriver run passed both journeys:

- Fresh wallet + real faucet click: 100 VTR, txid `3df084c9…`, block 17,119.
- Persisted wallet restart: a second session unlocked the wallet and reached
  the dashboard.

The app log is daily rotated (`vtorrent.log.YYYY-MM-DD`). Duplicate header
batches are now rejected before decoding while a body window is in flight.

## `ccb0104` — BTC relay fix and final E2E

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`d3637d7a405f23e3bf3778c8e2b29b841d695c765ce769951c8466587d74c5f5`, built
from `ccb0104`.

The WebDriver run passed both journeys:

- Fresh wallet + real faucet click: 100 VTR, txid `76c44b25…`, block 22,217.
- Persisted wallet restart: a second session unlocked the wallet and reached
  the dashboard.

This build also carries the Bitcoin SPV fix (`relay=false` and parallel
compact-filter discovery), verified separately at 979,522 synced headers.

## `aa52b27` — `serde_json` security rebuild

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`0c5a71c20d27e26d942d1d0550ebdd49589e6fcf5271f951eb9abad59b343163`,
built from `aa52b27`.

The rebuild pins `serde_json` 1.0.157 for RUSTSEC-2026-0649/-0650/-0659.
`scripts/audit-deps.sh` passes with no unignored vulnerabilities. The
WebDriver run passed both journeys:

- Fresh wallet + real faucet click: 100 VTR, txid `a8f37de0…`, block 25,116.
- Persisted wallet restart: a second session unlocked the wallet and reached
  the dashboard.

## Torrent UI refresh and sync assertion

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`659e57074f5b301ee220aafb03f5e6b73e5bf8cd57613182f112c3f924c2879b`.

The Torrents page now accepts a `.torrent` file as well as a magnet, shows
inbound-seeding status, surfaces remove errors instead of swallowing them, and
no longer describes the daemon's periodic on-chain settlement as a payment
channel. The desktop still does not start a seeder or the incentive ledger;
that scope is in `docs/torrent-status.md`. UI tests are **95 passing**.

The WebDriver journey now waits for the embedded node to advance past
**height 100**, then claims 100 VTR (txid `e6ab157c…`, block 26,833) and
restarts the persisted wallet.

## `aa97dec` — torrent controls and fresh desktop artifact

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`ea7f922cbd65a509b1b5df772aadbafa2ded9c652a76def47aaab4012c4ce1f9`.

The Torrents page now supports pause/resume, `.torrent` files, an opt-in
inbound-seeding toggle, and passphrase/TOTP force-remove with a write-off
warning. The UI remains explicit that the daemon ledger settles incentives.

WebDriver passed both journeys: node past height 100, claim
`ca1ba87c…` at block 27,550, and persisted-wallet restart. UI tests are
**96 passing**.

## Desktop settlement and torrent tools

Artifact: `vTorrent_2.0.0_amd64.deb`, SHA-256
`05477127c865a557eaf1ce17e390fdc135d0bc96e320c0d4beb941946fb2c460`
(15.01 MiB), built from `0642770`.

The desktop now runs the daemon's durable incentive journal/ledger/payment
worker, flushes it on node stop and app exit, and cancels torrent engines before
the flush. Standalone `vtorrent-create-torrent` and `vtorrent-tracker` tools
ship outside the workspace; their tests include a real 2-seeder/1-leecher
swarm.

WebDriver passed both journeys: node past height 100, claim `b9649177…` at
block 33,127, restart. UI tests 96; Tauri tests 114; torrent tools tests 21.
