# Chat HTTP RPC and daemon-backed chat session

Status: proposed for approval. Phase 2B-2 of the chat roadmap. Approach A: shared headless chat runtime.

## Intent

Make the existing desktop chat work for the standalone daemon and authenticated HTTP RPC clients without creating a second implementation of messaging, access gates, retries, or thread behavior. The daemon must be able to run a wallet-backed chat session over the overlay, and the desktop's in-process RPC server must expose the same `/api/v1/chat` surface while the desktop owns the wallet.

This phase does not add automatic relay sending. Phase 2B-3 remains a separate design.

## Scope

In scope:

- Extract the Tauri chat worker/runtime into a Tauri-independent shared runtime used by desktop and daemon.
- Add an RPC-backed chat host using the daemon hot wallet and encrypted chat store.
- Extend the RPC hot wallet to store per-network chat secrets.
- Enable the daemon overlay profile on public testnet so daemon chat has a network route.
- Add authenticated `/api/v1/chat` routes covering status, enable/disable, profile/invitation, contact lifecycle, messages, threads, and address proofs.
- Install the shared runtime handle in RPC state so the desktop in-process RPC server also serves chat routes, using the desktop wallet.
- Update chat, RPC, audit, and repository documentation plus tests.

Not in scope:

- Outbound relay sending or relay protocol changes (Phase 2B-3).
- Changes to the chat wire format, Noise protocol, store schema, or message limits.
- New chat WebSocket events or notification streams. RPC clients poll status/messages/threads; Tauri's existing `chat-unread`/`chat-event` events remain unchanged.
- Browser Chat UI changes. The desktop continues using Tauri commands; HTTP RPC is for daemon/CLI and desktop RPC parity.
- Automatic magnet download, swaps, payments, or any financial action from chat RPC.
- Groups, channels, offline delivery, attachments, disposable messages, multi-device sync, or relay fallback.
- Windows/macOS validation, the shared BTC test environment, and the 168-hour soak, which remain separate release work.

## What exists today

- `vtorrent-chat` owns the protocol, encrypted store version 3, `ChatService`, and `ChatEngine`. It is synchronous and does not depend on Tauri, RPC, or the node.
- `vtorrent-tauri/src/chat_runtime.rs` owns the async worker: command queue, overlay ingress/transport, reconnect/endpoint confirmation, timers, outbound dispatch, event emission, and drop-engine rules. It is coupled to Tauri `AppHandle`/`AppState` and Tauri error types.
- Tauri chat commands use a worker handle when present and fall back to direct `ChatService` calls for local operations/tests. Tauri events carry only generic unread/address-proof data.
- The RPC server runs in-process for the desktop and as the daemon's HTTP API. Protected routes require the configured API key and local-only binding rules.
- The RPC hot wallet (`HotWalletData`) stores a WIF, derived PQ seed, TOTP secret/step, and has no chat secrets. Desktop wallets use a different `WalletData` v5 payload with `chat_secrets`.
- The daemon public-testnet profile currently sets `use_overlay: false`; the desktop public-testnet profile enables the overlay.
- The node exposes one chat ingress channel and overlay handle through `enable_chat()`. A node process can only have one chat consumer.
- Network separation is explicit in `ChatNetwork` (mainnet, testnet, regtest). The desktop currently derives it from `public_testnet`/`regtest`, which would misclassify a legacy `--testnet` daemon as mainnet if copied without care.

## Approach A: shared headless chat runtime (selected)

Create a new workspace crate `vtorrent-chat-runtime` that owns the reusable async runtime and transport abstractions. Desktop and daemon both start this runtime with different host/wallet adapters and the same command/event semantics.

### Shared runtime crate

`vtorrent-chat-runtime` depends on `vtorrent-chat`, `vtorrent-node` (for `ChatOverlay`/overlay watch), `tokio`, and `tracing`. It has no Tauri dependency.

It exports:

