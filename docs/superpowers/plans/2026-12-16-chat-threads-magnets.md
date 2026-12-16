# Chat Threads and Magnet Sharing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let accepted chat contacts discuss a torrent or public trade thread and share a magnet card, with an explicit, wallet-gated Download action and no automatic metadata or network activity.

**Architecture:** Extend the existing encrypted `Message` transport frame with one reserved flag bit carrying a bounded, versioned JSON payload (`text`, optional `ThreadRef`, optional `MagnetCard`). Keep the existing Noise session, fragmentation, reassembly, dedupe, Ack, retry, rate-limit, and retention paths. Bump the encrypted chat store to version 3, carry thread/magnet fields through the engine and Tauri worker, and add thread navigation/cards to the React UI.

**Tech Stack:** Rust (edition 2021, serde/serde_json, thiserror, tokio tests), Tauri 2 commands/worker, React + TypeScript + Tailwind, Vitest/Testing Library.

**Spec:** [2026-12-16-chat-threads-magnets-design.md](../specs/2026-12-16-chat-threads-magnets-design.md)

## Global Constraints

- Work only on `feat/chat-threads-magnets`; keep v2.0.0 frozen and do not push without the user's choice.
- No new dependencies. Do not add `vtorrent-torrent` to `vtorrent-chat`; magnet URI validation lives in `vtorrent-chat/src/structured.rs` and must stay bounded and explicit.
- Do not change HTTP RPC routes, daemon chat, relay sending, wallet formats, or the torrent/trade command logic.
- A received magnet card never fetches metadata, resolves DHT, contacts trackers, or adds a torrent. Only an explicit Download click calls the existing `addTorrent` flow.
- Thread/trade state must never contain passphrases, OTPs, preimages, private keys, swap secrets, or wallet credentials.
- `ThreadRef` identity is `(kind, identifier)` only; claimed names/labels are untrusted display text and never affect equality/filtering.
- Structured frames are `FLAG_STRUCTURED = 0x01` only on `TransportKind::Message`; plain text stays raw UTF-8 with `flags = 0`. Invalid structured frames are dropped silently with no Ack and no storage.
- `vtorrent-chat` stays free of UI/Tauri logging of message bodies or metadata; do not add new tracing of thread/magnet content.
- Rust tests: `mkdir -p target/test-tmp` and run with `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"`. Frontend tests from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp"`. `/tmp` is a nearly full tmpfs.
- Format and lint before each commit: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` (scoped cargo test during steps is fine; run final gate in Task 9).
- Avoid comments unless required by existing style; keep public-item doc comments only.

## Review Focus

These are the failure classes most likely to hurt a user or reviewer; each has a test in the owning task.

1. **Hostile or malformed structured frames** (`wrong flags, bad JSON, unknown fields, oversize body, mismatched magnet hash, unsafe Unicode, bad trade reference`): must drop without Ack/storage/network side effects, while valid frames at exact bounds pass. Tests in Task 1 and Task 4.
2. **Cross-client and multi-fragment compatibility** (`structured flag on non-Message, mixed flags across fragments, old Phase 2A clients`): plain frames stay byte-identical; mixed/invalid flags conflict or reject; structured messages remain pending/Unconfirmed rather than falling back to plaintext. Tests in Task 1 and Task 4.
3. **Existing store migration** (`v1 and v2 state files`): v2 data (messages/contacts/blocks/seen/proofs/invitations) survives into v3 unchanged; v1 keeps the documented conservative reset; unknown versions still fail. Tests in Task 2.
4. **Thread identity and entry-flow mistakes** (`same key with different labels, Share with long/unsafe names or many trackers, nav flow auto-selecting the wrong contact, thread navigation with trade secrets`): labels ignored for filtering; Share sanitizes/truncates and drops trackers without failing; arrival requires explicit contact choice; trade state only has public id/label. Tests in Tasks 1, 3, 6, 7, 8.
5. **Magnet Download safety** (`no auto-add on render, no wallet address, backend holding/duplicate error, success without navigation, access-loss clearing`): no `addTorrent` until click; disabled with clear reason; inline errors; generic added notice/link; thread/magnet/draft state cleared on disable/access loss. Tests in Task 8.

---

### Task 1: Structured message protocol and wire flag

**Files:**
- Create: `vtorrent-chat/src/structured.rs`
- Modify: `vtorrent-chat/src/wire.rs` (`CHAT_WIRE_VERSION`, frame validation/decode/tests)
- Modify: `vtorrent-chat/src/reassembly.rs` (`ReassemblyOutcome::Complete` and partial flags/tests)
- Modify: `vtorrent-chat/src/engine.rs` (only update existing `Complete { flags: _, .. }` match to compile)
- Modify: `vtorrent-chat/src/model.rs` (make existing unsafe-character helper `pub(crate)` for reuse)
- Modify: `vtorrent-chat/src/lib.rs` (module + exports)
- Test: inline `#[cfg(test)]` modules in `structured.rs`, `wire.rs`, `reassembly.rs`

**Interfaces:**
- Consumes: existing `ChatError`, `MAX_MESSAGE_BODY = 8192`, `MAX_FRAGMENT_BODY = 960`, `MAX_FRAGMENTS = 9`, existing alias unsafe-character set.
- Produces (exported from `vtorrent-chat/src/lib.rs`):
```rust
pub const FLAG_STRUCTURED: u8 = 0x01; // wire.rs
pub const CHAT_STRUCTURED_VERSION: u8 = 1;
pub const MAX_THREAD_LABEL_BYTES: usize = 128;
pub const MAX_TRADE_REFERENCE_BYTES: usize = 64;
pub const MAX_MAGNET_NAME_BYTES: usize = 128;
pub const MAX_MAGNET_URI_BYTES: usize = 2048;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThreadRef {
    Torrent {
        info_hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Trade {
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
}
impl ThreadRef {
    pub fn validate(&self) -> Result<()>;
    pub fn same_thread(&self, other: &Self) -> bool;
    pub fn label(&self) -> Option<&str>;
    pub(crate) fn key(&self) -> ThreadKey; // private ThreadKey: Torrent(String) | Trade(String)
    pub(crate) fn identifier(&self) -> &str;
}
// PartialEq/Eq manually compare kind + identifier only; Debug redacts label.

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MagnetCard {
    pub info_hash: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size: Option<u64>,
    pub magnet: String,
}
impl MagnetCard { pub fn validate(&self) -> Result<()>; }
// Debug redacts name and magnet URI.

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StructuredMessage {
    pub version: u8,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet: Option<MagnetCard>,
}
impl StructuredMessage {
    pub fn new(text: impl Into<String>, thread: Option<ThreadRef>, magnet: Option<MagnetCard>) -> Self;
    pub fn validate(&self) -> Result<()>;
    pub fn encode(&self) -> Result<Vec<u8>>;
    pub fn decode(bytes: &[u8]) -> Result<Self>;
}
// Debug redacts text, thread label, and magnet content.

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ThreadSummary { pub thread: ThreadRef, pub last_message_at: u64 }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThreadFilter { All, Main, Thread { thread: ThreadRef } }
impl ThreadFilter {
    pub fn validate(&self) -> Result<()>;
    pub fn matches(&self, thread: Option<&ThreadRef>) -> bool;
}
```
- `ThreadFilter` wire JSON: `{"scope":"all"}`, `{"scope":"main"}`, `{"scope":"thread","thread":{"kind":"torrent","info_hash":"...","name":"..."}}`.
- `TransportFrame::validate` and `decode` call a shared check: `Message` allows `flags == 0` or `flags == FLAG_STRUCTURED`; all other kinds require `flags == 0`; reject any other bit (including `0x03`).
- `ReassemblyOutcome::Complete { message_id: [u8; 16], body: Vec<u8>, flags: u8 }`; partials record `flags`, require matching flags on later fragments, and preserve flags on completion. Single-fragment completion returns `frame.flags`.

