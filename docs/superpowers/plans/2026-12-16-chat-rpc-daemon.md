# Chat HTTP RPC and Daemon Chat Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the existing chat engine through a shared headless runtime for both desktop and daemon, persist RPC-wallet chat secrets in an encrypted hot-wallet v3, and expose authenticated `/api/v1/chat` routes.

**Architecture:** Add `vtorrent-chat-runtime`, a Tauri-independent async worker around `ChatEngine` with `ChatHost`/`ChatEventSink`/`ChatTransport` interfaces. Tauri and daemon both start this runtime; Tauri uses a desktop-wallet host and daemon/RPC uses an RPC-wallet host. `RpcAppState` holds the runtime handle and unlocked hot-wallet chat state; `HotWalletData` version 3 stores chat secrets encrypted. Authenticated RPC routes delegate to the same runtime commands as Tauri.

**Tech Stack:** Rust (edition 2021), tokio, axum, serde/serde_json, thiserror, tracing, Tauri 2, Vitest/React unchanged.

**Spec:** [2026-12-16-chat-rpc-daemon-design.md](../specs/2026-12-16-chat-rpc-daemon-design.md)

## Global Constraints

- Work only on `feat/chat-rpc-daemon`; keep v2.0.0 frozen; do not push or merge without the user's choice.
- No new external dependencies; new crates use workspace/path dependencies only. Do not add `vtorrent-torrent` to `vtorrent-chat`.
- Do not change chat wire protocol, store version 3, message limits, or Phase 2A/2B-1 desktop behavior/semantics. All existing chat/Tauri/RPC tests must remain green.
- `HotWalletData` version 3 adds serde-defaulted encrypted `chat_secrets`; version 1/2 payloads remain readable and upgrade on write. Chat secrets and the zeroizing unlocked passphrase exist in memory only while the RPC hot wallet is unlocked; clear on lock and wallet import overwrite; never return them in RPC responses, logs, Debug output, URLs, or errors.
- Runtime runs on every daemon profile. Explicit `ChatNetwork` mapping: public testnet and legacy `--testnet` -> `Testnet`; regtest -> `Regtest`; mainnet -> `Mainnet`. Public-testnet daemon enables overlay (`use_overlay: !isolated`); isolated regtest keeps overlay disabled while local history/disable work.
- All `/api/v1/chat` routes are in the protected router (API-key middleware, loopback/no-key policy). Contact keys, QR codes, message bodies, thread/magnet data, and proof challenges travel in POST JSON bodies, never URLs; no payload/secret logging; no new WebSocket chat event format.
- Every chat read and non-disable mutation enforces wallet unlock and `require_vtr_holding`; status reports locked/ineligible/disabled/offline/enabled; disable requires unlocked wallet + installed runtime/node but no holding threshold. Lock, wallet switch/import overwrite, disable, eligibility loss, or overlay loss drops the engine/sessions/retries.
- No automatic magnet download, metadata fetch, swap, or payment from chat or RPC. No relay sending or wire changes.
- Use `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"` for cargo tests (mkdir -p first; `/tmp` near full). Format and clippy clean: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
- Comments only when necessary; public items use `///` doc comments. Follow existing module/error/test patterns.

## Review Focus

1. **Secret exposure/lifecycle** (`HotWalletData` v3, passphrase buffer, `wallet/import` overwrite, lock, persistence failure): chat secrets and passphrase never appear in RPC responses, errors, logs, URLs, or Debug; v1/v2 unlock preserves old behavior; failed save rolls back; lock/overwrite clears. Tests in Tasks 3, 4, 7.
2. **Access gate and drop parity** (locked/ineligible/disabled/offline, disable without holding, reads/mutations holding check, route loss, lock during session): RPC/desktop runtime drops engine and sessions promptly, permits local history/disable without route, and never bypasses `require_vtr_holding`. Tests in Tasks 1, 2, 4, 5.
3. **Runtime ownership and coexistence** (desktop Tauri host + desktop in-process RPC, daemon RpcChatHost, node stop, one chat consumer per node, network mapping): one runtime per node handle, handle installed in both Tauri and RPC state, cleared on stop, no reference cycle, legacy testnet/public testnet/regtest/mainnet map correctly; public testnet daemon overlay enabled while isolated regtest local-only. Tests in Tasks 2, 5, 6.
4. **RPC protocol/safety** (auth middleware, JSON request shapes, optional filter/limit defaults, structured magnet/thread send, address proof ownership/signing, error non-echo): protected routes require API key when set, bodies/contacts/secrets stay out of URLs/logs/errors, valid structured payloads round-trip, invalid payloads fail safely, proofs only sign owned wallet address. Tests in Tasks 4, 7.
5. **Existing behavior regression** (Phase 2A/2B-1 Tauri worker tests, endpoint confirmation, retries, events, direct fallback, node real-overlay engine test): shared runtime extraction and Tauri adapter preserve all existing tests/events/delivery states without changing chat core. Tests in Tasks 1, 2, 6.

---

### Task 1: Shared `vtorrent-chat-runtime` crate

**Files:**
- Modify: `Cargo.toml` (workspace `members` add `vtorrent-chat-runtime`)
- Create: `vtorrent-chat-runtime/Cargo.toml`
- Create: `vtorrent-chat-runtime/src/lib.rs`
- Create: `vtorrent-chat-runtime/src/types.rs`
- Create: `vtorrent-chat-runtime/src/host.rs`
- Create: `vtorrent-chat-runtime/src/transport.rs`
- Create: `vtorrent-chat-runtime/src/worker.rs`
- Test: inline `#[cfg(test)]` modules in runtime crate (real `ChatSecrets`/`ChatStore`, fake host/transport)

