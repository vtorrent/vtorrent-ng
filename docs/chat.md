# Chat

Status: Phase 2A, Phase 2B-1, Phase 2B-2, and Phase 2B-3 implemented. Desktop clients and the daemon/RPC server share the headless `vtorrent-chat-runtime` worker: desktop and standalone daemon clients exchange online, direct-first, end-to-end encrypted messages over the overlay, with best-effort relay through up to 3 directly connected mutual peers when direct sending fails, including torrent/trade threads and magnet cards. Authenticated HTTP RPC clients can drive the same daemon-backed chat session under `/api/v1/chat`.

## What works

- Each wallet has an independent chat identity per network: a secp256k1 contact-signing key, an X25519 Noise key, and a random history key. None derive from the wallet seed or a spending key. Desktop chat stores them in the encrypted desktop wallet (`WalletData` v5); daemon/RPC chat stores them in the encrypted hot wallet (`HotWalletData` v3). Both hosts use the same `vtorrent-chat-runtime` worker, `ChatEngine`, store format, access gates, retries, and thread behavior.
- Chat is disabled by default. Enabling it requires an unlocked wallet and the same holding policy as torrent downloads. The desktop defaults to 100 VTR held for one hour on public testnet, 100 VTR held for 24 hours on mainnet, and zero on local regtest. The daemon defaults to 100 VTR held for one hour. Enabling chat does not spend the VTR.
- A contact code is a private `vtrchat1:` invitation that expires after 24 hours and can be rotated or revoked by disabling chat. Phase 2A codes include the overlay node ID and an endpoint when the overlay exposes one. The raw invitation token is never returned separately or logged. A changed key for an existing contact requires explicit replacement confirmation. Loopback, private, link-local, CGNAT, unspecified, multicast, broadcast, and ULA endpoints are local network endpoints. The desktop shows the address for confirmation. [Local address approval](#local-address-approval) applies to the exact IP and port.
- Scanning a code saves a preview. Choosing **Send request** starts the encrypted handshake and presents the token. The recipient must explicitly accept before either side can send text. Crossed requests require acceptance on both sides. Declining consumes the invitation.
- Messages use `Noise_IK_25519_ChaChaPoly_SHA256` over the existing overlay UDP sessions, with stateless nonces, a replay window, authenticated frame metadata, and bounded reassembly. There is no TCP or plaintext fallback.
- Sending is direct-first. When direct connect or send fails, the worker submits the same raw encrypted chat frame to the overlay for best-effort relay through up to 3 directly connected mutual overlay peers. Relay packets are at most 1,164 bytes (a 1-byte tag, 32-byte target or source node ID, and raw chat frame of at most 1,131 bytes) within the 1,200-byte overlay UDP budget; the chat wire format itself is unchanged. A recipient learns a reply route from accepted forwarded frames, caches it for 10 minutes with at most 1,024 routes, and clears a matching route on decline. An overlay that is running forwards chat relay requests by default between active sessions only: there is no store-and-forward, offline queue, or forwarding to disconnected peers. Per-peer and global relay quotas are 2,000 frames / 4 MiB per peer per minute and 8,000 frames / 16 MiB globally per minute, enforced separately for requests and forwards, with up to 1,024 tracked quota peers. Relays see the encrypted chat frames plus source, target, timing, and size metadata; they do not see plaintext, contacts, invitation tokens, thread or magnet content, or chat keys, but they can drop, delay, or correlate traffic and provide no anonymity.
- Only an authenticated acknowledgment (Ack) from the recipient marks a message **Delivered**. If the local UDP send succeeds, the worker skips the relay even when a connection refresh failed. A stale connection can accept a send that never reaches the recipient. Direct and relayed messages follow the same retry schedule.
- Texts are limited to 8 KiB UTF-8, split into at most 9 fragments of 960 bytes. The sender waits 1, 2, 4, then 8 seconds between attempts. Each retry uses the same message ID and fresh transport nonces. Without an Ack, the sender shows **Unconfirmed** after the fourth retry. Recipients store the message and dedupe entry atomically before sending an Ack; duplicates are re-acknowledged without storing twice. Stored message history is also checked by contact and message ID after the one-hour seen-id retention expires, so a delayed retry after restart cannot duplicate history. Unconfirmed outgoing messages are re-armed once per engine restart. There are no read receipts.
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
- Relay forwarding budgets: 2,000 frames / 4 MiB per minute per active session and 8,000 frames / 16 MiB per minute globally, enforced separately for relay requests and forwarded frames, with at most 1,024 tracked quota peers and 1,024 cached reply routes.
- History retains 1,000 messages per contact, 10,000 total, and 16 MiB of message bodies; structured messages count their encoded JSON size against the body cap. Oldest entries are evicted first. Seen IDs are kept for one hour with 1,000 per contact and 50,000 total caps. Seen address proofs are pruned at expiry with 1,000 per contact and 10,000 total caps. Message and seen IDs are unique per contact in stored state.
- Messages and timestamps older than five minutes are rejected. Reassembly state expires after 30 seconds, handshakes after 30 seconds, and idle sessions after five minutes. Chat keeps incomplete fragments separate for each peer, session, and message ID. A full retry can complete in a new session even if an old fragment remains. Chat can reorder authenticated fragments that reach it. The overlay still drops UDP packets below its highest accepted counter.

## What is not available

- Store-and-forward or offline delivery through relays. Relay sending is best effort and needs an active path through directly connected mutual peers; relays can drop, delay, or correlate frames, do not confirm delivery, and are not anonymous.
- Thread discovery, membership, or server-side thread state beyond local message filters and summaries. Magnet card metadata and names are unverified claims until the torrent is fetched.
- Groups, channels, offline delivery, attachments, disappearing messages, multi-device sync, and OS notifications.
- Anonymity. The overlay exposes network endpoints and traffic timing. Tor and I2P are separate transports.

## Access gate and lifecycle

The desktop checks wallet unlock and `require_vtr_holding` before every chat read and non-disable mutation, and rechecks each command, ingress event, and periodic tick. Disabling chat requires an unlocked wallet and a running node, but not the holding threshold. A zero threshold still requires an unlocked wallet. The ineligible screen also offers **Disable chat**.

The desktop public-testnet profile enables the overlay. The daemon enables the overlay on the public-testnet profile and on mainnet or legacy `--testnet` profiles unless `--isolated` is set; regtest is isolated with the overlay disabled for local-only chat. The daemon starts the shared runtime on every profile, mapping public testnet and legacy testnet to the testnet chat network, regtest to regtest, and mainnet to mainnet. The desktop also installs its shared runtime handle in the in-process RPC state so desktop `/api/v1/chat` routes use the desktop wallet and host.

If the overlay is unavailable, profile and network commands return an offline error; local history listing, thread summaries, and disabling chat remain available while unlocked and eligible. On wallet lock, wallet switch, import overwrite, disable, eligibility loss, or overlay loss, the chat worker drops its engine, sessions, handshakes, retries, and queued network work. The desktop UI polls chat status every two seconds, stops profile and message polling, ignores live events, and clears the QR code, contacts, conversation history, drafts, proof previews, and unread state whenever chat is not enabled or status/profile loading fails. RPC clients poll status and history and must discard cached chat data on the same access transitions. The gate is local client policy. A modified client can skip it, and a chat recipient cannot verify the sender's balance.

Locking a wallet cancels outstanding chat dials, direct sends, and relay sends
before the lock command returns. The daemon also cancels them when it detects
unlock expiry or replaces the wallet. Reopening the same profile starts a new
chat session. Stored messages can retry with their original IDs, but the old
network operations cannot resume.

### Local address approval

Confirm the exact IP address and port before chat can dial a local endpoint.
Approval for one port does not cover another port on the same machine.
A global endpoint or a code without an address gives no permission to dial
a local address found through discovery. Chat can reply over an existing
authenticated connection without dialing. If a saved local address awaits
confirmation, chat blocks both direct sends and relay for that contact.

When there is no connection, chat tries the saved address first. A different
authorized address from discovery gets a separate attempt. Each dial can take
up to five seconds. Waiting fragments share the result. After a failed dial,
chat checks whether the peer established a direct connection before trying
another address or a relay.

Blocking or removing a contact, changing its identity, or withdrawing address
approval cancels queued work for that contact. Packets already sent cannot be
recalled. A later scheduled attempt needs current permission and a valid session.
Approving a contact again leaves **Unconfirmed** history alone. If two signing
identities share an overlay ID, chat keeps both histories and stops sending to
that ID until a single authorized contact has a matching session.

### When there is no chat session

With regular timer ticks, the sender requests a session at 0, 1, 3, and 7
seconds. All messages waiting for that contact share the first message's
30-second deadline. A cached connection can refresh at 1 second and, if that
fails, at 7 seconds. Each refresh has a two-second limit.

If either peer establishes a verified session in time, the sender uses the
original message IDs. The retry clock for a new message starts with its first
send. If the deadline passes, waiting messages become **Unconfirmed** without
using another retry. A new message can start a new wait. If the sender restarts
after a message timed out before its first send, the message still has its
initial send and four retries available.

### If the recipient locks the wallet

Locking the desktop wallet drops the recipient's chat and overlay sessions.
Unlocking does not announce the recipient's return. If a message still needs an Ack at
the second retry, the sender also asks to renew the session. Pending messages
to that contact share one handshake during the retry window.

With regular timer ticks, the sender retries the message 1, 3, 7, and 15 seconds
after the first send. It sends the renewal request at 3 seconds and can repeat
the same request at 4, 6, and 10 seconds. Once the session is ready, the next
scheduled retry uses it. Renewal adds no message retries. Only an Ack marks
the message **Delivered**.

The sender can still see a connection after the recipient has lost it. If the
renewal remains unanswered, the sender can reconnect at 4 seconds and try
once more at 10 seconds if the first reconnect failed. Each attempt has a
two-second limit. The sender keeps the usual endpoint confirmation rules.
The old chat session remains usable during renewal. The last Ack stops
renewal requests. The sender can still accept a valid response to an outstanding
request before it expires.

**Upgrade both peers for reliable reconnection.** Each replacement needs a
fresh, compatible node version exchange before it counts as a connected peer.
Older clients can skip that exchange on refresh. The node drops incomplete
registrations after 30 seconds. If an interrupted reconnect leaves it unclear
which session the peer uses at the same socket, the node disconnects that route
until the next authorized dial.

If the recipient misses the renewal requests, the message can remain
**Unconfirmed**. Once both clients are online, lock and unlock the **sender's**
desktop wallet to retry unconfirmed messages with their original IDs.
Sending the same text as a new message creates a different ID and can produce
a duplicate.

## Rust adapter changes

`ChatTransport` uses `known_endpoint` followed by `connect` with the checked
address. External implementations must remove `connect_known`. The node's
`ChatOverlay::connect_known` API remains available.

`ChatHost` implementations must share one `ChatSendScope` per wallet unlock
and clone it into `WalletSnapshot::sends`. Call `revoke().await` on the shared
scope when clearing access. This cancels transport operations, waits for them
to stop, and replaces the scope for the next unlock. Transport futures must
release their work on drop and must not acquire wallet locks.

## Storage and backup

The profile ID and keys live in the encrypted wallet. Back up both the wallet file and the chat directory. Restoring a wallet seed or mnemonic alone does not restore chat keys. A 2.0.0 client cannot read a version 5 desktop wallet after chat keys are added, and an older daemon that only understands hot-wallet payload versions 1 and 2 cannot unlock a version 3 `wallet.json`. A new hot-wallet import always writes v3. Any successful authenticated verification of an existing v1/v2 JSON payload (unlock, import overwrite, or another authenticated wallet operation such as send or swap) upgrades it to v3 and persists that migration, and RPC chat-secret persistence writes v3. Existing v1/v2 JSON hot wallets remain readable by current binaries, but any v3 write makes the file unreadable to older v1/v2-only daemons even before chat secrets are added. Importing a hot wallet with overwrite clears the in-memory chat secrets and passphrase, drops the runtime engine, and leaves any existing chat store subject to the same orphan-profile fail-closed check.

The store is version 3. Version 2 stores migrate by bumping the version and preserving all data. Version 1 stores use the conservative migration: contacts, blocks, and the invitation are preserved, contacts are marked unready, and old message/seen/proof data is cleared. Phase 2A clients reject and silently drop structured frames with the unknown flag bit rather than render thread/magnet messages, but plain messages remain compatible. Phase 1 contacts have no overlay node ID or stored invitation token; the UI asks for a fresh contact code and replacement confirmation before messaging.

If chat data exists for a different profile, including when this wallet has its own chat keys but no store for them, the client fails closed with a `chat data exists` message. Restore the wallet backup that created the data, or move the chat directory aside before creating a new identity. The client never silently replaces missing keys, creates a second profile beside existing data, or reads another profile's history.

## Run the local chat tests

On Linux, use the [pinned Rust toolchain](../rust-toolchain.toml) with the
locked dependencies in Cargo's cache. Run the whole block from the root of
a fresh checkout. The subshell gives each test command a private directory
for [TOTP replay state](totp-replay.md) and leaves your shell settings intact.

```sh
(
	set -e
	umask 077
	cp release/Cargo.lock Cargo.lock
	export TMPDIR="$PWD/target/test-tmp"
	export TMP="$TMPDIR" TEMP="$TMPDIR"
	mkdir -p "$TMPDIR"
	export VTORRENT_TOTP_STATE_DIR

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo test --offline --locked -p vtorrent-overlay --lib loopback_overlay_

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo test --offline --locked -p vtorrent-node --lib node::chat_integration_tests::

	VTORRENT_TOTP_STATE_DIR=$(mktemp -d)
	cargo test --offline --locked -p vtorrent-rpc --lib handlers::chat::tests::
)
```

At `e53b1227`, these commands select 2 overlay tests, 10 node tests, and
22 RPC tests. They cover version expiry, direct delivery, relay delivery,
and receiver restart. The integration tests use temporary keys and real
UDP traffic on loopback. They need no running daemon, public peers, or STUN.

Each new chat peer binds `127.0.0.1:0` once, keeps the socket, and advertises
the assigned port. On restart, the receiver reuses its identity and exact
address while the sender stays online. Only `AddrInUse` on that address
triggers another bind attempt every 20 ms for up to eight seconds. If startup
fails, check the operation, address, and underlying error in the test output.

## Public NAT field test

On 2026-12-18 UTC, Linux release daemons behind one NAT exchanged chat messages
with a temporary peer on `seed3.vtorrent.org` over UDP 443. The test used
disposable `--public-testnet` profiles, authenticated loopback RPC, no bootstrap,
and `--vtr-min-holding-vtr 0` on the test processes only. The public peer ran
`ab8b4396` throughout. The live seed services and firewall stayed unchanged.

With the original clients, each fragment waited for another five-second direct
connection timeout. A 3,840-byte message showed `unconfirmed` before its Ack
arrived at about 21 seconds. The receiver had no complete 8 KiB message after
62 seconds. Nine fragments can span 40 seconds between the first and last
arrival, beyond the 30-second reassembly limit.

With the `857ccc15` fix, frames already waiting for the same peer, endpoint,
and confirmation state share the failed attempt. Each frame still checks for
an active direct session. Later sends try the direct path again.

| Check | Result with the updated clients |
|---|---|
| Direct connection | A client using default STUN discovered a public address and a translated UDP port. It initiated contact with the public peer. Both sides received and acknowledged an 8 KiB message. |
| Forced relay | Two clients advertised unused loopback ports to prevent direct contact. Before endpoint confirmation, the public peer saw zero relay requests in ten seconds. After confirmation, the peer saw request and forward tags `0x13` and `0x14`, and the clients completed contact acceptance. |
| Content and retries | Both histories matched on six distinct message IDs and bodies: plain text, a trade thread, a torrent thread with a magnet, 3,840 bytes, and 8 KiB in each direction. The three large sends showed `delivered` by the 5.9-second observation in each case. Both thread summaries matched the expected types. |
| Lock during a send | The locked profile returned HTTP 403. No relay request or recipient copy appeared during the ten-second check. Unlocking resumed the pending 8 KiB message and produced one matching copy and an Ack. |
| Relay removed | After four retries, the sender showed `unconfirmed`. The receiver had no copy. |

The original public peer also rejected a blocked contact's invitation, and
unblocking left the contact removed. The test profiles and temporary peer were
removed. Both HTTPS faucets still responded and UDP 443 was free.

This run covers outbound NAT traversal and a forced public relay. Direct
discovery between two independent NATs, desktop interaction, and the default
100 VTR threshold were outside this field test.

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

### Three-node relay manual test

1. Start three public-testnet clients **A**, **B**, and **R** with separate app profiles and data directories, each unlocked with at least 100 VTR and running with the overlay enabled. Arrange that A and B each have an active overlay session to R but no direct session to each other, for example on separate hosts with UDP between A and B blocked while both can reach R. Relay forwarding is default-on while the overlay runs; no relay opt-in is required.
2. Complete the contact request and accept flow between A and B while direct sessions between them are blocked. Confirm the handshake and acceptance traverse R and both contacts show accepted.
3. From A send a plain message and then a structured torrent/magnet message (for example through **Share** on a torrent). Confirm the sender shows Pending, then Delivered only after B's chat Ack, and B shows the message in the expected thread with a claimed magnet card. The relay code never parses or decrypts the opaque inner chat frame, so R's relay logs and packet captures show only encrypted frames plus source/target/timing/size metadata, with no plaintext message body, contact details, invitation token, thread label, or magnet fields.
4. Send a reply from B to A and confirm it is delivered through the learned relay route. Send 8,192 bytes of plain text in each direction. Check that each recipient stores one complete copy with the original message ID and that both senders receive an Ack.
5. Stop R or remove A's relay connectivity while A and B still have no direct route. Send another message and confirm it retries and ends Unconfirmed rather than Delivered or lost, with no store-and-forward delivery after R returns. Restore a route and confirm a new message can be delivered again.
6. Add an unconfirmed local/private endpoint for a contact on a relay-only path; confirm the client neither dials nor relays to that endpoint until the endpoint is confirmed. Lock the wallet, disable chat, or lose eligibility while relay sends are pending; confirm pending sends stop and no relay traffic continues.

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