- Runtime types moved from the Tauri worker: `ChatCommand`, `ChatRuntimeHandle` (replacing/aliasing `ChatWorkerHandle`), `ChatTransport`, `OverlayTransport`, `ChatStatus`/`ChatAccessState`, address-proof preview/message/sent types, and runtime error/result types.
- `ChatHost` trait implemented by the desktop and RPC adapters. It provides async access checks, building a `ChatService` for a network/create/route combination, disabling the local store, computing status, and returning a wallet snapshot used to drop the engine on wallet switch/change.
- `ChatEventSink` trait. Tauri implements the existing `chat-unread`/`chat-event` emissions. RPC/daemon uses a no-op sink for this phase.
- `start_chat_runtime(host, chat_rx, overlay_watch, event_sink) -> ChatRuntimeHandle` with the existing 1-second tick, 2-second revalidation, overlay/transport watch, command queue, outbound dispatch, proof commands, and drop-engine behavior.

Host implementations own wallet-specific details, including generating/persisting chat secrets and orphan-store checks. Runtime owns engine/session state, timers, retry/ack semantics, transport dispatch, endpoint connection rules, and access-loss dropping. This keeps the desktop and daemon behavior aligned without making `vtorrent-chat` async or node-aware.

Runtime errors have stable categories (`Locked`, `Offline`, `Disabled`, `Ineligible(message)`, `Wallet/Storage`, `Internal`) and never include message bodies, contact keys, thread labels, magnet URIs, or secrets. Tauri maps them to `TauriError` keeping existing command messages; RPC maps them to `RpcError` with safe HTTP responses.

### Desktop adapter

`vtorrent-tauri/src/chat_runtime.rs` becomes a thin adapter:

- `TauriChatHost` implements `ChatHost` using the existing desktop `AppState`, `chat_access`, `build_chat_service_for_access`, wallet snapshot, and disable logic.
- `TauriEventSink` emits the existing generic Tauri events.
- The node start path creates the shared runtime with `AppHandle`/`TauriChatHost`, stores the runtime handle in Tauri state for commands, and installs a clone in `rpc_state.chat_runtime` so desktop HTTP RPC handlers use the same worker.
- Existing Tauri commands keep their current arguments/responses and direct fallback behavior for local operations/tests. Existing tests remain green, updated to the moved command types.

### RPC/daemon host

`vtorrent-rpc` gets a `chat_runtime` adapter module implementing `ChatHost` over `RpcAppState`:

- Access requires an unlocked hot wallet, the configured holding check (`require_vtr_holding`), a configured chat data directory, and a running chat runtime/route as appropriate. Status reports locked, offline, ineligible, disabled/orphaned, or enabled without returning identifiers or counts.
- `build_service` obtains the active network's chat secrets, enforces the same orphan-profile rules as desktop, creates `ChatStore` under `<data-dir>/chat/<network>/<profile-id>`, and returns `ChatService` with the runtime route.
- `disable` uses the local store without requiring a route, matching desktop behavior. Local message/thread listing and disable remain available while unlocked/eligible when the overlay is unavailable; network operations return offline.
- Wallet snapshot includes the active wallet identity and chat profile id so lock, import overwrite, wallet switch, or secret replacement drops the engine and sessions.
- Address-proof signing for RPC uses the unlocked hot wallet WIF only after verifying the requested address is owned by that hot wallet; it never uses chat keys for wallet signatures.

`RpcAppState` gains:

- `chat_runtime: Arc<RwLock<Option<ChatRuntimeHandle>>>` (or equivalent async-safe slot).
- `chat_data_dir: Option<PathBuf>` set by the daemon to its data directory and by the desktop to its app-data directory.
- `chat_network: Option<ChatNetwork>` set explicitly by the host instead of inferred ad hoc: daemon maps public testnet and legacy `--testnet` to `ChatNetwork::Testnet`, regtest to `Regtest`, and mainnet to `Mainnet`; desktop keeps public testnet -> `Testnet`, regtest -> `Regtest`, otherwise `Mainnet` (and legacy testnet, if exposed by the desktop profile, maps to `Testnet` consistently).
- Unlocked hot-wallet chat state: the active chat secrets map and a zeroizing in-memory copy of the wallet passphrase while the RPC hot wallet is unlocked, needed to re-encrypt the wallet when creating/removing chat secrets. Both are cleared on `lock_wallet` and overwritten/cleared on wallet import.

The runtime host must not create a reference cycle with `RpcAppState`; it can share cloned `Arc` state handles or use a weak reference.

### Hot wallet version 3

`HotWalletData` gains:

```json
{
  "version": 3,
  "wif": "...",
  "pq_seed": "...",
  "otp_secret": null,
  "last_totp_step": null,
  "chat_secrets": {
    "vtorrent-testnet": { "...": "ChatSecrets" }
  }
}
```

