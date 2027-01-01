# Coordinator-free multi-desktop discovery implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prove three packaged Linux desktops can discover, transfer, withdraw and recover without the private discovery coordinator.

**Architecture:** Move metadata rounds, one-hop forwarding, introduction routing, consent activation and per-dial rechecks into a bounded per-app discovery runtime attached to each app's own node transport. Remove the coordinator binary, socket, remote attachment and agent control operations. Run publisher, neighbor and receiver packaged apps in an isolated namespace and verify the proof from per-app Rust status and independent traffic/file observations.

**Tech Stack:** Rust, Tokio, Tauri, WebdriverIO, Python 3, Bash, and Linux namespaces.

**Spec:** [Coordinator-free multi-desktop discovery design](../specs/2027-01-01-coordinator-free-discovery-design.md)

## Global Constraints

- Base branch `a5542963e3793b403ca80cb8de6194e8a67991ee`; preserve `main`, `origin/main`, protected test branches, the original checkout, all published discovery branches and all sealed evidence.
- Use `discovery-lab` and `e2e-discovery-fixture` only for the private Linux fixture. Ordinary builds and all-feature builds without a Rust-owned fixture must emit no discovery traffic.
- Use synthetic wallets and fixtures in an isolated namespace with only loopback and `9.9.9.9`, no default route, bootstrap, DHT, external trackers, broadcasts or live wallets. Keep public endpoint validation and the isolated HTTP tracker fallback fixture.
- Run Cargo with `PATH="$HOME/.install-action/bin:$PATH" TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"` and `--offline --locked`. Give each TOTP-touching command a fresh `VTORRENT_TOTP_STATE_DIR` under `target/test-tmp`.
- Preserve authentication, wallet formats, automatic fee selection, admission policy, consensus, genesis construction, snapshot data, CI configuration, release lock, catalog encoding, holding rules and chat relay behavior.
- Never log secrets or private keys. Never resubmit a settled field order or field refund. Never merge, tag, deploy, change seeds or run soak. Evidence directories use mode `0700`; sealed files use mode `0400`.

## Review Focus

- A withdrawn or renewed approval must not authorize a candidate, confirmation, allow reply or later dial, including payload and encryption fallback retries.
- A stale, wrong-peer, wrong-listing, wrong-round, mixed-generation or duplicate frame must not be forwarded, cached, confirmed or dialed, and must still charge budgets.
- A killed or locked app must stop its runtime, overlay, agent and sockets without leaving pending sends, live listeners or stale status accepted; recovery must not duplicate funding or payment.
- A restarted neighbor must restore its link and catalog and take part in a fresh round and lookup; killing the neighbor during an established direct transfer must not interrupt it or create another introduction.
- A fixture barrier, private config file, agent request or all-feature build without a fixture must never grant permission or emit discovery traffic.

---

### Task 1: Peer enrollment, status types and control protocol

**Files:**
- Create: `vtorrent-rpc/src/discovery/peer/mod.rs`
- Create: `vtorrent-rpc/src/discovery/peer/config.rs`
- Modify: `vtorrent-rpc/src/discovery.rs`
- Modify: `vtorrent-rpc/src/discovery/protocol.rs`
- Modify: `vtorrent-node/src/node/discovery.rs`

