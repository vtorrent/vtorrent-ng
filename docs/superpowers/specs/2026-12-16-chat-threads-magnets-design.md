# Chat threads and magnet sharing

Status: proposed for approval. Phase 2B-1 of the chat roadmap. No RPC, daemon, or relay changes.

## Intent

Let accepted contacts discuss a specific torrent or trade in a separate direct thread, and share a torrent magnet as a card inside chat. Receiving a card never fetches metadata, starts a download, or touches the wallet. Downloading is a separate explicit action that enters the existing holding-gated torrent add flow.

## Scope

In scope:

- One-to-one threads keyed by a torrent info hash or a public trade reference.
- Magnet cards with claimed name, size, info hash, and magnet URI.
- Torrent and Trade page entry points that open Chat with the chosen thread context.
- Thread filtering, thread summaries, card rendering, and an explicit **Download** action.
- Encrypted storage and the existing message security model: dedupe, acknowledgements, retries, rate limits, retention, and blocking.

Not in scope:

- HTTP RPC chat routes, daemon chat sessions, or changes to the RPC hot wallet.
- Automatic relay sending.
- Torrent metadata fetching, DHT lookup, or tracker contact while rendering a received card.
- Groups, public channels, channels with multiple members, or shared thread membership.
- Embedding swap secrets, passphrases, preimages, private keys, or wallet credentials in any message or thread reference.

## Approaches

### A. Structured payload on the existing Message frame (selected)

Use one reserved `TransportFrame.flags` bit (`FLAG_STRUCTURED = 0x01`) on `TransportKind::Message`. Plain text messages remain raw UTF-8 with `flags = 0`. Structured messages carry a versioned, bounded JSON body that can contain text, an optional thread reference, and an optional magnet card. They keep the existing Noise encryption, fragmentation, reassembly, rate limits, deduplication, acknowledgement, retry, and retention paths.

Trade-off: older Phase 2A clients reject nonzero flags and silently drop structured messages. Plain text stays compatible. The public testnet is pre-release, so structured messages require upgraded clients. The design accepts that upgrade cost.

### B. New TransportKind for structured messages

A dedicated kind would separate card traffic from text, but every structured message would need parallel acknowledgement, retry, dedupe, and rate handling, or a second frame linked to a text frame. Threaded text still needs structured metadata. This adds protocol surface without removing the thread requirement.

### C. Text conventions plus side-channel metadata

Encoding cards as specially formatted text or sending separate control frames creates ambiguous parsing, spoofable metadata, and ordering complexity. Rejected.

## Wire extension

`CHAT_WIRE_VERSION` stays 1. Add:

- `FLAG_STRUCTURED = 0x01`, valid only on `TransportKind::Message`. All other flag bits and nonzero flags on other kinds remain rejected.
- Structured `Message` body is a compact UTF-8 JSON object with `#[serde(deny_unknown_fields)]`, version 1, and total reassembled body at most 8,192 bytes:

```json
{
  "version": 1,
  "text": "optional message text",
  "thread": {
    "kind": "torrent",
    "info_hash": "40 lowercase hex characters",
    "name": "optional claimed torrent name"
  },
  "magnet": {
    "info_hash": "40 lowercase hex characters",
    "name": "claimed torrent name",
    "total_size": 123456,
    "magnet": "magnet:?xt=urn:btih:<info_hash>&dn=<encoded name>"
  }
}
```

`thread` and `magnet` are optional; at least one must be present. `text` may be empty only when `magnet` is present. If both a torrent thread and a magnet are present, their info hashes must match. JSON must be fully consumed with no trailing data, unknown fields are rejected, and all string and numeric bounds are checked before allocation or storage.

### Thread references

- Torrent: `info_hash` is exactly 40 lowercase hexadecimal characters (BitTorrent v1). `name` is optional untrusted display text, at most 128 bytes, with control and bidi/format characters rejected. The thread key is the info hash; the name is never identity or verification.
- Trade: `reference` is 1 to 64 ASCII characters matching `[A-Za-z0-9:_.-]+`. The UI uses a public DEX order ID. `label` is optional untrusted display text, at most 128 bytes, with the same character rules as torrent names. Never include swap secrets or private trade state.
- Labels are display hints only. Thread equality and filtering use `(kind, identifier)`, ignoring labels.

### Magnet cards

