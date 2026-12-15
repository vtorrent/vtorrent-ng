# Chat foundation implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the local foundation for encrypted P2P chat: per-wallet chat identities, signed contact QR codes, an encrypted contact store, the 100 VTR access gate, Tauri commands, and a Chat page. No network messaging yet.

**Architecture:** A new `vtorrent-chat` crate owns identities, contact records, the encrypted store, and the local contact state machine. Chat secrets live in a new defaulted `WalletData.chat_secrets` map keyed by network. Tauri commands build a short-lived `ChatService` per request after checking wallet unlock and `require_vtr_holding`, serialize read-modify-write access with a process mutex, and return a sanitized profile to React.

**Tech Stack:** Rust 2021, `secp256k1` ECDSA, `x25519-dalek`, `chacha20poly1305`, `serde_json`, Tauri 2, React + TypeScript + Tailwind, `qrcode.react`.

**Spec:** `docs/superpowers/specs/2026-12-15-chat-design.md`

## Global Constraints

- No consensus change and no on-chain chat data.
- Chat is disabled by default. Every store read and non-disable mutation requires an unlocked wallet and the holding gate. Disabling chat requires an unlocked wallet and a running node, but not the holding threshold. Check wallet unlock separately even when the threshold is zero.
- Reuse `vtorrent_rpc::handlers::wallet::require_vtr_holding` and `qualifying_vtr_balance`. Public testnet is 100 VTR with the 1-hour age; mainnet is 100 VTR with 24 hours; regtest is 0.
- Chat identity keys are random and independent. Never derive them from a WIF, mnemonic, wallet seed, or overlay key. Never spend VTR.
- Contact signing is secp256k1, not Ed25519. `scripts/audit-deps.sh` permits only `x25519-dalek` as a `curve25519-dalek` consumer; RUSTSEC-2026-0620 names `ed25519-dalek` as affected.
- The history key is a random 256-bit value. Encrypt the store with ChaCha20-Poly1305 and a fresh 96-bit nonce per write. Use `0600` files, `0700` directories, and atomic replace.
- Zeroize secret seeds and the history key on drop. Never log or return secret seeds, the history key, or message bodies. The active invitation QR is shown only to the local UI for sharing; never log it or expose the raw token separately.
- No network transport in this plan. Do not add overlay `chat` dispatch, Noise sessions, messages, acknowledgements, retries, presence, wallet proofs, or HTTP RPC routes.
- Rust 2021, `thiserror`, `tracing`, `///` docs on public items, no comments unless they explain a non-obvious invariant.
- Update the tracked `release/Cargo.lock` after dependency changes.
- Run Rust tests with `TMPDIR="$PWD/target/test-tmp"` because `/tmp` is a small tmpfs.
- Commit after each task. Run `cargo fmt --all -- --check` and the focused clippy/test commands before each commit.

## Review Focus

1. A restored older wallet backup has older or missing chat secrets while a newer store exists. The client must not silently mint a new identity or expose another profile's history, and a key mismatch must fail closed. Task 2 and Task 3.
2. A crash, full disk, or permission error during a store save must leave the previous encrypted state readable. Task 3.
3. Two chat commands run at once and one loses a contact, block, or invitation. Task 5.
4. A hostile QR string or alias causes a large allocation, panic, or control-character injection into the UI. Task 1 and Task 4.
5. The wallet locks or the balance falls between `get_chat_status` and a mutation. Every mutation must recheck and fail closed. Task 5.

---

### Task 1: Chat crate, identity, and signed contact QR

**Files:**
- Modify: `Cargo.toml` (workspace members)
- Create: `vtorrent-chat/Cargo.toml`
- Create: `vtorrent-chat/src/lib.rs`
- Create: `vtorrent-chat/src/error.rs`
- Create: `vtorrent-chat/src/identity.rs`
- Create: `vtorrent-chat/src/contact.rs`
- Test: inline `#[cfg(test)]` modules in `identity.rs` and `contact.rs`