**Interfaces:**
- Consumes: `vtorrent-chat` types (`ChatEngine`, `ChatService`, `ChatStore`, `ChatError`, `ChatProfile`, `ChatContactView`, `ChatEvent`, `ChatNetwork`, `ChatRoute`, `ThreadFilter`, `ThreadRef`, `MagnetCard`, `StoredMessage`, `ThreadSummary`, `address_proof_message`, `validate_address_proof_window`), `vtorrent-node::node::{ChatOverlay, OverlayChatDatagram, encode_chat_netmessage}`, `vtorrent-core::address::Address`, tokio mpsc/watch/oneshot/time/interval, serde/serde_json, tracing, thiserror, hex, rand.
- Produces (public from `vtorrent-chat-runtime`):
```rust
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
pub type Result<T> = std::result::Result<T, ChatRuntimeError>;

#[derive(Debug, thiserror::Error)]
pub enum ChatRuntimeError {
    #[error(transparent)] Chat(#[from] vtorrent_chat::ChatError),
    #[error("wallet is locked")] Locked,
    #[error("chat is offline/unavailable")] Offline,
    #[error("{0}")] Ineligible(String),
    #[error("{0}")] Wallet(String),
    #[error("{0}")] Node(String),
    #[error("{0}")] Internal(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAccessState { Locked, Offline, Ineligible, Disabled, Enabled }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatStatus {
    pub state: ChatAccessState,
    pub message: String,
    pub required_sats: u64,
    pub balance_sats: u64,
    pub restore_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAccess { pub network: vtorrent_chat::ChatNetwork }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletSnapshot {
    pub wallet_path: Option<std::path::PathBuf>,
    pub network: Option<vtorrent_chat::ChatNetwork>,
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct AddressProofPreview { pub challenge_hex: String, pub issued_at: u64, pub expires_at: u64, pub message: String }
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct AddressProofSent { pub address: String, pub message: String }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressProofMessage { pub message: String, pub sender_signing_key: [u8; 33], pub network: vtorrent_chat::ChatNetwork }

pub trait ChatHost: Send + Sync + 'static {
    fn status<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<ChatStatus>>;
    fn access<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<ChatAccess>>;
    fn build_service<'a>(&'a self, access: &'a ChatAccess, now: u64, create: bool, route: Option<vtorrent_chat::ChatRoute>) -> BoxFuture<'a, Result<vtorrent_chat::ChatService>>;
    fn disable<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<()>>;
    fn wallet_snapshot<'a>(&'a self, network: vtorrent_chat::ChatNetwork) -> BoxFuture<'a, Result<WalletSnapshot>>;
}

pub trait ChatEventSink: Send + Sync + 'static {
    fn emit_unread(&self, contact_signing_key: &str, alias: Option<&str>);
    fn emit_address_proof(&self, contact_signing_key: &str, address: &str, verified_at: u64);
}
pub struct NoopEventSink;
impl ChatEventSink for NoopEventSink { /* no-op */ }

pub enum ChatCommand { /* same variants/fields as existing Tauri ChatCommand, replies use runtime Result<T> */ }
#[derive(Clone)]
pub struct ChatRuntimeHandle { /* sender + test probe atomics */ }
impl ChatRuntimeHandle {
    pub fn sender(&self) -> tokio::sync::mpsc::Sender<ChatCommand>;
    pub fn engine_active_for_test(&self) -> bool;
    pub fn engine_sessions_for_test(&self) -> usize;
}

pub trait ChatTransport: Send + Sync { /* unchanged methods from Tauri chat_runtime */ }
pub struct OverlayTransport { /* ChatOverlay wrapper, same methods */ }
impl OverlayTransport { pub fn new(overlay: vtorrent_node::ChatOverlay) -> Self; }

pub fn start_chat_runtime<H: ChatHost, S: ChatEventSink>(
    host: std::sync::Arc<H>,
    chat_rx: tokio::sync::mpsc::Receiver<vtorrent_node::node::OverlayChatDatagram>,
    overlay_watch: tokio::sync::watch::Receiver<Option<vtorrent_node::ChatOverlay>>,
    sink: std::sync::Arc<S>,
) -> ChatRuntimeHandle;
pub fn spawn_chat_runtime<H: ChatHost, S: ChatEventSink>(
    host: std::sync::Arc<H>,
    chat_rx: tokio::sync::mpsc::Receiver<vtorrent_node::node::OverlayChatDatagram>,
    transport_watch: tokio::sync::watch::Receiver<Option<std::sync::Arc<dyn ChatTransport>>>,
    sink: std::sync::Arc<S>,
) -> ChatRuntimeHandle;
```
- `ChatCommand` variants exactly mirror current Tauri worker (`Enable`, `Disable`, `Profile`, `RotateInvitation`, `ImportContact`, `ConfirmEndpoint`, `RemoveContact`, `Block`, `Unblock`, `Request`, `Accept`, `Decline`, `Send`, `List`, `ListThreads`, `SetMuted`, `SetPresence`, `PrepareProof`, `ProofMessage`, `SendProof`, `Stop`) with `reply: oneshot::Sender<Result<T>>`.
- Move worker logic from `vtorrent-tauri/src/chat_runtime.rs` into `worker.rs`: 1s tick, 2s revalidate, overlay/transport watch, prepare/access/wallet-snapshot drop rules, endpoint confirmation/connect timeouts (5s), outbound dispatch, engine command handling, ingress/tick/revalidate, proof validation/address parsing, event alias/mute filtering then `sink` calls, command queue cap 64. Replace Tauri `AppState`/`TauriError` calls with `host` methods and `ChatRuntimeError`. Preserve `Stop` behavior and probe counts. `tracing` debug messages must contain no payload/secret content.

- [ ] **Step 1: Write failing runtime tests**
```rust
runtime_routes_commands_and_keeps_engine_state:
  // FakeHost supports enable/profile/list/disable with real temp ChatSecrets/ChatStore;
  // FakeTransport node id/endpoint; runtime Enable returns profile, engine_active_for_test true;
  // Profile/ListThreads work; Disable drops engine and calls host.disable; Stop drops engine.
runtime_drops_engine_on_access_loss:
  // after engine active, FakeHost access returns Locked; List command returns Locked
  // and engine_active_for_test false.
runtime_local_history_works_without_route_and_network_commands_are_offline:
  // enabled store with history; transport None; List returns stored messages; Enable/Request/Send
  // return ChatRuntimeError::Offline; Disable succeeds.
runtime_validates_proof_inputs:
  // invalid proof address/challenge returns chat serialization error without touching route;
  // valid inputs with accepted contact produce preview/message shape (fake host profile).
handle_probe_reports_engine_transitions:
  // OverlayTransport type compiles against ChatOverlay; handle sender accepts Stop;
  // probe methods report engine transitions.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-chat-runtime`
Expected: FAIL because crate/module/types do not exist.

- [ ] **Step 3: Implement runtime crate and move worker**

