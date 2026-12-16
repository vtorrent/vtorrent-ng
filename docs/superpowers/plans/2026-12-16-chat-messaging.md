# Chat messaging implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Two desktop vTorrent clients exchange online, end-to-end encrypted direct messages over the existing overlay, with contact requests, explicit acceptance, delivery acknowledgements, retries, blocking, muting, local encrypted history, presence, and an optional address proof.

**Architecture:** `vtorrent-chat` gains a Noise IK protocol layer using `snow` with a custom resolver over the workspace's X25519, ChaCha20-Poly1305, SHA-256, and RNG primitives. A wire codec, stateless transport with replay window, store version 2, and a `ChatEngine` handle handshakes, sessions, requests, messages, acknowledgements, retries, and presence without depending on Tauri or the overlay. The node routes overlay `"chat"` datagrams into a bounded ingress channel before chain dispatch. A Tauri `ChatWorker` injects wallet, holding, and overlay transport access, owns the engine while eligible, and exposes commands. React renders requests and conversations. Phase 2B covers HTTP RPC, the daemon chat session, magnets, and torrent/trade threads.

**Tech Stack:** Rust 2021, `snow` 0.10.3 with default features disabled, `x25519-dalek`, `chacha20poly1305`, `sha2`, `rand`, `secp256k1`, Tauri 2, React, TypeScript, Tailwind, `qrcode.react`.

**Specs:**
- `docs/superpowers/specs/2026-12-15-chat-design.md`
- `docs/superpowers/specs/2026-12-16-chat-wire-design.md`

## Global Constraints

- Transport is the existing overlay UDP data packet. Direct sessions only. No TCP or plaintext fallback, no automatic relay sending in Phase 2A.
- Do not enable `snow`'s `default-resolver` or `use-curve25519`. Use `snow = { version = "0.10.3", default-features = false, features = ["std"] }` and a custom resolver. `cargo tree -i curve25519-dalek --edges normal --depth 1` must list only `x25519-dalek`.
- Noise pattern is `Noise_IK_25519_ChaChaPoly_SHA256`. Bind version, network, session ID, and ordered overlay IDs in the prologue. Never send application data before the handshake completes.
- Validate low-order X25519 keys. The custom `Dh::dh` rejects an all-zero shared secret; snow passes 56-byte DH buffers, so use the first 32 bytes.
- Total overlay UDP payload is at most 1,200 bytes. `MAX_CHAT_FRAME = 1,131`, `MAX_FRAGMENT_BODY = 960`, `MAX_MESSAGE_BODY = 8,192`, `MAX_FRAGMENTS = 9`.
- Reject timestamps outside ±300 seconds, duplicate/conflicting fragments, replays, stale nonces, oversized frames, unknown kinds, and trailing bytes.
- Persist a message and its dedupe entry atomically before sending an Ack. Re-ack duplicates without storing or notifying twice. Retry at 1, 2, 4, and 8 seconds with the same message ID and fresh transport nonces; mark Unconfirmed after the last retry.
- Rate budgets: `MAX_PENDING_REQUESTS = 50`, `MAX_MESSAGES_PER_MINUTE_PER_CONTACT = 30`, `MAX_HANDSHAKES_PER_MINUTE_PER_PEER = 10`, `MAX_HANDSHAKES_PER_MINUTE_GLOBAL = 200`, `MAX_FRAMES_PER_MINUTE_PER_PEER = 240`, `MAX_BYTES_PER_MINUTE_PER_PEER = 256 * 1024`, `MAX_FRAMES_PER_MINUTE_GLOBAL = 2_000`, `MAX_BYTES_PER_MINUTE_GLOBAL = 4 * 1024 * 1024`. Count retries against frame and byte budgets; drop over-budget input silently.
- Every chat read and non-disable mutation requires an unlocked wallet and the 100 VTR holding policy. Disable requires unlock but not holding. On lock, switch, disable, or eligibility loss, drop the engine, sessions, handshake state, retries, and queued work. Never expose seeds, history keys, raw invitation tokens, or message bodies in logs or JavaScript beyond the active QR and the user's own history.
- Keep the existing Phase 1 store backward compatible by migrating version 1 to version 2. Run Rust tests with `TMPDIR="$PWD/target/test-tmp"`. Update `release/Cargo.lock` after dependency changes.
- Commit after each task. Run `cargo fmt --all -- --check` and focused clippy/tests before each commit.

## Review Focus

1. UDP reordering, duplication, loss, or retransmission must not corrupt message text, create duplicate history, or let an old nonce back in. Task 1, Task 2, and Task 5.
2. An unknown initiator must not elicit a responder reply without a valid unredeemed or idempotently redeemed invitation; a pinned contact assertion must match exactly. Task 2, Task 4, and Task 5.
3. Crossed requests must require explicit acceptance on both sides, and no message may be stored before the sender is allowed to send. Task 4 and Task 5.
4. Wallet lock, wallet switch, disable, or balance loss must stop all network traffic and drop sessions and retries; local history must become inaccessible. Task 5, Task 7, and Task 8.
5. Hostile frames, fragment floods, or queue saturation must not allocate unbounded memory, block the chain event loop, or panic. Task 2, Task 5, and Task 6.

---

### Task 1: Noise resolver, IK handshake, and stateless session

**Files:**
- Modify: `Cargo.toml` (workspace dependency for `snow`)
- Modify: `vtorrent-chat/Cargo.toml`
- Create: `vtorrent-chat/src/noise.rs`
- Create: `vtorrent-chat/src/session.rs`
- Modify: `vtorrent-chat/src/identity.rs` (retain noise seed, expose crate signing seed)
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `noise.rs` and `session.rs`