- [ ] **Step 1: Write failing protocol tests**

Add tests with these assertions:
```rust
// structured.rs
structured_round_trips_and_honors_exact_bounds:
  // 40 lowercase hex hash, 128-byte UTF-8 name/label, 64-byte trade ref,
  // encoded JSON <= 8192; decode(encode) == original; 2048-byte magnet passes.
thread_identity_ignores_labels:
  // same info_hash/reference with different name/label => same_thread() and ==.
structured_decode_rejects_invalid_shapes:
  // unknown field, trailing "{}", version 2, empty/oversize (>8192), no thread/magnet,
  // empty text without magnet, torrent thread/magnet hash mismatch, unsafe bidi/control,
  // "bad ref" reference, reference > 64, magnet missing xt, mismatched xt,
  // whitespace/control in magnet, magnet > 2048 all return Err.
magnet_validation_accepts_case_insensitive_matching_xt:
  // field info_hash must be lowercase; xt urn:btih uppercase matches case-insensitively;
  // multiple matching xt accepted; any mismatched btih xt rejected; magnet:? prefix required.
debug_output_redacts_structured_content:
  // Debug of ThreadRef/MagnetCard/StructuredMessage omits labels, names, text, magnet:?.
```
```rust
// wire.rs
message_structured_flag_is_only_valid_on_message:
  // Message flags 0x01 validates/decodes; Ack/Accept/Decline/Presence/Proof with 0x01 fail;
  // Message flags 0x02 and 0x03 fail; plain Message flags 0 encodes with bytes[2] == 0.
```
```rust
// reassembly.rs
reassembler_preserves_structured_flags:
  // single structured fragment Complete.flags == FLAG_STRUCTURED;
  // multi-fragment matching flags Complete.flags == FLAG_STRUCTURED;
  // mixed 0x00/0x01 fragments => Conflict/Err and no Complete.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat structured::tests wire::tests reassembly::tests`
Expected: FAIL because `structured` module, `FLAG_STRUCTURED`, and flags-preserving outcome do not exist.

- [ ] **Step 3: Implement protocol types, validation, and flags**

Implement `structured.rs` with exact bounds:
- Torrent `info_hash`: exactly 40 ASCII lowercase hex (`0-9a-f`). Optional `name`: at most 128 UTF-8 bytes, reject control and the same bidi/format ranges as `is_unsafe_alias_char` (make that helper `pub(crate)` in `model.rs` and reuse it).
- Trade `reference`: 1..=64 ASCII bytes, every char in `[A-Za-z0-9:_.-]`. Optional `label`: at most 128 UTF-8 bytes, same safe-text rule as torrent name.
- `MagnetCard`: lowercase 40-hex `info_hash`; `name` 1..=128 UTF-8 bytes safe text; `total_size` any `u64`; `magnet` 1..=2048 UTF-8 bytes, no char where `is_control()` or `is_whitespace()`, starts with `magnet:?`; split raw query on `&`, require every parameter to have `=`, and for every `xt` parameter require `urn:btih:<40 hex>` whose 40-hex value equals `info_hash` case-insensitively; require at least one `xt`; accept other params.
- `StructuredMessage`: `version == 1`; at least one of `thread`/`magnet` present; `text` may be empty only when `magnet.is_some()`; validate present thread/magnet; if both torrent thread and magnet, hashes must equal; `encode` serializes then rejects encoded length > `MAX_MESSAGE_BODY`; `decode` rejects empty/oversize bytes before `serde_json::from_slice` (fully consumed, unknown fields rejected), then validates.
- Custom `Debug` implementations redact text, labels/names, and magnet URI; expose safe `label()` for summaries.
- Wire/reassembly: add `FLAG_STRUCTURED`, shared flag check, partial flags matching, and `flags` in Complete. Update existing engine match arm to ignore flags for now.

- [ ] **Step 4: Run tests to verify pass**

Run the command from Step 2 (also full `cargo test -p vtorrent-chat --lib wire::tests reassembly::tests structured::tests`).
Expected: PASS; existing plain-frame tests remain green.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-chat/src/structured.rs vtorrent-chat/src/wire.rs vtorrent-chat/src/reassembly.rs vtorrent-chat/src/model.rs vtorrent-chat/src/engine.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add structured message protocol"
```

---

### Task 2: Chat store version 3 and message validation

**Files:**
- Modify: `vtorrent-chat/src/model.rs` (`StoredMessage`, `CHAT_STATE_VERSION`, migrations, validation/retention, debug, tests)
- Modify: `vtorrent-chat/src/store.rs` (load migration, tests)
- Update `StoredMessage` literal constructors in `vtorrent-chat/src/service.rs` (temporary `thread: None, magnet: None` until Task 3 owns payload plumbing)

**Interfaces:**
- Consumes: `StructuredMessage`, `ThreadRef`, `MagnetCard`, validation/encode from Task 1.
- Produces:
```rust
pub const CHAT_STATE_VERSION: u32 = 3;
impl StoredMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>;
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet: Option<MagnetCard>;
    pub fn storage_size(&self) -> usize; // encoded structured JSON length when thread/magnet present, else body.len()
}
impl ChatState {
    pub fn migrate_v1(&mut self); // existing conservative reset, sets version 3
    pub fn migrate_v2(&mut self); // if version == 2 set version = 3 preserving every field
}
```
- `ChatStore::load`: if `version == 1` call `migrate_v1`; if `version == 2` call `migrate_v2`; then `validate()`. `save` requires version 3.

- [ ] **Step 1: Write failing model/store tests**

Add/update tests with these assertions:
```rust
// model.rs
stored_message_thread_and_magnet_round_trip:
  // serde round-trip preserves thread/magnet; Debug does not contain body, label, name, magnet URI.
