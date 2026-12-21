# Connection recovery and chat delivery

Approved for local implementation on 2026-12-21. This correction starts at `09c7e1f2`. An interrupted replacement can leave both peers reporting a connection while neither receives data. A second problem lets a queued chat send outlive a block or withdrawal of endpoint approval. The shared transport must recover safely, and both desktop and daemon chat must respect the user's current permissions.

## Approaches and decisions

The user chose these policies:

- **Disconnect on uncertainty.** After a confirmation may have reached the same peer at the same socket, cancellation must retire the ambiguous connection. Finishing a replacement in the background could avoid a brief interruption but would continue connection work after cancellation. Preserve the old route before confirmation and when the replacement uses a separate socket.
- **Upgrade both ends for reliable refresh.** Continue to accept mixed pairs that complete a fresh compatible version exchange. The older `20dd6abc` peer can ignore a version before registration and reject a duplicate registration before sending its own version. Supporting rolling upgrades would require separate compatibility work. Never substitute a previous version, an overlay connection, or a chat Ack for a fresh node handshake.
- **One 30-second window for a missing chat session.** A second window would allow a slower return but double the handshake traffic. Stop after one window. Message retries have their own clock.
- **Keep direct-first relay.** Relay only if no usable direct route exists or the direct send fails. An unanswered refresh alone does not authorize copying encrypted frames to third parties. A stale socket can accept a local send that never reaches the peer. The sender may see **Unconfirmed**. This keeps the current exposure of source, destination, timing, and size to relays.
- **Cancel queued operations and preserve history.** Block, removal, identity replacement, and withdrawal of approval invalidate the affected work. A later scheduled attempt or sender restart needs current consent, route authorization, and a valid session to send the message. Restoring permission alone never rearms **Unconfirmed** history. Permanent cancellation would require new persistent state.
- **Approve the exact local dial address.** A private or LAN dial requires confirmation of that IP and port, including a discovered candidate. A global address or a code with no endpoint gives no permission to dial a local address. An existing authenticated connection can carry replies without a new dial. An unconfirmed saved local endpoint blocks direct use and relay even on a live connection.
- **Refuse ambiguous routes.** Keep both histories if two signing identities share an overlay ID. Never select a contact by list order. Suppress sends while more than one identity could use the route. Require a unique authorized contact and a matching session before sending again. Independent sessions for multiple contacts on one overlay are outside this correction.

The remaining details are implementation proposals. Use existing Rust dependencies, wallet and chat storage formats, wire packets, identity checks, and rate limits. Leave consensus, Bitcoin and swap behavior, torrent policy, release files, and the separate desktop test branch unchanged. No public testing, deployment, integration, or soak is part of this change.

## Shared overlay and node

Use one decision per full remote identity for both known and discovered endpoints. Keep the current handshake authentication and replay checks. Stage up to four authenticated packets for a provisional connection. Publish the winning connection before those packets, in receive order. A failed, cancelled, or superseded dial must never publish its provisional packets. Do not hold a session lock while waiting for event capacity.

Before sending a confirmation, arrange for cancellation to retire only the previous connection to that identity and socket if the send succeeds. On cancellation, timeout, or failed publication after that point, remove the ambiguous route from sends, connection checks, and relay candidates. Notify the node of the loss. An interrupted first dial has no previous route to retire. A later authorized dial must recover on the same socket. Do not redial solely because chat work was cancelled.

When dials cross, prefer the lower node ID as initiator. Retire competing inbound handshakes already pending when that dial wins. A delayed confirmation, stale cleanup, or an old command bridge must never replace, remove, or send over a newer connection. Keep unrelated peers and later legitimate dials eligible. Preserve per-IP and global bounds. Use local connection identity and ordered events. Add no wire fields.

Replace the virtual registration only for the matching, unbanned identity, including after a keepalive timeout. Reject a different identity at the same virtual address and preserve the generic peer manager's duplicate checks. Reset negotiated protocol state, outstanding ping, and fee and compact-block state. Retain rate and byte accounting. Close the previous command bridge. A replacement needs a fresh compatible `version` before chain messages or a connected peer count. Reject incompatible versions and respect bans throughout.

Use a 30-second node handshake deadline, matching TCP. On expiry, retire the incomplete registration and the corresponding overlay route so discovery can try again. A late timeout must leave any newer registration alone. Emit a disconnect only for a previously announced peer. Balance a withdrawn handshake with a new connection event only after successful negotiation. Both hosts must report one peer after repeated refreshes and zero after the final disconnect. Track desktop peers by address and recompute their best height, as the daemon does.

