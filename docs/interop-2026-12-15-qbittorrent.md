# qBittorrent interoperability result

Date: 2026-12-15
Directions: qBittorrent downloads from vTorrent **PASS**; vTorrent downloads
from qBittorrent **PASS**
Encryption: MSE/PE (RC4) in both directions

## Setup

| Item | Value |
|---|---|
| qBittorrent | 5.3.1 (libtorrent 2.1.3), `lscr.io/linuxserver/qbittorrent:latest`, digest `sha256:28815c59056685ecaa8a5daa56c632912093f834268f29763bb51c48600167fc` |
| Tracker | `vtorrent-tracker` from `tools/torrent-tools` |
| Payload | 4 MiB deterministic single file, 16 pieces of 256 KiB |
| vTorrent | The engine at the branch commit that adds this record |
| Harness | `scripts/interop-qbittorrent.sh` |

The harness uses ports 26910 (tracker), 26916 (vTorrent seeder), 26914
(qBittorrent peer), and 8090 (WebUI), so it can run alongside the Transmission
harness. It advertises the host LAN address because some clients avoid loopback
peers.

## Result 1: qBittorrent downloads from vTorrent

qBittorrent was set to **Require encryption** (`encryption=1` through the
WebUI API), downloaded all 4 MiB from the vTorrent seeder, and matched the
payload byte for byte. The seeder logged:

```
inbound torrent peer connected peer=10.0.2.51:<port> encrypted=true
```

## Result 2: vTorrent downloads from qBittorrent

After the seeder was stopped and the tracker reset, qBittorrent was the only
advertised peer. vTorrent initiated MSE, downloaded all 4 MiB, and matched the
payload. The engine logged:

```
outbound peer wire handshake complete peer=10.0.2.51:26914 encrypted=true
```

## Encryption policy note

qBittorrent's **Prefer encryption** mode accepted a plaintext outbound
connection to the vTorrent seeder in a separate run. Its **Require encryption**
mode initiated MSE and completed the same transfer. This is a qBittorrent
outbound policy difference, not a vTorrent defect: the vTorrent seeder in
`prefer` mode accepts both, and the same seeder accepted qBittorrent's MSE
handshake once qBittorrent initiated it. Use qBittorrent's Require encryption
mode when the test must prove qBittorrent initiated MSE.

## Not covered

- uTP.
- DHT-only discovery, UDP trackers, and v2 torrents.
- Public-network NAT and firewalls.
- qBittorrent on Windows or macOS.