**Interfaces:**
- Consumes: `snow::{Builder, HandshakeState, StatelessTransportState}`, `snow::resolvers::CryptoResolver`, `snow::types::{Cipher, Dh, Hash, Random}`, `x25519-dalek`, `chacha20poly1305`, `sha2`, `rand`.
- Produces:
  - `pub fn validate_x25519_public(key: &[u8; 32]) -> Result<()>`
  - `pub struct ReplayWindow` with `pub fn accept(&mut self, nonce: u64) -> bool` and `pub fn highest(&self) -> Option<u64>`.
  - `pub struct Session` with `pub fn seal(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<(u64, Vec<u8>)>` (returns nonce and ciphertext), `pub fn open(&mut self, nonce: u64, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>>`, `pub fn session_id(&self) -> [u8; 16]`.
  - `pub struct Handshake` with `initiator(identity: &ChatIdentity, remote_noise: [u8; 32], network: ChatNetwork, session_id: [u8; 16], initiator_overlay: [u8; 32], responder_overlay: [u8; 32]) -> Result<Self>`, `responder(identity: &ChatIdentity, network, session_id, initiator_overlay, responder_overlay) -> Result<Self>`, `write(&mut self, payload: &[u8]) -> Result<Vec<u8>>`, `read(&mut self, message: &[u8]) -> Result<Vec<u8>>`, `remote_static(&self) -> Option<[u8; 32]>`, `into_session(self) -> Result<Session>`.
  - `pub(crate) ChatIdentity::signing_seed(&self) -> &[u8; 32]` and `pub(crate) ChatIdentity::noise_secret(&self) -> &[u8; 32]` for crate-internal use.

- [ ] **Step 1: Add the dependencies and failing Noise tests**

Add `snow = { version = "0.10.3", default-features = false, features = ["std"] }` to `[workspace.dependencies]`, add `snow` and `sha2` to `vtorrent-chat/Cargo.toml`.

Tests:
- `ik_handshake_round_trips_with_payloads`: fixed initiator and responder identities and routes; message 1 payload `b"token"` arrives at responder; message 2 payload `b"assertion"` arrives at initiator; both derive sessions and exchange transport text in both directions.
- `ik_rejects_wrong_prologue_pinned_key_and_tampering`: change one prologue byte, one pinned key byte, and one ciphertext byte; each fails.
- `ik_rejects_low_order_keys`: use all-zero and `[1, 0, ...]` X25519 keys as remote static and as the responder static; handshake fails.
- `stateless_session_reorders_and_rejects_replay`: seal nonces 0, 1, 5; open 5, 1, 0 out of order; opening 1 again returns an error; opening nonce 0 after the window advances past 64 fails.
- `session_rejects_modified_associated_data`: seal with AD `b"header"`, open with `b"other"` fails.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat noise`
Expected: FAIL with missing `noise` module and types.

- [ ] **Step 3: Implement the custom snow resolver**

Implement `ChatResolver` in `noise.rs`:
- `SnowRng` fills bytes with `rand::rngs::OsRng`.
- `X25519Dh` implements `Dh` with `set`, `generate`, `pubkey`, `privkey`, and `dh`. `dh` requires `pubkey.len() >= 32` and `out.len() >= 32`, uses `pubkey[..32]`, writes `out[..32]`, and returns `Error::Dh` for an all-zero shared secret.
- `Sha256Hash` implements `Hash`: block 64, output 32, `result` writes the first 32 bytes of the digest into `out`.
- `ChaChaPolyCipher` implements `Cipher` with `chacha20poly1305` 0.10's `AeadInPlace` detached API, 12-byte nonce with the u64 counter in the last 8 bytes little-endian, tag appended, and `Error::Decrypt` on failure.
- `ChatResolver` resolves RNG, Curve25519 DH, SHA256, and ChaChaPoly only.
- Build with `Builder::with_resolver(params, Box::new(ChatResolver))`; `local_private_key`, `remote_public_key`, and `prologue` all return `Result` in snow 0.10.3.

Implement `Session` using `StatelessTransportState::write_message_with_additional_data` and `read_message_with_additional_data`. Keep `send_nonce` starting at 0 and checked-increment; return `SessionExhausted` when it would overflow. `ReplayWindow` is a 64-bit sliding window initialized empty; reject duplicates, nonces more than 64 behind the highest, and accept out-of-order nonces within the window.

- [ ] **Step 4: Run the tests and audit check**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.
Run: `cargo tree -i curve25519-dalek --edges normal --depth 1`
Expected: only `x25519-dalek v2`.

- [ ] **Step 5: Update the release lock and commit**

```bash
cp Cargo.lock release/Cargo.lock
cargo fmt --all
git add Cargo.toml vtorrent-chat/Cargo.toml vtorrent-chat/src/noise.rs vtorrent-chat/src/session.rs vtorrent-chat/src/identity.rs vtorrent-chat/src/lib.rs release/Cargo.lock
git commit -m "feat(chat): add Noise IK sessions with a custom resolver"
```

---

### Task 2: Identity assertions, outer frames, transport frames, and reassembly

**Files:**
- Create: `vtorrent-chat/src/wire.rs`
- Create: `vtorrent-chat/src/reassembly.rs`
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `wire.rs` and `reassembly.rs`

**Interfaces:**
- Consumes: `ChatIdentity`, `ChatNetwork`, `secp256k1`, `x25519-dalek`, `sha256d`, `ChatError`.
- Produces:
  - Constants `CHAT_WIRE_VERSION = 1`, `MAX_CHAT_FRAME = 1_131`, `MAX_FRAGMENT_BODY = 960`, `MAX_MESSAGE_BODY = 8_192`, `MAX_FRAGMENTS = 9`, `MAX_CHAT_DATAGRAM = 1_200`, `MAX_CLOCK_SKEW_SECS = 300`, `MAX_IDENTITY_TTL_SECS = 86_400`.
  - `pub struct ChatIdentityAssertion { version, network, signing_key: [u8; 33], noise_key: [u8; 32], overlay_node_id: [u8; 32], issued_at: u64, expires_at: u64, signature: [u8; 64] }` with `sign(&ChatIdentity, network, overlay_node_id, issued_at, expires_at) -> Result<Self>`, `encode(&self) -> Vec<u8>`, `decode(&[u8]) -> Result<Self>`, `verify(&self, now: u64, expected_network: ChatNetwork, expected_noise: [u8; 32], expected_overlay: [u8; 32]) -> Result<()>`.
  - `pub struct HandshakePayload { pub assertion: ChatIdentityAssertion, pub invitation_token: Option<[u8; 32]> }` with `encode` and `decode`.
  - `pub enum OuterFrame { Handshake { session_id: [u8; 16], message: Vec<u8> }, Transport { session_id: [u8; 16], nonce: u64, ciphertext: Vec<u8> } }` with `encode` and `decode`; reject payloads over `MAX_CHAT_FRAME`.
  - `pub enum TransportKind { Message = 1, Ack = 2, Accept = 3, Decline = 4, Presence = 5, Proof = 6 }`.
  - `pub struct TransportFrame { version, kind, flags, fragment_index, fragment_count, session_id: [u8; 16], message_id: [u8; 16], timestamp: u64, from_overlay_id: [u8; 32], to_overlay_id: [u8; 32], body: Vec<u8> }` with `encode`/`decode` and validation.
  - `pub enum ReassemblyOutcome { Partial, Complete { message_id: [u8; 16], body: Vec<u8> }, Duplicate, Conflict }`.
  - `pub struct Reassembler` with `new(now: u64) -> Self`, `push(&mut self, frame: &TransportFrame, now: u64) -> Result<ReassemblyOutcome>`, `expire(&mut self, now: u64)`, and bounds per peer and global.

- [ ] **Step 1: Write the failing codec and reassembly tests**

Golden tests:
- `assertion_encoding_is_stable`: fixed seed, network, overlay ID, times; assert encoded hex length 179 and exact field offsets/prefix.
- `handshake_payload_round_trips_with_and_without_token`: assert the 2-byte length is 179 and the token flag is 0 or 1; reject wrong length, trailing bytes, and an oversized payload.
- `outer_frame_round_trips_and_rejects_oversize`: a 1,131-byte frame decodes; 1,132 bytes fails; unknown type/version/trailing bytes fail.
- `transport_frame_round_trips_and_checks_metadata`: each kind encodes/decodes; reject unknown kind, nonzero flags, fragment index >= count, count 0 or > 9, body over 960, trailing bytes.
- `datagram_budget_stays_under_1200_bytes`: max fragment frame with max body, encrypted with a session tag of 16 and wrapped in an outer transport header (26), `NetMessage` header (16), and overlay header (53), is at most 1,200 bytes.
- `assertion_signature_and_field_binding`: wrong network, signing key, noise key, overlay ID, expired, future issued, or TTL over 24 hours fails.

Reassembly tests:
- `reassembles_fragments_out_of_order`: 8 KiB body in 9 fragments arrives shuffled and completes as valid UTF-8.
- `duplicate_fragment_is_ignored_and_conflict_drops_message`: same fragment twice with same bytes returns Partial; different bytes returns Conflict and removes the partial.
- `expires_and_bounds_partials`: after 30 seconds the partial is gone; 33rd partial for one peer fails; global cap fails; total partial bytes over 64 KiB for one peer fails.
- `rejects_invalid_utf8_and_oversized_body`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat wire`
Expected: FAIL with missing modules.