- `info_hash`: 40 lowercase hex characters.
- `name`: 1 to 128 bytes of safe display text. The UI labels it as claimed.
- `total_size`: optional nonnegative byte count claimed by the sender.
- `magnet`: 1 to 2,048 bytes, no whitespace or control characters, starts with `magnet:?`, and contains at least one `xt=urn:btih:<info_hash>` parameter whose 40-hex value matches `info_hash` case-insensitively. Multiple `xt` values are allowed only when every `urn:btih:` value matches.
- On receipt the card is validated structurally only. The client fetches no metadata, resolves no DHT entry, contacts no tracker, and starts no transfer. The magnet URI is not rendered as clickable markup.
- The **Download** action is the only path from a card to the torrent flow. It calls the existing wallet-gated `addTorrent` command with `source_type = "magnet"`. The existing holding check, duplicate handling, wallet selection, and error messages apply unchanged.

### Compatibility and abuse limits

- Plain `Message` frames are byte-identical to Phase 2A. Structured frames are rejected by unmodified Phase 2A clients as unknown flags, so the sender remains unconfirmed until both clients upgrade. No fallback to plaintext or unencrypted metadata.
- Structured messages count as one new message against the per-contact 30/minute budget and against frame and byte budgets including retries. Fragmentation and reassembly bounds are unchanged.
- Invalid structured JSON, unknown fields, oversize bodies, invalid thread references, mismatched magnet hashes, and unsafe labels are dropped silently; the sender sees retries then **Unconfirmed**. Blocked contacts are dropped before storage.
- The stored and displayed text is the `text` field plus card fields. No raw JSON is logged, included in notifications, or shown as HTML.

## Storage

Bump `CHAT_STATE_VERSION` to 3. Version 2 states bump to version 3 without resetting fields. Version 1 states keep the existing `migrate_v1` reset of fields that v1 could not contain, then bump to 3; contacts, blocks, invitations, and legitimate v1 fields are preserved. New `thread` and `magnet` fields use serde defaults.

`StoredMessage` gains:

- `thread: Option<ThreadRef>` with serde default.
- `magnet: Option<MagnetCard>` with serde default.

The message `body` remains the text field. Retrying a structured message reconstructs the structured body from the stored text, thread, and magnet fields. `ChatState::validate` validates thread and magnet bounds, enforces the torrent thread/magnet hash match, and rejects duplicate message and seen IDs as before. `Debug` for `StoredMessage` continues to redact `body`; thread and magnet display labels are also redacted in debug output.

Add `ThreadSummary { thread: ThreadRef, last_message_at: u64 }`. Summaries are derived from stored messages by thread key, keep the newest non-empty display label or label-less thread, and never include message bodies.

## Service, engine, and Tauri

- `vtorrent-chat`: add `ThreadRef`, `MagnetCard`, `StructuredMessage`, `ThreadSummary`, `ThreadFilter` (`All`, `Main`, `Thread(ThreadRef)`), and validation/encoding helpers.
- `ChatService`:
  - `queue_outgoing_message` and `store_incoming_message` accept optional thread and magnet fields; dedupe, rate limiting, retention, and body-size checks include the encoded structured body size.
  - `list_messages(signing_key, limit, before, filter)` filters by `All`, `Main` (no thread), or a thread key. Existing callers with no filter retain all-message behavior.
  - `list_threads(signing_key)` returns thread summaries ordered newest first.
- `ChatEngine`:
  - `queue_message` remains plain text. Add `queue_structured_message(signing_key, text, thread, magnet, now)`.
  - Outbound structured messages use `FLAG_STRUCTURED`, keep the same message ID and retry logic, and reconstruct the structured body from storage on retry.
  - Inbound `Message` with `FLAG_STRUCTURED` is decoded and validated after reassembly and before storage. Plain `Message` with `flags = 0` follows the existing path. Acks are sent only after a valid structured message is stored or matches a duplicate.
  - `list_messages` and `list_threads` pass through the filters above. No thread metadata is added to handshakes, control frames, or presence frames.
- Tauri worker and commands:
  - `send_chat_message` gains optional `thread` and `magnet` arguments. Omitting both preserves the Phase 2A call shape and sends plain text.
  - `list_chat_messages` gains an optional thread filter. Omitting it preserves the Phase 2A all-message response.
  - Add `list_chat_threads(signing_key)`.
  - Worker route, unlock, holding, local-endpoint, and offline rules are unchanged. Thread and magnet metadata are never logged in command errors.
- No HTTP RPC routes in this phase.

## Desktop behavior

### Entry points

- **Torrents page:** each session row offers **Discuss** and **Share**. Discuss navigates to `/chat` with `location.state = { thread: Torrent { info_hash, name } }`. Share also includes a prefilled magnet draft built from the session's info hash, sanitized claimed name, size, and trackers (`magnet:?xt=urn:btih:<hash>&dn=<encoded>&tr=...`). Before building the card, remove or replace unsafe control/format characters in the claimed name, trim it to 128 UTF-8 bytes on a character boundary, and use a short info-hash label if nothing remains. Include trackers in order while the encoded magnet stays at most 2,048 bytes; drop trackers that do not fit. If the session has no valid 40-hex info hash, disable Share with a reason. Long names or tracker lists never fail the share flow. Nothing is sent until the user selects a contact and presses Send.
- **Trade page:** each order row offers **Discuss**. It navigates to `/chat` with `location.state = { thread: Trade { reference: order.id, label: "<offerAsset>/<requestAsset>" } }`. Never pass passphrases, preimages, private keys, or swap secret state in navigation state.
- Reloading the page drops navigation state; persisted messages remain reachable through thread chips. No sensitive state is placed in URLs.