validate_messages_checks_structured_bounds:
  // magnet-only with body "" validates; empty body with no magnet fails;
  // empty body with only thread fails; mismatched torrent/magnet fails; unsafe label fails;
  // encoded structured payload > MAX_MESSAGE_BODY fails state validation.
migrate_v2_only_bumps_version:
  // state.version = 2 with contacts/messages/seen/proofs/invitation; migrate_v2 => 3,
  // all collections/fields preserved.
// store.rs
v2_state_migrates_to_v3_preserving_data:
  // encrypted version-2 JSON with contact, plain message, seen, invitation loads as version 3,
  // thread/magnet None, same ids/body; save persists {"version": 3}.
v1_state_migrates_to_v3_with_documented_reset:
  // existing v1 test updated: version == 3, contacts/blocks/invitation preserved, v1-only fields reset.
structured_payload_bytes_count_toward_retention:
  // store messages with large magnets so encoded sizes exceed MAX_STORED_BODY_BYTES;
  // oldest evicted based on structured payload size, newest kept.
migration_rejects_unknown_store_version:
  // raw version 4 rejected; version 2 accepted; save with version 2 rejected (save_requires_version_three).
```
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat model::tests store::tests`
Expected: FAIL because store is version 2 and fields/migrations are missing.

- [ ] **Step 3: Implement store version 3**

Add serde-defaulted optional fields and `storage_size`. Update `Debug` to emit `"[REDACTED]"` for thread/magnet when present. Bump constant to 3; keep `migrate_v1` reset behavior and set version to `CHAT_STATE_VERSION`; add `migrate_v2` preserving all fields. Update `store.rs` load branch and tests. In `validate_messages`: plain messages require non-empty body and length <= `MAX_MESSAGE_BODY`; structured messages allow empty body only when magnet present (enforced by `StructuredMessage::validate`), validate/encode a `StructuredMessage` built from stored body/thread/magnet, reject encoded length > `MAX_MESSAGE_BODY`, and map errors to `ChatError::Corrupt`. Sum `storage_size()` into `MAX_STORED_BODY_BYTES` in both `validate` and `enforce_retention` (subtract same size when evicting). Update all `StoredMessage` literals in the crate with `thread: None, magnet: None` for now.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2. Expected: PASS, including existing retention/dedupe tests.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-chat/src/model.rs vtorrent-chat/src/store.rs vtorrent-chat/src/service.rs
git commit -m "feat(chat): migrate encrypted store to version 3"
```

---

### Task 3: Service payload support, thread filtering, and summaries

**Files:**
- Modify: `vtorrent-chat/src/service.rs`
- Modify: `vtorrent-chat/src/engine.rs` (update existing call sites only: pass `None, None` and `ThreadFilter::All`)
- Modify: `vtorrent-chat/src/engine.rs` existing `list_messages` call sites/tests to pass `ThreadFilter::All`
- Modify: `vtorrent-tauri/src/chat_runtime.rs` and `vtorrent-tauri/src/commands/chat.rs` existing `list_messages` call sites only (pass `ThreadFilter::All`)
- Modify: `vtorrent-node/src/node/chat_integration_tests.rs` existing `list_messages` calls only (pass `ThreadFilter::All`)
- Test: inline service tests

**Interfaces:**
- Consumes: `ThreadRef`, `MagnetCard`, `ThreadFilter`, `ThreadSummary`, `StructuredMessage`, `StoredMessage::storage_size`.
- Produces:
```rust
impl ChatService {
    pub fn queue_outgoing_message(
        &self, signing_key: &str, message_id: [u8; 16], body: &str,
        thread: Option<ThreadRef>, magnet: Option<MagnetCard>, timestamp: u64, now: u64,
    ) -> Result<StoredMessage>;
    pub fn store_incoming_message(
        &self, signing_key: &str, message_id: [u8; 16], body: &str,
        thread: Option<ThreadRef>, magnet: Option<MagnetCard>, timestamp: u64, now: u64,
    ) -> Result<IncomingMessageOutcome>;
    pub fn list_messages(
        &self, signing_key: &str, limit: usize, before_timestamp: Option<u64>, filter: ThreadFilter,
    ) -> Result<Vec<StoredMessage>>;
    pub fn list_threads(&self, signing_key: &str) -> Result<Vec<ThreadSummary>>;
}
impl ChatEngine {
    pub fn list_messages(
        &self, signing_key: &str, limit: usize, before_timestamp: Option<u64>, filter: ThreadFilter,
    ) -> Result<Vec<StoredMessage>>;
}
```
- Validation: if `thread` and `magnet` are both `None`, keep existing plain-body checks. Otherwise build `StructuredMessage` from body + fields, validate/encode, and require encoded length <= `MAX_MESSAGE_BODY`. Store `thread`/`magnet` on `StoredMessage`. Do not include payload content in error strings.
- `list_messages`: validate `filter`, then apply `filter.matches(message.thread.as_ref())` before timestamp/pagination/sort/truncate.
- `list_threads`: validate signing key, load state, include only messages with `thread.is_some()`, no message bodies in output. Group by `ThreadRef::key()`; `last_message_at` is max message timestamp; label comes from the highest `(timestamp, created_at)` message whose thread label is non-empty, else `None`; construct a thread with that key/label. Sort summaries by `last_message_at` descending, then kind/identifier ascending.

- [ ] **Step 1: Write failing service tests**

Add tests with these assertions:
```rust
queue_and_store_structured_message_round_trip:
  // queue_outgoing_message with torrent thread + matching magnet stores fields and pending state;
  // store_incoming_message returns Stored, preserves body/thread/magnet; repeat returns Duplicate;
  // empty body with magnet succeeds.
structured_payload_is_validated_and_rate_limited_as_one:
  // mismatch/invalid thread/magnet/oversize encoded returns Err without saving;
  // 30 structured messages accepted, 31st returns RateLimited.
list_messages_filters_all_main_and_thread_ignoring_labels:
  // main message, torrent thread with label A, same thread with label B, trade thread;
  // All returns all; Main returns only no-thread; Thread with label C matches torrent key;
  // Thread other key empty.
list_threads_returns_newest_label_and_newest_first:
  // threads from multiple messages/contacts; newest sorted by last_message_at;
  // later label-less message keeps newest non-empty earlier label; body text never appears.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat service::tests`
Expected: FAIL because signatures/fields/list_threads are missing.

- [ ] **Step 3: Implement service changes and compile call-site updates**