- [ ] **Step 3: Implement the codecs and reassembler**

Use explicit little-endian byte layouts from the wire spec. No serde, no bincode. `decode` must check every length before slicing, reject trailing bytes, and never allocate based on an untrusted length before checking the remaining input. `ChatIdentityAssertion::sign` signs `sha256d("vtorrent-chat-identity-v1" || fields)` with the chat signing seed; verification parses the compressed secp256k1 key and verifies the compact signature. `verify` also checks the remote Noise key equals `expected_noise` and the overlay ID equals `expected_overlay`. `HandshakePayload::decode` requires an assertion length of exactly 179.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/wire.rs vtorrent-chat/src/reassembly.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add wire records, frames, and reassembly"
```

---

### Task 3: Store version 2 and message model

**Files:**
- Modify: `vtorrent-chat/src/model.rs`
- Modify: `vtorrent-chat/src/store.rs`
- Modify: `vtorrent-chat/src/error.rs` (add any migration/size errors needed)
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `model.rs` and `store.rs`

**Interfaces:**
- Consumes: version 1 `ChatState` on disk.
- Produces:
  - `CHAT_STATE_VERSION = 2`, `MAX_MESSAGES_PER_CONTACT = 1_000`, `MAX_TOTAL_MESSAGES = 10_000`, `MAX_STORED_BODY_BYTES = 16 * 1024 * 1024`, `MAX_SEEN_PER_CONTACT = 1_000`, `MAX_SEEN_TOTAL = 50_000`, `SEEN_RETENTION_SECS = 3_600`.
  - `Invitation.redeemed_by: Option<String>`, `redeemed_at: Option<u64>` with serde defaults.
  - `ChatContact` adds `invitation_token: Option<String>`, `outgoing_request: bool`, `incoming_request: bool`, `accepted_incoming: bool`, `accepted_outgoing: bool`, `request_id: Option<String>`, `muted: bool`, `presence_enabled: bool`, `last_seen_at: Option<u64>`, `verified_address: Option<String>`, `verified_at: Option<u64>`, all with serde defaults. Redact `invitation_token` in Debug.
  - `Direction { Incoming, Outgoing }`, `DeliveryState { Pending, Delivered, Unconfirmed }`, `StoredMessage { message_id, contact_signing_key, direction, body, timestamp, state, attempts, next_retry_at, created_at, updated_at }`, `SeenMessageId { message_id, contact_signing_key, seen_at }`.
  - `ChatState` adds `messages: Vec<StoredMessage>` and `seen: Vec<SeenMessageId>` with serde defaults; `ChatState::migrate_v1(&mut self)` marks version 2 and leaves contacts with request flags false; `enforce_retention(&mut self)` evicts oldest messages and stale seen IDs.
  - `ChatStore::load(now)` returns a version 2 state after in-memory migration; `ChatStore::save` requires version 2 and writes version 2.

- [ ] **Step 1: Write the failing migration and retention tests**

- `v1_state_migrates_to_v2_preserving_contacts_blocks_and_invitation`: write a version 1 state file using the Phase 1 struct layout, load it, assert version 2, contacts present with all request flags false and `invitation_token` None, blocks and invitation preserved, `messages`/`seen` empty; save and reload as version 2.
- `invitation_token_is_encrypted_and_redacted`: save a contact with a token; the state file does not contain the token hex; Debug output contains `"[REDACTED]"` and not the token.
- `messages_evict_oldest_at_count_and_byte_caps`: insert over 1,000 messages for one contact and verify oldest dropped; total 10,000; body bytes over 16 MiB; all keep newest.
- `seen_ids_prune_after_one_hour_and_caps`: old seen IDs drop, per-contact and total caps hold.
- `validate_rejects_bad_request_flags_and_direction`: inconsistent request flags or unknown delivery state are rejected.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat migration`
Expected: FAIL with missing fields/version.

- [ ] **Step 3: Implement the v2 model and migration**