**Interfaces:**
- Consumes: `vtorrent_core::crypto::sha256d`, `secp256k1`, `x25519_dalek`, `sha2`, `rand`, `zeroize`, `serde`, `base64`, `hex`.
- Produces:
  - `pub enum ChatNetwork { Mainnet, Testnet, Regtest }` with `as_str(self) -> &'static str`, `parse(&str) -> Result<Self>`, `byte(self) -> u8`, `from_byte(u8) -> Result<Self>`.
  - `pub struct ChatSecrets` with `generate(now: u64) -> Self`, `from_parts(profile_id: [u8; 16], signing_seed: [u8; 32], noise_seed: [u8; 32], history_key: [u8; 32], created_at: u64) -> Self`, `validate(&self) -> Result<()>`.
  - `pub struct ChatIdentity` with `from_secrets(&ChatSecrets) -> Result<Self>`, `signing_public(&self) -> [u8; 33]`, `noise_public(&self) -> [u8; 32]`, `fingerprint(&self, ChatNetwork) -> String`, `contact_qr(&self, ChatNetwork, Option<[u8; 32]>, Option<SocketAddr>, now: u64) -> Result<String>`, `contact_qr_with_token(&self, ChatNetwork, Option<[u8; 32]>, Option<SocketAddr>, token: [u8; 32], issued_at: u64, expires_at: u64) -> Result<String>`.
  - `pub struct ContactRecord` with public fields `version`, `network`, `signing_key: [u8; 33]`, `noise_key: [u8; 32]`, `overlay_node_id: Option<[u8; 32]>`, `invitation: [u8; 32]`, `issued_at: u64`, `expires_at: u64`, `endpoint: Option<SocketAddr>`, plus `encode(&self) -> Vec<u8>`, `decode(&[u8]) -> Result<Self>`, `verify_signature(&self, &[u8; 64]) -> Result<()>`.
  - `pub struct VerifiedContact { pub record: ContactRecord, pub invitation_digest: [u8; 32] }`.
  - `pub fn parse_contact_qr(qr: &str, now: u64, expected: ChatNetwork) -> Result<VerifiedContact>`.
  - Constants `CONTACT_QR_PREFIX`, `CONTACT_DOMAIN`, `INVITATION_TTL_SECS`, `CLOCK_SKEW_SECS`, `MAX_QR_LEN`, `MAX_ALIAS_BYTES`.
  - `pub enum ChatError` with `InvalidQr(String)`, `Expired`, `WrongNetwork`, `BadSignature`, `Locked`, `Disabled`, `Ineligible(String)`, `OrphanedStore(String)`, `ContactNotFound`, `Blocked`, `IdentityChanged`, `LimitReached`, `InvalidAlias`, `Corrupt(String)`, `Io(String)`, `Serialization(String)`, and `pub type Result<T> = std::result::Result<T, ChatError>`.

- [ ] **Step 1: Add the crate and empty modules**

Add `"vtorrent-chat"` to `[workspace] members`. Add dependencies `vtorrent-core`, `secp256k1`, `x25519-dalek`, `sha2`, `rand`, `zeroize`, `serde`, `thiserror`, `hex`, `base64`; `tempfile` is a dev-dependency. Export the planned modules from `lib.rs`.

- [ ] **Step 2: Write the failing identity and QR tests**

```rust
fn test_secrets() -> ChatSecrets {
    ChatSecrets::from_parts([0x11; 16], [0x22; 32], [0x33; 32], [0x44; 32], 1_700_000_000)
}

#[test]
fn contact_qr_round_trips_and_verifies() {
    let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
    let qr = identity
        .contact_qr(ChatNetwork::Testnet, None, None, 1_700_000_000)
        .unwrap();
    let verified = parse_contact_qr(&qr, 1_700_000_100, ChatNetwork::Testnet).unwrap();
    assert_eq!(verified.record.signing_key, identity.signing_public());
    assert_eq!(verified.record.noise_key, identity.noise_public());
    assert_eq!(verified.record.expires_at, 1_700_000_000 + INVITATION_TTL_SECS);
}

#[test]
fn contact_record_encoding_is_stable() {
    let record = ContactRecord {
        version: 1,
        network: ChatNetwork::Testnet,
        signing_key: [0x02; 33],
        noise_key: [0x03; 32],
        overlay_node_id: None,
        invitation: [0x04; 32],
        issued_at: 1_700_000_000,
        expires_at: 1_700_086_400,
        endpoint: None,
    };
    let bytes = record.encode();
    assert_eq!(bytes.len(), 116);
    let expected_prefix = format!(
        "0101{}{}00{}{}{}",
        "02".repeat(33),
        "03".repeat(32),
        hex::encode(1_700_000_000u64.to_le_bytes()),
        hex::encode(1_700_086_400u64.to_le_bytes()),
        "04".repeat(32),
    );
    assert_eq!(hex::encode(&bytes), expected_prefix);
}
```

Add `contact_qr_rejects_tampering_wrong_network_and_expiry`: decode the payload, flip one signing-key byte, re-encode, and assert `parse_contact_qr` errors; also assert errors for the wrong network, a timestamp past expiry, malformed base64, and a payload at `MAX_QR_LEN`.