- `chat_secrets: BTreeMap<String, ChatSecrets>` uses serde defaults so existing version 1/2 payloads still decrypt. Chat secrets are keyed by `ChatNetwork::as_str()`.
- Existing versions 1 and 2 remain readable; the first successful unlock/write that upgrades the wallet persists version 3. `wallet/import` creates version 3 with an empty map. Old daemons that only accept versions 1/2 will reject v3, which must be documented alongside backup implications.
- RPC chat enable generates a new network's `ChatSecrets` only when the wallet is unlocked and the holding gate passes, then atomically persists the updated wallet before advertising the profile or writing chat history. Failure rolls back the in-memory secrets exactly like the desktop wallet save rollback. Updates are serialized against unlock/lock/import so concurrent wallet operations cannot clobber each other.
- `wallet/import` with overwrite clears in-memory chat secrets and passphrase, drops the runtime engine through revalidation, and leaves any old encrypted chat store subject to the existing orphan-profile fail-closed check.
- Secrets never appear in RPC responses, logs, Debug output, URLs, or errors. `lock_wallet` clears chat secrets and the zeroizing passphrase before reporting success.

### Daemon runtime startup and overlay profiles

The daemon starts the shared chat runtime on every node profile, not only public testnet. The runtime handle is installed in `rpc_state.chat_runtime`, with `RpcChatHost` using the explicit `chat_network` mapping above. Overlay availability still follows each profile:

- Mainnet and legacy `--testnet` keep their current overlay-enabled behavior.
- Public testnet now enables the overlay (`use_overlay` is true unless the node is isolated, matching the desktop public-testnet profile).
- Regtest remains isolated with overlay disabled. Its runtime still starts, so local history/listing and disable work while unlocked/eligible, while enable/network operations return offline.
- On any profile, overlay loss drops the engine and returns offline for network chat operations, matching desktop lifecycle behavior.

Update the existing daemon config tests and docs to cover public-testnet overlay enablement, the explicit testnet/regtest/mainnet chat-network mapping, and local-only behavior on isolated profiles.

## RPC surface

All routes live under the protected `/api/v1/chat` router, require the configured API key when set, and follow the server's existing loopback/no-key and non-loopback refusal rules. Contact keys, QR codes, message bodies, magnet data, and proof challenges are sent in JSON request bodies, never in URLs. No raw request/response bodies or contact/message content are logged.

| Method | Path | Request | Response |
|---|---|---|---|
| GET | `/api/v1/chat/status` | none | `ChatStatus` (`state`, `message`, `required_sats`, `balance_sats`, `restore_required`) |
| POST | `/api/v1/chat/enable` | none | `ChatProfile` |
| POST | `/api/v1/chat/disable` | none | `{ "success": true }` |
| GET | `/api/v1/chat/profile` | none | `ChatProfile` |
| POST | `/api/v1/chat/invitation/rotate` | none | `ChatProfile` |
| POST | `/api/v1/chat/contacts/import` | `{ qr, alias?, replace? }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/confirm-endpoint` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/remove` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/block` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/unblock` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/request` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/accept` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/decline` | `{ signing_key }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/mute` | `{ signing_key, muted }` | `ChatProfile` |
| POST | `/api/v1/chat/contacts/presence` | `{ signing_key, enabled }` | `ChatProfile` |
| POST | `/api/v1/chat/messages/send` | `{ signing_key, body, thread?, magnet? }` | `StoredMessage` |
| POST | `/api/v1/chat/messages/list` | `{ signing_key, limit?, before?, filter? }` | `Vec<StoredMessage>` |
| POST | `/api/v1/chat/threads/list` | `{ signing_key }` | `Vec<ThreadSummary>` |
| POST | `/api/v1/chat/proofs/prepare` | `{ contact_signing_key, address }` | `AddressProofPreview` |
| POST | `/api/v1/chat/proofs/send` | `{ contact_signing_key, address, challenge_hex, issued_at, expires_at }` | `{ address, message }` |