**Interfaces:**
- `PeerBootstrap { identity_file: PathBuf, enrollment_file: PathBuf, barrier_dir: Option<PathBuf> }`
- `PeerIdentity { node_id: String, udp_addr: SocketAddr, tcp_addr: Option<SocketAddr> }`
- `PeerEntry { node_id: String, udp_addr: SocketAddr, tcp_addr: Option<SocketAddr> }`
- `Topology { initial_links: Vec<String>, metadata_target: Option<String>, metadata_source: Option<String>, forward_from: Option<String>, forward_to: Option<String>, introduce_via: Option<String>, introduce_from: Option<String>, introduce_to: Option<String> }`
- `Enrollment { peers: Vec<PeerEntry>, topology: Topology }`
- `Enrollment::validate(&self, local_id: &str, local_udp: SocketAddr) -> Result<(), String>`
- `read_enrollment(path: &Path) -> Result<Enrollment, String>` and `write_identity(path: &Path, identity: &PeerIdentity) -> Result<(), String>` reject symlinks, non-regular files, wrong ownership, non-owner-only parent or file modes, unknown fields and oversized input.
- `PeerMetrics { links, round, round_done, round_cancelled, metadata_sent, metadata_received, metadata_forwarded, introduction_attempts, introductions, dial_checks, consent_denials, direct_link_observed, pending_introductions, confirmed_introductions }` with numeric fields `u64`, counts `usize` where appropriate, and camelCase serde names.
- `Message::Recheck` and `Message::Allow([u8; 16], u16)` in `protocol.rs`, still within the 512-byte strict frame.
- `Node::start_discovery_loopback_for_test(&mut self, socket: UdpSocket, key: PathBuf) -> Result<(), String>` under `discovery-lab` Linux, using `Overlay::start_loopback_for_test` and the existing `install_discovery` path.

- [ ] **Step 1: Write failing config and protocol tests**

Add tests in `peer/config.rs` and `protocol.rs`:
- `accepts_exact_enrollment_and_rejects_duplicate_unknown_or_self_peers`: duplicate node IDs, duplicate UDP addresses, unknown topology IDs, missing TCP port, mismatched TCP/UDP IPs and invalid hex fail.
- `writes_identity_and_rejects_non_private_paths`: owner-only atomic write succeeds; symlink, wrong mode, non-regular and oversized files fail.
- `recheck_and_allow_round_trip_and_limits`: both new variants round-trip, trailing bytes and frames over 512 bytes fail, and request/listing/nonce fields remain bound.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `PATH="$HOME/.install-action/bin:$PATH" TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib discovery::peer`
Expected: missing `peer` module and new message variants.

- [ ] **Step 3: Implement the config, path checks and protocol variants**

Use the existing strict private-path validation style from `discovery_fixture.rs` and strict bincode decoding in `protocol.rs`. Add the feature-gated `pub mod peer;` declaration under `discovery-lab` Linux. Add the loopback node constructor and one node test proving two enrolled loopback transports exchange a frame and reject an unenrolled peer.

- [ ] **Step 4: Run the tests to verify they pass**