- [ ] **Step 3: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: FAIL to compile with missing `ChatSecrets`, `ChatIdentity`, and `ContactRecord`.

- [ ] **Step 4: Implement the identity and contact codec**

Use `SecretKey::from_slice` and `SECP256K1` for signing. Sign `sha256d(CONTACT_DOMAIN || record_bytes)` and store a 64-byte compact ECDSA signature. `ContactRecord::decode` rejects an unknown version, unknown flag bits, bad key lengths, noncanonical lengths, and trailing bytes. `parse_contact_qr` rejects a payload longer than `MAX_QR_LEN`, decodes exactly `record || 64-byte signature`, verifies the signature against the record key, checks `issued_at <= now + CLOCK_SKEW_SECS`, `expires_at > now`, and `expires_at - issued_at <= INVITATION_TTL_SECS`. Derive `invitation_digest` as `sha256d(b"vtorrent-chat-invitation-v1" || invitation)`. Format the fingerprint as `sha256d(b"vtorrent-chat-fingerprint-v1" || network.as_str() || signing_key || noise_key)`, truncated to 16 bytes and grouped as eight 4-hex groups separated by `-`.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS. Also add and pass `chat_secrets_validate_and_redact` and `random_qr_tokens_differ`.

- [ ] **Step 6: Refresh the release lock and commit**

```bash
cargo check -p vtorrent-chat
cp Cargo.lock release/Cargo.lock
cargo fmt --all
git add Cargo.toml vtorrent-chat release/Cargo.lock
git commit -m "feat(chat): add identity and signed contact QR"
```

---

### Task 2: Persist chat secrets in the wallet

**Files:**
- Modify: `vtorrent-wallet/Cargo.toml`
- Modify: `vtorrent-wallet/src/wallet.rs:21,95-122,405-440,556-615`
- Modify: `vtorrent-wallet/src/error.rs`
- Test: `vtorrent-wallet/src/wallet.rs` tests

**Interfaces:**
- Consumes: `vtorrent_chat::{ChatNetwork, ChatSecrets}`.
- Produces:
  - `WalletData.chat_secrets: std::collections::BTreeMap<String, ChatSecrets>` with `#[serde(default)]`, keyed by `ChatNetwork::as_str()`.
  - `Wallet::ensure_chat_secrets(&mut self, network: ChatNetwork, now: u64) -> Result<(ChatSecrets, bool)>`, where the bool is true when a new entry was inserted.
  - `Wallet::chat_secrets(&self, network: ChatNetwork) -> Option<&ChatSecrets>`.
  - `WalletError::Chat(String)` and `From<vtorrent_chat::ChatError>`.

- [ ] **Step 1: Write the failing wallet tests**

```rust
#[test]
fn chat_secrets_are_created_once_and_survive_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wallet.json");
    let mut wallet = Wallet::create("passphrase").unwrap();
    let (first, created) = wallet
        .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1_700_000_000)
        .unwrap();
    assert!(created);
    wallet.save(&path).unwrap();
    let mut restored = Wallet::load(&path, "passphrase", None).unwrap();
    let (second, created) = restored
        .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1_700_000_001)
        .unwrap();
    assert!(!created);
    assert_eq!(first.profile_id, second.profile_id);
    assert_eq!(first.signing_seed, second.signing_seed);
}
```

Also add tests named `chat_secrets_are_network_scoped` (testnet and mainnet entries have different profile IDs and signing seeds) and `chat_secret_debug_is_redacted` (the formatted secrets do not contain the signing seed or history key and do contain `REDACTED`).

