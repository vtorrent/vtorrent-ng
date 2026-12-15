# Encrypted P2P Chat — Design

Status: DRAFT for product/security review (no consensus change)
Scope: new chat subsystem, `vtorrent-overlay` integration, RPC, Tauri, UI.
Dependency: the 100 VTR holding gate described in `docs/testnet-vision.md` §5.

## 1. Goal and MVP boundary

Ship **one-to-one, online, end-to-end encrypted text messages** with:

- Contact QR exchange and contact requests.
- Blocking and muting.
- Delivery acknowledgements and duplicate/replay rejection.
- Local encrypted history and a contact list.
- The existing 100 VTR holding gate for using chat.
- No messages on chain and no public chat directory.

Out of MVP scope: groups, channels, offline store-and-forward, attachments,
magnet sharing inside chat, disappearing messages, multi-device sync, and
moderation/reporting. These are follow-ups, not reasons to delay the MVP.

## 2. Transport: reuse the encrypted overlay

`vtorrent-overlay` already provides authenticated X25519 + ML-KEM-768 +
ChaCha20-Poly1305 UDP packets with hole punching and relay fallback
(`Overlay::send`, `OverlayEvent::DataReceived`). Chat must not add a second
transport or a hand-rolled cipher.

Add a **chat service tag** to the overlay application protocol:

- The node already decodes `DataReceived` payloads as `NetMessage` and feeds
  them to the overlay ingress. Add a `"chat"` `NetMessage` command carrying a
  `bincode` `ChatEnvelope`.
- The node dispatches `"chat"` payloads to the chat service instead of the
  chain sync handler.
- The chat service sends with `Overlay::send(node_id, encoded_net_message)`;
  the overlay performs the actual encryption.
- Direct TCP P2P connections are **not** used for chat: they are not
  end-to-end encrypted, and contacts may not be chain peers.
- If the overlay is disabled (`--isolated`, local regtest, or `--no-overlay`),
  chat reports unavailable rather than falling back to plaintext.

This keeps the chat payload inside a transport that is already reviewed and
tested for hole punching, relay fallback, and encryption.

## 3. Identity and contact QR

### 3.1 Keys

- **Chat transport identity:** the overlay's persistent X25519 node key
  (`OverlayConfig.key_file`). Its public key is the overlay node ID.
- **Wallet binding:** a signature by the wallet spending key over a
  domain-separated string:

  ```text
  vtorrent-chat-identity-v1
  <wallet-address>
  <overlay-node-id-hex>
  <issued-at-unix>
  ```

  The signature uses `vtorrent_core::message::sign_message` (already
  domain-separated from transaction signatures). The spending key signs only
  this binding; it is never used as the chat encryption key.
- **No key reuse:** the overlay X25519 key encrypts transport traffic; the
  wallet key proves ownership of the address. The chat history key is derived
  separately (§5).

### 3.2 QR / contact string

```text
vtrchat1:<address>:<node-id-hex>:<issued-at>:<signature-base64>:<endpoint?>
```

`endpoint` is optional `ip:port` (or `[v6]:port`) for LAN/direct use. When it
is absent, the chat service can ask the overlay registry/DHT for the node ID.
Parsing must validate every field, the address network prefix, the node ID
length, and the signature; a tampered QR must fail verification.

A contact request is the first `ChatEnvelope` from an unknown address/node.
The recipient sees the signed identity, can accept or block, and the request
counts toward the unknown-request cap.

## 4. Chat envelope

```text
ChatEnvelope {
  version: u8,              // 1
  from_address: String,     // V...
  to_address: String,       // V...
  from_node_id: [u8; 32],
  message_id: [u8; 16],     // random
  timestamp: u64,           // Unix seconds
  kind: Message | Ack | Request,
  body: String,             // <= 8 KiB UTF-8
  identity_issued_at: u64,
  identity_signature: String,
}
```

- Bincode-encoded as the `"chat"` `NetMessage` payload.
- The overlay authenticates the sender's node ID; the envelope's
  `from_node_id` must match it.
- The wallet binding signature in the envelope (or the contact profile) must
  verify for `from_address` and `from_node_id`.
- **Replay/duplicate:** keep a bounded set of seen `message_id`s per contact;
  reject timestamps outside ±5 minutes of local time; reject a second
  message with the same ID. Acks reference the original message ID.
- **Size/rate:** reject bodies over 8 KiB, unknown senders beyond one pending
  request, and more than 30 messages/minute per contact. The transport also
  has its own packet limits.
- **Ack:** recipient sends `kind: Ack` after persisting the message. The
  sender marks the message delivered on ack. No read receipts in the MVP.

## 5. Local storage

`<data-dir>/chat/`:

- `profile.json` — wallet binding, contact list (address, node ID, alias,
  endpoint, accepted/blocked/muted), unknown requests, settings.
- `messages.enc` — encrypted message history.

Encryption:

- Derive a 32-byte history key with a domain-separated SHA-256/HKDF over the
  unlocked wallet's private key, for example
  `SHA256("vtorrent-chat-history-v1" || WIF)`. Do not persist the derived key;
  zeroize it on lock/drop.
- Encrypt the serialized history with ChaCha20-Poly1305 using a random
  96-bit nonce per write; store `{nonce, ciphertext}`. Atomic write (temp +
  rename) with `0600` permissions.
- Chat requires an unlocked wallet, which the holding check already needs.
  Locking the wallet makes the chat page show locked and stops the service.
- Bound storage: 1,000 messages per contact, 10,000 total, oldest evicted
  first. Contacts and blocks are bounded separately.