Run the command from Step 2 plus `cargo test --offline --locked -p vtorrent-node --features discovery-lab --lib discovery`.
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/discovery.rs vtorrent-rpc/src/discovery/peer vtorrent-rpc/src/discovery/protocol.rs vtorrent-node/src/node/discovery.rs
git commit -m "feat(discovery): add peer enrollment and recheck protocol types"
```

### Task 2: Peer runtime foundation and metadata rounds

**Files:**
- Create: `vtorrent-rpc/src/discovery/peer/runtime.rs`
- Create: `vtorrent-rpc/src/discovery/peer/metadata.rs`
- Modify: `vtorrent-rpc/src/discovery.rs`
- Modify: `vtorrent-rpc/src/discovery/fixture.rs` (add `Handle::Peer`, keep `Handle::Local` for regression tests)
- Modify: `vtorrent-rpc/src/server/server_tests/discovery.rs` (declare `mod peer;`)
- Add tests: `vtorrent-rpc/src/discovery/peer/metadata.rs` unit tests and `vtorrent-rpc/src/server/server_tests/discovery/peer.rs`

**Interfaces:**
- `PeerTiming { round: Duration, window: Duration, recheck: Duration, confirmed: Duration }`, defaulting to 60s, 5s, 5s and 600s.
- `PeerRuntime::start(state: Arc<AppState>, transport: Transport, inbox: Inbox, bootstrap: PeerBootstrap, tcp_addr: Option<SocketAddr>, stop: CancellationToken) -> Result<PeerAttachment, String>`.
- `PeerRuntime::start_with_timing(state: Arc<AppState>, transport: Transport, inbox: Inbox, bootstrap: PeerBootstrap, tcp_addr: Option<SocketAddr>, stop: CancellationToken, timing: PeerTiming) -> Result<PeerAttachment, String>` for crate tests.
- `PeerRuntime::{live, now, stop_token, metrics}` and `PeerRuntime::introduce(&self, state: &AppState, session: &str, grant: Grant, stop: CancellationToken) -> Result<DiscoveryPeer, String>` (metadata task owns the runtime; introduction is completed in Task 3).
- `PeerAttachment::close(self).await` cancels pending work, joins the runtime tasks, stops initial link retries and detaches the handle.
- `Service::peer_metrics(&self) -> Option<PeerMetrics>` and `Service::now(&self) -> u64` use the attached handle clock.

**Behavior to implement:**
- `PeerRuntime::start` validates private paths, writes `PeerIdentity` from the transport and supplied TCP address, waits for the enrollment file, validates it against the local identity and UDP address, enrolls all peers with `Transport::enroll_remote`, attaches `Handle::Peer`, and starts a connector for `topology.initial_links`. Initial links retry until first success; no automatic reconnect after loss.
- One bounded event loop owns the inbox, pending maps, round timer and command channel. Keep all locks brief and never await network I/O while holding service, chain, catalog, session or wallet locks.
- Publisher timer starts one selection-independent round every `timing.round` when share is on, the configured metadata target link is live and eligible approvals exist. Build records with the existing `approved_records`/`seed_record` helpers and the existing 3/4 metadata budget and record limits. Recheck share, activation, suspended state, live seed and cancellation before every frame; pause at the fixture `withdraw-round` point only when armed.
- Neighbor validates a complete current-round `BMT1` batch against its own canonical catalog and help opt-in, forwards validated records once immediately for that round to its configured target, and retains no forwarding evidence across rounds. Revalidate canonical keys before each forward send.
- Receiver independently validates complete records and inserts only matching canonical keys into the existing cache with the runtime clock. Reconcile on opt-out, catalog events, shutdown and generation change.
- Preserve exact existing limits: 16 records, 64 KiB dictionary, 256 KiB aggregate, 1,200-byte frames, 320 frames/round, 128 queued frames, five-second assembly, 256 entries for ten minutes, strict public v1 checks, separate metadata/control buckets, 1 to 32 KiB/s configurable rates, finite torrent limit lowering, drops and failure classes.

- [ ] **Step 1: Write failing runtime/metadata tests**

Add to `peer/metadata.rs` and `server_tests/discovery/peer.rs`:
- `metadata_round_reaches_receiver_through_one_hop_without_coordinator`: three loopback runtimes with three app states, matching catalog and one consented listing; advance the round clock; receiver verifies exact listing and all three nodes report edge byte counters.
- `neighbor_forwards_only_current_round_and_revalidates_catalog`: stale round dropped, already-forwarded round not forwarded again, catalog replacement before forward drops the record.
- `metadata_opt_out_and_generation_change_cancel_send_and_clear_cache`: disabling share/help/find cancels pending sends, clears evidence and leaves no receiver cache.
- `peer_status_metrics_report_links_round_state_and_bounded_queues`: metrics reflect active links, round state and bounded pending counts; close detaches the handle and rejects later work.
- `metadata_rate_buckets_do_not_borrow_between_classes`: metadata pacing cannot consume control balance and drops count invalid/duplicate frames.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `PATH="$HOME/.install-action/bin:$PATH" TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib ` (focused filter `discovery::peer`).
Expected: runtime types and `Handle::Peer` missing.

- [ ] **Step 3: Implement `PeerRuntime`, `PeerAttachment` and metadata flow**

Move shared fixture helpers to `pub(super)` as needed without changing their checks. Reuse `batches::{cache, wire, verify}`, `approved_records`, `seed_record`, `capture_approval`, `active_approval`, `charge_locked`, `Rate` and `canonical`. The actor must send each batch frame only after its role/consent/link/deadline checks and must count metadata and control traffic separately.

- [ ] **Step 4: Run the tests to verify they pass**

Run the focused command from Step 2 and `cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib discovery`.
Expected: new metadata tests pass; existing discovery unit tests remain green.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/discovery vtorrent-rpc/src/server/server_tests/discovery.rs vtorrent-rpc/src/server/server_tests/discovery/peer.rs
git commit -m "feat(discovery): run metadata rounds in each peer runtime"
```