Implement validation helper and signatures above; update stored message literals with `thread`/`magnet`. Add `list_threads`. Update every workspace `list_messages` caller/test to pass `ThreadFilter::All` (engine wrapper, internal engine lookups, Tauri list commands/tests, node integration test), and update queue/store callers to pass `None, None` for plain text. Update all service tests accordingly.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `cargo check --workspace --all-targets --all-features` with TMP env.
Expected: PASS and workspace compiles.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-chat/src/service.rs vtorrent-chat/src/engine.rs vtorrent-tauri/src/chat_runtime.rs vtorrent-tauri/src/commands/chat.rs vtorrent-node/src/node/chat_integration_tests.rs
git commit -m "feat(chat): add structured message service and thread summaries"
```

---

### Task 4: Engine structured send, receive, retries, and real-overlay proof

**Files:**
- Modify: `vtorrent-chat/src/engine.rs` (structured queue/inbound/retry, flags in sealing, list_threads, tests)
- Modify: `vtorrent-node/src/node/chat_integration_tests.rs` (extend real-overlay test)
- Test: inline engine tests + node integration test

**Interfaces:**
- Consumes: `StructuredMessage`, `FLAG_STRUCTURED`, `ReassemblyOutcome::Complete { message_id, body, flags }`, service signatures from Task 3.
- Produces:
```rust
impl ChatEngine {
    pub fn queue_structured_message(
        &mut self, signing_key: &str, text: &str,
        thread: Option<ThreadRef>, magnet: Option<MagnetCard>, now: u64,
    ) -> Result<(StoredMessage, Vec<ChatDatagram>)>;
    pub fn list_messages(
        &self, signing_key: &str, limit: usize, before_timestamp: Option<u64>, filter: ThreadFilter,
    ) -> Result<Vec<StoredMessage>>;
    pub fn list_threads(&self, signing_key: &str) -> Result<Vec<ThreadSummary>>;
}
```
- `queue_message` remains plain text and passes `(None, None)` to the service. `queue_structured_message` requires at least one of `thread`/`magnet` (rejecting both `None` as a serialization error), then shares the can-send/require-peer/queue/session-handshake path, storing text/thread/magnet; rejects invalid payload via service before storing.
- `send_message_on_session`: if both stored `thread` and `magnet` are `None`, use `flags = 0` and raw `body.as_bytes()`; otherwise reconstruct `StructuredMessage { version: CHAT_STRUCTURED_VERSION, text: message.body.clone(), thread: message.thread.clone(), magnet: message.magnet.clone() }`, encode bounded JSON, use `flags = FLAG_STRUCTURED`. Retries and restarts reconstruct from stored fields identically.
- `seal_transport_parts` gains a `flags: u8` parameter (all non-message callers pass 0; message caller passes computed flags). `Reassembler` supplies `flags` on Complete.
- Inbound Message Complete: if `flags == 0`, existing UTF-8/plain path stores with `None, None`; if `flags == FLAG_STRUCTURED`, `StructuredMessage::decode(&body)` then store its `text/thread/magnet`. Invalid decode/validation returns default output with no Ack, no storage, no event. Stored/Duplicate outcomes Ack as before; Blocked/Ineligible/RateLimited/Serialization drop silently. Only plain frames (or valid structured frames) Ack.
- No thread metadata added to handshake/Ack/Accept/Decline/Presence/Proof frames or events.

- [ ] **Step 1: Write failing engine tests**

Add/update tests with these assertions:
```rust
structured_magnet_card_round_trips_with_ack_and_event:
  // establish_pair; queue_structured_message(torrent thread + matching magnet + text);
  // receiver gets 1 Unread event, 1 Ack, stored message fields + text match;
  // sender state becomes Delivered on processing Ack.
structured_message_retries_and_restarts_from_stored_fields:
  // drop Ack, tick through retries, restart sender, tick resumes and receiver stores once;
  // final message fields/body match original; no duplicate history.
structured_message_fragments_round_trip_with_same_flags:
  // long text/magnet payload spans multiple fragments; reversed delivery still stores fields.
invalid_structured_message_drops_without_ack_or_storage:
  // use seal_raw with FLAG_STRUCTURED to send: bad JSON, unknown field, mismatched thread/magnet hash,
  // and plain text bytes with structured flag; each recv_raw yields no datagrams/events and no stored message.
thread_filter_and_summaries_pass_through_engine:
  // messages in Main/torrent/trade; engine.list_messages filters correctly;
  // engine.list_threads returns summaries newest first with labels and no body; label differences match.
```
In `vtorrent-node/src/node/chat_integration_tests.rs`, extend `request_accept_and_message_cross_a_real_overlay` after the plain message:
```rust
let share = engine_a.queue_structured_message(&b_signing, "magnet for you",
    Some(ThreadRef::Torrent { info_hash: "ab".repeat(20), name: Some("Linux ISO".into()) }),
    Some(MagnetCard { info_hash: "ab".repeat(20), name: "Linux ISO".into(),
        total_size: Some(1234), magnet: "magnet:?xt=urn:btih:...&dn=Linux%20ISO".into() }), now + 2)
let received = engine_b.list_messages(&a_signing, 10, None, ThreadFilter::Thread { thread: /* same key with different label */ }).unwrap();
assert_eq!(received[0].body, "magnet for you");
assert!(received[0].magnet.is_some());
```
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat engine::tests && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-node chat_integration_tests`
Expected: FAIL because engine structured methods/flag handling are missing.

- [ ] **Step 3: Implement engine behavior**

Add `queue_structured_message`, refactor shared queue/send path, update `seal_transport_parts` flags, implement structured inbound decode/store, add `list_threads` wrapper, and update test helper `seal_raw` to accept a flags argument (or add `seal_raw_flags` wrapper while keeping existing calls flags 0). Preserve existing plain message tests and crossed-request/acceptance behavior. Update `find_stored_message` and Ack lookups to use `ThreadFilter::All`.

- [ ] **Step 4: Run tests to verify pass**