## Desktop startup

Bind the actual TCP listener under the desktop lifecycle guard before starting payment, torrent, chat, or swap workers. Hand that socket to the node's existing accept loop. A bind failure must return a visible startup error and leave no running handle, dependent workers, or chain lock. Keep the daemon's usual bind path. Do not wait for a seed, STUN, or full synchronization to report local listener readiness. Preserve access revocation, stop during bootstrap, payment drain, and confirmed shutdown. A retry after port release must work in the same process.

## Chat worker and engine

Track ordinary work as well as renewals. Bind each queued frame to its contact and route when the worker creates it, including work prepared during the command that changes a contact. Revoke affected work before acknowledging block, removal, identity change, or loss of route approval. Ignore alias-only changes. A later unblock or confirmation cannot make an old queued frame valid again. Cancel all queued work on access, transport, or engine loss. Drop completed tasks promptly.

Check current authorization after waiting for a connection, before dialing, before direct send, and before relay. Pass the checked address directly to the dial. Do not look up a different address or add a LAN candidate after the check. Cancel stalled operations on revocation. Missing or ambiguous contact data must never grant dialing or relay permission. Preserve invitation, acceptance, decline, proof, and Ack behavior under their existing eligibility rules. Unrelated contacts continue. Datagrams already handed to the socket cannot be recalled.

For an eligible message without a session, share one establishment request per contact. With regular ticks, send at elapsed seconds 0, 1, 3, and 7. A cached connection may refresh at 1 and again at 7 only if the first refresh failed. Each refresh has a two-second limit. Never extend the window when another message joins. On the first tick at or beyond 30 seconds, end that wait and mark its still-waiting messages **Unconfirmed** without adding attempts. Reject late establishment responses even before the next tick. A new message can start a new window. Controls and proofs keep their own lifetimes.

If either side establishes a verified session in time, stop outstanding establishment work. Send waiting messages with their original IDs. Start the normal retry clock on the first message send. Preserve existing attempt counts for previously sent messages. Keep sender restart recovery. A receiver unlock sends no announcement and does not rearm older **Unconfirmed** history.

With a live session, retry messages at 1, 3, 7, and 15 seconds. Keep the old chat session usable during renewal. Share renewal requests at 3, 4, 6, and 10 seconds, with two-second cached reconnects at 4 and, after failure, 10. Use a verified replacement on the next scheduled retry. Stop renewal sends on the final Ack, peer establishment, success, expiry, or lost access. A valid outstanding response may still arrive after a late Ack until expiry. Preserve `ChatService::has_pending_delivery` and ordinary retries under handshake table pressure.

Reassemble by peer, session, and message ID. Keep aggregate per-peer and global count and byte limits and the 30-second partial lifetime. Reject conflicting fragments within a session. Never combine sessions or discard a new fragment merely because the old session has a partial. Store and deduplicate by contact and original message ID across sessions. Only an authenticated Ack marks delivery.

## Verification and scope

Keep shared connection and desktop readiness corrections in a separate local commit from chat worker and engine corrections. The implementer chooses internal types, synchronization, helper boundaries, and test fixtures.

- Test cancellation before and after remote activation, blocked publication, separate sockets, both crossed orders, a later dial, and the four-packet limit. Check real traffic in both directions and fresh versions after recovery.
- Test repeated refresh, keepalive expiry, handshake timeout, late events, collisions, bans, incompatible versions, and retained limits. Check counts on both hosts. Repeat mixed pairs in both directions and document the upgrade requirement.
- Hold the desktop port, check startup and status, release it, accept a real protocol-5 peer, lock, and rebind. Recheck interrupted bootstrap and payment shutdown.
- Gate queued direct and relay operations during block, removal, reimport, access loss, and unrelated contact updates. Cover changed LAN addresses, replies over existing connections, ambiguous contacts, and fresh consent. Test idle expiry, shared waits, successful establishment, sender restart, late Acks, stalled refreshes, and direct failure versus local success.
- Exercise a full 8 KiB final retry with partial, reordered, delayed, and duplicate fragments, and a lost Ack. Require one saved ID with no fifth retry. Reordering applies to authenticated fragments admitted to chat. The overlay still rejects UDP packets below its highest accepted counter. Repeat the receiver-only unlock timing cases.

Use isolated loopback, synthetic state, and offline locked builds. Keep earlier executable and evidence files untouched. Reserve the release check and packaged journeys for a new clean candidate. A fresh independent integration review and explicit approval remain necessary.
