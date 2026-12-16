# Chat

Status: Phase 2A implemented. Desktop clients exchange online, direct, end-to-end encrypted messages over the overlay. Phase 2B adds HTTP RPC, the daemon session, magnets, and torrent/trade threads.

## What works

- Each wallet has an independent chat identity per network: a secp256k1 contact-signing key, an X25519 Noise key, and a random history key. None derive from the wallet seed or a spending key.
- Chat is disabled by default. Enabling it requires an unlocked wallet and the same holding policy as torrent downloads: 100 VTR on public testnet and mainnet, zero on local regtest. The VTR is not spent.
- A contact code is a private `vtrchat1:` invitation that expires after 24 hours and can be rotated or revoked by disabling chat. Phase 2A codes include the overlay node ID and an endpoint when the overlay exposes one. The raw invitation token is never returned separately or logged. A changed key for an existing contact requires explicit replacement confirmation. Loopback, private, link-local, CGNAT, unspecified, multicast, broadcast, and ULA endpoints are treated as local network endpoints: the desktop shows the endpoint and requires confirmation before dialing it. Global endpoints and codes without an endpoint are allowed automatically.
- Scanning a code saves a preview. Choosing **Send request** starts the encrypted handshake and presents the token. The recipient must explicitly accept before either side can send text. Crossed requests require acceptance on both sides. Declining consumes the invitation.
- Messages use `Noise_IK_25519_ChaChaPoly_SHA256` over the existing overlay UDP sessions, with stateless nonces, a replay window, authenticated frame metadata, and bounded reassembly. There is no TCP or plaintext fallback.
- Texts are limited to 8 KiB UTF-8, split into at most 9 fragments of 960 bytes. The sender retries at 1, 2, 4, and 8 seconds with the same message ID and fresh transport nonces, then shows **Unconfirmed**. Recipients store the message and dedupe entry atomically before sending an Ack; duplicates are re-acknowledged without storing twice. Stored message history is also checked by contact and message ID after the one-hour seen-id retention expires, so a delayed retry after restart cannot duplicate history. Unconfirmed outgoing messages are re-armed once per engine restart. There are no read receipts.
- Contacts can be muted, removed, blocked, or unblocked. Blocking removes the contact and prevents re-import until unblocked; unblocking does not restore the contact. Muting suppresses notifications only.
- Presence is opt-in per accepted contact. The desktop sends an encrypted heartbeat every 30 seconds and shows the peer online while a heartbeat was received within 90 seconds. Presence is off by default, stops on block, lock, disable, or eligibility loss, and does not answer public probes.
- An optional wallet-address proof lets a user prove control of one VTR address inside an accepted conversation. The desktop prepares and displays the exact domain-separated message, the user explicitly confirms, and the wallet signs only that message. The recipient verifies the address signature and expiry and stores the verified address. Bounded seen-proof records keyed by contact, challenge, and issue time reject replays: a replayed valid proof does not update the verified timestamp or emit another event. The proof never spends VTR and never reuses the spending key as a chat key.
- New messages produce a generic in-app notice and unread badge with the contact alias only. No message body appears in notices, titles, or the `chat-unread` event. Muted contacts do not notify.
- The encrypted state lives at `<app-data>/chat/<network>/<profile-id>/state.enc`. On Unix the chat, network, and profile directories are `0700` and the state file is `0600`. The profile, request tokens, contacts, blocks, messages, dedupe records, seen-proof records, presence, and proof dates are encrypted with ChaCha20-Poly1305.

## Limits

- Up to 30 new messages per minute per accepted contact, counted in both directions against a local 60-second window. Duplicates do not count.
- Up to 50 pending incoming requests. Handshakes are limited to 10 per minute per peer and 200 per minute globally.
- Frame and byte budgets: 240 frames / 256 KiB per minute per peer; 2,000 frames / 4 MiB per minute globally. Retries count against frame and byte budgets.
- History retains 1,000 messages per contact, 10,000 total, and 16 MiB of message bodies; oldest entries are evicted first. Seen IDs are kept for one hour with 1,000 per contact and 50,000 total caps. Seen address proofs are pruned at expiry with 1,000 per contact and 10,000 total caps. Message and seen IDs are unique per contact in stored state.
- Messages and timestamps older than five minutes are rejected. Reassembly state expires after 30 seconds; handshakes after 30 seconds; idle sessions after five minutes.