Run commands from Step 2. Expected: PASS, including existing plain-text, fragmentation, restart, and real-overlay tests.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-chat/src/engine.rs vtorrent-node/src/node/chat_integration_tests.rs
git commit -m "feat(chat): send and receive structured magnet and thread messages"
```

---

### Task 5: Tauri worker and commands

**Files:**
- Modify: `vtorrent-tauri/src/chat_runtime.rs` (`ChatCommand`, worker handlers, `cmd_send`/`cmd_list`/new `cmd_list_threads`, tests)
- Modify: `vtorrent-tauri/src/commands/chat.rs` (commands/impls, tests)
- Modify: `vtorrent-tauri/src/main.rs` (register `list_chat_threads`)
- Test: inline Tauri tests in both Rust files

**Interfaces:**
- Consumes: engine `queue_structured_message`, `list_messages(..., filter)`, `list_threads`; service `list_threads`; `ThreadRef`, `MagnetCard`, `ThreadFilter`, `ThreadSummary`.
- Produces:
```rust
// chat_runtime.rs ChatCommand
Send { signing_key: String, body: String, thread: Option<ThreadRef>, magnet: Option<MagnetCard>, reply: oneshot::Sender<Result<StoredMessage>> }
List { signing_key: String, limit: usize, before: Option<u64>, filter: ThreadFilter, reply: oneshot::Sender<Result<Vec<StoredMessage>>> }
ListThreads { signing_key: String, reply: oneshot::Sender<Result<Vec<ThreadSummary>>> }

// commands/chat.rs
#[tauri::command]
pub async fn send_chat_message(state: tauri::State<'_, AppState>, signing_key: String, body: String,
    thread: Option<ThreadRef>, magnet: Option<MagnetCard>) -> Result<StoredMessage>;
#[tauri::command]
pub async fn list_chat_messages(state: tauri::State<'_, AppState>, signing_key: String,
    limit: Option<usize>, before: Option<u64>, filter: Option<ThreadFilter>) -> Result<Vec<StoredMessage>>;