Then add a test that loads a v4 wallet JSON with no `chat_secrets` key and checks it migrates to version 5 with an empty map. Use the existing `Wallet::save`/`load` fixtures in this module.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-wallet chat_`
Expected: FAIL with missing methods and fields.

- [ ] **Step 3: Implement the wallet field and methods**

Bump `WALLET_FORMAT_VERSION` to 5. Add the field with `#[serde(default)]`. `ensure_chat_secrets` generates with `ChatSecrets::generate(now)`, inserts under `network.as_str()`, and returns a clone plus the created flag. It does not save; the caller must call `Wallet::save` before advertising or writing history.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-wallet`
Expected: PASS, including the existing wallet tests.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-wallet/Cargo.toml vtorrent-wallet/src/wallet.rs vtorrent-wallet/src/error.rs
git commit -m "feat(chat): store per-network chat keys in the wallet"
```

---

### Task 3: Encrypted contact store

**Files:**
- Create: `vtorrent-chat/src/model.rs`
- Create: `vtorrent-chat/src/store.rs`
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `model.rs` and `store.rs`

**Interfaces:**
- Consumes: `ChatNetwork`, `ChatSecrets`, `ChaCha20Poly1305`, `serde_json`, `std::fs`.
- Produces:
  - `pub struct ChatState { pub version: u32, pub enabled: bool, pub profile_id: String, pub invitation: Option<Invitation>, pub contacts: Vec<ChatContact>, pub blocks: Vec<BlockedIdentity>, pub created_at: u64, pub updated_at: u64 }` with `new(profile_id: &str, now: u64) -> Self`, `validate(&self) -> Result<()>`, `touch(&mut self, now: u64)`.
  - `pub struct Invitation { pub token: String, pub issued_at: u64, pub expires_at: u64 }`.
  - `pub struct ChatContact { pub signing_key: String, pub noise_key: String, pub overlay_node_id: Option<String>, pub endpoint: Option<String>, pub alias: Option<String>, pub invitation_digest: String, pub added_at: u64 }`.
  - `pub struct BlockedIdentity { pub signing_key: String, pub blocked_at: u64 }`.
  - `pub struct ChatStore` with `new(data_dir: &Path, network: ChatNetwork, secrets: &ChatSecrets) -> Result<Self>`, `network(&self) -> ChatNetwork`, `path(&self) -> &Path`, `exists(&self) -> bool`, `load(&self, now: u64) -> Result<ChatState>`, `save(&self, &ChatState) -> Result<()>`.
  - `pub fn existing_profiles(data_dir: &Path, network: ChatNetwork) -> Result<Vec<String>>`, returning the profile IDs whose `state.enc` exists.
  - Constants `CHAT_STATE_VERSION`, `MAX_CONTACTS = 500`, `MAX_BLOCKS = 1_000`.

- [ ] **Step 1: Write the failing store tests**

```rust
#[test]
fn store_round_trips_and_rejects_a_wrong_key() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = test_secrets();
    let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
    let mut state = ChatState::new(&secrets.profile_id, 100);
    state.enabled = true;
    store.save(&state).unwrap();
    assert_eq!(store.load(101).unwrap().enabled, true);

    let wrong = ChatSecrets::from_parts([0x11; 16], [9; 32], [9; 32], [9; 32], 100);
    let wrong_store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &wrong).unwrap();
    assert!(wrong_store.load(101).is_err());
}

#[test]
fn store_is_isolated_by_network_and_profile() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = test_secrets();
    let testnet = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
    testnet.save(&ChatState::new(&secrets.profile_id, 1)).unwrap();
    let mainnet = ChatStore::new(dir.path(), ChatNetwork::Mainnet, &secrets).unwrap();
    assert!(!mainnet.exists());
}
```

Add `store_rejects_truncated_and_corrupt_files` (flip a byte and truncate one byte), `store_files_are_owner_only` under `#[cfg(unix)]` (file mode `0600`, directory `0700`), `failed_save_keeps_the_previous_state` (make the directory read-only under unix, attempt a save, restore permissions, assert the old state loads), and `existing_profiles_lists_only_store_directories` (a stray directory without `state.enc` is ignored).

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat store`
Expected: FAIL with missing `ChatStore` and `ChatState`.

- [ ] **Step 3: Implement the state model and encrypted store**

File format: `b"VTRCHAT1"` followed by a random 12-byte nonce and the ChaCha20-Poly1305 ciphertext of `serde_json::to_vec(state)`. Use AAD `b"vtorrent-chat-store-v1\n" + network.as_str() + b"\n" + profile_id`. Load failures distinguish `Corrupt` (short file, bad magic) from decrypt failures. `new` computes and validates the path but creates no directory; `save` creates the profile directory with mode `0700`, writes a unique sibling temp file opened with `create_new(true)` and mode `0600`, calls `sync_all`, renames over the target, then fsyncs the directory. `load` on a missing file returns `ChatState::new(profile_id, now)`; `save` validates `state.profile_id` matches the store and `state.validate()` passes. `existing_profiles` treats a missing chat root as empty and ignores entries that are not directories or lack `state.enc`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/model.rs vtorrent-chat/src/store.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add encrypted per-profile contact store"
```

---

### Task 4: Local contact service

**Files:**
- Create: `vtorrent-chat/src/service.rs`
- Modify: `vtorrent-chat/src/lib.rs`
- Test: inline tests in `service.rs`

