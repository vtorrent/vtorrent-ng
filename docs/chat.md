# Chat

Status: Phase 2A, Phase 2B-1, and Phase 2B-2 implemented. Desktop clients and the daemon/RPC server share the headless `vtorrent-chat-runtime` worker: desktop and standalone daemon clients exchange online, direct, end-to-end encrypted messages over the overlay, including torrent/trade threads and magnet cards, and authenticated HTTP RPC clients can drive the same daemon-backed chat session under `/api/v1/chat`. Phase 2B-3 outbound relay sending remains planned.

## What works

- Each wallet has an independent chat identity per network: a secp256k1 contact-signing key, an X25519 Noise key, and a random history key. None derive from the wallet seed or a spending key. Desktop chat stores them in the encrypted desktop wallet (`WalletData` v5); daemon/RPC chat stores them in the encrypted hot wallet (`HotWalletData` v3). Both hosts use the same `vtorrent-chat-runtime` worker, `ChatEngine`, store format, access gates, retries, and thread behavior.
- Chat is disabled by default. Enabling it requires an unlocked wallet and the same holding policy as torrent downloads: 100 VTR on public testnet and mainnet, zero on local regtest. The VTR is not spent.
- A contact code is a private `vtrchat1:` invitation that expires after 24 hours and can be rotated or revoked by disabling chat. Phase 2A codes include the overlay node ID and an endpoint when the overlay exposes one. The raw invitation token is never returned separately or logged. A changed key for an existing contact requires explicit replacement confirmation. Loopback, private, link-local, CGNAT, unspecified, multicast, broadcast, and ULA endpoints are treated as local network endpoints: the desktop shows the endpoint and requires confirmation before dialing it. Global endpoints and codes without an endpoint are allowed automatically.
- Scanning a code saves a preview. Choosing **Send request** starts the encrypted handshake and presents the token. The recipient must explicitly accept before either side can send text. Crossed requests require acceptance on both sides. Declining consumes the invitation.
- Messages use `Noise_IK_25519_ChaChaPoly_SHA256` over the existing overlay UDP sessions, with stateless nonces, a replay window, authenticated frame metadata, and bounded reassembly. There is no TCP or plaintext fallback.
- Texts are limited to 8 KiB UTF-8, split into at most 9 fragments of 960 bytes. The sender retries at 1, 2, 4, and 8 seconds with the same message ID and fresh transport nonces, then shows **Unconfirmed**. Recipients store the message and dedupe entry atomically before sending an Ack; duplicates are re-acknowledged without storing twice. Stored message history is also checked by contact and message ID after the one-hour seen-id retention expires, so a delayed retry after restart cannot duplicate history. Unconfirmed outgoing messages are re-armed once per engine restart. There are no read receipts.
- Torrent and public trade conversations are threads inside a contact's chat, not separate contacts or subscriptions. **Discuss** on a torrent or trade order, and **Share** on a torrent, open `/chat` with that thread preselected; the conversation still requires choosing a contact explicitly. The chat thread bar shows **Main** plus thread chips merged from stored summaries and any pending navigation thread, and selecting a chip filters messages to that thread. Thread identity uses the info hash or trade reference; names and labels are untrusted display text only, and summaries contain no message bodies.
- Structured messages carry an optional thread and/or magnet card in a versioned JSON payload on `FLAG_STRUCTURED`. Limits: thread `name`, trade `label`, and magnet `name` up to 128 UTF-8 bytes without control, bidi, or other unsafe alias characters; trade reference 1..=64 ASCII characters from `[A-Za-z0-9:_.-]`; magnet URI up to 2,048 bytes with a matching `xt=urn:btih:` hash; serialized payload up to 8,192 bytes. At least one of thread or magnet is required, empty text is allowed only with a magnet, and a torrent thread and magnet must share the same info hash. Structured messages count as one message toward the 30/minute limit; invalid structured frames are dropped silently without an Ack or storage, and plain messages remain unchanged.
- Magnet cards render locally from the claimed fields in the message: a **Claimed torrent** label, claimed name, optional claimed size, and a shortened info hash. No metadata is fetched, no magnet link is rendered, and receiving a card never adds a torrent. **Download** requires an unlocked wallet address, calls the existing `addTorrent` path so the VTR holding gate applies, shows backend errors inline, and on success offers a link to the torrents page.
- Contacts can be muted, removed, blocked, or unblocked. Blocking removes the contact and prevents re-import until unblocked; unblocking does not restore the contact. Muting suppresses notifications only.
- Presence is opt-in per accepted contact. The desktop sends an encrypted heartbeat every 30 seconds and shows the peer online while a heartbeat was received within 90 seconds. Presence is off by default, stops on block, lock, disable, or eligibility loss, and does not answer public probes.
- An optional wallet-address proof lets a user prove control of one VTR address inside an accepted conversation. The desktop prepares and displays the exact domain-separated message, the user explicitly confirms, and the wallet signs only that message. The recipient verifies the address signature and expiry and stores the verified address. Bounded seen-proof records keyed by contact, challenge, and issue time reject replays: a replayed valid proof does not update the verified timestamp or emit another event. The proof never spends VTR and never reuses the spending key as a chat key.
- New messages produce a generic in-app notice and unread badge with the contact alias only. No message body appears in notices, titles, or the `chat-unread` event. Muted contacts do not notify.
- The encrypted state lives at `<app-data>/chat/<network>/<profile-id>/state.enc`. On Unix the chat, network, and profile directories are `0700` and the state file is `0600`. The profile, request tokens, contacts, blocks, messages, dedupe records, seen-proof records, presence, and proof dates are encrypted with ChaCha20-Poly1305.