### Task 3: Peer introduction, confirmation and per-dial rechecks

**Files:**
- Create: `vtorrent-rpc/src/discovery/peer/introduction.rs`
- Modify: `vtorrent-rpc/src/discovery/peer/{mod,runtime}.rs`
- Add tests: `vtorrent-rpc/src/discovery/peer/introduction.rs` and `server_tests/discovery/peer.rs`

**Interfaces:**
- `PeerRuntime::introduce` returns a confirmed `DiscoveryPeer` only after the receiver-side admission, candidate, direct link, challenge, confirmation and endpoint checks complete.
- `DiscoveryPeer` eligibility callback calls the runtime recheck path, increments local dial checks, sends `Recheck` on the direct link and accepts only a matching `Allow` within `timing.recheck`; it rechecks the grant, session, settings, wallet, holdings, cancellation and direct generation.
- Publisher pending introduction records: bound to request, requester, neighbor link generation, captured 16-byte activation, share opt-in, live seed/listener and `timing.window`; consumed by the first valid challenge.
- Publisher confirmed records: bounded to 128, at most `timing.confirmed` (600s), one per requester/listing/request, removed on withdrawal, activation change, session/listener loss, link generation change, requester replacement or shutdown.
- Fixture barrier helper `fixture_wait(barrier_dir, name, cancel, deadline)`: if `<name>.arm` exists, writes `<name>.waiting` (0600) and waits for `<name>.release` or cancellation/deadline; otherwise returns immediately. No authorization check is skipped. Named points: `forward` at neighbor before forward, `dispatch` at publisher before candidate, `candidate` at receiver before direct challenge, `confirmed` at receiver after confirmation, `withdraw-round` at publisher before first batch frame. At receiver dials, `fallback` pauses at per-intro check 2 and `payload` at per-intro check 3.

**Behavior to implement:**
- Receiver lookup uses its configured `introduce_via` link. Check find opt-in, unsuspended catalog, matching cache grant, wallet unlock, aged holding, session, public/trackerless metadata and cancellation before Request and again after Candidate and Confirm. The exclusive five-second deadline starts after lock admission; waits include inbox acquisition.
- Neighbor requires help opt-in, live link, canonical trackerless listing for the transaction ID and request budgets (8 per peer, 64 total per rolling minute), forwards `Forward(requester)` once to `introduce_to`, returns only a matching Candidate from that target link with the expected identity and observed UDP address.
- Publisher requires share opt-in, canonical key, live complete public seed, enabled session, active per-listing consent and metadata service before Candidate and before Confirm. Challenge must come from the authenticated requester on a direct link whose observed address matches the enrolled requester UDP address. Store and consume the pending entry atomically; duplicate Challenge gets no reply.
- Receiver Candidate validation requires an enrolled peer other than self/neighbor with matching UDP address. Open or reuse the direct overlay link, verify observed direct address, send Challenge bound to the original request and direct generation. Confirm requires matching echo, nonzero port, direct IP match, expected publisher TCP port from enrollment, existing public-target validation and live local eligibility.
- Recheck/Allow uses the original `Request` and challenge nonce/port on the direct link. Publisher checks confirmed record, captured activation, requester, direct generation, share opt-in, seed session and listener, and never the original pending deadline. Re-sharing creates a new activation and denies old pending/confirmed work.
- Enforce one pending lookup per session, 128 pending lookups, one candidate, per-link generation pinning, frame size/trailing checks, quota retention across reconnects and bounded confirmed records. On failed/cancelled lookup close any direct link it opened and release the session.
- Add the fixture barrier hook before each relevant send or check only when the corresponding `.arm` file exists. Release only ends the wait; all checks still run after it.

