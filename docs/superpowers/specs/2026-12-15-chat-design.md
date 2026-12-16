# Encrypted P2P chat for public testnet

Approved 2026-12-15. Phase 1 local foundation and Phase 2A desktop messaging are implemented from
[the foundation plan](../plans/2026-12-15-chat-foundation.md) and
[the messaging plan](../plans/2026-12-16-chat-messaging.md). Phase 2B-1 desktop
threads/magnets and Phase 2B-2 shared runtime plus HTTP RPC/daemon chat are
implemented; Phase 2B-3 outbound relay sending remains pending.
See [the chat wire protocol](2026-12-16-chat-wire-design.md) and [chat status](../../chat.md).
This supersedes the wallet-address contact format in `d14e280d`. See [testnet vision, section 5](../../testnet-vision.md#5-encrypted-p2p-messaging).

## Scope and approaches

Two online users can exchange private messages without paying, revealing a wallet address,
or publishing a contact directory. Chat uses no blockchain records or consensus changes.
Keep groups, public channels, offline delivery, file transfers, and device sync for later.

The selected approach runs Noise between chat identities over `vtorrent-overlay`.
Overlay encryption alone ties contacts to a node key and its lifecycle. A separate TCP
listener adds another port and NAT setup. Noise over the existing overlay keeps independent
keys and reuses connectivity, at the cost of handling datagram loss and reordering.
Direct peers can see network endpoints. Relays can observe timing, size, and routing IDs.
Do not promise anonymity, post-quantum chat authentication, or automatic relay fallback.

## Access and lifecycle

Chat starts disabled. Enabling it requires an unlocked wallet and the shared
`require_vtr_holding` policy in `vtorrent-rpc/src/handlers/wallet.rs`. Check unlock
separately even when the configured threshold is zero. Public testnet requires 100 VTR
of qualifying holdings under the same age and pending-spend rules as downloads.
Never send a balance proof or charge for a message. This is local client policy.

One Rust service owns a wallet and network scoped session. Check access before opening
history, exporting a contact, accepting, sending, receiving, or acknowledging. Recheck on
balance changes and periodically while active. On lock, wallet switch, disable, or loss
of eligibility, invalidate the session generation, cancel retries, drop queued work,
clear UI caches and notifications, and erase active secrets. Reject stale completions.
Require a fresh check before resuming. Always allow disabling chat while the wallet is
unlocked, even when the holding threshold is no longer met. A locked wallet already stops
chat and cannot decrypt the store; unlock it to disable or rotate. An unavailable overlay
disables network operations but eligible users can still read local history.

## Keys, contacts, and privacy

Generate random, independent X25519 Noise, secp256k1 contact-signing, and 256-bit history
keys in Rust. Store per-network secrets in an optional, defaulted field of encrypted
`WalletData` in `vtorrent-wallet/src/wallet.rs`. Save the wallet before advertising an
identity or writing history. Never derive chat keys from a WIF, mnemonic, or overlay key.

Contact signing uses secp256k1 rather than Ed25519. The 2.0.1 audit gate permits only
x25519-dalek as a curve25519-dalek consumer, and RUSTSEC-2026-0620 names ed25519-dalek
as affected. A separate secp256k1 key keeps chat identity independent from the wallet
without adding that dependency.

Keep secret buffers zeroizing and out of debug output, RPC, and JavaScript. A new encrypted
wallet backup and the encrypted chat store are both needed to restore chats. A seed alone
cannot recover these keys. Never silently replace missing keys or unreadable history.

Use `vtrchat1:` plus unpadded base64url of a canonical, signed binary record. Sign the
domain `vtorrent-chat-contact-v1` and the entire record: version, network identifier,
signing public key, Noise public key, overlay node ID, issue and expiry times, a random
single-use 256-bit invitation token, and an
optional tagged numeric endpoint including port. Phase 2 contact codes include the
overlay node ID and an endpoint when the overlay exposes one. Phase 1 contacts without a
route need a fresh code and replacement confirmation. Bound input before decoding. Reject
noncanonical encodings, trailing data, expired or wrong-network records, invalid keys,
and invalid signatures. Share an endpoint only by explicit choice. Do not dial on scan.
Require confirmation for LAN endpoints. Without a known route, show unavailable and
offer a fresh QR. Treat the QR as a private invitation. Allow revocation and expire it
after 24 hours. Do not assume the DHT resolves arbitrary contact IDs.

Key contacts by signing public key. Show a fingerprint of the network and both chat
public keys for independent comparison. Treat the active invitation QR as a bearer secret:
show it only in the local UI for sharing, never log it, and never return the raw token
separately. A self-signature cannot prove who supplied a QR.
Pin accepted keys. Require explicit reverification for changed keys. Accept newer signed
route updates only for the pinned identity. Never merge contacts by name or wallet address.
For testnet, offer an optional proof of control of one selected VTR address inside an
accepted session. Show the address, recipient, and expiry before each signing approval.
Use the existing wallet message signer with a chat-specific domain, both chat identities,
address, network, recipient challenge, and expiry. This proves neither balance nor control
of other addresses. Never include the proof in ordinary messages.

Presence defaults off. Users may enable it separately for each accepted contact.
Send encrypted online heartbeats only to those contacts during an active session.
Expire the indicator after 90 seconds without a heartbeat. Stop on revocation, blocking,
lock, or loss of eligibility. Never publish last-seen times or answer public probes. No read
receipts. Warn that sending messages and delivery receipts reveals activity.

## Sessions and delivery

Proposed wire choices for protocol review before network release:

1. In `vtorrent-node/src/node/mod.rs`, route a bounded `chat` command from decoded
   `OverlayEvent::DataReceived` to a dedicated bounded queue before chain dispatch.
   Preserve the authenticated source node ID. Reject this command on TCP. Never block
   chain processing on chat storage or a full queue. Use `Overlay::send` for a connected
   peer. The current `send_data` sends directly. Prove relay sending separately.
2. Use `snow` 0.10.3 with `Noise_IK_25519_ChaChaPoly_SHA256` and a custom
   `CryptoResolver` over the audited X25519, ChaCha20-Poly1305, SHA-256, and RNG
   primitives. Do not enable snow's default resolver or its curve25519 feature; see
   [the wire protocol](2026-12-16-chat-wire-design.md). The QR supplies the pinned
   responder key. Bind protocol version, network, session ID and
   ordered overlay IDs in the prologue. Exchange signed records inside encrypted handshake
   payloads without redistributing invitation tokens. Use a separate signed identity
   record without a token for this exchange. An unknown initiator presents the token
   inside the encrypted first payload. Before responding, validate the source route,
   static key, signed identity, and either a valid invitation or a pinned contact.
   Silently drop unauthorized attempts. Atomically bind a redeemed token to the pending
   requester and allow idempotent retries only for that request. Never send
   application data before mutual authentication. Cache exact handshake responses for
   bounded retransmission. Expire incomplete sessions and negotiate fresh keys on restart.
3. Use Noise stateless transport with a unique monotonic nonce per direction and session.
   Reject counter exhaustion. Track authenticated nonces with a bounded replay window.
   Authenticate frame metadata including session, kind, recipient, random 128-bit message
   ID, timestamp, fragment index and count. Cap the entire UDP payload at 1,200 bytes
   including overlay and relay overhead. Limit UTF-8 text to 8 KiB after reassembly.
   Reject conflicting fragments, excessive counts, stale timestamps beyond five minutes,
   and oversized lengths before allocation. Bound partial assemblies by time, bytes,
   and count per peer and globally. Never display partial text.
4. Commit the message and deduplication record atomically before sending an encrypted
   delivery acknowledgement. Match receipts to the authenticated contact and pending ID.
   Retry with the same message ID and fresh transport nonces after 1, 2, 4, and 8 seconds.
   Re-acknowledge an authenticated duplicate without storing or notifying twice. Persist
   deduplication through the entire timestamp window, including clock skew and restarts.
   Show unconfirmed on timeout or restart. Never claim that a missing receipt proves loss.

Scanning only previews a contact. Choosing **Send request** authorizes the recipient
locally. The recipient must explicitly accept before either side can exchange text.
Send an authenticated acceptance and persist both decisions. Crossed requests require
explicit acceptance on each side. Declining consumes the invitation and clears the
request. Blocking overrides all states. Unblocking never restores consent automatically.
Invited peers may submit one bounded request per identity, without a message body.
Cap the inbox at 50 requests. Limit handshakes and requests by route and globally before
expensive work. Limit accepted contacts to 30 new messages per minute each. Apply separate
frame and byte budgets including retries. Drop blocked traffic before storage or receipts.
Muting suppresses notifications only. Default to generic notifications without previews.

## Storage and interfaces

Use a transactional store under `<data-dir>/chat/<network>/<random-profile-id>/`.
Encrypt contacts, requests, blocks, settings, conversation context, receipts, and history
with ChaCha20-Poly1305 and a fresh random 96-bit nonce per write. Authenticate schema,
profile, network, record type, and opaque record ID. Keep indexes and journals free of
plaintext contacts and content. Use owner-only directories and files. Retain the newest
1,000 messages per contact and 10,000 overall. Do not evict active replay protection.

Authenticated RPC under `/api/v1/chat` and Tauri call the same service. Status can report
locked, ineligible, disabled, offline, or ready without exposing identifiers or counts.
Provide enable, disable, profile, contact request, accept, block, unblock, mute, paginated
history, send, and delivery updates. Keep message bodies and contact records out of URLs,
logs, and analytics. Restrict plaintext API data to local trusted callers.

Phase 1 implements the Tauri surface only. Phase 2A delivers desktop messaging. HTTP RPC
needs a wallet-backed daemon chat session and is Phase 2B.

The protected Chat page provides QR export and import, verification, requests, contacts,
conversation history, delivery state, and safety controls. Treat all content as untrusted
text. Render magnet cards with claimed name and size when available. Only an explicit
download action enters the normal gated torrent flow. Never fetch metadata on receipt.
Torrent discussions and trade conversations are direct threads keyed by an info hash or
public trade reference. Never include swap secrets or trigger payments from chat.

## Delivery and acceptance

1. **Local security.** Test old wallet loading, backup and restore, passphrase changes,
   wrong keys, tampering, interrupted writes, retention, cross-profile isolation, lock
   races, and qualifying balances below and at 100 VTR. Test zero-threshold locked wallets.
2. **Network.** Freeze wire encodings, resource budgets and test vectors after protocol
   review. Verify two independent clients, changed keys, altered QR endpoints, replay,
   reordering, loss of the first receipt, restart, maximum-size text and queue saturation.
   Verify no plaintext on the wire and no TCP fallback. Exercise real NAT and forced relay
   paths separately. Record unsupported routes as unavailable.
3. **Desktop.** Exercise both APIs and the complete contact journey, including explicit
   acceptance, crossed requests, mute, block, lock, unlock, balance loss, and privacy
   defaults. Verify silence for missing, revoked, expired, or reused invitations. Check
   heartbeat expiry, per-contact revocation, and rejection of replayed address proofs.
4. **Integration.** Test magnet consent, torrent and trade thread isolation, and absence
   of implicit network or financial actions. Record independent desktop evidence before
   starting the feature-complete 168-hour soak.

The builder chooses the storage engine, internal module layout, and UI styling. Security
review of the concrete protocol and implementation remains a release requirement.