## What is not available

- HTTP RPC routes and the daemon-backed chat session (Phase 2B).
- Magnet sharing, torrent discussions, and trade conversations inside chat (Phase 2B).
- Automatic outbound relay sending. Phase 2A uses direct overlay sessions; if no direct route exists, messages remain pending or unconfirmed.
- Groups, channels, offline delivery, attachments, disappearing messages, multi-device sync, and OS notifications.
- Anonymity. The overlay exposes network endpoints and traffic timing. Tor and I2P are separate transports.

## Access gate and lifecycle

The desktop checks wallet unlock and `require_vtr_holding` before every chat read and non-disable mutation, and rechecks each command, ingress event, and periodic tick. Disabling chat requires an unlocked wallet and a running node, but not the holding threshold. A zero threshold still requires an unlocked wallet. The ineligible screen also offers **Disable chat**.

The desktop public-testnet profile enables the overlay. If the overlay is unavailable, profile and network commands return an offline error; local history listing and disabling chat remain available while unlocked and eligible. On wallet lock, wallet switch, disable, eligibility loss, or overlay loss, the chat worker drops its engine, sessions, handshakes, retries, and queued network work. The UI polls chat status every two seconds, stops profile and message polling, ignores live events, and clears the QR code, contacts, conversation history, drafts, proof previews, and unread state whenever chat is not enabled or status/profile loading fails. The gate is local client policy. A modified client can skip it, and a chat recipient cannot verify the sender's balance.

## Storage and backup

The profile ID and keys live in the encrypted wallet. Back up both the wallet file and the chat directory. Restoring a wallet seed or mnemonic alone does not restore chat keys. A 2.0.0 client cannot read a version 5 wallet after chat keys are added.

Version 1 stores migrate to version 2 on load and save. Phase 1 contacts have no overlay node ID or stored invitation token; the UI asks for a fresh contact code and replacement confirmation before messaging.

If chat data exists for a different profile, including when this wallet has its own chat keys but no store for them, the client fails closed with a `chat data exists` message. Restore the wallet backup that created the data, or move the chat directory aside before creating a new identity. The client never silently replaces missing keys, creates a second profile beside existing data, or reads another profile's history.

## Manual test

1. Start two desktop clients with separate app profiles or data directories on the public testnet, unlock each wallet with at least 100 VTR, and ensure each node is running with the overlay enabled.
2. On both clients open **Chat** and enable it. Confirm each invitation QR includes its route hint and expiry.
3. Copy client B's contact code into client A. Confirm a preview appears, then choose **Send request**.
4. On client B accept the incoming request. Client A should show the contact as accepted.
5. Send a message from A. Confirm it appears as Pending, then Delivered, and arrives on B. Send a reply from B.
6. Toggle **Share online status** on one client and confirm the other shows the peer online while heartbeats arrive.
7. On A, prepare an address proof, check the displayed message, confirm it, and verify B shows the address as verified.
8. Mute the contact and send another message; confirm no notice appears on the muted side. Block and unblock the contact, then re-import a fresh code to restore the conversation.
9. Disable chat on one client; the QR and conversation should disappear and the other side should stop receiving replies. Drop below the holding threshold and confirm the ineligible notice still offers **Disable chat** and that history disappears. Lock the wallet and confirm chat reports locked and clears content until unlock.

## Related

- Design: [encrypted P2P chat for public testnet](superpowers/specs/2026-12-15-chat-design.md)
- Wire protocol: [chat wire protocol](superpowers/specs/2026-12-16-chat-wire-design.md)
- Product scope: [testnet vision, section 5](testnet-vision.md#5-encrypted-p2p-messaging)