- [ ] **Step 1: Write failing introduction and recheck tests**

Add:
- `introduction_uses_neighbor_one_hop_direct_udp_confirmation_and_recheck`: complete Request/Forward/Candidate/Challenge/Confirm, `DiscoveryPeer` endpoint, first dial recheck Allow, and counters for attempts/confirmations/dial checks.
- `withdrawal_and_new_activation_deny_pending_confirm_and_recheck`: withdraw before Confirm and after Confirm; re-share before Confirm and before Recheck; old activation never confirms or allows; `consent_denials` increments.
- `remote_withdrawal_limit_lets_neighbor_forward_before_publisher_denial`: neighbor help on, publisher share off; neighbor forwards Request, publisher emits no Candidate/Confirm/Allow and no TCP endpoint is returned.
- `cancel_deadline_wrong_generation_duplicate_challenge_and_quota_fail_closed`: cancelled lookup, deadline at 4,999/5,000/5,001 ms, wrong direct generation, duplicate Challenge, oversize frames, excess per-peer/total quota and stale confirmed record expiry.
- `fixture_barriers_pause_without_bypassing_checks`: armed `forward`, `dispatch`, `candidate`, `confirmed`, `fallback`, `payload` and `withdraw-round` writes waiting and resumes only on release or cancellation; withdrawal while paused still denies.

- [ ] **Step 2: Run the tests to verify they fail**

Run the focused `discovery::peer` test command from Task 2.
Expected: introduction flow and recheck behavior missing.

- [ ] **Step 3: Implement the peer protocol state machines and recheck path**

Use `DiscoveryPeer::new(...).with_eligibility(...)` from `vtorrent-torrent`; bind the closure to the runtime grant, session, introduction nonce, seed identity/endpoint and direct link. Keep `allowed` per confirmed attempt and never reuse it for a new grant or activation. Route inbox frames through the bounded runtime dispatcher; pending replies use oneshot channels and expire by deadline including lock or inbox wait.

- [ ] **Step 4: Run the tests to verify they pass**

