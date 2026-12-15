# Torrent Peer Encryption (MSE/PE) — Design

Status: implemented and interop-tested on 2026-12-14
Scope: `vtorrent-torrent` (peer wire, engine), config/UI.
Motivation: the torrent handshake is plaintext (`peer_wire.rs`), so traffic is
trivially identifiable. ISPs and network observers can throttle, fingerprint, or
block it, and peers are linkable. Message Stream Encryption / Protocol Encryption
(MSE/PE) is the standard fix.

The Transmission reverse-interop test on 2026-12-14 made this concrete:
Transmission prefers MSE on outbound connections, sent an MSE handshake to the
then plaintext-only seeder, and the seeder closed the connection. After this
implementation, both Transmission directions complete with `encrypted=true`.

## 1. Exact wire format

Implement MSE/PE as specified by the de-facto Vuze/libtorrent format.

- `P` is the 96-byte (768-bit) prime:
  `ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f14374fe1356d6d51c245e485b576625e7ec6f44c42e9a63a36210000000000090563`.
- `G = 2`.
- Private exponent: 160 random bits, nonzero and less than `P - 1`.
- Public key: `Y = G^X mod P`, encoded as a 96-byte big-endian integer.
- Shared secret `S = Y_peer^X mod P`, encoded as a 96-byte big-endian integer.
- `SKEY` is the 20-byte torrent info hash.
- `HASH(X)` is SHA-1.

Packet flow:

1. Initiator: `Ya (96) || PadA (0..=512 random)`.
2. Receiver: `Yb (96) || PadB (0..=512 random)`.
3. Initiator: `HASH("req1" + S) || (HASH("req2" + SKEY) XOR HASH("req3" + S))`
   followed by the RC4-encrypted `VC (8 zero) || crypto_provide (4) ||
   len(PadC) (2) || PadC || len(IA) (2) || IA`.
4. Receiver: RC4-encrypted `VC (8 zero) || crypto_select (4) ||
   len(PadD) (2) || PadD`.
5. Both sides continue with the selected method. RC4 keys:
   `SHA1("keyA" + S + SKEY)` for initiator-to-receiver and
   `SHA1("keyB" + S + SKEY)` for receiver-to-initiator. Discard the first 1024
   bytes of each keystream.

The receiver scans the plaintext stream for `HASH("req1" + S)` to find the end
of `PadA`. The initiator scans the ciphertext for the encrypted eight-byte
`VC` marker to find the end of `PadB`; the marker is computed from a clone of the
incoming RC4 state so the real keystream is not advanced by the scan.

## 2. Negotiation

- `crypto_provide` and `crypto_select` advertise and choose RC4 (`0x02`). The
  client offers RC4 only; a post-handshake plaintext selection is not useful
  for this feature.
- Config modes:
  - `prefer` (default for daemon and desktop): try MSE first; on failure,
    reconnect and use plaintext.
  - `require`: refuse plaintext peers and refuse a plaintext MSE selection.
  - `off`: plaintext only; refuse inbound MSE.
- The library default stays `off` so existing unit tests and callers do not
  change behavior. Daemon and desktop startup set `prefer`.
- Inbound detection: peek the first 20 bytes. If they equal
  `\x13BitTorrent protocol`, use plaintext (unless `require`). Otherwise use
  MSE (unless `off`). The seeder passes its registered info hashes to the MSE
  receiver so it can match `HASH("req2" + info_hash)`.
- Inbound plaintext still requires the BEP-10 extension bit; the MSE path reads
  the BitTorrent handshake through the encrypted stream and applies the same
  check.

## 3. Implementation plan

New `vtorrent-torrent/src/mse.rs`:

- DH helpers using `num-bigint` for the fixed group. Do not hand-roll modular
  exponentiation.
- RC4 using the RustCrypto `rc4` crate, with a 20-byte key and the mandatory
  1024-byte discard. Unit-test the discard with a known RC4 vector.
- `MseStream<S>` wraps an `AsyncRead + AsyncWrite` and applies two RC4 states.
  It exposes `read`, `read_exact`, and `write_all`. RC4 is the only method this
  implementation selects after the obfuscated handshake.
- `initiate(stream, info_hash)` and `accept(stream, known_hashes)` perform the
  handshake and return the stream and, for the receiver, the matched info hash.
  The whole handshake has a single deadline, so a byte-at-a-time peer cannot
  hold a seeder slot indefinitely.
- A process-wide mode (`Off`, `Prefer`, `Require`) with a setter used by the
  daemon and desktop startup.

Integrate:

- `PeerConnection` stores a `PeerIo` enum (`Plain(TcpStream)` or
  `Mse(MseStream<TcpStream>)`). Its send, receive, handshake, and reply paths use
  the enum.
- Outbound `PeerConnection::connect` tries MSE in `prefer`/`require`; `prefer`
  reconnects plaintext on failure.
- Inbound `PeerConnection::accept` peeks 20 bytes, chooses plaintext or MSE, and
  receives the seeder's known info hashes.
- The seeder calls `accept` with `registry.info_hashes()`.
- Daemon flag `--torrent-encryption`.
- Desktop: a persisted setting in `desktop-settings.json`, exposed in the
  torrent settings panel. `VTR_TORRENT_ENCRYPTION` is the fallback for a fresh
  profile. The RPC settings endpoint accepts the mode for the current process.
- HTTP tracker announces add `supportcrypto=1` whenever encryption is enabled;
  trackers that ignore it are unaffected.

## 4. Security position

RC4 is weak. MSE/PE's purpose is defeating naive DPI, throttling, and passive
fingerprinting, not resisting a powerful adversary. Do not market it as strong
confidentiality. For anonymity, use Tor/I2P (`docs/privacy-design.md`). The DH
must use the fixed MSE group and a 160-bit exponent; the RC4 discard is
mandatory; the req/VC construction must match the spec exactly.

## 5. Tests

- DH agreement and 96-byte encoding.
- RC4 key derivation and 1024-byte discard.
- Full handshake over a loopback duplex/TCP pair: both sides derive the same S,
  the receiver matches the info hash, VC passes, and payload bytes round-trip
  encrypted in both directions.
- `prefer` falls back to plaintext against a plaintext-only listener; `require`
  refuses it; `off` refuses an inbound MSE connection.
- The two live-swarm integration tests run with `MseMode::Require`, so a
  successful download proves the live seeder and engine both completed MSE.
- The tracker URL builder advertises `supportcrypto=1` only when encryption is
  enabled.
- Transmission reverse interop with its default `preferred` encryption seeds
  from vTorrent and matches the payload (`encrypted=true`).
- Forward interop downloads from Transmission with MSE
  (`encrypted=true`).
- qBittorrent 5.3.1 in Require-encryption mode initiates MSE to the vTorrent
  seeder, and vTorrent initiates MSE to qBittorrent as a seeder; both match the
  payload (`encrypted=true`).

## 6. Non-goals

- Not a replacement for Tor/I2P anonymity (orthogonal).
- Not a new cipher (MSE/PE uses RC4 for interop).
- Not part of the current soak window.
- uTP, PEX, and tracker `crypto_flags` are separate work.

## 7. References

- `vtorrent-torrent/src/peer_wire.rs` plaintext handshake/wire.
- `docs/privacy-design.md` transport anonymity, orthogonal.
- Vuze MSE wiki and the libtorrent `pe_crypto`/`bt_peer_connection` state machine.
- `scripts/interop-transmission-seed.sh` runs the reverse interop.

## 8. Implementation and interop result

- `vtorrent-torrent/src/mse.rs` implements the initiator and receiver state
  machines, the fixed group, RC4 with the mandatory discard, and
  `Off`/`Prefer`/`Require`.
- `PeerConnection` wraps plain TCP or an MSE stream behind `PeerIo`. Inbound
  detection peeks 20 bytes; the seeder passes `SeederRegistry::info_hashes()`
  so the receiver can match `HASH("req2" + info_hash)`.
- Daemon: `--torrent-encryption <off|prefer|require>`, default `prefer`.
- Desktop: the torrent settings panel saves the mode in
  `desktop-settings.json`; `VTR_TORRENT_ENCRYPTION` is the fallback for a fresh
  profile, and the RPC endpoint can change it for the current process.
- HTTP announces add `supportcrypto=1` when encryption is enabled. UDP
  announces are unchanged.
- Transmission 4.1.5 digest
  `sha256:5965c4fa29bdc5f2da0be179e12724c80c4afce1a839fcec265d534bd414c180`
  passed both directions. Evidence:
  `docs/interop-2026-12-14-transmission.md`.
- Transmission ignores peers on loopback addresses. The reverse harness
  therefore binds and advertises the host's LAN address (override with
  `ADVERTISE_IP`). This is a test-harness constraint, not a protocol change.
- qBittorrent 5.3.1 (libtorrent 2.1.3), image digest
  `sha256:28815c59056685ecaa8a5daa56c632912093f834268f29763bb51c48600167fc`,
  passed both directions on 2026-12-15; its Require-encryption mode is the one
  that initiates MSE, while Prefer accepts plaintext on outbound. uTP and PEX
  remain follow-ups.