**Interfaces:**
- Consumes: `ChatIdentity`, `ChatStore`, `ChatState`, `parse_contact_qr`.
- Produces:
  - `pub struct ChatService` with `new(identity: ChatIdentity, store: ChatStore) -> Self`, `network(&self) -> ChatNetwork`.
  - `pub struct ChatProfile { pub network: String, pub signing_key: String, pub noise_key: String, pub fingerprint: String, pub enabled: bool, pub qr: Option<String>, pub qr_expires_at: Option<u64>, pub contacts: Vec<ChatContact>, pub blocks: Vec<BlockedIdentity> }`.
  - `ChatService::{profile(now), enable(now), disable(now), rotate_invitation(now), import_contact(qr, alias, replace, now), remove_contact(signing_key, now), block(signing_key, now), unblock(signing_key, now)}`. Every method returns `Result<ChatProfile>` except `disable` which returns `Result<()>`.

- [ ] **Step 1: Write the failing service tests**

```rust
#[test]
fn enable_persists_and_profile_creates_one_invitation() {
    let (service, _dir) = test_service();
    let profile = service.enable(1_000).unwrap();
    assert!(profile.enabled);
    let qr = profile.qr.unwrap();
    let again = service.profile(1_001).unwrap();
    assert_eq!(again.qr.as_deref(), Some(qr.as_str()));
}

#[test]
fn import_contact_requires_confirmation_for_a_changed_key() {
    let alice_secrets = ChatSecrets::from_parts([0x11; 16], [0x22; 32], [0x33; 32], [0x44; 32], 1);
    let bob_secrets = ChatSecrets::from_parts([0x55; 16], [0x66; 32], [0x77; 32], [0x88; 32], 1);
    let (alice, _alice_dir) = test_service_with(&alice_secrets);
    let (bob, _bob_dir) = test_service_with(&bob_secrets);
    bob.enable(1_000).unwrap();
    let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
    alice.import_contact(&bob_qr, Some("Bob"), false, 1_001).unwrap();

    let changed_secrets = ChatSecrets::from_parts([0x99; 16], [0x66; 32], [0xaa; 32], [0xbb; 32], 1);
    let changed = ChatIdentity::from_secrets(&changed_secrets).unwrap();
    let changed_qr = changed.contact_qr(ChatNetwork::Testnet, None, None, 1_002).unwrap();
    let error = alice.import_contact(&changed_qr, None, false, 1_003).unwrap_err();
    assert!(error.to_string().contains("identity changed"));
    let profile = alice.import_contact(&changed_qr, None, true, 1_004).unwrap();
    assert_eq!(profile.contacts[0].noise_key, hex::encode(changed.noise_public()));
}
```

Add `blocking_removes_and_prevents_reimport`, `unblock_allows_reimport`, `profile_does_not_expose_seeds`, `oversized_or_control_character_alias_is_rejected`, `contact_cap_is_enforced`, and `disable_clears_the_invitation_and_re_enable_rotates`. Define test helpers `test_service()` and `test_service_with(&ChatSecrets)` that build a service over a temp store; keep the temp directory alive for the test.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat service`
Expected: FAIL with missing `ChatService`.

- [ ] **Step 3: Implement the service**

`enable` sets `enabled`, clears an expired invitation, saves, and returns `profile`. `disable` sets `enabled = false`, clears the invitation, and saves. `profile` requires `enabled`, creates an invitation when missing or expired, saves, and builds the QR with `contact_qr_with_token`. `import_contact` parses with the store network, rejects blocked keys, rejects a changed signing record with a different noise key, overlay ID, or endpoint unless `replace`, validates the alias (trimmed, at most `MAX_ALIAS_BYTES` bytes, no control characters), enforces `MAX_CONTACTS`, and stores only the invitation digest. `block` adds a `BlockedIdentity` (deduplicated) and removes any contact with that key. `unblock` removes the block. All mutations save.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-chat`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-chat/src/service.rs vtorrent-chat/src/lib.rs
git commit -m "feat(chat): add local contact service"
```

---

### Task 5: Tauri commands and access enforcement

**Files:**
- Modify: `vtorrent-tauri/Cargo.toml`
- Modify: `vtorrent-tauri/src/commands/mod.rs`
- Create: `vtorrent-tauri/src/commands/chat.rs`
- Modify: `vtorrent-tauri/src/error.rs`
- Modify: `vtorrent-tauri/src/state.rs:100-160,240-270`
- Modify: `vtorrent-tauri/src/main.rs:22-120`
- Test: `vtorrent-tauri/src/commands/chat.rs` tests

**Interfaces:**
- Consumes: `vtorrent_chat::{ChatNetwork, ChatProfile, ChatService, ChatSecrets, ChatStore}`, `vtorrent_rpc::handlers::wallet::{qualifying_vtr_balance, require_vtr_holding}`.
- Produces:
  - `pub enum ChatAccessState { Locked, Offline, Ineligible, Disabled, Enabled }` with `#[serde(rename_all = "snake_case")]`.
  - `pub struct ChatStatusResult { pub state: ChatAccessState, pub message: String, pub required_sats: u64, pub balance_sats: u64 }`.
  - Commands `get_chat_status`, `enable_chat`, `disable_chat`, `get_chat_profile`, `rotate_chat_invitation`, `import_chat_contact`, `remove_chat_contact`, `block_chat_identity`, `unblock_chat_identity`.
  - `TauriError::Chat(String)` and `From<vtorrent_chat::ChatError>`.
  - `AppState.chat_lock: tokio::sync::Mutex<()>`.