Run focused peer tests and the full discovery unit tests. Expected: all pass, including existing `Fixture` regression tests.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/discovery vtorrent-rpc/src/server/server_tests/discovery/peer.rs
git commit -m "feat(discovery): add coordinator-free peer introductions and dial rechecks"
```

### Task 4: App lifecycle integration and coordinator removal

**Files:**
- Modify: `vtorrent-rpc/src/discovery.rs`
- Modify: `vtorrent-rpc/src/discovery/fixture.rs`
- Modify: `vtorrent-rpc/src/discovery/agent.rs`
- Delete: `vtorrent-rpc/src/discovery/coordinator.rs`
- Delete: `vtorrent-rpc/src/bin/discovery-coordinator.rs`
- Modify: `vtorrent-rpc/Cargo.toml` (remove coordinator bin)
- Modify: `vtorrent-tauri/src/discovery_fixture.rs`

**Interfaces:**
- Remove `coordinator` module/bin, `RemoteAttachment`, `RemoteFixture`, `Handle::Remote`, `CoordinatorRequest` and `CoordinatorReply`.
- `agent::Role` adds `Neighbor`. `agent::Snapshot` adds `sequence`, `links`, `round`, `round_done`, `round_cancelled`, `metadata_sent`, `metadata_received`, `metadata_forwarded`, `introduction_attempts`, `introductions`, `dial_checks`, `consent_denials`, `direct_link_observed`.
- `agent::Request`/`Response` keep only private setup/observation operations: `Snapshot`, `Mine`, `AcceptBlock`, `ReplayBlock`, `PreparePublisherTorrent`, `RetrySettlement`, `CanonicalHas`, `ReceiverCacheValid`, `ExpireCache`. Remove `Enroll`, `Connect`, `Link`, `Observed`, `SendFrame`, `ReceiveFrame`, `PublisherRecords`, `PublisherConsentsActive`, `PublisherConsentFor`, `InsertVerified` and `ReceiverCheck`, and their response variants. Internal fixture test helpers may remain if not reachable through the agent.
- `MultiConfig { agent_socket: PathBuf, identity_file: PathBuf, enrollment_file: PathBuf, barrier_dir: Option<PathBuf> }`; reject `coordinatorSocket` and validate all paths stay inside the owner-only fixture directory, are distinct from status and each other, and are not symlinks.
- `Role` in the Tauri fixture adds `Neighbor`; only Publisher creates a torrent seeder and TCP listener.
- `run_multi` creates `PeerBootstrap`, starts `PeerRuntime` after seeder setup, awaits enrollment attachment, serves the reduced agent, writes per-app status atomically using the runtime/agent snapshot and monotonic sequence only when content changes, and closes the attachment before overlay cleanup. Wallet lock/node stop cancels the fixture handle, stops runtime, overlay and agent, and leaves no listener.
- `Service::attach` uses the peer handle; `Handle::Peer` reports live/all role capabilities for its own state, `receiver_state` by `Arc::ptr_eq`, current runtime clock and runtime metrics.

**Behavior to implement:**
- Keep `Fixture::start` and its `Network` variant as in-process regression support. Do not delete the old isolated tests. Remove coordinator-only imports, exports, tests and config fields.
- Preserve the existing single-desktop fixture path (`run_receiver`/`run_publisher`) and all UI settings/consent/Add/retry/tracker controls.
- Status writer: serialize the per-app snapshot with `sequence`, compare content excluding sequence, increment and atomically replace `config.status` only on change; terminal content stays stable. The agent snapshot reads the same live state. Scenario phases and combined proof values belong to the external test driver.

- [ ] **Step 1: Write failing integration tests**

Add tests in `vtorrent-tauri/src/discovery_fixture.rs`:
- `multi_config_rejects_coordinator_socket_and_unsafe_enrollment_paths`: coordinator field unknown, symlink/non-private identity, enrollment, barrier and status paths rejected; valid neighbor/publisher/receiver configs accepted.
- `multi_agent_only_exposes_setup_and_observation`: every removed JSON op is rejected; snapshot, mine/accept/replay, prepare torrent, canonical/cache observation and settlement retry remain.
- `peer_status_sequence_changes_only_when_content_changes`: identical polls do not advance sequence or rewrite content; changed content advances sequence; terminal record remains byte-stable.
- `runtime_attach_close_detaches_and_stops_overlay_and_agent`: close detaches the service, cancels runtime work, closes sockets and leaves no live task.
- Update RPC compile/tests for removed coordinator exports and new Handle delegation.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `PATH="$HOME/.install-action/bin:$PATH" TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test --offline --locked -p vtorrent-tauri --features e2e-discovery-fixture --lib discovery_fixture`
Expected: coordinator fields/types still exist and new behavior missing.

- [ ] **Step 3: Remove coordinator code and wire the peer runtime**

Update `run_multi` with `PeerRuntime::start`, reduced agent handler, neighbor role and status writer. Replace `RemoteAttachment` with `PeerAttachment`; adjust `stop`/shutdown ordering so the agent listener drains pending requests and the attachment closes before removing sockets. Update `discovery.rs` cfg stubs for non-Linux builds.

- [ ] **Step 4: Run the focused tests and compile ordinary builds**

Run the Tauri command from Step 2, `cargo test --offline --locked -p vtorrent-rpc --features discovery-lab --lib discovery`, and `cargo check --offline --locked -p vtorrent-daemon -p vtorrent-tauri`.
Expected: all pass; no coordinator binary target remains (`cargo metadata`/Cargo.toml check).

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc vtorrent-tauri/src/discovery_fixture.rs
git commit -m "refactor(discovery): remove coordinator and attach peer runtime to desktops"
```

### Task 5: Coordinator-free three-desktop packaged proof and recovery suite