Add `#[serde(default)]` to every new field so a version 1 `ChatState` deserializes. In `ChatStore::load`, detect `state.version == 1`, set version 2, validate, and return. In `save`, require version 2, call `enforce_retention`, validate, and save atomically. Keep existing `0600`/`0700` and AAD behavior. Debug for `ChatContact` and `ChatState` must redact `invitation_token` and `Invitation.token`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS, including Phase 1 tests.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/model.rs vtorrent-chat/src/store.rs vtorrent-chat/src/error.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add encrypted message and request store v2"
```

---

### Task 4: Request, acceptance, and message operations in the service

**Files:**
- Modify: `vtorrent-chat/src/contact.rs` (`VerifiedContact` exposes the invitation token)
- Modify: `vtorrent-chat/src/service.rs`
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `service.rs`

**Interfaces:**
- Consumes: `ChatState` v2, `ChatStore`, `parse_contact_qr`.
- Produces:
  - `VerifiedContact.invitation: [u8; 32]`; remove `Debug` from `VerifiedContact` or redact the token so it cannot be logged.
  - `pub struct ChatContactView { signing_key, noise_key, overlay_node_id, endpoint, alias, added_at, outgoing_request, incoming_request, accepted_incoming, accepted_outgoing, request_id, muted, presence_enabled, last_seen_at, verified_address, verified_at }` with no `invitation_token` and no `invitation_digest`. `ChatProfile.contacts` becomes `Vec<ChatContactView>`. `ChatContact` remains the encrypted store record.
  - `pub struct ChatRoute { pub overlay_node_id: [u8; 32], pub endpoint: Option<SocketAddr> }`.
  - `ChatService::with_route(identity, store, route)`; `ChatService::new` remains route-less for tests. `profile`, `enable`, and `rotate_invitation` put the route overlay ID and endpoint into the QR. `ChatProfile` adds `overlay_node_id: Option<String>` and `endpoint: Option<String>` from the active route.
  - `import_contact` stores the scanned token encrypted in `invitation_token` and leaves request flags false (preview). Re-import with the same key updates route/token; a changed key still requires `replace`.
  - `prepare_outgoing_request(signing_key, request_id: [u8; 16], now) -> Result<ChatProfile>`; requires a preview with token and overlay node ID.
  - `record_incoming_request(assertion: &ChatIdentityAssertion, token: Option<[u8; 32]>, request_id: [u8; 16], now) -> Result<IncomingRequestOutcome>` where the outcome is `Created`, `Idempotent`, `AcceptedContact`, or `Rejected`.
  - `accept_incoming(signing_key, now) -> Result<()>`, `decline_incoming(signing_key, now) -> Result<()>`, `record_accept(signing_key, now) -> Result<()>`, `record_decline(signing_key, now) -> Result<()>`, `can_send(signing_key) -> Result<bool>`, `can_receive(signing_key) -> Result<bool>`.
  - `queue_outgoing_message(signing_key, message_id: [u8; 16], body: &str, timestamp: u64, now) -> Result<StoredMessage>`; returns `ChatError::RateLimited` when the contact has 30 new messages in the last 60 seconds.
  - `store_incoming_message(signing_key, message_id, body, timestamp, now) -> Result<IncomingMessageOutcome>` with `Stored`, `Duplicate`, and `RateLimited`; counts pending incoming requests and rejects a new unknown request when `MAX_PENDING_REQUESTS` is reached in `record_incoming_request`.
  - `mark_delivered(message_id, now)`, `mark_retry(message_id, attempts, next_retry_at, now)`, `mark_unconfirmed(message_id, now)`, `due_retries(now) -> Result<Vec<StoredMessage>>`, `list_messages(signing_key, limit, before_timestamp) -> Result<Vec<StoredMessage>>`.
  - `set_muted(signing_key, muted, now)`, `set_presence_enabled(signing_key, enabled, now)`, `record_presence(signing_key, now)`, `record_address_proof(signing_key, address, now)`.
  - `contact_route(signing_key) -> Result<Option<(String, [u8; 32], Option<SocketAddr>, Option<[u8; 32]>)>>` (signing key, overlay ID, endpoint, pending token) for the engine.

- [ ] **Step 1: Write the failing service tests**

- `preview_contact_stores_token_without_sending`: import a code; flags false; token present in state; profile JSON and Debug do not contain the token.
- `incoming_request_redeems_invitation_once`: valid token creates a pending request and sets `redeemed_by`; same token from same key is idempotent; same token from a different key is rejected; expired/redeemed token rejected.
- `pinned_contact_request_requires_matching_assertion`: a known contact with a changed overlay/noise key is rejected without `replace`.
- `crossed_requests_need_both_accepts`: both directions set; `can_send` is false until both `accepted_incoming` and `accepted_outgoing`; one-way request accepts after the recipient accepts and the initiator records Accept.
- `decline_and_block_clear_requests`: decline clears request flags and token; block removes contact and prevents reimport; unblock does not restore.
- `incoming_message_dedupes_and_persists`: first store `Stored`, second `Duplicate`; state/message count stays 1; invalid UTF-8/oversize/empty body rules.
- `outgoing_message_retry_states`: queue Pending, mark retry, mark delivered, mark unconfirmed; `due_retries` honors next_retry_at.
- `messages_list_is_paginated_newest_first`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat service`
Expected: FAIL with missing methods.

- [ ] **Step 3: Implement the request state machine**

Canonicalize signing keys with the existing curve validation. `record_incoming_request` verifies the assertion network/time via `assertion.verify` using the assertion's own keys and the expected network (the engine has already checked the Noise remote static key and overlay source); it checks blocks, finds an existing contact by signing key, rejects a changed overlay/noise key, and handles the invitation:
- If the contact already has `accepted_incoming` or `accepted_outgoing` with matching keys, return `AcceptedContact` (no token needed).
- If the contact has `outgoing_request` (crossed), keep it and set `incoming_request`.
- If the contact is new, require a valid token; create the contact from the assertion with `incoming_request = true`, `request_id`, `invitation_token = None`.
- For the invitation: if expired or `redeemed_by` is another signing key, reject; if unredeemed, set `redeemed_by = signing_key` and `redeemed_at = now`; if redeemed by the same key, idempotent.
- Persist and return `Created`/`Idempotent`.