- [ ] **Step 1: Write the failing Tauri tests**

Use the existing `tauri::test::mock_builder` pattern. Create a wallet with `Wallet::create`, save it to a temp directory, set `state.wallet` and `state.wallet_path`, set `state.set_app_data_dir(dir.path())`, and install a `NodeHandle` whose `rpc_state.vtr_min_holding_sats` is 0 or 1.

```rust
#[tokio::test]
async fn status_is_locked_without_an_unlocked_wallet() {
    let app = test_app();
    let status = get_chat_status(app.state::<AppState>()).await.unwrap();
    assert!(matches!(status.state, ChatAccessState::Locked));
}

#[tokio::test]
async fn enable_persists_and_profile_returns_a_qr() {
    let app = unlocked_test_app(0);
    let profile = enable_chat(app.state::<AppState>()).await.unwrap();
    assert!(profile.enabled);
    assert!(profile.qr.unwrap().starts_with("vtrchat1:"));
    let status = get_chat_status(app.state::<AppState>()).await.unwrap();
    assert!(matches!(status.state, ChatAccessState::Enabled));
}

#[tokio::test]
async fn below_holding_is_rejected_before_the_store_is_created() {
    let app = unlocked_test_app(1);
    let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
    assert!(error.to_string().contains("requires holding at least"));
    let state = app.state::<AppState>();
    assert!(!state.app_data_dir.lock().unwrap().as_ref().unwrap().join("chat").exists());
}
```

Add `zero_threshold_still_requires_an_unlocked_wallet`, `import_rejects_a_tampered_qr`, `block_then_unblock_round_trip`, `profile_has_no_seed_fields`, and `missing_wallet_keys_with_existing_chat_data_fail_closed`. For the last test, create a store for profile A with wallet A, then install wallet B with no chat secrets for the same network and assert `enable_chat` fails with a message containing `chat data exists` and does not create a second profile directory.

Add `concurrent_imports_are_serialized`: build two valid QRs from two identities, call the shared import implementation twice with `tokio::join!` against the same `AppState`, and assert the final profile contains both contacts. Put the `chat_lock` acquisition inside that shared implementation so this test exercises it.