**Files:**
- Modify: `scripts/desktop-discovery-multiprocess.sh`
- Modify/rewrite: `scripts/discovery_resilience.py` (single shared driver for default, withdrawal, neighbor and resilience stages; remove coordinator launch/status code)
- Modify: `vtorrent-ui/e2e/desktop-discovery-multiprocess-{publisher,receiver,withdraw-publisher,withdraw-receiver,resilience}.spec.js`
- Create: `vtorrent-ui/e2e/desktop-discovery-multiprocess-neighbor.spec.js`
- Modify: `vtorrent-ui/e2e/desktop-discovery.js`
- Update: `docs/torrent-status.md`

**Interfaces and harness behavior:**
- Build only the packaged desktop DEB; never build or launch a coordinator binary. Each stage starts three packaged app profiles: publisher, neighbor and receiver, with separate HOME/XDG/fixture/agent sockets, per-app TOTP directories and three WebDriver ports.
- Start three tauri-drivers/apps, wait for their `identity_file` files, read node IDs, UDP addresses and publisher TCP address, then write each app's private `Enrollment` using these topologies:
  - Publisher: peers neighbor and receiver; `initial_links=[neighbor]`, `metadata_target=neighbor`.
  - Neighbor: peers publisher and receiver; `initial_links=[]`, `forward_from=publisher`, `forward_to=receiver`, `introduce_from=receiver`, `introduce_to=publisher`.
  - Receiver: peers neighbor and publisher; `initial_links=[neighbor]`, `metadata_source=neighbor`, `introduce_via=neighbor`, publisher entry carries its TCP endpoint.
- The Python driver may drive agent setup/observation, mine blocks through the publisher agent and `AcceptBlock` into neighbor/receiver, send settlement retries and write scenario/barrier markers. It never sends discovery frames, enrolls peers, approves consent or inserts evidence. UI specs use their own app status and driver markers, not a combined coordinator status.
- Neighbor UI spec creates its own testnet wallet, enables only **Help other peers find seeds**, and waits for markers. Publisher/receiver specs reuse existing wallet, share/consent, find/inbound seeding, Discover Add, Try again, tracker review and Cancel controls. Keep the existing single-desktop specs green.
- Implement default proof: distinct PIDs/exes/HOME/XDG/node IDs/UDP endpoints/publisher TCP; no coordinator process, binary or socket; one metadata edge path with positive publisherSent/neighborReceived/neighborSent/receiverReceived; exact verified listing; zero TCP before Add; direct confirmation; exact 524,288-byte file and reseed; one settlement of 24,414 base units with six confirmations and matching ledger; two settlement retry requests with queue drains, account/mempool stability, persisted state and terminal per-app status sequences.
- Implement mid-round withdrawal stage: arm `withdraw-round`, wait for waiting marker/round-active, stop sharing before any frame, verify round cancelled/done, no evidence/session/TCP and no charge. At the six consent boundaries arm the runtime barriers and use the UI choreography from the design: keep withdrawn at `forward` until failure/paused then re-share for the next retry; withdraw and re-share before release at `dispatch`, `candidate`, `confirmed`, `fallback` and `payload`; assert the existing cumulative dial-check/SYN targets, no forbidden dial/session/file/payment and single transfer settlement after final retry. Include the remote-withdrawal control where the neighbor forwards but publisher withholds Candidate/Confirm/Allow and no TCP starts.
- Implement resilience stages: `consent`, `publisher`, `receiver`, `lock`, `neighbor` (neighbor outage recovery), and `neighbor-transfer` (neighbor killed after first verified piece during established transfer). Publisher/receiver/lock/neighbor recoveries reopen the same three profiles with fresh processes, verify matching heights 1–3 tips, replay 1–3 into all three chains/catalogs without new funding/publication, verify restored paused Discover download/partial bytes independent of live downloaded bytes, require fresh opt-ins and explicit retry, fresh BEP-9 validation, 23,651 base units for 507,904 bytes on partial recovery or 24,414 on neighbor outage recovery, one payment/six confirmations. `lock` verifies agent/socket/process stop and reopen. `neighbor-transfer` expects direct transfer completion and one 24,414 payment without pause/restart. Keep `Connections` AF_PACKET SYN observation with drop checking and exact ports.
- Update `docs/torrent-status.md` with the coordinator-free architecture, proof scope, neighbor-loss controls, remote withdrawal limit and remaining limitations.