## Limits

- Up to 30 new messages per minute per accepted contact, counted in both directions against a local 60-second window. Structured thread/magnet messages count as one message. Duplicates do not count.
- Up to 50 pending incoming requests. Handshakes are limited to 10 per minute per peer and 200 per minute globally.
- Frame and byte budgets: 240 frames / 256 KiB per minute per peer; 2,000 frames / 4 MiB per minute globally. Retries count against frame and byte budgets.
- History retains 1,000 messages per contact, 10,000 total, and 16 MiB of message bodies; structured messages count their encoded JSON size against the body cap. Oldest entries are evicted first. Seen IDs are kept for one hour with 1,000 per contact and 50,000 total caps. Seen address proofs are pruned at expiry with 1,000 per contact and 10,000 total caps. Message and seen IDs are unique per contact in stored state.
- Messages and timestamps older than five minutes are rejected. Reassembly state expires after 30 seconds; handshakes after 30 seconds; idle sessions after five minutes.

## What is not available

- Automatic outbound relay sending (Phase 2B-3). Desktop and daemon chat use direct overlay sessions; if no direct route exists, messages remain pending or unconfirmed.
- Thread discovery, membership, or server-side thread state beyond local message filters and summaries. Magnet card metadata and names are unverified claims until the torrent is fetched.
- Groups, channels, offline delivery, attachments, disappearing messages, multi-device sync, and OS notifications.
- Anonymity. The overlay exposes network endpoints and traffic timing. Tor and I2P are separate transports.

## Access gate and lifecycle

The desktop checks wallet unlock and `require_vtr_holding` before every chat read and non-disable mutation, and rechecks each command, ingress event, and periodic tick. Disabling chat requires an unlocked wallet and a running node, but not the holding threshold. A zero threshold still requires an unlocked wallet. The ineligible screen also offers **Disable chat**.

The desktop public-testnet profile enables the overlay. The daemon enables the overlay on the public-testnet profile and on mainnet or legacy `--testnet` profiles unless `--isolated` is set; regtest is isolated with the overlay disabled for local-only chat. The daemon starts the shared runtime on every profile, mapping public testnet and legacy testnet to the testnet chat network, regtest to regtest, and mainnet to mainnet. The desktop also installs its shared runtime handle in the in-process RPC state so desktop `/api/v1/chat` routes use the desktop wallet and host.