Add `mutation_rechecks_access_after_a_status_change`: enable chat and confirm `Enabled`, then clear the RPC wallet unlock or raise `vtr_min_holding_sats` above the balance, and assert the next import fails without changing the store.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-tauri --lib commands::chat`
Expected: FAIL with missing commands and `ChatAccessState`.

- [ ] **Step 3: Implement the commands**

Add `chat_lock` to `AppState` and its constructor. `get_chat_status` never creates keys or writes: clone the RPC state, return `Offline` when no node is running, `Locked` when `state.wallet` is none or `rpc.is_wallet_unlocked().await` is false, `Ineligible` when `qualifying_vtr_balance` is below `vtr_min_holding_sats`, and otherwise read the existing store to report `Enabled` or `Disabled`. When the wallet has no chat secrets for the network but `existing_profiles` returns any profile, report `Disabled` with a restore-the-matching-wallet message instead of creating a new identity.

Mutations take `chat_lock` inside a shared `*_impl(&AppState, ...)` helper that the Tauri command calls, so the concurrency test exercises the lock. Check `is_wallet_unlocked` and `require_vtr_holding` before creating any key or store directory, then call `ensure_chat_secrets`, save the wallet when a key is new, and build the `ChatService`. `get_chat_profile` also takes the lock because it may create an invitation, as do `enable_chat`, `rotate_chat_invitation`, and every contact mutation. Before generating a missing key, call `existing_profiles`; if any profile exists, return `ChatError::OrphanedStore` and leave the wallet and store untouched. `get_chat_profile` requires enabled state. `disable_chat` returns `()`. Map all chat errors to `TauriError::Chat`. Never log a QR or contact alias at `info` or above.

Register every command in `main.rs`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR="$PWD/target/test-tmp" cargo test -p vtorrent-tauri --lib commands::chat`
Expected: PASS. Then run `cargo clippy -p vtorrent-tauri --all-targets -- -D warnings`.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add vtorrent-tauri/Cargo.toml vtorrent-tauri/src/commands/mod.rs vtorrent-tauri/src/commands/chat.rs vtorrent-tauri/src/error.rs vtorrent-tauri/src/state.rs vtorrent-tauri/src/main.rs
git commit -m "feat(chat): expose gated desktop chat commands"
```

---

### Task 6: Chat page and navigation

**Files:**
- Create: `vtorrent-ui/src/hooks/useChat.ts`
- Create: `vtorrent-ui/src/pages/ChatPage.tsx`
- Create: `vtorrent-ui/src/pages/ChatPage.test.tsx`
- Modify: `vtorrent-ui/src/App.tsx`
- Modify: `vtorrent-ui/src/components/Layout.tsx:1-46`
- Modify: `vtorrent-ui/src/components/Layout.test.tsx`
- Modify: `vtorrent-ui/src/pages/page-gutters.test.tsx`

**Interfaces:**
- Consumes: Tauri commands from Task 5, `isTauri`, `tauriInvoke`, `camel`, `describeError`, `qrcode.react`.
- Produces:
  - `export type ChatAccessState = 'locked' | 'offline' | 'ineligible' | 'disabled' | 'enabled'`.
  - `export interface ChatStatus { state: ChatAccessState; message: string; requiredSats: number; balanceSats: number }`.
  - `export interface ChatContact { signingKey: string; noiseKey: string; overlayNodeId: string | null; endpoint: string | null; alias: string | null; invitationDigest: string; addedAt: number }`.
  - `export interface ChatBlock { signingKey: string; blockedAt: number }`.
  - `export interface ChatProfile { network: string; signingKey: string; noiseKey: string; fingerprint: string; enabled: boolean; qr: string | null; qrExpiresAt: number | null; contacts: ChatContact[]; blocks: ChatBlock[] }`.
  - Functions `fetchChatStatus`, `enableChat`, `disableChat`, `fetchChatProfile`, `rotateChatInvitation`, `importChatContact(qr, alias, replace)`, `removeChatContact`, `blockChatIdentity`, `unblockChatIdentity`.

- [ ] **Step 1: Write the failing page test**

Mock `../hooks/useChat`. Cover these flows:

```tsx
it('shows the holding shortfall', () => {
  chat.status.mockResolvedValue({
    state: 'ineligible',
    message: 'Using chat requires holding at least 100.00 VTR',
    requiredSats: 10_000_000_000,
    balanceSats: 0,
  })
  render(<ChatPage />)
  expect(screen.getByTestId('chat-notice')).toHaveTextContent('100.00 VTR')
})

it('enables chat and shows the invitation QR', async () => {
  chat.status.mockResolvedValue({ state: 'disabled', message: '', requiredSats: 0, balanceSats: 0 })
  chat.enable.mockResolvedValue(profile)
  render(<ChatPage />)
  fireEvent.click(await screen.findByTestId('chat-enable'))
  expect(await screen.findByTestId('chat-qr-value')).toHaveTextContent('vtrchat1:')
})

it('imports a contact and lists it', async () => {
  chat.profile.mockResolvedValue(profile)
  chat.importContact.mockResolvedValue({ ...profile, contacts: [contact] })
  render(<ChatPage />)
  fireEvent.change(await screen.findByTestId('chat-import-qr'), { target: { value: 'vtrchat1:abc' } })
  fireEvent.click(screen.getByTestId('chat-import-submit'))
  expect(await screen.findByText('Bob')).toBeInTheDocument()
})
```

Add `requires the replace checkbox for a changed key`, `blocks and unblocks a contact`, and `disables chat and hides the QR`.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd vtorrent-ui && CI=true pnpm vitest run src/pages/ChatPage.test.tsx`
Expected: FAIL because `ChatPage` does not exist.

- [ ] **Step 3: Implement the hook and page**

The hook throws `Chat is available in the desktop app` when `isTauri()` is false and applies `camel` to every Tauri result. The page loads status on mount and loads the profile when enabled. Render loading, locked, offline, ineligible, and disabled states before the enabled view. The enabled view has the fingerprint, `QRCodeSVG` plus a copyable `data-testid="chat-qr-value"` code, a rotate button, an import form with optional alias and a `data-testid="chat-import-replace"` checkbox, the contact list with block and remove buttons, and the blocked list with unblock. Every action sets a busy state, catches errors with `describeError`, and refreshes the profile or status. Use the existing `p-6 space-y-6` page gutter.