`can_send`: for a contact with `outgoing_request && incoming_request`, require `accepted_incoming && accepted_outgoing`; for one-way outgoing require `accepted_outgoing`; for one-way incoming require `accepted_incoming`. `can_receive` is the symmetric condition for the peer's ability to send. `store_incoming_message` checks `can_receive` before storing, checks timestamp/body, and atomically appends the message and seen entry. `queue_outgoing_message` checks `can_send`, body ≤ 8 KiB valid UTF-8, appends Pending. `enforce_retention` runs on save.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/contact.rs vtorrent-chat/src/service.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add requests, acceptance, and message operations"
```

---

### Task 5: Chat engine: handshakes, sessions, requests, messages, retries

**Files:**
- Create: `vtorrent-chat/src/engine.rs`
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `engine.rs` (two-engine in-memory loopback)

**Interfaces:**
- Consumes: `Handshake`, `Session`, `OuterFrame`, `HandshakePayload`, `TransportFrame`, `Reassembler`, `ChatService`, `ChatRoute`.
- Produces:
  - `pub struct ChatDatagram { pub to_node_id: String, pub payload: Vec<u8> }` (`payload` is the encoded `NetMessage` `"chat"` payload without the outer NetMessage envelope? Define: `payload` is the inner chat frame, and the Tauri/overlay layer wraps it in `NetMessage` with command `"chat"`; the node ingress provides the `NetMessage.payload`.)
  - `pub struct ChatEngineOutput { pub datagrams: Vec<ChatDatagram>, pub events: Vec<ChatEvent> }` and `pub enum ChatEvent { Unread { contact_signing_key: String }, AddressProof { contact_signing_key: String, address: String, verified_at: u64 } }`.
  - `pub struct ChatEngine { identity, store, network, route, sessions, handshakes, reassembly, ... }`.
  - `ChatEngine::new(identity, store, route) -> Self`.
  - `profile(now)`, `enable(now) -> Result<(ChatProfile, Vec<ChatDatagram>)>`, `disable(now) -> Result<()>`, `rotate_invitation(now)`, `import_contact(qr, alias, replace, now)`, `request_contact(signing_key, now) -> Result<Vec<ChatDatagram>>`, `accept_contact(signing_key, now) -> Result<Vec<ChatDatagram>>`, `decline_contact(signing_key, now) -> Result<Vec<ChatDatagram>>`, `block(signing_key, now)`, `unblock`, `remove_contact`, `set_muted`, `set_presence_enabled`, `queue_message(signing_key, body, now) -> Result<(StoredMessage, Vec<ChatDatagram>)>`, `list_messages`, `handle_datagram(from_node_id, payload, now) -> Result<ChatEngineOutput>`, `tick(now) -> Result<ChatEngineOutput>`. Invalid, unauthorized, or unknown-session frames return `Ok(ChatEngineOutput::default())` so the worker drops them without surfacing errors; store and internal failures return errors.
  - `pub struct EngineStats` or test accessors for sessions/handshakes? Tests can assert behavior through messages and store.

- [ ] **Step 1: Write the failing two-engine tests**

Test harness: two temp stores, two `ChatIdentity`s, two `ChatRoute`s; a `deliver(from, to, output)` loop calls `to.handle_datagram(from_node_id, payload, now)` and collects `output.datagrams` replies.

- `request_accept_and_message_round_trip`: A imports B's QR, requests; B receives a pending request; B accepts; A receives Accept; A sends `"hello"`; B stores it; A gets Ack and the message is Delivered; B sends a reply on the same session; A stores it.
- `unknown_initiator_without_token_gets_no_reply`: handshake message 1 without a token or with a wrong/redeemed token returns no datagram; no contact/request is created.
- `crossed_requests_require_both_accepts`: A and B request each other; neither can send until both accept; messages before acceptance are rejected and not stored.
- `message_loss_and_duplicate_ack`: drop the first Ack, tick retries with the same message ID and a fresh transport nonce; deliver the message twice; recipient stores once and re-acks; sender becomes Delivered; after all retries without Ack it becomes Unconfirmed.
- `udp_reordering_fragmentation_and_replay`: deliver fragments out of order; duplicate and old nonces are dropped; conflicting fragment drops the message; a replayed completed message is re-acked but not stored twice.
- `rate_budgets_drop_floods_and_reject_excess_requests`: 11th handshake in a minute from one peer is dropped; per-peer and global frame/byte budgets drop excess input including repeated frames; a 51st pending incoming request is rejected; a 31st new message in a minute is rejected or not stored.
- `stale_timestamp_oversize_and_bad_recipient_are_rejected`.
- `restart_resumes_pending_without_duplicate_history`: build a new engine from the same store after an Unconfirmed message; `tick` resends and a duplicate incoming is not stored.
- `handshake_retries_and_accept_retries_are_bounded`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat engine`
Expected: FAIL with missing module.

- [ ] **Step 3: Implement the engine**

Handshake/initiation:
- Generate a random 16-byte session ID. For a request, build `HandshakePayload { assertion, invitation_token: Some(token) }`; for an accepted contact, token None. Build `Handshake::initiator` with the contact's chat Noise key and ordered overlay IDs (own, peer), write message 1, wrap in `OuterFrame::Handshake`, and store a pending handshake with purpose `Request` or `Session`, retry times 1/2/4 seconds, and expiry 30s.
- `request_contact` calls `prepare_outgoing_request` with the session ID as request ID and returns the handshake datagram.
- `accept_contact` calls `accept_incoming` and seals an `Accept` frame (message_id = request ID). If the contact has an established session, return it immediately. If not, start a fresh handshake (token None) and queue the Accept frame to flush when message 2 completes; retry Accept up to three times at 1, 2, and 4 seconds. Duplicate Accepts are idempotent.
- `handle_datagram`:
  - Decode `OuterFrame`; for Handshake, find/create a responder handshake for `(from_node_id, session_id)`. For a new session, build `Handshake::responder`; read message 1 payload; decode `HandshakePayload`; verify assertion with `expected_noise = handshake.remote_static()` and `expected_overlay = source`; call `service.record_incoming_request` (which validates the token/contact) or, for an accepted pinned contact, require matching keys. If accepted/valid, write message 2 with the responder's assertion, cache the response keyed by `(from_node_id, session_id)` for 30s, install the session, and return the handshake reply. If invalid, drop silently. Cache/reply idempotently for duplicate message 1.
  - Initiator receiving a Handshake message with a pending session: read message 2 payload, verify the responder assertion against the pinned contact, install the session, remove the pending handshake. If the purpose was Session, flush due messages; if Request, wait for Accept.
  - Transport: find the session by `session_id`; open the outer frame with AD; decode inner `TransportFrame`; check from/to/session/timestamp; handle Message (reassembly; on complete call `store_incoming_message`; on `Stored` and not muted push `ChatEvent::Unread`; return Ack; on Duplicate re-ack; on Conflict ignore), Ack (mark delivered), Accept (record_accept; flush due messages), Decline, Presence (record_presence), Proof (Task 9 verifies and pushes `ChatEvent::AddressProof`).
  - Re-send/retry: `tick` expires handshakes/sessions/reassembly, retries handshake message 1 and cached message 2, initiates a fresh handshake for accepted contacts with pending messages when no session exists, sends due message retries (1,2,4,8s) and marks Unconfirmed after the 8s attempt fails, retries Accept/Decline up to 3 times, and handles presence heartbeats (Task 9).