If the overlay is unavailable, profile and network commands return an offline error; local history listing, thread summaries, and disabling chat remain available while unlocked and eligible. On wallet lock, wallet switch, import overwrite, disable, eligibility loss, or overlay loss, the chat worker drops its engine, sessions, handshakes, retries, and queued network work. The desktop UI polls chat status every two seconds, stops profile and message polling, ignores live events, and clears the QR code, contacts, conversation history, drafts, proof previews, and unread state whenever chat is not enabled or status/profile loading fails. RPC clients poll status and history and must discard cached chat data on the same access transitions. The gate is local client policy. A modified client can skip it, and a chat recipient cannot verify the sender's balance.

## Storage and backup

The profile ID and keys live in the encrypted wallet. Back up both the wallet file and the chat directory. Restoring a wallet seed or mnemonic alone does not restore chat keys. A 2.0.0 client cannot read a version 5 desktop wallet after chat keys are added, and an older daemon that only understands hot-wallet payload versions 1 and 2 cannot unlock a version 3 `wallet.json`. A new hot-wallet import always writes v3. Any successful authenticated verification of an existing v1/v2 JSON payload (unlock, import overwrite, or another authenticated wallet operation such as send or swap) upgrades it to v3 and persists that migration, and RPC chat-secret persistence writes v3. Existing v1/v2 JSON hot wallets remain readable by current binaries, but any v3 write makes the file unreadable to older v1/v2-only daemons even before chat secrets are added. Importing a hot wallet with overwrite clears the in-memory chat secrets and passphrase, drops the runtime engine, and leaves any existing chat store subject to the same orphan-profile fail-closed check.

The store is version 3. Version 2 stores migrate by bumping the version and preserving all data. Version 1 stores use the conservative migration: contacts, blocks, and the invitation are preserved, contacts are marked unready, and old message/seen/proof data is cleared. Phase 2A clients reject and silently drop structured frames with the unknown flag bit rather than render thread/magnet messages, but plain messages remain compatible. Phase 1 contacts have no overlay node ID or stored invitation token; the UI asks for a fresh contact code and replacement confirmation before messaging.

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
9. On the torrents page, open **Share** on a completed or active torrent. Confirm chat opens with the torrent thread pending and a claimed magnet draft preview (name, optional size, shortened hash; no `magnet:?` text). Confirm no contact conversation is selected until a contact is chosen explicitly. Send the draft with empty or non-empty text; confirm the message appears in the torrent thread on the sender and receiver and the receiver shows a magnet card with claimed fields and no magnet link.
10. On the receiver's magnet card, confirm **Download** is disabled without an unlocked wallet address and shows the unlock reason. With a funded unlocked wallet click **Download** and confirm the torrent is added through the normal holding gate (or shows the gate/backend error inline when refused or already added). Confirm receiving the card did not add the torrent automatically.
11. Open **Discuss** on a torrent and **Discuss** on a trade order (order book and my orders). Confirm `/chat` opens the corresponding torrent or trade thread, thread chips filter Main/thread history, labels are display-only, and messages sent in a thread stay in that thread.
12. Open chat with a pending torrent/trade thread and magnet draft, then disable chat or lose eligibility; confirm the thread bar, chips, pending thread, magnet draft, magnet cards, and history disappear and do not return after re-enabling (chat returns to Main with no pending thread/magnet). Repeat with wallet lock and profile polling failure, confirming cached content clears until access returns.
13. Disable chat on one client; the QR and conversation should disappear and the other side should stop receiving replies. Drop below the holding threshold and confirm the ineligible notice still offers **Disable chat** and that history disappears. Lock the wallet and confirm chat reports locked and clears content until unlock.

### Daemon and HTTP RPC manual test

Start two public-testnet daemons with separate data directories, RPC ports, and P2P listen ports, for example `--public-testnet --data-dir <dir> --rpc-addr 127.0.0.1:22525 --listen 127.0.0.1:22526` and `22527`/`22528`. When an API key is configured, send `-H "X-Api-Key: $KEY"` on every request; add `-H 'Content-Type: application/json'` for POST bodies. Set `A` and `B` to the two base URLs and fund each wallet to at least 100 VTR.