- [ ] **Step 1: Write the coordinator-free harness/UI assertions first**

Update the launcher/Python/UI specs to expect three apps, identity/enrollment bootstrap, no coordinator, per-app status, and the new neighbor role. Add assertions for exact file bytes, ownership markers, hard-link checks, traffic counters, barriers, PIDs/profiles, status sequences and cleanup. Keep the single-desktop and old isolated scripts unchanged.

- [ ] **Step 2: Run the packaged proof and observe failures**

Run: `scripts/desktop-discovery-multiprocess.sh` and `scripts/desktop-discovery-multiprocess.sh --resilience` with a fresh TOTP state per app. Expect failure before app integration/spec alignment; fix only test harness and app integration mismatches, not checks.

- [ ] **Step 3: Complete app status, UI spec wiring and proof stages**

Implement the three-desktop launcher and stage logic. Use `PeerStatus` values from each app; verify all three terminal Rust status sequences, unchanged terminal content, exact evidence and cleanup baseline. Ensure no coordinator socket/config/process exists in any stage.

- [ ] **Step 4: Run all packaged modes and regression commands**

Run default/withdraw, `--resilience` all cases, `scripts/test-torrent-discovery.sh --batches`, `--introduction`, `--hosts`, `--fallback`, single-desktop `scripts/desktop-discovery-e2e.sh`, and `scripts/test-torrent-hosts.sh`. Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add scripts/desktop-discovery-multiprocess.sh scripts/discovery_resilience.py vtorrent-ui/e2e docs/torrent-status.md
git commit -m "test(discovery): prove coordinator-free three-desktop discovery and recovery"
```

### Task 6: Exact-commit validation, review, sealing and publication

**Files:** private evidence under `target/test-tmp/`; no product changes except reviewed documentation updates.

**Interfaces:** Validate the exact head/tree with the full repository checks and both packaged proof modes. Obtain independent review of implementation and packaged evidence. Seal the exact evidence and publish the unmerged branch only if absent on both remotes.

- [ ] **Step 1: Run the exact validation matrix**

Run with the required Cargo environment and fresh TOTP directories: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, ordinary builds, full workspace tests, focused discovery/torrent/RPC/incentive/node/Tauri/frontend suites, lint/type checks, all isolated scripts and packaged proof modes. Record command outputs and counts.

- [ ] **Step 2: Verify process, traffic, file, status and cleanup evidence**

Check three packaged PIDs/exes/profiles/node IDs/UDP endpoints, absence of coordinator, metadata edge counters, six denial boundaries, withdraw/recovery/neighbor cases, SYN observations with no drops, exact files/markers/hard links, payment recipients/amounts/confirmations/ledger/intents, two retry requests/queue drains/stability, per-app status sequences/terminal records, clean three-directory baseline, and no secrets/paths in logs/proof.

- [ ] **Step 3: Independent review**

Dispatch fresh reviewers for the exact implementation range and exact packaged evidence. Resolve blocking findings, rerun affected checks and record approvals.

- [ ] **Step 4: Seal evidence**

Create a mode `0700` evidence directory, copy final reports/logs/diff/provenance and `SHA256SUMS`, set files mode `0400`, verify manifest and all files, preserve earlier seals and reserved checkout/refs.

- [ ] **Step 5: Publish unmerged branch**

Check absence on `fork` and `origin`, push without tags using absence leases, read back both heads and immutable publication receipts, verify all prior heads/tags/seals unchanged. Do not merge, tag, deploy, change seeds, run soak or claim production readiness.