- Session selection: `sessions: HashMap<[u8;16], PeerSession>` plus a map `(peer, initiator_role) -> session_id`; outbound uses an established session this side initiated if present, otherwise the peer-initiated session. Expire after 5 minutes idle.
- Never hold a session across store errors; on `ChatService` errors drop the session? At least log and return.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/engine.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add encrypted chat engine and loopback tests"
```

---

### Task 6: Node overlay ingress, transport handle, and public testnet overlay

**Files:**
- Create: `vtorrent-node/src/node/chat.rs` (or extend `overlay.rs`)
- Modify: `vtorrent-node/src/node/mod.rs`
- Modify: `vtorrent-tauri/src/commands/node.rs`
- Modify: `vtorrent-tauri/src/commands/node/tests.rs`
- Test: node tests for overlay routing and chat handle; node config test

**Interfaces:**
- Consumes: `Overlay`, `OverlayEvent`, `Endpoint`, `NetMessage`, `MAX_PAYLOAD_SIZE`.
- Produces:
  - `pub struct OverlayChatDatagram { pub from_node_id: String, pub payload: Vec<u8> }` in `vtorrent-node` (the node does not depend on `vtorrent-chat`; Tauri maps it to the engine input).
  - `pub struct ChatOverlay { overlay: Overlay, node_id: String }` with `pub fn node_id(&self) -> &str`, `pub fn endpoint(&self) -> Option<std::net::SocketAddr>`, `pub async fn connect(&self, node_id: &str, endpoint: std::net::SocketAddr) -> Result<()>`, `pub async fn connect_endpoint(&self, endpoint: &Endpoint) -> Result<()>`, `pub async fn send(&self, node_id: &str, payload: &[u8]) -> Result<()>`, `pub async fn is_connected(&self, node_id: &str) -> bool`, `pub async fn known_endpoint(&self, node_id: &str) -> Option<Endpoint>`.
  - `Node::enable_chat(&mut self) -> (mpsc::Receiver<OverlayChatDatagram>, watch::Receiver<Option<ChatOverlay>>)`; sets a bounded `chat_tx` (256) and overlay watch; called before `node.start()`.
  - Route overlay payloads: after decoding `NetMessage`, if the command is exactly `"chat"` (zero-padded), send a bounded clone to the chat channel with `try_send` and never send it to chain ingress. Drop if full or payload > `MAX_CHAT_FRAME` (the outer chat frame max 1,131). Non-chat commands keep the existing chain path.
  - `apply_testnet_profile` sets `config.use_overlay = true`; update its test.

- [ ] **Step 1: Write the failing node tests**

- `chat_overlay_command_is_routed_and_not_chain_dispatched`: build a decoded `NetMessage` with command `"chat"`; the routing helper returns `Chat` and does not enqueue chain; a `"ping"` message still goes to chain.
- `chat_ingress_drops_oversize_and_full_queue_without_blocking`: oversize payload is dropped; filling the bounded queue drops new messages without awaiting.
- `chat_overlay_handle_exposes_node_id_and_advertised_endpoint`: start an overlay with a loopback advertised address on an ephemeral port; the watch yields a handle with the same node ID and endpoint; `send` to an unknown peer returns an error.
- `public_testnet_profile_enables_overlay`: `apply_testnet_profile` sets `use_overlay` true; local regtest/isolated still disables it.
- Existing `apply_testnet_profile` test at `vtorrent-tauri/src/commands/node/tests.rs:509` updated.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-node chat` and `cargo test -p vtorrent-tauri --lib apply_testnet_profile`
Expected: FAIL with missing chat handle/route and `use_overlay` false.

- [ ] **Step 3: Implement the node chat channel and transport handle**

Add `chat_tx: Option<mpsc::Sender<OverlayChatDatagram>>` and `chat_overlay_tx: Option<watch::Sender<Option<ChatOverlay>>>` to `Node`. In `start_overlay`, send `Some(ChatOverlay { overlay: overlay.clone(), node_id: overlay.keypair.node_id() })` after successful start; if overlay is disabled or fails, send `None`. In the overlay event task, factor the decoded-message routing into a helper that checks the command and sends to `chat_tx` with `try_send`, otherwise to `overlay_ingress_tx`. The chat handle's `endpoint()` is `overlay.our_endpoint().map(|e| e.addr)`; `connect` builds `Endpoint::new(node_id.to_string(), endpoint)` and calls `overlay.connect`. `known_endpoint` searches `overlay.known_endpoints()`.

Update the desktop testnet profile to enable overlay. Do not change daemon/local regtest defaults.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-node` and `cargo test -p vtorrent-tauri --lib apply_testnet_profile`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-node/src/node vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/commands/node/tests.rs
git commit -m "feat(chat): route overlay chat datagrams and enable testnet overlay"
```

---

### Task 7: Tauri chat worker, transport, and network commands

**Files:**
- Create: `vtorrent-tauri/src/chat_runtime.rs`
- Modify: `vtorrent-tauri/src/commands/chat.rs`
- Modify: `vtorrent-tauri/src/state.rs`
- Modify: `vtorrent-tauri/src/commands/node.rs`
- Modify: `vtorrent-tauri/src/main.rs`
- Test: `vtorrent-tauri/src/chat_runtime.rs` tests and updated `commands/chat.rs` tests