- [ ] **Step 4: Add the route and navigation**

Add a protected `/chat` route that renders `ChatPage`. Add a `Connect` navigation group with a `MessageCircle` icon and a `Chat` link. Update `Layout.test.tsx` to assert the Connect group and Chat link. Add ChatPage to `page-gutters.test.tsx` and mock `useChat` there with a disabled status.

- [ ] **Step 5: Run lint, tests, and the build**

Run: `cd vtorrent-ui && pnpm lint && CI=true pnpm test && CI=true pnpm build`
Expected: lint exit 0, all tests pass, build exit 0.

- [ ] **Step 6: Commit**

```bash
git add vtorrent-ui/src/hooks/useChat.ts vtorrent-ui/src/pages/ChatPage.tsx vtorrent-ui/src/pages/ChatPage.test.tsx vtorrent-ui/src/App.tsx vtorrent-ui/src/components/Layout.tsx vtorrent-ui/src/components/Layout.test.tsx vtorrent-ui/src/pages/page-gutters.test.tsx
git commit -m "feat(chat): add desktop chat setup page"
```

---

### Task 7: Documentation and full verification

**Files:**
- Create: `docs/chat.md`
- Modify: `docs/superpowers/specs/2026-12-15-chat-design.md`
- Modify: `release/Cargo.lock`
- Test: full release gate

**Interfaces:**
- Consumes: everything from Tasks 1-6.
- Produces: the Phase 1 status record and release-gate evidence.

- [ ] **Step 1: Write the Phase 1 status document**

`docs/chat.md` states what works (encrypted per-wallet identity, 24-hour private QR invitation, saved contacts, blocking, enable/disable, 100 VTR gate), what does not (network messages, requests and acceptance, delivery receipts, presence, wallet linking, HTTP RPC, groups, offline delivery), and the security limits (local policy, no anonymity claim, a wallet seed alone does not restore chat). Include the store path (`<app-data>/chat/<network>/<profile-id>/state.enc`), the backup requirement (encrypted wallet plus chat directory), the multi-wallet fail-closed rule (if chat data exists but the wallet lacks matching keys, restore the wallet backup or move the chat directory), and a short manual test procedure. Note that a 2.0.0 client cannot read a v5 wallet after chat keys are added.

- [ ] **Step 2: Mark the spec status**

Change the spec header to "Approved 2026-12-15. Phase 1 local foundation implemented; Phase 2 network messaging pending." Add a one-line link to `docs/chat.md`. Do not rewrite the protocol sections.

- [ ] **Step 3: Refresh the tracked release lock**

```bash
cp Cargo.lock release/Cargo.lock
git diff --stat release/Cargo.lock
```

Confirm the diff adds the `vtorrent-chat` package and its path dependencies. The base release lock was stale for `vtorrent-torrent`'s `portmapper` dependency, so the refresh also adds `portmapper` and its transitive crates. Confirm `x25519-dalek` remains the only direct `curve25519-dalek` consumer, and record this pre-existing sync in the ledger rather than treating the whole delta as chat-only.

- [ ] **Step 4: Run the full Rust checks**

```bash
TMPDIR="$PWD/target/test-tmp" cargo fmt --all -- --check
TMPDIR="$PWD/target/test-tmp" cargo clippy --workspace --all-targets --all-features -- -D warnings
TMPDIR="$PWD/target/test-tmp" cargo test --workspace --all-features
```

Expected: formatting clean, clippy exit 0, every test target reports `test result: ok` with zero failures.

- [ ] **Step 5: Run the full release gate**

```bash
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 RUN_AUDIT=1 scripts/release-check.sh >target/chat-foundation-gate.log 2>&1
```

Expected: the log ends with `result=ok` and prints the package size and SHA-256. The audit consumer check must still list only `x25519-dalek`.

- [ ] **Step 6: Commit**

```bash
git add docs/chat.md docs/superpowers/specs/2026-12-15-chat-design.md release/Cargo.lock
git commit -m "docs(chat): record phase 1 foundation"
```

---

## Deferred to the messaging plan

The next plan covers the overlay `chat` dispatch, `Noise_IK` sessions, framed messages, delivery acknowledgements and retries, replay protection, presence, optional wallet-address proofs, contact requests and acceptance, HTTP RPC routes, and the two-node interoperability journey. Do not add those to this foundation.