#[tauri::command]
pub async fn list_chat_threads(state: tauri::State<'_, AppState>, signing_key: String)
    -> Result<Vec<ThreadSummary>>;
```
- `send_chat_message_impl(state, signing_key, body, thread, magnet)`: if `thread.is_some() || magnet.is_some()`, engine `queue_structured_message`; else `queue_message` (plain Phase 2A shape). `None, None` from omitted Tauri args preserves plain send.
- `list_chat_messages_impl(..., filter, now)`: default `ThreadFilter::All` when `None`; worker `cmd_list` passes filter to engine/service; direct fallback passes filter to service.
- `list_chat_threads_impl(state, signing_key, now)`: worker command prepares access like list; if engine exists use `engine.list_threads`, otherwise direct service fallback (`build_chat_service_for_access`, profile check, `service.list_threads`). Access/unlock/holding/disabled/offline rules unchanged. No new logging of payloads.
- Register command in `main.rs` invoke handler and re-export already comes from `pub use chat::*`.

- [ ] **Step 1: Write failing Tauri tests**

Update existing calls to pass `None, None` for send and `None` filter for list. Add tests:
```rust
// chat_runtime.rs tests
worker_sends_structured_thread_and_magnet_and_lists_filtered:
  // accepted_worker_fixture; send_chat_message(state,b_key,"check this",Some(torrent thread),Some(card))
  // => stored thread/magnet match; drain frame to b_engine via handle_datagram and verify received fields;
  // list_chat_messages(... Some(ThreadFilter::Thread{thread})) returns it; Main filter returns empty;
  // list_chat_threads returns summary with matching key/last_message_at.
plain_send_without_optional_args_still_sends_plain_text:
  // send_chat_message(state, b_key, "plain", None, None) stores thread/magnet None and round-trips plain body.
structured_command_errors_do_not_echo_payload:
  // invalid magnet/label with secret marker returns Err whose Display does not contain marker or magnet://.
// commands/chat.rs tests
list_messages_enforces_access_and_enabled_chat:
  // existing test updated with filter None; also assert list_chat_threads enforces locked/disabled.
list_chat_threads_direct_fallback_returns_empty_for_new_contact:
  // unlocked/eligible/enabled no worker => empty summaries; locked/disabled errors.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri chat_runtime::tests commands::chat::tests`
Expected: FAIL because new commands/commands fields are missing.

- [ ] **Step 3: Implement Tauri plumbing**

Update `ChatCommand` variants and worker match arms, `send_chat_message`/`list_chat_messages` command signatures and impls, add `list_chat_threads`, update main handler registration, and update all existing Tauri tests/callers for new parameters. Keep `chat_runtime` imports and `TauriError` conversion unchanged; ensure payload values never appear in error strings/logs.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2. Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/chat_runtime.rs vtorrent-tauri/src/commands/chat.rs vtorrent-tauri/src/main.rs
git commit -m "feat(chat): expose thread and magnet commands to desktop"
```

---

### Task 6: Frontend chat API, navigation helpers, and Torrent/Trade entry points

**Files:**
- Modify: `vtorrent-ui/src/hooks/useChat.ts`
- Create: `vtorrent-ui/src/utils/chatThreads.ts`
- Modify: `vtorrent-ui/src/pages/TorrentPage.tsx`
- Modify: `vtorrent-ui/src/pages/TradePage.tsx`
- Test: create `vtorrent-ui/src/utils/chatThreads.test.ts`, `vtorrent-ui/src/hooks/useChat.test.ts`, `vtorrent-ui/src/pages/TradePage.test.tsx`; modify `vtorrent-ui/src/pages/TorrentPage.test.tsx`

**Interfaces:**
- Consumes: Tauri commands from Task 5.
- Produces in `useChat.ts` (exported):
```ts
export type ChatThreadRef =
  | { kind: 'torrent'; infoHash: string; name?: string | null }
  | { kind: 'trade'; reference: string; label?: string | null }
export interface ChatMagnetCard { infoHash: string; name: string; totalSize: number | null; magnet: string }
export type ChatThreadFilter =
  | { scope: 'all' } | { scope: 'main' } | { scope: 'thread'; thread: ChatThreadRef }
export interface ChatThreadSummary { thread: ChatThreadRef; lastMessageAt: number }
export interface ChatMessage {
  messageId: string; contactSigningKey: string; direction: ChatMessageDirection; body: string;
  timestamp: number; state: ChatMessageState; attempts: number;
  thread?: ChatThreadRef | null; magnet?: ChatMagnetCard | null;
}
export async function sendChatMessage(
  signingKey: string, body: string,
  options?: { thread?: ChatThreadRef | null; magnet?: ChatMagnetCard | null },
): Promise<ChatMessage>;
export async function listChatMessages(
  signingKey: string, limit?: number | null, before?: number | null,
  filter?: ChatThreadFilter,
): Promise<ChatMessage[]>;
export async function listChatThreads(signingKey: string): Promise<ChatThreadSummary[]>;
```
- Invoke serialization: convert camelCase TS fields to Rust serde snake_case only for invoke args: `thread.info_hash`, `thread.label`/`name`, `magnet.info_hash`, `magnet.total_size`, filter `{scope:'thread',thread:...}`. Omit `thread`/`magnet` args entirely when `options` is absent or both null; omit `filter` arg when undefined. Responses continue through `camel()`.
- `chatThreads.ts`:
```ts
export interface ChatNavigationState { thread: ChatThreadRef; magnetDraft?: ChatMagnetCard | null }
export function threadKey(thread: ChatThreadRef): string; // kind + normalized id
export function shortThreadLabel(thread: ChatThreadRef): string;
export function buildTorrentShare(input: { infoHash: string; name: string; sizeBytes: number; trackers: string[] }): ChatNavigationState | null;
export function buildTradeDiscussion(order: { id: string; offerAsset: string; requestAsset: string }): ChatNavigationState | null;
export function parseChatNavigation(state: unknown): ChatNavigationState | null;
```
- `buildTorrentShare`: accept only 40-hex info hash (normalize to lowercase; otherwise return null). Sanitize claimed name by replacing/rejecting control/bidi/format chars, trimming, and truncating to <=128 UTF-8 bytes on a character boundary; if empty use a short info-hash label (first 12 hex chars). `magnet` starts `magnet:?xt=urn:btih:<lower>&dn=<encodeURIComponent(name)>`; append `&tr=<encodeURIComponent(tracker)>` in original order only while UTF-8 byte length <=2048, dropping trackers that do not fit. `totalSize` is `sizeBytes` if nonnegative safe integer else null. Return `{ thread: { kind:'torrent', infoHash, name }, magnetDraft: { infoHash, name, totalSize, magnet } }`.
- `buildTradeDiscussion`: validate id matches `/^[A-Za-z0-9:_.-]{1,64}$/` (otherwise null); label is sanitized `${offerAsset}/${requestAsset}` (<=128 bytes, omit if empty); return only `{thread:{kind:'trade', reference:order.id, label}}`.
- `parseChatNavigation`: validate shape, valid torrent hash/trade ref, and optional magnet draft fields; return null for malformed state (never throw).
- Torrent page: each session row adds **Discuss** and **Share** buttons. `Discuss` navigates `/chat` with `{ state: { thread: share.thread } }`; `Share` navigates with full `buildTorrentShare` result. If share is null (no valid 40-hex info hash), disable both with a visible/title reason. Nothing is sent on navigation. Use a `data-testid` per row if needed (`torrent-discuss-${id}`, `torrent-share-${id}`).
- Trade page: each order row (order-book sell/buy rows and My Orders rows) adds **Discuss**; navigate `/chat` with `buildTradeDiscussion(order)` state. Disable with reason if null. Never put passphrase/OTP/preimage/swap state in navigation state.

- [ ] **Step 1: Write failing frontend tests**

Assertions:
```ts
// utils/chatThreads.test.ts
buildTorrentShare_sanitizes_and_bounds_magnet:
  // valid 40-hex (uppercase normalized), 128-byte UTF-8 name boundary, empty/unsafe-only name -> short hash;
  // long tracker list keeps encoded magnet <= 2048 bytes and includes fitting trackers in order;
  // invalid hash returns null.
buildTradeDiscussion_only_uses_public_order_id_and_assets:
  // valid id -> {kind:'trade', reference:id, label:'VTR/BTC'}; JSON contains no passphrase/preimage/secret;
  // invalid id returns null.
parseChatNavigation_ignores_malformed_state.
// hooks/useChat.test.ts (mock ../api helpers)
sendChatMessage_preserves_plain_call_and_serializes_structured_fields:
  // plain call invokes {signingKey, body} without thread/magnet keys;
  // structured call sends nested info_hash/total_size snake_case.
listChatMessages_omits_filter_unless_present_and_serializes_thread_filter:
  // no filter -> no filter arg; Main -> {scope:'main'}; Thread -> nested snake_case.
listChatThreads_invokes_command_and_camelizes_summary.
// TorrentPage.test.tsx
torrent row offers Discuss and Share navigation:
  // fixture with valid hash; click Discuss -> /chat probe state.thread kind torrent/infoHash/name;
  // click Share -> state.thread + state.magnetDraft with magnet/totalSize; nothing calls addTorrent.
invalid hash disables Discuss and Share with reason.
// TradePage.test.tsx
order rows offer Discuss with public trade thread state:
  // click order-book/My Orders Discuss -> /chat state.thread {kind:'trade', reference:id, label:'VTR/BTC'};
  // state JSON has no passphrase/preimage/private key fields.
```
Update existing TorrentPage fixture `infoHash` from `'abc123'` to a valid 40-hex string (e.g. `'ab'.repeat(20)`) so Share is enabled; add a separate invalid-hash case.

- [ ] **Step 2: Run tests to verify failure**

Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" pnpm test -- src/utils/chatThreads.test.ts src/hooks/useChat.test.ts src/pages/TorrentPage.test.tsx src/pages/TradePage.test.tsx`
Expected: FAIL because helpers/buttons/API types are missing.

- [ ] **Step 3: Implement API/hooks/helpers and page entry points**

Add the serialization wrappers and exports in `useChat.ts`; implement `chatThreads.ts`; add `useNavigate` and Discuss/Share buttons to TorrentPage rows; add `useNavigate` and Discuss buttons to TradePage order rows; update page imports (`MessageCircle`/`Share2` from lucide-react or text labels). Ensure navigation state has only public fields.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `TMPDIR="$PWD/../target/test-tmp" pnpm lint`.
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useChat.ts vtorrent-ui/src/utils/chatThreads.ts vtorrent-ui/src/pages/TorrentPage.tsx vtorrent-ui/src/pages/TradePage.tsx vtorrent-ui/src/utils/chatThreads.test.ts vtorrent-ui/src/hooks/useChat.test.ts vtorrent-ui/src/pages/TorrentPage.test.tsx vtorrent-ui/src/pages/TradePage.test.tsx
git commit -m "feat(ui): add torrent and trade chat entry points"
```

---

### Task 7: Chat thread bar, filtering, pending thread, and explicit contact choice

**Files:**
- Modify: `vtorrent-ui/src/pages/ChatPage.tsx`
- Modify: `vtorrent-ui/src/pages/ChatPage.test.tsx`
- Modify: `vtorrent-ui/src/pages/page-gutters.test.tsx` (mock new `listChatThreads` export)

**Interfaces:**
- Consumes: `listChatThreads`, `listChatMessages(..., filter)`, `sendChatMessage(..., options)`, `parseChatNavigation`, `threadKey`, `shortThreadLabel`, `ChatThreadFilter`, `ChatThreadSummary`, `ChatThreadRef`.
- State:
  - Parse `location.state` once on mount (`useLocation`); `navigation = parseChatNavigation(location.state)`.
  - `selectedThread: ChatThreadRef | null` initialized from `navigation?.thread ?? null` (`null` means Main filter).
  - `pendingThread: ChatThreadRef | null` initialized from `navigation?.thread ?? null`; retained for page lifetime (even when Main/another thread selected), cleared by `clearChatContent`.
  - `threads: ChatThreadSummary[]` loaded from `listChatThreads(selectedSigningKey)` for selected contact, merged with `pendingThread` by `threadKey` (summary label preferred when non-empty; pending kept when no stored summary), and cleared on contact change/access clearing. `threadFilter` is `{scope:'main'}` when `selectedThread === null`, else `{scope:'thread', thread:selectedThread}`.
  - `messageState` keyed by `{ signingKey, threadKey: string, items }` so switching threads/contacts never displays stale messages.
- On arrival with navigation state, do not auto-select `profile.contacts[0]`; selected contact remains null until the user clicks an accepted contact. Normal Chat without navigation keeps first-contact auto-selection. If no contact selected, existing prompt shows; send form remains absent/disabled until contact selected and allowed to send.
- Thread bar (when a contact is selected): **Main** button selects `null`; pending + stored thread chips select the corresponding `ChatThreadRef`. Labels use `shortThreadLabel` and indicate Torrent/Trade; chip selection filters history via `ThreadFilter::{Main,Thread}`. Thread bar refreshes on contact change, poll load, and after send (best effort; poll also refreshes). Selecting Main does not remove `pendingThread`; selecting pending chip works before any message is stored.
- Message load effect calls `Promise.all([listChatMessages(selectedSigningKey, 50, null, threadFilter), listChatThreads(selectedSigningKey)])`; updates messages only if `(signingKey, threadKey)` still matches; poll/focus/visibility behavior stays. Clear errors/threads consistently on failure.
- Composer send for threads: if `selectedThread` is non-null, call `sendChatMessage(signingKey, body, { thread: selectedThread })`; if Main and no magnet, keep the existing two-argument call `sendChatMessage(signingKey, body)`. After send refresh threads and update message list only if key matches. Existing crossed-request, access, endpoint-confirmation, offline gating unchanged.
- `clearChatContent` clears `threads`, `selectedThread`, and `pendingThread` in addition to existing cached chat content (draft/magnet reset completed in Task 8).

- [ ] **Step 1: Write failing ChatPage tests**

Wrap all existing `render(<ChatPage />)` calls in a `MemoryRouter` helper (e.g. `renderChatPage(state?)` with `initialEntries={[{ pathname:'/chat', state }]}`); add `listChatThreads` mock (default `[]`) and reset in `beforeEach`. Add tests:
```ts
navigation thread preselects thread but requires explicit contact:
  // state {thread: torrent}; profile has 2 accepted contacts; no auto-selected contact, no send form;
  // after click contact, listChatMessages called with filter {scope:'thread', thread};
  // pending chip exists and is selected.
pending_thread_stays_available_after_main_and_filtering:
  // nav thread with no stored threads; select contact; click Main -> filter main and pending chip remains;
  // click pending chip -> filter thread again; switching filter does not show stale opposite-thread messages.
stored_thread_chips_merge_pending_and_use_summaries:
  // listChatThreads returns summary for same key with label + another trade thread;
  // pending label merged without duplicate; selecting chip calls listChatMessages with that thread filter.
threaded_send_uses_structured_options_and_refreshes_threads:
  // select thread, type text, send -> sendChatMessage(signingKey, text, {thread}); listChatThreads called again;
  // plain Main send still calls sendChatMessage with only two args (existing test keeps passing).
clears_thread_chips_and_pending_thread_on_access_loss:
  // start from navigation state with pending chip, then status becomes ineligible/profile fails/disable;
  // chips, selected thread, pending thread, and message content disappear; re-enable does not resurrect pending.
```
- [ ] **Step 2: Run tests to verify failure**

Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" pnpm test -- src/pages/ChatPage.test.tsx src/pages/page-gutters.test.tsx`
Expected: FAIL because ChatPage still uses 3-arg list and has no thread bar/nav state.

- [ ] **Step 3: Implement ChatPage thread behavior**

Add `useLocation` import and nav parsing; implement state, contact selection rule, thread bar UI/chips, filtered message loading/thread summary polling, keyed message cache, structured threaded send branch, and clearing. Update `page-gutters.test.tsx` mock with `listChatThreads: vi.fn().mockResolvedValue([])`. Keep existing test mock behavior for `sendChatMessage` plain calls.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and full `pnpm test` in `vtorrent-ui` with TMPDIR.
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/pages/ChatPage.tsx vtorrent-ui/src/pages/ChatPage.test.tsx vtorrent-ui/src/pages/page-gutters.test.tsx
git commit -m "feat(ui): filter chat history by torrent and trade threads"
```

---

### Task 8: Magnet draft preview, card rendering, and explicit wallet-gated Download

**Files:**
- Create: `vtorrent-ui/src/components/ChatMagnetCard.tsx`
- Modify: `vtorrent-ui/src/pages/ChatPage.tsx`
- Modify: `vtorrent-ui/src/pages/ChatPage.test.tsx` (mock `useWallet` and `useNode.addTorrent`)
- Create: `vtorrent-ui/src/components/ChatMagnetCard.test.tsx`

**Interfaces:**
- Consumes: `ChatMagnetCard` type, `addTorrent` from `hooks/useNode`, `useWallet().defaultAddress` in ChatPage, `describeError`, `Link`.
- Produces:
```tsx
// components/ChatMagnetCard.tsx (import the hook type as ChatMagnetCardData to avoid name collision)
interface ChatMagnetCardProps {
  messageId: string;
  card: ChatMagnetCardData;
  walletAddress: string | null;
}
export default function ChatMagnetCard(props: ChatMagnetCardProps): JSX.Element;
```
- Component renders only claimed values: claimed name (with explicit "claimed" wording), claimed size if `totalSize != null`, shortened info hash. Never render raw magnet URI as text, link, image, or HTML (`dangerouslySetInnerHTML` forbidden). Download button:
  - disabled when `walletAddress` is null/empty with visible reason ("Unlock a wallet address to download") or while downloading/added.
  - click calls `addTorrent(card.magnet, 'magnet', walletAddress)` exactly once per attempt; no fetch/metadata/DHT/tracker action on render or effect.
  - backend rejection displays inline error text via `describeError(e, 'Could not add torrent')`; success shows generic **Torrent added** notice and a link to `/torrents`; no automatic navigation.
- ChatPage:
  - `const { defaultAddress } = useWallet()`.
  - `magnetDraft: ChatMagnetCardType | null` initialized from `navigation?.magnetDraft ?? null`; cleared by remove, successful send, and `clearChatContent`.
  - When `magnetDraft` present, show removable card preview above composer with claimed name/size/short hash and Remove button (`chat-magnet-draft`, `chat-magnet-draft-remove`); no raw magnet link.
  - Composer allows send with empty text when `magnetDraft` is non-null; Send disabled when both draft text trimmed is empty and no magnet draft.
  - Send options: if selected thread or magnet draft present call `sendChatMessage(signingKey, body, { thread: selectedThread, magnet: magnetDraft })`; otherwise call two-arg plain form. After success clear draft text and magnet draft; sent message appended to matching filtered list.
  - Render `ChatMagnetCard` for every sent/received message with `message.magnet` (including empty-body magnet-only messages; skip empty body text element). Pass `defaultAddress`.
  - `clearChatContent` also clears `magnetDraft` with thread/chips on disable, profile failure, access loss, lock, etc.

- [ ] **Step 1: Write failing tests**

```tsx
// ChatMagnetCard.test.tsx (mock ../hooks/useNode addTorrent and wrap MemoryRouter)
renders_claimed_card_without_fetching_or_linking_magnet:
  // render with magnet card; addTorrent not called; claimed name/size/short hash shown;
  // raw magnet URI not in document; no anchor with magnet: href.
download_click_is_the_only_addTorrent_path:
  // click Download -> addTorrent called once with (card.magnet, 'magnet', 'Vwallet');
  // success shows "Torrent added" and link /torrents; no automatic navigation.
download_requires_wallet_address_and_shows_backend_errors:
  // walletAddress null => Download disabled, reason shown, addTorrent never called;
  // rejected addTorrent with "requires holding at least 100 VTR" => inline error shown and button re-enabled.
// ChatPage.test.tsx (mock useWallet defaultAddress mutable; mock useNode addTorrent)
navigation_magnet_draft_preview_removal_and_empty_text_send:
  // nav state {thread, magnetDraft}; preview shows claimed fields, no raw magnet text;
  // select contact; Send enabled with empty text; click Send -> sendChatMessage(signingKey, '', {thread, magnetDraft});
  // remove draft -> Send disabled with empty text; draft removed.
received_magnet_card_renders_and_download_uses_wallet:
  // listChatMessages returns incoming message with magnet and empty body; card visible;
  // addTorrent not called on render; click card Download -> addTorrent called once with magnet/wallet defaultAddress;
  // error from addTorrent shown inline.
clears_magnet_draft_and_thread_state_on_access_loss:
  // start from navigation state with magnetDraft/thread; disable or become ineligible;
  // draft preview, thread chips, pending thread, magnet cards disappear; re-enable has no pending magnet draft.
```
Update ChatPage test mocks: add `listChatThreads` already; mock `../hooks/useWallet` returning `{ defaultAddress: wallet.defaultAddress }` (mutable hoisted variable reset each test) and `../hooks/useNode` returning `{ addTorrent: vi.fn() }`; existing page-gutters already mocks useWallet with `defaultAddress: null`, so no magnet download test there.

- [ ] **Step 2: Run tests to verify failure**

Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" pnpm test -- src/components/ChatMagnetCard.test.tsx src/pages/ChatPage.test.tsx`
Expected: FAIL because component/draft/card rendering is missing.

- [ ] **Step 3: Implement component and ChatPage wiring**

Implement `ChatMagnetCard.tsx` with local download/error/added state and no effects; wire `useWallet`/`addTorrent` through ChatPage as above; render draft preview/removal and message magnet cards; extend composer submit logic; update clearing. Preserve existing no-magnet tests and two-arg send call shape.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and full `TMPDIR="$PWD/../target/test-tmp" pnpm test && TMPDIR="$PWD/../target/test-tmp" pnpm lint` from `vtorrent-ui`.
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/components/ChatMagnetCard.tsx vtorrent-ui/src/components/ChatMagnetCard.test.tsx vtorrent-ui/src/pages/ChatPage.tsx vtorrent-ui/src/pages/ChatPage.test.tsx
git commit -m "feat(ui): render magnet cards with explicit download"
```

---

### Task 9: Documentation and full release gate

**Files:**
- Modify: `docs/superpowers/specs/2026-12-16-chat-wire-design.md`
- Modify: `docs/chat.md`
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`

- [ ] **Step 1: Update wire spec**

Change status to Phase 2B-1 implemented. Document `FLAG_STRUCTURED = 0x01` valid only on Message, other kinds/flags rejected; plain `flags = 0` byte-identical; structured JSON schema/version 1, bounds (threads, trade ref, magnet URI, total body 8192), validation rules, at-least-one thread/magnet, empty text only with magnet, hash match; reassembly fragments must match flags and Complete carries flags; structured invalid frames drop without Ack/storage; old Phase 2A clients reject nonzero flags and do not fall back. Mention store version 3? Keep wire spec focused, add compatibility note.

- [ ] **Step 2: Update chat docs and audit**

`docs/chat.md`: mark Phase 2B-1 implemented; document magnet cards, torrent/trade threads, local-only card rendering, explicit Download via existing holding gate, thread summaries/filtering, store v3 migration (v2 preserved; v1 keeps conservative reset), structured message limits and 30/min counting, compatibility with Phase 2A clients, clear updated "What is not available" (leave HTTP RPC/daemon chat and relay sending), and add manual test steps for torrent Share/Discuss and trade Discuss, magnet card download/error, and access clearing.

`docs/torrent-testnet-audit-2026-12-14.md`: update the "Torrent and trade conversations" row from Missing to Implemented (Phase 2B-1 desktop) naming `vtorrent-chat/src/structured.rs`, `engine.rs`, `ChatPage.tsx`, `ChatMagnetCard.tsx`, thread/magnet tests; update the remaining Phase 2B summary to HTTP RPC/daemon chat and relay sending only; adjust the "Contact discovery and blocking" note that deferred thread/magnet sharing has landed.

- [ ] **Step 3: Commit docs**

```bash
git add docs/superpowers/specs/2026-12-16-chat-wire-design.md docs/chat.md docs/torrent-testnet-audit-2026-12-14.md
git commit -m "docs(chat): document threads, magnets, and store v3"
```

- [ ] **Step 4: Run full release gate**

Run from repo root with clean tree:
```bash
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Expected: `result=ok`, full workspace tests, frontend lint/tests, dependency audit consumer check still only `x25519-dalek v2`, desktop package built/verified, desktop WebDriver E2E passed. Record the commit SHA, `.deb` size/SHA-256, and any environment-limited gate (e.g. no display for E2E) honestly; do not claim a skipped gate passed.

- [ ] **Step 5: Review handoff**

Run a final whole-branch review against the spec before merging (fresh reviewer if subagent-driven). Fix findings with focused commits, re-run affected tests, then run the full gate again. Do not push or merge into `main` without the user's choice.