**Interfaces:**
- Consumes: `ChatEngine`, `ChatDatagram`, `ChatOverlay`, `ChatService`, `require_vtr_holding`, `AppHandle`.
- Produces:
  - `pub trait ChatTransport: Send + Sync` with `node_id() -> &str`, `endpoint() -> Option<SocketAddr>`, `send(node_id, payload) -> BoxFuture<Result<(), String>>`, `connect(node_id, endpoint) -> BoxFuture<Result<(), String>>`; production `OverlayTransport(ChatOverlay)`; test `ChannelTransport`.
  - `pub enum ChatCommand` for network and route-aware actions: `Enable { reply }`, `Disable { reply }`, `Profile { reply }`, `RotateInvitation { reply }`, `Request { signing_key, reply }`, `Accept { signing_key, reply }`, `Decline { signing_key, reply }`, `Send { signing_key, body, reply }`, `List { signing_key, limit, before, reply }`, `SetMuted { signing_key, muted, reply }`, `SetPresence { signing_key, enabled, reply }`, `SendProof { signing_key, payload, reply }`, `Stop`.
  - `pub struct ChatWorkerHandle { tx: mpsc::Sender<ChatCommand> }` in `AppState` (`pub chat_worker: TokioMutex<Option<ChatWorkerHandle>>`).
  - Tauri commands: `request_chat_contact`, `accept_chat_request`, `decline_chat_request`, `send_chat_message`, `list_chat_messages`, `mute_chat_contact`, `set_chat_presence_enabled`. Existing Phase 1 commands remain and share `chat_lock`.
  - Worker lifecycle: spawn in `start_node` after `node.enable_chat()`; it receives `(chat_rx, overlay_watch, command_rx, app_handle, transport_factory)`. It validates access (node, wallet unlock, holding, chat enabled) before building an engine; builds `ChatRoute` from the overlay handle node ID and endpoint; on access loss drops the engine and clears sessions; on `stop_node` the worker stops. On every ingress/tick/command it checks access and revalidates at most every 2 seconds. The worker acquires `chat_lock` around store operations and never holds it across transport awaits.
  - Commands that need network return `TauriError::Chat("chat is offline/unavailable")` when no overlay handle; local history/list commands can work while overlay is unavailable but still require unlock/holding.

- [ ] **Step 1: Write the failing worker tests**

Use `ChannelTransport` with two worker instances? The worker needs `AppHandle`; for protocol tests use two `ChatEngine`s (Task 5). Worker tests with one Tauri mock app and a fake transport:
- `worker_drops_engine_on_lock_and_returns_locked`: enable chat, unlock/holding, start worker, request a send; clear RPC unlock; send command returns `locked`; engine/session map is empty (test accessor).
- `worker_rebuilds_engine_after_unlock_and_receives_ingress`: feed a handshake frame from a second engine through the ingress channel while eligible; the worker emits the reply on the fake transport; after lock and unlock, a new handshake is required.
- `send_message_requires_enabled_chat_and_route`: with overlay handle `None`, send returns offline; with a route, sends a handshake or message datagram via the transport.
- `phase_one_commands_still_work_without_worker`: existing enable/profile/import/block tests remain green.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-tauri --lib chat_runtime`
Expected: FAIL with missing worker/commands.

- [ ] **Step 3: Implement the worker and commands**

`OverlayTransport::send` calls `ChatOverlay::send(node_id, payload)`. `connect` calls `ChatOverlay::connect`. The worker maps `ChatEngineOutput.datagrams` to transport sends and forwards `ChatEngineOutput.events` to the frontend (Task 9); if no route is connected, call `connect` with the contact route endpoint before sending, with a bounded timeout, and drop/retry on failure without blocking the worker loop (spawn send task or select). The worker receives node ingress `OverlayChatDatagram { from_node_id, payload }` and calls `engine.handle_datagram`, sending replies. The ticker runs every 1 second for retries and every 2 seconds for access revalidation. All outbound payloads are the raw inner chat frame; the Tauri overlay transport must wrap them in a `NetMessage` with command `"chat"` encoded with the same 16-byte envelope as the node's `encode_overlay_message`? The overlay `send` expects the application payload that the receiver's `decode_overlay_message` parses as a `NetMessage`. The node inbound `OverlayEvent::DataReceived` gives `NetMessage.payload` (the chat frame). So the Tauri side must encode a `NetMessage` with command `"chat"` and the chat frame payload before `ChatOverlay::send`. Use `vtorrent_p2p::message::NetMessage::new("chat", payload)` and `encode_overlay_message` (make it public in `vtorrent-node` or duplicate the 16-byte envelope helper). Define `wrap_chat_netmessage(frame: &[u8]) -> Vec<u8>` and test the round trip with node decode.
- The worker's `send` command queues the message via engine, sends returned datagrams, returns the stored message view.
- Existing Phase 1 commands continue to use `ChatService` with route-less QR; after Task 7, the Tauri `enable_chat` command should use the worker/route for the QR (overlay node ID/endpoint) or add a route-aware profile command. Use the worker for `enable`/`profile`/`rotate`? To avoid two sources of truth, make the Tauri `enable_chat`, `get_chat_profile`, and `rotate_chat_invitation` commands go through the worker when it is running, so the QR includes the overlay route; keep direct service fallback when no worker (tests/offline). Document this in the task.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-tauri --lib`
Expected: PASS, including Phase 1 chat tests.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-tauri/src/chat_runtime.rs vtorrent-tauri/src/commands/chat.rs vtorrent-tauri/src/state.rs vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/main.rs
git commit -m "feat(chat): add Tauri chat worker and network commands"
```

---

### Task 8: Desktop request and conversation UI

**Files:**
- Modify: `vtorrent-ui/src/hooks/useChat.ts`
- Modify: `vtorrent-ui/src/pages/ChatPage.tsx`
- Modify: `vtorrent-ui/src/pages/ChatPage.test.tsx`
- Test: page tests for the full journey

**Interfaces:**
- Consumes: new Tauri commands from Task 7, existing Phase 1 commands.
- Produces:
  - `ChatProfile` adds `overlayNodeId: string | null` and `endpoint: string | null` from Task 4.
  - Types `ChatMessageState = 'pending' | 'delivered' | 'unconfirmed'`, `ChatMessage { messageId, contactSigningKey, direction, body, timestamp, state, attempts }`, and commands `listChatMessages`, `requestChatContact`, `acceptChatRequest`, `declineChatRequest`, `sendChatMessage`, `muteChatContact`, `setChatPresenceEnabled`.
  - Page layout: contact list with request badges; incoming request accept/decline; contact preview "Send request"; conversation pane with message bubbles, timestamps, `Pending`/`Delivered`/`Unconfirmed` labels, send form (blocked when not allowed/offline), mute/block controls; QR with route hint; offline/unavailable states; history loaded for the selected contact.

- [ ] **Step 1: Write the failing page tests**

- `shows incoming requests and accepts them`: profile with a pending incoming contact; click Accept; command called; contact moves to accepted.
- `shows a preview and sends the request`: imported preview contact; click Send request; command called; status shows waiting.
- `sends a message and shows delivery state`: accepted contact; type and send; message appears Pending; refresh returns Delivered; label updates.
- `crossed request disables send until both accept`: both flags; send disabled until accept; then enabled.
- `blocks and mutes a contact` and `shows offline/unavailable route`.
- `does not display partial or untrusted HTML`: body rendered as text.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd vtorrent-ui && TMPDIR="$PWD/../target/test-tmp" CI=true pnpm vitest run src/pages/ChatPage.test.tsx`
Expected: FAIL with missing hooks/UI.

