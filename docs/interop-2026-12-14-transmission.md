# Transmission interoperability result

Date: 2026-12-14
Direction: vTorrent downloads from Transmission
Result: **PASS**

## Setup

| Item | Value |
|---|---|
| Transmission | 4.1.5, `lscr.io/linuxserver/transmission:latest`, digest `sha256:5965c4fa29bdc5f2da0be179e12724c80c4afce1a839fcec265d534bd414c180` |
| Tracker | `vtorrent-tracker` from `tools/torrent-tools` |
| Payload | 8 MiB deterministic single file, 32 pieces of 256 KiB |
| vTorrent | The engine at the branch commit that adds this record |
| Harness | `scripts/interop-transmission.sh` |

The tracker and Transmission run on loopback with the private-target override
enabled in the manual harness. The production policy still rejects private peers
unless the operator opts in.

## Result

Transmission verified the payload and seeded at 100%. vTorrent announced through
the tracker, connected to Transmission, downloaded all 8 MiB, and matched the
payload byte for byte. The tracker scrape reported one seeder before the
download.

## Defect found and fixed

The leecher sent an empty bitfield (`bits: vec![]`). The live-swarm seeder
tolerated it, but Transmission closed the connection. The engine now sends a
zeroed bitfield of the correct length for the torrent. That change is the only
peer-wire fix needed for this direction.

Diagnostics added while isolating the defect:

- Tracker announce failures are logged instead of swallowed.
- Peer connection failures are logged with the address.

## Not covered

- qBittorrent.
- vTorrent as the seeder with Transmission as the leecher.
- DHT-only discovery, UDP trackers, encrypted peer connections, and v2 torrents.
- Public-network NAT and firewalls.

Those remain part of the interoperability matrix before the testnet release.