- Route handlers invoke the same `ChatCommand`/runtime handle as Tauri. `status` can be computed by the host without a route; if no runtime is installed it reports `offline` ("Start the node to use chat."). Missing runtime for other routes returns the same offline error category.
- `filter` accepts the existing `ThreadFilter` JSON (`all`, `main`, or a torrent/trade thread) and defaults to `all`, preserving Phase 2A/2B-1 behavior. `limit` defaults to 50 and is clamped to the per-contact cap.
- Error mapping: locked wallet -> 403 (`RpcError::WalletLocked`); validation, disabled, offline, ineligible holding, orphan store, wrong state, and unsupported contact -> 400 with the same safe message used by desktop; internal errors -> 500 generic without logging payload content. No route leaks whether a contact exists beyond the normal safe error; no message/thread/magnet content appears in errors.
- Address proof RPC signs only after validating the unlocked hot wallet owns the requested address; the address-proof message is the same domain-separated format as desktop and never uses chat signing keys.
- No download/magnet-fetch route is added. A client that wants to download a magnet must separately call the existing holding-gated torrent add endpoint with explicit input.

## Lifecycle and security rules

- Every chat read and non-disable mutation checks wallet unlock and `require_vtr_holding` on the active host. Status may report locked/ineligible without passing the holding check. Disable requires an unlocked wallet and installed node/runtime but not the holding threshold.
- Lock, wallet switch, wallet import overwrite, disable, eligibility loss, or overlay loss drops the runtime engine, sessions, handshakes, retries, and queued network work; Tauri/RPC state and pending message cache are not exposed after access loss.
- Chat secrets remain in the encrypted wallet and encrypted chat store only; no secret material is returned by RPC, logged, or included in errors/debug output. The zeroizing unlocked passphrase and chat secrets are cleared on lock.
- Desktop RPC continues to use the desktop `WalletData`/Tauri host; daemon RPC uses `HotWalletData` v3. The two formats are not merged in this phase.
- Existing chat wire/store/schema and local-only magnet safety remain unchanged. RPC chat cannot trigger downloads, trades, or payments automatically.

## Testing

- `vtorrent-chat-runtime`: fake host/transport tests for every command, timers/retries, access-loss/wallet-snapshot dropping, overlay loss/offline behavior, event sink delivery, proof commands, and error mapping. Verify no payload/secrets appear in errors.
- Tauri: existing chat runtime/command tests remain green with the shared runtime; add a test that node start installs a runtime handle into `rpc_state` and desktop RPC chat routes call it through the Tauri host.
- RPC wallet/store tests: v1/v2 hot-wallet payload migration to v3, encrypted chat secrets not exposed in responses/logs/debug, unlock installs/clears chat secrets and passphrase, import overwrite clears them and orphaned stores fail closed, concurrent unlock/chat-enable persistence rollback.
- RPC handler tests: auth/loopback behavior, status states (locked/offline/ineligible/disabled/enabled/orphan), every route's request/response shape, holding gate enforcement on reads and mutations, disable without holding, contact request/accept/block/mute/presence lifecycle, send/list/thread/magnet structured payload, thread filters/summaries, proof prepare/send, invalid payload non-echo, and no sensitive values in URLs/logs.
- Daemon config and startup tests: public-testnet profile enables overlay; isolated regtest remains overlay-disabled while local runtime operations still work; daemon starts the shared runtime on every profile, installs the handle, and maps mainnet/legacy testnet/public testnet/regtest to the intended `ChatNetwork`.
- Integration: two-client shared runtime test over real overlay (desktop/runtime or daemon host) covering request/accept, structured magnet/thread message, ack/delivery, lock/disable/eligibility drop, and offline/later retry behavior. Keep the existing Phase 2B-1 real-overlay engine test green.
- Docs and full release gate (format/clippy, audit, workspace tests, frontend tests, desktop package/E2E).

## Delivery

1. Extract and test `vtorrent-chat-runtime`; adapt Tauri to the shared runtime and keep desktop tests green.
2. Extend `RpcAppState`, `HotWalletData` v3, RPC chat host, and `/api/v1/chat` routes; test wallet/secret lifecycle and RPC behavior.
3. Wire daemon and desktop runtime startup into RPC state; enable daemon public-testnet overlay; add integration/lifecycle tests.
4. Update `docs/chat.md`, `docs/rpc-api.md`, `docs/torrent-testnet-audit-2026-12-14.md`, AGENTS workspace crate table, and run the full release gate.

Phase 2B-3 outbound relay sending remains a separate follow-up after this lands.