Create crate with exact interfaces above; port existing Tauri worker code mechanically, replacing `app`/`state` with `Arc<H>`/`Arc<S>`. `status` trait method is not used by worker command loop except adapters; `prepare` uses `host.access` and `host.wallet_snapshot`; `cmd_disable` calls `host.disable`; `cmd_list`/`cmd_list_threads` local fallback uses `host.build_service(access, now, false, None)`. Proof helpers use `vtorrent_chat::address_proof_message`/`validate_address_proof_window` and address parse. Keep `#[allow(clippy::too_many_arguments)]` only where existing patterns need it. Add `vtorrent-chat-runtime` to root workspace.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2. Expected: PASS, existing `vtorrent-chat` tests unaffected.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml vtorrent-chat-runtime
git commit -m "feat(chat): extract shared chat runtime"
```

---

### Task 2: Adapt Tauri to shared runtime

**Files:**
- Modify: `vtorrent-tauri/Cargo.toml` (add path dependency `vtorrent-chat-runtime`)
- Modify: `vtorrent-tauri/src/chat_runtime.rs` (replace worker implementation with `TauriChatHost`, `TauriEventSink`, start wrapper, test transport/fixture updates)
- Modify: `vtorrent-tauri/src/commands/chat.rs` (use runtime types/commands; make host helpers `pub(crate)`; map runtime errors)
- Modify: `vtorrent-tauri/src/state.rs` (`chat_worker: TokioMutex<Option<ChatRuntimeHandle>>`)
- Modify: `vtorrent-tauri/src/commands/node.rs` (handle type/import updates only; RPC handle wiring is Task 5)
- Modify: `vtorrent-tauri/src/error.rs` (`From<ChatRuntimeError> for TauriError`)
- Test: existing `vtorrent-tauri` chat/runtime tests updated; no behavior changes

**Interfaces:**
- Consumes: Task 1 runtime crate exports.
- Produces:
```rust
// chat_runtime.rs
pub struct TauriChatHost<R: tauri::Runtime + 'static> { app: tauri::AppHandle<R> }
impl<R: tauri::Runtime + 'static> TauriChatHost<R> { pub fn new(app: AppHandle<R>) -> Self; }
impl<R> vtorrent_chat_runtime::ChatHost for TauriChatHost<R> { ... }
pub struct TauriEventSink<R: tauri::Runtime + 'static> { app: AppHandle<R> }
impl<R> vtorrent_chat_runtime::ChatEventSink for TauriEventSink<R> { ... }
pub fn start_chat_worker<R: tauri::Runtime + 'static>(
    app: AppHandle<R>,
    chat_rx: tokio::sync::mpsc::Receiver<vtorrent_node::node::OverlayChatDatagram>,
    overlay_watch: tokio::sync::watch::Receiver<Option<vtorrent_node::ChatOverlay>>,
) -> vtorrent_chat_runtime::ChatRuntimeHandle;
pub use vtorrent_chat_runtime::{AddressProofMessage, AddressProofPreview, AddressProofSent, ChatCommand, ChatRuntimeHandle};
pub type ChatWorkerHandle = ChatRuntimeHandle; // compatibility alias if useful
```
- Tauri host mappings:
  - `TauriChatHost::status` -> existing `get_chat_status_impl` logic returning runtime `ChatStatus`.
  - `access` -> `chat_access`; `build_service` -> `build_chat_service_for_access`; `disable` -> `disable_chat_locked`; `wallet_snapshot` -> current Tauri snapshot with `wallet_path`, `network`, `profile_id` from desktop `wallet.chat_secrets(network)`.
  - `TauriError` -> runtime error maps preserving existing command error text: `WalletLocked|WalletNotInitialized` -> `Locked`, `NodeError(msg)` -> `Node(msg)`, `Wallet(msg)` -> `Wallet(msg)`, `Internal(msg)` -> `Internal(msg)`, all `Chat(msg)` -> `ChatError::Ineligible(msg)` or equivalent that maps back to `TauriError::Chat(msg)`.
  - `From<ChatRuntimeError> for TauriError`: `Locked` -> `WalletLocked`; `Offline` -> `TauriError::Chat("chat is offline/unavailable")`; `Ineligible(msg)`/`Chat(e)` -> `TauriError::from(e)` or `TauriError::Chat(msg)`; `Wallet`/`Node`/`Internal` map to corresponding variants. Existing Tauri error assertions/messages must match.
- `commands/chat.rs`: import runtime `ChatStatus`/`ChatAccessState`/`ChatCommand`/proof types; retain `pub(crate) type ChatStatusResult = ChatStatus` if tests/API use it; `worker_sender` returns `mpsc::Sender<ChatCommand>`; `await_worker` maps `ChatRuntimeResult<T>` to Tauri `Result<T>`; `get_chat_status_impl` returns Tauri `Result<ChatStatus>` for host or runtime result? Host trait returns runtime Result; expose `pub(crate) async fn get_chat_status_impl(state:&AppState) -> Result<ChatStatus>` (Tauri Result) and host maps; Tauri command returns `Result<ChatStatus>`.
- `TauriEventSink` emits exact existing payloads:
  - `chat-unread`: `{"contact_signing_key": key, "alias": alias, "count": 1}` (runtime already suppresses muted contacts);
  - `chat-event`: `{"kind":"address_proof","contact_signing_key":key,"address":address,"verified_at":verified_at}`.
- Tauri `start_chat_worker` calls `vtorrent_chat_runtime::start_chat_runtime(Arc::new(TauriChatHost::new(app.clone())), chat_rx, overlay_watch, Arc::new(TauriEventSink::new(app)))`.
- Tests: update `ChannelTransport` to implement runtime `ChatTransport`; `spawn_test_worker` uses `vtorrent_chat_runtime::spawn_chat_runtime` with `TauriChatHost`/`TauriEventSink`; update handle type/command result mappings in tests. All existing behavior tests must stay unchanged in assertions.

- [ ] **Step 1: Write/adapt failing tests**

Update existing Tauri tests to target shared runtime types/host while preserving assertions:
```rust
// existing tests to keep/adapt in chat_runtime.rs + commands/chat.rs:
// request/accept/message round-trip, crossed requests, structured thread/magnet send/list/filter,
// worker_emits_generic_unread_events_and_suppresses_muted_contacts (exact JSON payload keys/values),
// worker_emits_address_proof_events_and_stores_verified_address,
// worker_drops_engine_on_lock_and_returns_locked, worker_rebuilds_engine_after_unlock_and_receives_ingress,
// worker_returns_offline_when_overlay_is_lost, local endpoint confirmation/known endpoint tests,
// commands/chat.rs access/locked/disabled/holding/proof tests and list_threads tests.
// Add TauriError <-> ChatRuntimeError mapping assertions:
// locked, offline, node error, chat/ineligible, wallet/internal messages preserve expected strings.
```
- [ ] **Step 2: Run focused tests to verify failure/compile gap**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri chat_runtime::tests commands::chat::tests`
Expected: FAIL/compile errors because Tauri still uses its old local worker.

