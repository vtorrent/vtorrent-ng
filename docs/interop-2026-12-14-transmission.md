# Transmission interoperability result

Date: 2026-12-14
Directions: vTorrent downloads from Transmission **PASS**; vTorrent seeds to
Transmission **PASS**
Encryption: MSE/PE (RC4) in both directions

## Setup

| Item | Value |
|---|---|
| Transmission | 4.1.5, `lscr.io/linuxserver/transmission:latest`, digest `sha256:5965c4fa29bdc5f2da0be179e12724c80c4afce1a839fcec265d534bd414c180` |
| Tracker | `vtorrent-tracker` from `tools/torrent-tools` |
| Payload | 8 MiB deterministic single file, 32 pieces of 256 KiB |
| vTorrent | The engine at the branch commit that adds this record |
| Download harness | `scripts/interop-transmission.sh` |
| Seed harness | `scripts/interop-transmission-seed.sh` |

The tracker and Transmission run on the host network with the private-target
override enabled in the manual harness. The production policy still rejects
private peers unless the operator opts in.

## Result 1: vTorrent downloads from Transmission

Transmission verified the payload and seeded at 100%. vTorrent announced through
the tracker, connected to Transmission, downloaded all 8 MiB, and matched the
payload byte for byte. The tracker scrape reported one seeder before the
download.

With `MseMode::Prefer`, vTorrent initiated MSE and Transmission selected RC4.
The engine logged:

```
outbound peer wire handshake complete peer=127.0.0.1:26904 encrypted=true
```

## Result 2: vTorrent seeds to Transmission

Transmission downloaded all 8 MiB from the vTorrent seeder and the payload
matched byte for byte. Transmission used its default encryption setting
(`preferred`); no plaintext fallback was forced. The seeder logged:

```
inbound torrent peer connected peer=10.0.2.51:<port> encrypted=true
```

Both harnesses fail unless the peer handshake logs `encrypted=true`, so a
plaintext fallback cannot pass as MSE.

The reverse harness creates a torrent whose announce URL uses the host's LAN
address. Transmission refuses to dial peers on loopback addresses, so a
loopback-only test never reaches the seeder even though the tracker returns the
peer. This is a Transmission behavior, not a vTorrent defect. Set
`ADVERTISE_IP` to override the detected address on unusual networks.

## Defects found and fixed

1. The leecher sent an empty bitfield (`bits: vec![]`). The live-swarm seeder
   tolerated it, but Transmission closed the connection. The engine now sends a
   zeroed bitfield of the correct length for the torrent.
2. The seeder had no MSE/PE support. Transmission prefers MSE on outbound
   connections and closed the plaintext connection with `early eof`. The
   `vtorrent-torrent::mse` module now implements the initiator and receiver
   handshakes, RC4 with the mandatory 1024-byte discard, and the
   `prefer`/`require`/`off` policy.

Diagnostics added while isolating the defects:

- Tracker announce failures are logged instead of swallowed.
- Peer connection failures are logged with the address.
- Successful peer handshakes log the encryption status.

## Not covered

- qBittorrent.
- uTP.
- DHT-only discovery, UDP trackers, and v2 torrents.
- Public-network NAT and firewalls.

Those remain part of the interoperability matrix before the testnet release.