1. Import and unlock each hot wallet, then confirm status:
   ```bash
   curl -s -X POST "$A/api/v1/wallet/import" -H 'Content-Type: application/json' \
     -d '{"wif":"<wif>","passphrase":"<pass>"}'
   curl -s -X POST "$A/api/v1/wallet/unlock" -H 'Content-Type: application/json' \
     -d '{"passphrase":"<pass>","timeout_seconds":300}'
   curl -s "$A/api/v1/chat/status"
   ```
   Status should report `disabled` (not `locked` or `ineligible`). With chat disabled, `POST /api/v1/chat/profile` returns 400.
2. Enable chat on both daemons with `POST /api/v1/chat/enable`. Each response is a `ChatProfile` containing `qr`, `signing_key`, `overlay_node_id`, and `endpoint`; `GET /api/v1/chat/status` should now report `enabled`. Treat the QR as a private invitation.
3. Import B's `qr` on A via `POST /api/v1/chat/contacts/import` with `{"qr":"<B qr>","alias":"b"}`. If the endpoint is local/private, confirm it with `POST /api/v1/chat/contacts/confirm-endpoint` and `{"signing_key":"<B signing_key>"}`. Start the request on A with `POST /api/v1/chat/contacts/request` and `{"signing_key":"<B signing_key>"}`. On B, fetch `GET /api/v1/chat/profile`, accept A with `POST /api/v1/chat/contacts/accept` and `{"signing_key":"<A signing_key>"}`. Both profiles should show the contact as accepted.
4. Send a plain text message from A with `POST /api/v1/chat/messages/send` and `{"signing_key":"<B signing_key>","body":"hello"}`. Confirm B receives it via `POST /api/v1/chat/messages/list` and that B can reply.
5. Send a structured torrent/magnet message from A with `POST /api/v1/chat/messages/send`:
   ```json
   {
     "signing_key": "<B signing_key>",
     "body": "",
     "thread": {"kind": "torrent", "info_hash": "<40 lowercase hex>", "name": "Example"},
     "magnet": {
       "info_hash": "<40 lowercase hex>",
       "name": "Example",
       "total_size": 12345,
       "magnet": "magnet:?xt=urn:btih:<40 lowercase hex>&dn=Example"
     }
   }
   ```
   On B call `POST /api/v1/chat/messages/list` with `{"signing_key":"<A signing_key>","limit":50,"filter":{"scope":"thread","thread":{"kind":"torrent","info_hash":"<40 lowercase hex>"}}}` and `POST /api/v1/chat/threads/list`. Confirm the stored message has `thread` and `magnet` fields and the thread summary contains no message body. Confirm no download, trade, or payment happens over chat RPC; downloading requires a separate holding-gated torrent add call.
6. Lock A with `POST /api/v1/wallet/lock`. `GET /api/v1/chat/status` should report `locked`, and chat list/profile/mutation calls should return 403 until unlock. Unlock A again and confirm status returns. Drop a wallet below the holding threshold: status reports `ineligible`, non-disable chat operations return 400, and `POST /api/v1/chat/disable` still succeeds while unlocked. While disabled, profile and message mutations return 400 and status reports `disabled`.
7. On an existing enabled profile with local history, make the overlay unavailable (for example stop the overlay or run a testnet profile with `--isolated` against the same chat store). Confirm `POST /api/v1/chat/messages/list` and `POST /api/v1/chat/threads/list` still return local history and `POST /api/v1/chat/disable` works while unlocked and eligible, while enable/network operations return 400 `chat is offline/unavailable`. On isolated regtest, enable and network operations return the same offline error because the runtime has no overlay route; local list/thread calls succeed only when a previously enabled store and secrets exist for the regtest network.

## Related

- Design: [encrypted P2P chat for public testnet](superpowers/specs/2026-12-15-chat-design.md)
- Wire protocol: [chat wire protocol](superpowers/specs/2026-12-16-chat-wire-design.md)
- Product scope: [testnet vision, section 5](testnet-vision.md#5-encrypted-p2p-messaging)