- [ ] **Step 3: Implement Tauri adapter**

Replace Tauri worker with host/sink adapters and type imports as above; remove copied worker implementation; update state/error/commands/node imports. Preserve `state.chat_lock` direct-fallback serialization and all Tauri command signatures/return JSON shapes.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2, then `cargo test -p vtorrent-tauri` and `cargo test -p vtorrent-chat-runtime` with TMP env.
Expected: all existing Tauri tests pass plus new mapping tests.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/Cargo.toml vtorrent-tauri/src/chat_runtime.rs vtorrent-tauri/src/commands/chat.rs vtorrent-tauri/src/state.rs vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/error.rs
git commit -m "refactor(chat): run desktop chat on shared runtime"
```

---

### Task 3: RPC hot-wallet v3 chat secrets and state

**Files:**
- Modify: `vtorrent-rpc/Cargo.toml` (add path dependency `vtorrent-chat`)
- Modify: `vtorrent-rpc/src/state.rs` (new fields + constructors)
- Modify: `vtorrent-rpc/src/handlers/mod.rs` (`HotWalletData` v3, auth details helper, version upgrade tests)
- Modify: `vtorrent-rpc/src/handlers/wallet.rs` (unlock installs chat secrets/passphrase; lock/import overwrite clears; persistence locking)
- Create: `vtorrent-rpc/src/chat_wallet.rs` (chat-secret persistence helper)
- Modify: `vtorrent-rpc/src/lib.rs` (`pub mod chat_wallet;` or `pub(crate) mod`)
- Test: inline `handlers/mod.rs`, `handlers/wallet.rs`, `chat_wallet.rs` tests

**Interfaces:**
- Consumes: `vtorrent_chat::{ChatSecrets, ChatNetwork}`, `vtorrent_wallet::encryption::{decrypt_wallet, encrypt_wallet}`, existing `HotWalletData`/`persist_hot_wallet_payload`/`persist_wallet`.
- Produces:
```rust
// state.rs fields added to AppState (initialized in new/new_with_shared)
pub chat_data_dir: Option<std::path::PathBuf>,
pub chat_network: Option<vtorrent_chat::ChatNetwork>,
pub hot_wallet_passphrase: Arc<tokio::sync::RwLock<Option<zeroize::Zeroizing<String>>>>,
pub chat_secrets: Arc<tokio::sync::RwLock<std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>>>,
pub wallet_chat_lock: Arc<tokio::sync::Mutex<()>>,

// handlers/mod.rs
pub(crate) struct HotWalletData {
    pub version: u8,
    pub wif: zeroize::Zeroizing<String>,
    #[serde(default)] pub pq_seed: Option<zeroize::Zeroizing<String>>,
    pub otp_secret: Option<zeroize::Zeroizing<String>>,
    #[serde(default)] pub last_totp_step: Option<u64>,
    #[serde(default)] pub chat_secrets: std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>,
}
pub(crate) async fn verify_wallet_auth_details(
    state: &AppState, passphrase: &str, otp_code: Option<&str>,
) -> RpcResult<(zeroize::Zeroizing<String>, std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>)>;
pub async fn verify_wallet_auth(state: &AppState, passphrase: &str, otp_code: Option<&str>) -> RpcResult<zeroize::Zeroizing<String>>;

// chat_wallet.rs
pub(crate) async fn ensure_chat_secrets(
    state: &AppState, network: vtorrent_chat::ChatNetwork, now: u64,
) -> RpcResult<vtorrent_chat::ChatSecrets>;
```
- `HotWalletData` versions 1, 2, 3 accepted; version 1/2 upgrade sets `version = 3` and persists when existing upgrade path persists (v1 PQ seed, TOTP step, or chat-secret write); missing `chat_secrets` defaults empty; every stored `ChatSecrets` validates on decrypt.
- `verify_wallet_auth_details` returns WIF + chat secrets map; `verify_wallet_auth` wraps it returning WIF only. `unlock_with_passphrase` acquires `wallet_chat_lock`, calls details, restores swap wallet/keys as existing, and on success sets `hot_wallet_passphrase = Some(Zeroizing::new(passphrase.to_string()))` and `chat_secrets = map`; on any error leaves locked/cleared state. `lock_wallet` acquires `wallet_chat_lock` and clears existing fields plus passphrase/chat_secrets. `import_wallet` acquires `wallet_chat_lock`; new `HotWalletData` has version 3, `chat_secrets: BTreeMap::new()`; after success clears in-memory passphrase/chat_secrets (starts locked) and persists; overwrite auth still requires old passphrase.
- `ensure_chat_secrets`: acquire `wallet_chat_lock`; require `state.is_wallet_unlocked().await` and unlocked passphrase (else `WalletLocked`); if in-memory map has network return clone; else require `wallet_encrypted` and passphrase; decrypt wallet plaintext, parse `HotWalletData` (version 1..3 accepted), generate `ChatSecrets::generate(now)` + validate, insert keyed by `network.as_str()`, set version 3, call `persist_hot_wallet_payload` (make that helper `pub(crate)`; it atomically swaps/persists/reverts on failure), then update in-memory map and return secret. Error messages never contain secret bytes.
- No API responses expose `chat_secrets`/passphrase; no `Debug` derive on hot-wallet structs with secrets.

- [ ] **Step 1: Write failing wallet/state tests**
```rust
hot_wallet_v3_round_trips_chat_secrets_and_upgrades_v1_v2_to_v3:
  // v3 encrypted payload with testnet ChatSecrets unlocks and returns same profile id;
  // v1/v2 payloads without chat_secrets still unlock and persisted payload becomes version 3
  // with empty chat_secrets; invalid ChatSecrets hex fails as corrupt/internal.