### Chat page

- Read optional navigation state on mount and preselect its thread. Arriving with navigation state clears any prior selection and does not auto-select the first contact, even though normal Chat keeps its existing auto-selection. Prompt for an accepted contact; sending stays disabled until one is selected and allowed to send.
- Show a thread bar for the selected contact: **Main** plus thread chips from `list_chat_threads`, labeled by the newest claimed name/label or a shortened info hash/reference. Merge the navigation-supplied `pendingThread` into this bar by thread key, show it selected even when no message exists yet, and keep it available for the lifetime of the Chat page even if the user selects Main or another thread, so they can return before the first send. After a reload only stored threads remain. Selecting a chip filters history with `ThreadFilter::Thread`; **Main** uses `ThreadFilter::Main`. The thread bar refreshes after send, receive, and contact changes.
- The composer includes the selected thread. When navigation supplied a magnet draft, show a removable card preview above the message box; the user may remove it to send text only. Send calls `send_chat_message` with `thread` and `magnet` when present. The existing crossed-request, access, endpoint-confirmation, and offline gating still apply.
- Render received and sent magnet cards as cards showing the claimed name, claimed size, and shortened info hash, with clear "claimed" wording. They do not fetch metadata or render raw magnet HTML. A **Download** button calls `addTorrent(magnet, 'magnet', walletAddress)` only on click. If the wallet has no unlocked default address, the button is disabled with a clear reason. Backend holding, duplicate, and validation errors appear as inline text. After a successful add, show a generic **Torrent added** notice and a link to Torrents; do not navigate automatically.
- Thread labels, card names, and message text are untrusted display text. React escapes them; no `dangerouslySetInnerHTML`.
- Disable clearing and access-loss clearing also clear the selected thread, magnet draft, and thread chips with the other cached chat content.

## Security and privacy

- Thread metadata and magnet cards are encrypted inside the existing Noise transport and encrypted local store. No thread or magnet data goes on chain.
- The wallet spending key is never used for thread or card data. Downloading uses the same wallet-gated `addTorrent` path as the Torrents page.
- A malicious card can claim any name or size and include trackers in its magnet URI. The UI never trusts those claims, never fetches them, and only acts after an explicit Download click.
- Trade thread references are public order IDs or pair labels only. The UI must not pass swap secrets, passphrases, OTP codes, preimages, or private keys.
- Phase 2A clients drop structured frames; the UI shows the normal retry and Unconfirmed state rather than a false delivery.

## Tests

- Wire: plain text unchanged; structured flag accepted only on Message; unknown fields, trailing data, wrong versions, oversize JSON, empty text without magnet, mismatched torrent/magnet hashes, unsafe names/labels, bad trade references, and invalid magnet URIs rejected; all fields at their exact limits accepted.
- Store: version 1 and 2 stores migrate to version 3; thread and magnet round-trip; duplicate message and seen validation; retention and dedupe unchanged; structured body size counted against limits.
- Engine/service: send, receive, Ack, duplicate, retry, and restart for magnet and threaded messages; thread filtering and summaries; wrong-thread or invalid structured frames dropped without Ack or storage; existing plain-text and crossed-request tests stay green.
- Tauri: optional arguments preserve Phase 2A calls; structured send/list/threads through worker with access and route gating; direct fallback tests.
- UI: Torrent Discuss/Share and Trade Discuss navigation; thread chip filtering and labels; magnet card renders claimed values without fetching; no `addTorrent` call on render; Download calls `addTorrent` once with the magnet and wallet address; disabled Download without address; backend error display; draft removal; thread/magnet state cleared on disable and access loss.
- Integration: extend the real-overlay two-client test or add a focused engine test proving a magnet card and torrent thread survive the real message path with matching body and card fields.

## Delivery

1. Wire types, structured codec, and flags validation.
2. Store version 3 and migration.
3. Service and engine structured send/receive, filtering, and thread summaries.
4. Tauri arguments and commands.
5. Torrent/Trade entry points, Chat thread bar, magnet cards, explicit download, and tests.
6. Docs update and full release gate.

RPC/daemon chat, relay sending, and unrelated Discover/torrent work remain separate follow-ups.