- Profile data (addresses, aliases) is stored in the same encrypted history
  file or a separately encrypted profile; do not leave message text or
  contact graphs in plaintext.

## 6. Access gate

Reuse `vtorrent_rpc::handlers::wallet::require_vtr_holding(state, "Using chat")`
before:

- Opening the chat page/API.
- Sending a message.
- Accepting a contact request.

The recipient does not need to prove the sender's balance: the local client
cannot verify a third party's holding without a signed balance proof, and the
vision explicitly says recipients do not need the sender's balance. Unknown
requests are rate-limited and blockable. The gate counts confirmed spendable,
staked, and registered cold-stake VTR exactly like torrent downloads
(`docs/torrent-status.md`), with the minimum holding age.

Chat does not spend VTR.

## 7. API and desktop

RPC (all gated except `status`):

| Method | Path | Purpose |
|---|---|---|
| GET | `/api/v1/chat/status` | overlay availability, node ID, pending requests, gate state |
| GET | `/api/v1/chat/profile` | identity QR, contacts, blocks, requests |
| POST | `/api/v1/chat/contacts` | add/accept/block/mute a contact |
| GET | `/api/v1/chat/messages?address=` | bounded conversation history |
| POST | `/api/v1/chat/send` | send a text message |
| POST | `/api/v1/chat/block` | block/unblock an address or node ID |

Tauri commands mirror these for the desktop. The chat service owns the
overlay send handle and receives `"chat"` messages from the node's overlay
event loop; the RPC state holds a `ChatHandle` with an mpsc sender and a
shared status/profile store.

Desktop:

- New **Chat** destination in the sidebar and a protected route.
- Contact list with unread/request badges, conversation view, delivery
  ticks, block/mute controls.
- **My QR** panel (copy/export) and **Add contact** QR paste/scan flow.
- Offline/overlay-disabled, wallet-locked, and below-holding notices.
- No plaintext logging of message bodies.

## 8. Security and privacy position

- Transport confidentiality/integrity comes from the overlay's X25519 +
  ML-KEM-768 + ChaCha20-Poly1305, not from chat code.
- The wallet binding is a signature, not a new key exchange. A stolen chat
  history file without the wallet key is unreadable.
- Online-only messages mean traffic analysis can observe that two overlay
  node IDs exchange packets. Do not claim anonymity; use Tor/I2P
  (`docs/privacy-design.md`) when that matters.
- The recipient learns the sender's wallet address only after the signed
  request; presence is opt-in because the overlay is only started when the
  node runs.
- No message content, contact list, or chat metadata is put on chain.
- Denial-of-service: per-contact rate limits, request cap, size cap, bounded
  history, and the existing overlay relay limits.
- The 100 VTR gate is a local policy, not a cryptographic proof to the peer.

## 9. Tests

- Identity binding: sign/verify a QR; wrong address, wrong node ID, tampered
  timestamp, and malformed QR fail.
- Envelope: encode/decode; oversize body; unknown version; node-ID mismatch;
  duplicate message ID; stale timestamp; ack round-trip.
- Store: encrypt/write/reload with the same wallet key; wrong key fails;
  per-contact and total caps evict oldest; 0600 and atomic write.
- Overlay integration: two local overlay instances connect over loopback,
  exchange a `"chat"` `NetMessage`, receive the ack, and persist both sides.
- Blocking: a blocked sender is dropped before storage; unblocking restores.
- Holding gate: send/read/accept fail below 100 VTR and succeed after a
  confirmed qualifying output; lock makes chat unavailable.
- RPC/Tauri: status, profile, send, messages, block; unknown request cap.
- UI: contact request, conversation send, delivery tick, block, QR panel,
  gate/offline/locked states.

## 10. Phased delivery

1. **Local foundation:** chat identity binding, QR codec, encrypted profile
   and history, RPC/Tauri skeleton, Chat page shell. No network yet.
2. **Overlay service:** `"chat"` NetMessage dispatch, send/receive, acks,
   replay/size/rate limits, two-node loopback test.
3. **Contacts and safety:** requests, accept/block/mute, unknown-request cap,
   holding gate, UI polish.
4. **Testnet evidence:** two independent desktops exchange messages over the
   overlay, block/recover, restart and unlock, and a message survives a
   wallet lock/unlock cycle; add to the testnet acceptance journey.

## 11. Open decisions for review

1. Reuse the overlay transport (recommended) or add a dedicated Noise TCP
   listener with its own port mapping?
2. Derive the history key from the wallet key (recommended; locked chat) or
   from the overlay key (chat readable while the wallet is locked)?
3. Store the profile encrypted with the history key, or keep only contacts
   plaintext for pre-unlock UI? (Recommend encrypted; show a locked state.)
4. Include the optional endpoint in the QR, or rely only on overlay
   rendezvous/DHT for contact discovery?
5. MVP message size 8 KiB, rate 30/minute, history caps 1,000/contact and
   10,000 total — acceptable defaults?
6. Is “online only, no offline delivery” acceptable for the first public
   testnet, with store-and-forward as a follow-up?

## 12. References

- `vtorrent-overlay/src/overlay.rs` — `Overlay::send`, `DataReceived`, relay.
- `vtorrent-overlay/src/crypto.rs` — X25519 + ML-KEM + ChaCha20 transport.
- `vtorrent-core/src/message.rs` — domain-separated wallet signatures.
- `vtorrent-rpc/src/handlers/wallet.rs` — `require_vtr_holding` gate.
- `docs/testnet-vision.md` §5 — messaging requirements.
- `docs/privacy-design.md` — anonymity is orthogonal (Tor/I2P).