unlock_installs_chat_secrets_and_passphrase_and_lock_clears_them:
  // unlock_with_passphrase populates state.chat_secrets map + Some(passphrase) + wallet keys;
  // lock_wallet clears wallet keys, passphrase, chat_secrets; is_wallet_unlocked false.
import_overwrite_clears_old_chat_secrets_and_passphrase:
  // state with old unlocked secrets/passphrase; import_wallet overwrite true with new WIF/passphrase;
  // in-memory map empty, passphrase None, wallet starts locked; old secrets not returned.
ensure_chat_secrets_persists_encrypted_and_rolls_back_on_save_failure:
  // unlocked v3 v2/v3 wallet; ensure_chat_secrets(Testnet, now) returns valid secrets,
  // persisted encrypted wallet decrypts to version 3 with same secrets; second call returns same secret;
  // with wallet_path unwritable/invalid, call returns error and in-memory map stays unchanged.
ensure_chat_secrets_requires_unlocked_wallet:
  // locked state returns WalletLocked; wrong version/corrupt payload returns safe error.
```
Update existing RPC tests expecting `HotWalletData.version == 2` to version 3; preserve version 1 unlock/TOTP/PQ coverage.

- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc handlers::tests chat_wallet::tests handlers::wallet::tests`
Expected: FAIL because fields/version 3/helper do not exist.

- [ ] **Step 3: Implement hot-wallet v3 and chat-secret state**

Add fields to both AppState constructors; refactor `verify_wallet_auth` to details helper; update `HotWalletData` versions/upgrade; update unlock/lock/import locking/clearing; implement `chat_wallet::ensure_chat_secrets` using `persist_hot_wallet_payload`/`persist_wallet`. Ensure zeroizing strings and no logging of payloads.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2, then `cargo test -p vtorrent-rpc` with TMP env.
Expected: PASS; existing wallet/TOTP/swap tests remain green.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/Cargo.toml vtorrent-rpc/src/state.rs vtorrent-rpc/src/handlers/mod.rs vtorrent-rpc/src/handlers/wallet.rs vtorrent-rpc/src/chat_wallet.rs vtorrent-rpc/src/lib.rs
git commit -m "feat(rpc): store encrypted chat secrets in hot wallet v3"
```

---

### Task 4: RPC chat host, runtime slot, and HTTP routes

**Files:**
- Modify: `vtorrent-rpc/Cargo.toml` (add path dependency `vtorrent-chat-runtime`)
- Modify: `vtorrent-rpc/src/state.rs` (add `chat_runtime` slot + constructors)
- Create: `vtorrent-rpc/src/chat_host.rs` (`RpcChatHost` implementing `ChatHost`)
- Create: `vtorrent-rpc/src/handlers/chat.rs` (routes/request types/helpers/error mapping + tests)
- Modify: `vtorrent-rpc/src/handlers/mod.rs` (`pub mod chat;`)
- Modify: `vtorrent-rpc/src/server.rs` (add protected `/api/v1/chat` routes)
- Modify: `vtorrent-rpc/src/lib.rs` (`pub mod chat_host;`)
- Test: inline `chat_host.rs` + `handlers/chat.rs` tests

**Interfaces:**
- Consumes: Task 1 runtime types/handle; Task 3 `AppState` chat fields, `ensure_chat_secrets`; RPC wallet unlock/holding helpers (`qualifying_vtr_balance`, `require_vtr_holding`), `existing_profiles`, `ChatStore`, `ChatIdentity`, `ChatService`, `ChatError`, `ChatProfile`, `StoredMessage`, `ThreadRef/Filter/Summary/MagnetCard`, `ChatProofPayload`, `CHAT_PROOF_VERSION`.
- Produces:
```rust
// state.rs
pub chat_runtime: Arc<tokio::sync::RwLock<Option<vtorrent_chat_runtime::ChatRuntimeHandle>>>;
// initialized None in both constructors; mutate in place.

// chat_host.rs
pub struct RpcChatHost { /* AppState clone with fresh private chat_runtime slot to avoid cycle */ }
impl RpcChatHost {
    pub fn new(state: &AppState) -> Self;
}
impl vtorrent_chat_runtime::ChatHost for RpcChatHost { ... }