- [ ] **Step 3: Implement the UI**

Keep the existing visual language, gutter, and `data-testid` conventions. Poll `listChatMessages` for the selected contact every 1 second while the page is focused and eligible; stop on unmount. Refresh profile after request/accept/decline/block/mute. Do not show message bodies in notifications or titles. Show "Re-import code" for legacy contacts without an overlay node ID. Show the route/endpoint in the QR card and a clear offline notice when the overlay is unavailable.

- [ ] **Step 4: Run lint, tests, and the build**

Run: `cd vtorrent-ui && pnpm lint && TMPDIR="$PWD/../target/test-tmp" CI=true pnpm test && TMPDIR="$PWD/../target/test-tmp" CI=true pnpm build`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useChat.ts vtorrent-ui/src/pages/ChatPage.tsx vtorrent-ui/src/pages/ChatPage.test.tsx
git commit -m "feat(chat): add encrypted conversation UI"
```

---

### Task 9: Presence, optional address proof, and generic notifications

**Files:**
- Modify: `vtorrent-chat/src/engine.rs`, `model.rs`, `service.rs`
- Modify: `vtorrent-tauri/src/chat_runtime.rs`, `commands/chat.rs`, `main.rs`
- Modify: `vtorrent-ui/src/hooks/useChat.ts`, `ChatPage.tsx`, tests
- Test: engine/service/Tauri/page tests

**Interfaces:**
- Presence: `set_presence_enabled` exists; engine `tick` sends a Presence frame every 30 seconds to accepted contacts with presence enabled and an active session; incoming Presence calls `record_presence(contact, now)`; UI treats a contact as online while `last_seen_at` is within 90 seconds; stop sending on lock/disable/eligibility loss; no public probe response to non-contacts.
- Address proof:
  - `ChatProofPayload { version: 1, network, from_signing_key, to_signing_key, address, challenge: [u8; 16], issued_at, expires_at, signature_b64 }` encoded inside a `Proof` frame. Domain string `vtorrent-chat-address-proof-v1\n<network>\n<from_signing_key>\n<to_signing_key>\n<address>\n<challenge>\n<issued_at>\n<expires_at>`.
  - `ChatEngine::send_proof(signing_key, payload, now) -> Result<Vec<ChatDatagram>>` seals and sends a Proof frame on an established session (starting a handshake if needed).
  - Tauri commands `preview_chat_address_proof(address)` (returns the exact message, no key access) and `send_chat_address_proof(contact_signing_key, address, challenge, expires_at)` (requires unlocked wallet; signs with `Wallet::wif_for_address(address)` + `vtorrent_core::message::sign_message`, calls `ChatCommand::SendProof`, and returns the preview). The UI requires explicit confirmation after displaying the message; never auto-send.
  - Recipient verifies signature with `vtorrent_core::message::verify_message`, checks network, both signing keys, address, challenge, and expiry; the engine calls `ChatService::record_address_proof(signing_key, address, now)` to store `verified_address`/`verified_at` on the contact (encrypted) and the UI shows it. The engine handles an incoming `Proof` frame and returns a `ChatEvent::AddressProof` for the UI.
- Notifications: on a stored incoming message, worker emits a Tauri `chat-unread` event with the contact alias and count only (no body). Muted contacts do not emit. The frontend shows a generic in-app notice and unread badge; no OS preview.

- [ ] **Step 1: Write failing tests** for presence heartbeat/expiry/opt-in, proof preview/sign/verify/tamper/expiry, muted notification suppression, and explicit confirmation.
- [ ] **Step 2: Run tests to verify they fail.**
- [ ] **Step 3: Implement presence, proof, and notification paths.**
- [ ] **Step 4: Run all chat/Tauri/frontend tests.**
- [ ] **Step 5: Commit** `feat(chat): add presence, address proof, and generic notifications`.

---

### Task 10: Documentation, real overlay integration, and full gate

**Files:**
- Modify: `docs/chat.md`, `docs/superpowers/specs/2026-12-15-chat-design.md`, `docs/superpowers/specs/2026-12-16-chat-wire-design.md`, `docs/torrent-testnet-audit-2026-12-14.md`
- Create or extend integration tests: `vtorrent-chat/tests` or `vtorrent-tauri` loopback test with two `Overlay` instances or a `ChatEngine` two-client test plus node routing test
- Test: full release gate

- [ ] **Step 1: Add a two-client integration test** that runs the node chat routing with two local overlay handles (advertised loopback addresses) or two Tauri workers with real overlay transports, exchanges a request, acceptance, and message, verifies the payload, and checks blocking. If the overlay STUN path is unavailable locally, use an advertised loopback endpoint and document the direct-session evidence.
- [ ] **Step 2: Update `docs/chat.md`** with Phase 2A behavior, route requirements, request/crossed rules, delivery states, presence, proof, limits, and the Phase 2B deferred list (HTTP RPC/daemon chat, magnet/torrent/trade threads, relay sending).
- [ ] **Step 3: Update the audit matrix** for encrypted direct messages, contact discovery/blocking, and the Phase 1/2A status.
- [ ] **Step 4: Run the full Rust and frontend checks and the release gate** with `TMPDIR="$PWD/target/test-tmp"`:
  `RUN_DESKTOP_E2E=1 RUN_AUDIT=1 scripts/release-check.sh >target/chat-messaging-gate.log 2>&1`
  Expected: `result=ok`; audit consumer check lists `x25519-dalek` only.
- [ ] **Step 5: Commit** `docs(chat): record phase 2A messaging`.

---

## Deferred to Phase 2B

- HTTP RPC `/api/v1/chat` and the daemon-backed chat session. It needs chat secrets in the RPC wallet state and the daemon overlay chat channel.
- Magnet sharing, torrent discussions, and trade conversations in chat.
- Automatic outbound relay sending and relay-path proofs.
- Groups, channels, offline delivery, attachments, disappearing messages, multi-device sync.