// handlers/chat.rs request structs (serde snake_case)
ChatSigningKeyRequest { signing_key: String }
ChatImportContactRequest { qr: String, alias: Option<String>, #[serde(default)] replace: bool }
ChatMuteRequest { signing_key: String, muted: bool }
ChatPresenceRequest { signing_key: String, enabled: bool }
ChatSendMessageRequest { signing_key: String, #[serde(default)] body: String, #[serde(default)] thread: Option<ThreadRef>, #[serde(default)] magnet: Option<MagnetCard> }
ChatListMessagesRequest { signing_key: String, limit: Option<usize>, before: Option<u64>, #[serde(default)] filter: Option<ThreadFilter> }
ChatPrepareProofRequest { contact_signing_key: String, address: String }
ChatSendProofRequest { contact_signing_key: String, address: String, challenge_hex: String, issued_at: u64, expires_at: u64 }

// axum handlers
get_chat_status, enable_chat, disable_chat, get_chat_profile, rotate_chat_invitation,
import_chat_contact, confirm_chat_contact_endpoint, remove_chat_contact, block_chat_identity,
unblock_chat_identity, request_chat_contact, accept_chat_request, decline_chat_request,
mute_chat_contact, set_chat_presence_enabled, send_chat_message, list_chat_messages,
list_chat_threads, prepare_chat_address_proof, send_chat_address_proof
```
- `RpcChatHost`:
  - `new` clones `AppState` and replaces its `chat_runtime` with a fresh empty `Arc<RwLock<Option<_>>>` so the host does not own the runtime slot/handle cycle; other shared Arcs (`chain`, wallet fields, `chat_secrets`, `hot_wallet_passphrase`, etc.) remain shared. `chat_network`/`chat_data_dir` required; missing returns safe `Internal`.
  - `status`: if wallet not present (`wallet_encrypted` none) or not unlocked -> `Locked` with `"Unlock your wallet to use chat."`; compute `qualifying_vtr_balance`; if below `vtr_min_holding_sats` -> `Ineligible` same message format as Tauri; require data dir/network; check `existing_profiles` vs `chat_secrets` map -> `Disabled` with orphan message/`restore_required: true` on mismatch/missing keys with existing store; check store enabled -> `Enabled`/`Disabled`. It never creates keys/store.
  - `access`: require wallet unlocked else `Locked`; `require_vtr_holding(&state,"Using chat")` -> `Ineligible(message)` on Err; require data dir/network; return `ChatAccess { network }`.
  - `build_service`: require unlocked; resolve data dir/network; run orphan checks against `existing_profiles`; if `create=true` and no secret, call `chat_wallet::ensure_chat_secrets` and map errors; if `create=false` and no secret -> `ChatRuntimeError::Chat(ChatError::Disabled)` (or orphan `ChatError::OrphanedStore` when store exists); build identity/store/service with route if Some. Map `RpcError::WalletLocked` <-> `Locked`, bad/forbidden -> `Ineligible`/`Chat`, internal -> `Internal` without payload.
  - `disable`: require unlocked; data dir/network; if no secret or store missing -> Ok; else build service without route and call `disable(now)`.
  - `wallet_snapshot(network)`: shared wallet path (if field exists), `network: Some(network)`, `profile_id` from `chat_secrets` map entry.
- RPC route behavior:
  - `GET /api/v1/chat/status` checks `state.chat_runtime.read().await.is_some()`: if absent return `Json(ChatStatus { state: Offline, message: "Start the node to use chat.", required_sats: rpc.vtr_min_holding_sats, balance_sats: 0, restore_required: false })`; if present build `RpcChatHost::new(&state)` and return host.status(now).
  - Other routes get handle sender from `state.chat_runtime`; missing -> `RpcError::BadRequest("chat is offline/unavailable")`; send `ChatCommand` with oneshot; await reply; map `ChatRuntimeError`:
    - `Locked` or `Chat(ChatError::Locked)` -> `RpcError::WalletLocked` (403)
    - `Offline` -> `RpcError::BadRequest("chat is offline/unavailable")`
    - `Ineligible(msg)` or `Chat(ChatError::Ineligible(msg))` -> `RpcError::BadRequest(msg)`
    - `Chat(ChatError::Disabled)` -> `RpcError::BadRequest("chat is disabled")`
    - `Chat(other)` -> `RpcError::BadRequest(other.to_string())` (messages are safe validation/state errors)
    - `Wallet/Node` -> `RpcError::BadRequest(message)` (user-facing)
    - `Internal(msg)` -> `RpcError::Internal(msg)` only for internal invariant failures; runtime messages contain no payload/secrets.
  - `list_chat_messages`: limit `unwrap_or(50).clamp(1, MAX_MESSAGES_PER_CONTACT)`, filter `unwrap_or(ThreadFilter::All)`, pass to `ChatCommand::List`.
  - `send_chat_message`: if thread/magnet present use `Send` as runtime handles structured; empty body allowed only with magnet via service validation; no payload echo.
  - `send_chat_address_proof`: mirror Tauri flow: send `ChatCommand::ProofMessage` -> get `AddressProofMessage`; check `state.wallet_change_address` equals request address (else BadRequest "address is not owned by the unlocked wallet"); clone WIF zeroizing from `wallet_wif` (else WalletLocked); `PrivateKey::from_wif` + `vtorrent_core::message::sign_message(&key, &proof.message)`; decode contact key/challenge; build `ChatProofPayload { version: CHAT_PROOF_VERSION, network: proof.network, from_signing_key: proof.sender_signing_key, to_signing_key, address, challenge, issued_at, expires_at, signature_b64 }`; encode; send `ChatCommand::SendProof`; return `AddressProofSent { address, message: proof.message }`. Never log message/payload/secret.
  - Route registration in `server.rs` protected router: GET `/api/v1/chat/status`; POST `/api/v1/chat/enable`, `/disable`, `/invitation/rotate`, `/contacts/{import,confirm-endpoint,remove,block,unblock,request,accept,decline,mute,presence}`, `/messages/send`, `/messages/list`, `/threads/list`, `/proofs/prepare`, `/proofs/send`; GET `/profile`. All under existing auth/rate layers.
- Tests:
  - `chat_host.rs`: status transitions locked (no/locked wallet), ineligible (threshold high), disabled (no store), enabled (created store), orphan (different profile store -> restore_required), access rejects locked/ineligible, build_service orphan/disabled/create, disable without holding, wallet snapshot changes on lock/import.
  - `handlers/chat.rs` via `tower::ServiceExt::oneshot(build_router(state))` with runtime handle installed and fake `ChatTransport` (no network needed for enable/profile/local commands):
    - `chat_routes_require_api_key_and_return_status_states`: API key set missing key 401, valid key 200; no handle status offline; locked/ineligible/disabled/enabled transitions.
    - `chat_routes_enable_profile_disable_and_thread_listing`: enable returns profile; profile; list threads empty; disable success without holding after threshold raised; re-enable requires holding; list local history works when transport missing.
    - `chat_routes_contact_and_message_shapes`: generate second identity QR, import/confirm/request/accept/mute/presence/block/unblock/remove via JSON bodies; send plain + structured magnet/thread, list with `filter` main/thread and `limit` clamp, list threads summary; invalid structured/magnet/thread error 400 without payload echo; contact key not required in URI.
    - `chat_routes_send_holding_gate_and_no_download_route`: every read/non-disable mutation rejects ineligible when threshold exceeded; disable still allowed; no `/api/v1/chat/download` or implicit torrent add route; torrent add still requires explicit existing route.
    - `chat_proof_routes_sign_only_owned_wallet_address`: prepare returns preview; send for non-owned address 400; send for owned address with unlocked WIF produces proof payload/SendProof command (use fake transport/engine or inspect received datagram); secrets/challenge not in errors/logs.
    - `chat_runtime_handle_missing_is_offline`: all non-status routes 400 offline when slot None.

- [ ] **Step 1: Write failing host/route tests** (assertions as above; use `state.chat_runtime.write().await = Some(handle)` with `spawn_chat_runtime` test host/transport or real `RpcChatHost`/store).
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc chat_host::tests handlers::chat::tests`
Expected: FAIL because host/routes/state field absent.

- [ ] **Step 3: Implement `RpcChatHost`, routes, and server registration**

Implement exact interfaces and behavior above. Keep error strings safe and no new payload logging. Add `axum` imports using existing patterns; no new deps beyond path crate.
- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2, then `cargo test -p vtorrent-rpc` with TMP env.
Expected: PASS, existing RPC server/wallet/swap tests green.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/Cargo.toml vtorrent-rpc/src/state.rs vtorrent-rpc/src/chat_host.rs vtorrent-rpc/src/handlers/chat.rs vtorrent-rpc/src/handlers/mod.rs vtorrent-rpc/src/server.rs vtorrent-rpc/src/lib.rs
git commit -m "feat(rpc): add shared chat host and RPC routes"
```

---

### Task 5: Daemon and desktop runtime wiring, public-testnet overlay

**Files:**
- Modify: `vtorrent-rpc/src/state.rs` (`pub fn chat_network_for_profile(public_testnet: bool, testnet: bool, regtest: bool) -> ChatNetwork` helper + tests)
- Modify: `vtorrent-daemon/src/config.rs` (`use_overlay: !isolated`, update public-testnet docs/tests)
- Modify: `vtorrent-daemon/src/main.rs` (set chat data/network; call `node.enable_chat()` and start shared runtime with `RpcChatHost`, install handle in `rpc_state.chat_runtime`; stop runtime on shutdown)
- Modify: `vtorrent-tauri/src/commands/node.rs` (set `rpc_state.chat_data_dir/chat_network`; start shared runtime from Task 2, install clone in `rpc_state.chat_runtime`; clear on stop)
- Modify: `vtorrent-tauri/src/chat_runtime.rs` (if needed use runtime `ChatRuntimeHandle` in start/stop; no RPC host here)
- Modify: `vtorrent-tauri/src/commands/node/tests.rs` (assert runtime handle installed after start; config/network mapping tests if applicable)
- Test: daemon config tests + Tauri node/chat runtime tests

**Interfaces:**
- Consumes: Task 2 Tauri adapter/handle, Task 4 `RpcChatHost`/state `chat_runtime` slot/routes, Task 3 chat fields/hot wallet state.
- Produces:
```rust
pub fn chat_network_for_profile(
    public_testnet: bool, testnet: bool, regtest: bool,
) -> vtorrent_chat::ChatNetwork; // public_testnet || testnet -> Testnet; else regtest -> Regtest; else Mainnet
```
- Daemon:
  - `network_profile`: `use_overlay: !isolated` so public testnet, legacy testnet, mainnet enable overlay; isolated regtest stays false. Update doc comments/tests (`public_testnet_profile_is_unisolated_and_bootstrap_free` asserts `use_overlay` true; legacy regtest false).
  - `main.rs`: set `rpc_state.chat_data_dir = Some(data_dir.clone())`, `rpc_state.chat_network = Some(chat_network_for_profile(profile.public_testnet, profile.testnet, profile.regtest))` before runtime start. Before moving `node` into `node.start()` task, call `let (chat_rx, overlay_watch) = node.enable_chat();`; start shared runtime:
    ```rust
    let chat_host = Arc::new(vtorrent_rpc::chat_host::RpcChatHost::new(&rpc_state));
    let chat_handle = vtorrent_chat_runtime::start_chat_runtime(
        chat_host, chat_rx, overlay_watch, Arc::new(vtorrent_chat_runtime::NoopEventSink),
    );
    *rpc_state.chat_runtime.write().await = Some(chat_handle);
    ```
    Mutate the existing `chat_runtime` Arc in place (clones like `rpc_state_for_unlock` must share it); start before `start_server` moves `rpc_state`; on shutdown send `Stop`/drop handle (clear slot).
- Tauri desktop:
  - Before/while constructing `NodeHandle`, set `rpc_state.chat_data_dir = Some(app_data_dir)` and `rpc_state.chat_network = Some(chat_network_for_profile(rpc_state.public_testnet, false, rpc_state.regtest))` (public testnet first maps Testnet; regtest only when regtest true and public false). Existing `chat_network(&rpc)` helper in commands/chat.rs may use `rpc.chat_network.unwrap_or_else(...)` to keep desktop host consistent.
  - After `let (chat_rx, overlay_watch) = node.enable_chat();` and `let chat_worker = start_chat_worker(...)`, store in `state.chat_worker` and install clone in `*rpc_state.chat_runtime.write().await = Some(chat_worker.clone())` before cloning `rpc_state` into NodeHandle (or after, same Arc). On `stop_node`, take Tauri worker, send `ChatCommand::Stop`, clear `*handle.rpc_state.chat_runtime.write().await = None` before dropping handle.
  - Desktop in-process RPC chat routes now work through the Tauri host/runtime handle installed in `rpc_state`.
- Tests:
  - `chat_network_for_profile_maps_public_testnet_and_legacy_testnet_to_testnet`: `(true,false,true)->Testnet`, `(false,true,false)->Testnet`, `(false,false,true)->Regtest`, `(false,false,false)->Mainnet`.
  - Daemon config test updated `public_testnet` use_overlay true; regtest false; legacy testnet true/mainnet true.
  - Tauri existing testnet node start test (`commands/node/tests.rs` desktop journey) asserts `state.node...rpc_state.chat_runtime.read().await.is_some()` and after `stop_node` slot is None.
  - Tauri RPC integration test: with accepted worker fixture, install its handle into fixture `rpc_state.chat_runtime`, build `vtorrent_rpc::server::build_router(rpc.clone())` and call `/api/v1/chat/status` or `/api/v1/chat/profile` via oneshot using Tauri state? Need router state is Arc<AppState> and runtime handle installed; status should return `enabled`/profile via Tauri host. If fixture worker host uses Tauri AppState and rpc_state clone shares chat_data_dir/network? Fixture setup should set `rpc.chat_data_dir` and `chat_network` in Task5; or test manually inserts handle and set fields. Assert HTTP route reaches Tauri runtime (profile returns signing key matching Tauri profile). Also test stop clears slot.
- [ ] **Step 1: Write failing mapping/wiring tests as above.**
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc state::tests && ... cargo test -p vtorrent-daemon config::tests && ... cargo test -p vtorrent-tauri commands::node::tests chat_runtime::tests`
Expected: FAIL for public_testnet use_overlay false and missing runtime handle/wiring.
- [ ] **Step 3: Implement daemon/Tauri wiring and config changes.**
- [ ] **Step 4: Run tests to verify pass**

Run Step 2 commands and `cargo test -p vtorrent-daemon --lib` / `cargo test -p vtorrent-tauri --lib` with TMP env. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/state.rs vtorrent-daemon/src/config.rs vtorrent-daemon/src/main.rs vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/chat_runtime.rs vtorrent-tauri/src/commands/node/tests.rs
git commit -m "feat(chat): wire daemon and desktop chat runtime into RPC"
```

---

### Task 6: Real-overlay two-client shared runtime integration

**Files:**
- Modify: `vtorrent-node/src/node/chat.rs` (`pub fn ChatOverlay::new` visibility for integration test; add a small public helper only if needed to decode chat NetMessage envelopes)
- Modify: `vtorrent-rpc/Cargo.toml` (dev-dependency `vtorrent-overlay = { path = "../vtorrent-overlay" }` and `vtorrent-chat-runtime` already normal dep; `vtorrent-node` already dep)
- Test: new `#[cfg(test)]` module in `vtorrent-rpc/src/handlers/chat.rs` or `vtorrent-rpc/src/chat_host.rs` using two real `vtorrent_overlay::Overlay` instances, two `RpcChatHost` states, two shared runtimes, and overlay event forwarding.

**Interfaces:**
- Consumes: `vtorrent_overlay::{Overlay, OverlayConfig, OverlayEvent}`, `vtorrent_node::{node::{ChatOverlay, encode_chat_netmessage, OverlayChatDatagram}}`, runtime `OverlayTransport`/`start_chat_runtime`, `RpcChatHost`, Task 3 wallet/chat setup.
- Produces: no new production API beyond exposing `ChatOverlay::new` and any tiny test helper needed; test harness starts two real overlays on ephemeral loopback UDP ports with temp key files, wraps each with `ChatOverlay::new`, forwards `OverlayEvent::DataReceived` payloads (unwrapping 16-byte `"chat"` envelope) into runtime `chat_rx`, and forwards runtime outbound through `OverlayTransport` (real overlay send).
- Test assertions:
  - `shared_runtime_two_clients_exchange_structured_thread_over_real_overlay`:
    - set up RPC wallet v3/unlocked state + temp chat data dir + `chat_network = Testnet`, start two runtime handles installed in each state; enable both; get profiles/QRs; import B QR into A with local endpoint confirmation; request from A; poll/wait for B incoming request, accept on B; wait A accepted; send structured torrent thread + magnet card from A (with text); wait B receives message with matching body/thread/magnet in filtered thread list; wait A message state `Delivered` after ack; verify sender/receiver thread summary contains key and no body.
    - `lock_disable_and_offline_recovery`: lock A wallet -> A runtime engine drops (`engine_active_for_test` false) and commands return locked; unlock A -> engine resumes; set B transport/overlay watch None -> A? or B network commands return offline while local history list still works; restore transport -> pending/retry delivers once; disable B -> store disabled and A sees no new messages / B commands disabled. Keep test bounded with timeout polling (no fixed long sleeps).
- [ ] **Step 1: Write failing integration test**

Add test as above (expected compile failure until `ChatOverlay::new` public/helper/test harness added).
- [ ] **Step 2: Run test to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc shared_runtime_two_clients_exchange_structured_thread_over_real_overlay -- --nocapture`
Expected: FAIL/compile error because visibility/helper/harness missing.
- [ ] **Step 3: Implement test harness/visibility change minimally**

Expose only what the test needs; do not change runtime/wire behavior. Keep production code comments minimal; use test timeouts and cleanup temp dirs/overlays on drop.
- [ ] **Step 4: Run test to verify pass**

Run command from Step 2 and `cargo test -p vtorrent-node chat_integration_tests` with TMP env.
Expected: PASS, existing real-overlay engine test still passes.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/node/chat.rs vtorrent-rpc/Cargo.toml vtorrent-rpc/src/handlers/chat.rs vtorrent-rpc/src/chat_host.rs
git commit -m "test(chat): exercise shared runtime over real overlay"
```

---

### Task 7: Documentation and full release gate

**Files:**
- Modify: `docs/chat.md`
- Modify: `docs/rpc-api.md`
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`
- Modify: `AGENTS.md` (workspace crate table/count if runtime crate added; keep concise)
- Modify: `docs/superpowers/specs/2026-12-16-chat-design.md` or `2026-12-15-chat-design.md` only if status note needs alignment (do not rewrite phase history)

- [ ] **Step 1: Update docs**

`docs/chat.md`: status Phase 2A/2B-1/2B-2 implemented; shared runtime and RPC host; daemon/desktop chat behavior; hot wallet v3 encrypted chat secrets, backup implications, old daemon v3 incompatibility; public-testnet daemon overlay enabled and regtest local-only; remaining Phase 2B only outbound relay sending; add daemon/RPC manual test steps (unlock/import, enable, contact QR, request/accept, structured magnet/thread message, lock/eligibility/disable clearing, local history when overlay absent).

`docs/rpc-api.md`: add Authentication scope note for `/api/v1/chat` protected routes and hot-wallet v3; add Chat section with exact route table/request/response shapes, optional filter/limit defaults, status states, errors (locked 403, validation/state 400), no contact/message data in URLs/logs, address proof signing rules, no download/financial actions, `HotWalletData` v3/chat secrets backup note.

`docs/torrent-testnet-audit-2026-12-14.md`: update Messaging/Contact/Thread rows and remaining Phase 2B summary to HTTP RPC/daemon chat landed; only outbound relay sending and public internet/NAT field evidence remain; note daemon public-testnet overlay now enabled.

`AGENTS.md`: add `vtorrent-chat-runtime` crate line if crate added and update crate count/layout accurately; do not alter v2.0.0 constraints.

- [ ] **Step 2: Commit docs**

```bash
git add docs/chat.md docs/rpc-api.md docs/torrent-testnet-audit-2026-12-14.md AGENTS.md docs/superpowers/specs/2026-12-15-chat-design.md
git commit -m "docs(chat): document shared runtime and RPC chat"
```

- [ ] **Step 3: Run full release gate on clean tree**

```bash
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Expected: `result=ok`, fmt/clippy clean, dependency audit consumer `x25519-dalek v2` only, all workspace tests, frontend 206+, torrent-tools, desktop E2E 2/2, package verified. Record exact commit SHA, test counts, `.deb` size/SHA-256, and any environment-limited gate honestly; do not claim skipped checks passed. If the gate exposes a code failure, stop and report BLOCKED with exact output for a fix round.

- [ ] **Step 4: Final whole-branch review handoff**

Run final whole-branch review against spec + plan; fix load-bearing findings in one fix wave and one scoped re-review per process; then re-run the full gate if the fix wave changes code. Do not push or merge into main without the user's choice.
