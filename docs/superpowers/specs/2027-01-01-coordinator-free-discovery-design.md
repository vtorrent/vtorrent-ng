# Coordinator-free multi-desktop discovery proof design

## Intent

Prove three independent packaged Linux desktops can complete trackerless discovery, direct transfer, withdrawal and recovery without the private coordinator process, coordinator socket or remote control API.

The three desktops are the publisher, a mutual neighbor and the receiver. The neighbor is a normal packaged app whose user enables **Help other peers find seeds**. Each process keeps its own node, overlay socket, wallet, chain, catalog, torrent queue, UI and private fixture profile.

This remains an isolated fixture experiment. It removes the trusted coordinator authority and proves peer-owned negotiation inside the fixture boundary. It is not production peer negotiation, public-network discovery or NAT traversal.

## Approaches

| Option | Trade-off |
| --- | --- |
| **A. Peer-owned discovery service** | Each app owns its metadata rounds, forwarding, introduction frames, local role checks, consent checks and dial rechecks on its own node. Removes the coordinator and its authority. |
| **B. Coordinator embedded in the neighbor app** | Reuses the coordinator control code, but one peer still decides introductions and eligibility. It does not remove the central authority. |
| **C. Special relay binary** | Keeps the same central control path under another name. It does not remove the dependency. |

The maintainer selected **A** with a third packaged desktop as the mutual neighbor.

## Goals and boundaries

Goals:

- Remove the coordinator binary, module, socket, combined status authority, remote attachment and agent discovery-control RPCs.
- Move metadata scheduling, one-hop forwarding, introduction routing, per-dial rechecks and status reporting into each app process.
- Keep independent role opt-ins, per-live-seed consent, unlocked signing access, aged 100 VTR holding, Discover provenance and current canonical trackerless listing checks.
- Preserve exact raw `info` bytes, evidence verification and ten-minute cache retention, five-second introduction limits, sixty-second metadata ticks, discovery bandwidth limits and separate metadata/control budgets.
- Preserve the existing withdrawal denial boundaries, interruption recovery, one-payment settlement, SYN accounting, two settlement retry requests and persisted state checks.
- Make explicit enrollment the only fixture trust establishment, with no public trust or identity negotiation.

Non-goals:

- Production peer negotiation, capability discovery, public testnet activation, NAT traversal, DHT or tracker discovery, public endpoint changes or mixed-version behavior.
- Payment-submission crash recovery, coordinator-free daemon production activation, release tags, merges, deployment, seeds or soak.
- Wallet, consensus, genesis, snapshot, catalog encoding, tracker fallback, chat relay, fee selection, admission policy or CI changes.
- A new discovery UI. The existing settings, consent, Add, Try again, tracker override and Cancel controls remain.

Anti-goals:

- No peer, relay or helper that sees all three roles' consent, wallets, holdings, queues or evidence.
- No test agent operation that sends protocol frames, chooses introductions, inserts verified evidence or approves eligibility.
- No test-only authorization bypass. Fixture barriers may pause work but cannot skip, grant or change a check.
- No discovery traffic in ordinary builds or all-feature builds without a Rust-owned fixture.

## Architecture

### Processes and ownership

The packaged proof starts three packaged desktop processes with separate HOME, XDG, data, download, wallet, node key, chain, catalog, queue, UI and fixture directories. Publisher and receiver keep their funded synthetic wallets. The neighbor has its own profile and wallet but needs no funding or holding for the help role. The neighbor enables help through its own UI and keeps find and share off.

Each app owns:

- One overlay UDP socket bound to the fixture address `9.9.9.9` and an ephemeral or launcher-assigned port.
- One persisted overlay node key in its own profile.
- Its normal RPC state and UI, including discovery settings, consents, cache, queue and settlement.
- A bounded discovery runtime attached to its own node transport and RPC state.

The previous coordinator's middle node is replaced by the neighbor desktop. No fourth overlay node, helper process or Unix control socket participates in discovery.

### Trust and enrollment

The fixture trust anchor is a private, owner-only enrollment configuration in each app's fixture directory. It names all three enrolled peer node identities, UDP addresses and, for the publisher, its expected torrent TCP port. Each app is mutually enrolled with the other two so the receiver and publisher can establish the introduced direct link. The receiver and publisher are not initial neighbors for metadata forwarding.

Each app generates or loads its own overlay key, derives its node identity and publishes that identity and UDP address in a private fixture file. After all three identities exist, the launcher writes each app's enrollment and topology file. The apps load that file before connecting. No process reads another profile's secret key. No agent call performs enrollment or dialing.

Overlay authentication still pins each peer identity to its observed address and current connection generation. Discovery frames are accepted only from an enrolled peer on a live observed generation. The fixture topology names the fixed metadata route and one introduction forwarding target; it restricts where frames may travel but never grants authorization. Role settings, live consents, catalog state, wallet, holdings, session state and cancellation still decide every action.

The test launcher may fund wallets, drive UI actions, mine or replay fixture blocks, prepare the fixture torrent and request settlement retries through the private agent. It does not enroll peers, send frames, introduce peers or insert evidence.

### Runtime lifecycle

A shared runtime in `vtorrent-rpc`, active only for Linux `discovery-lab` with a private fixture, attaches to the app's RPC state. It owns the node inbox, timers, pending exchanges and protocol state. The existing in-process `Fixture` and isolated test transport remain as regression controls; the coordinator module and remote attachment are removed.

One bounded event loop or equivalent ingress per app owns protocol transitions. It must not hold service, wallet, chain, catalog, session or transport locks across network I/O. Pending lookups, forwarded introductions, confirmed introductions and batch assemblies are bounded. Deadlines include inbox acquisition and waiting for the local service lock. Shutdown cancels pending work, stops the overlay and joins tasks. Wallet lock and node stop stop the runtime, overlay and agent consistently with the existing interruption behavior. Existing agent requests drain on shutdown.

### Removal of control paths

Delete the `vtorrent-discovery-coordinator` binary target, coordinator module, coordinator status/config handling, `RemoteAttachment`, remote fixture handle, `CoordinatorRequest`/`CoordinatorReply` and agent operations that send or receive discovery frames, enroll or connect peers, inspect links, return publisher records, check remote consent, insert verified records or check receiver eligibility. Agent remains private fixture setup and observation only: snapshot, mine, accept or replay block, prepare publisher torrent, read-only cache/canonical checks and settlement retry.

No discovery action may call the agent, read an agent socket or consult another process's fixture files. Every peer enforces its own role and consent locally.

### Per-app status and fixture barriers

Each app writes its own atomic JSON status file in its private fixture directory using a Rust-owned monotonically increasing sequence and owner-only permissions. It reports local identity, PID, addresses, settings, generation, links, bytes, drops, last failure, round state, cache evidence, seeds, sessions and introduction/recheck counters. No Rust process aggregates the three roles into a combined status.

The test driver may read the three status files and agent snapshots and combine them for assertions and the proof JSON. It records the three terminal Rust status sequences and verifies each sequence is monotonic and unchanged after its terminal record. It may write scenario markers and launch or kill fixture processes. Cross-process phases, combined proof fields and UI scenario releases belong to the test driver, not to a Rust app status file. UI specs wait on their own app status or driver markers, not on a combined coordinator phase.

The existing isolated `scripts/test-torrent-discovery.sh` modes, single-desktop journeys, host tests and in-process `Fixture` tests remain regression controls. Internal fixture helpers used only by those in-process tests may remain if they are not reachable through the private agent or a config. Replace the multiprocess coordinator scripts, specs and configs with the coordinator-free versions.

Bounded fixture waits may pause a runtime at named pre-send or pre-recheck points so the UI withdrawal can be placed at a specific boundary. A release marker only ends the wait. The runtime still performs every normal role, consent, consent-activation, catalog, wallet, holding, link, deadline and cancellation check. Fixture waits are unavailable without the private fixture and cannot authorize or skip work.

## Distributed protocol

### Frames and limits

Keep the experimental `LAB1` control frame tag and strict bincode decoding, maximum 512 bytes, and the `BMT1` metadata batch tag with maximum 1,200 bytes per frame. Reject malformed, oversized, trailing, mixed-generation and unexpected frames. Every exchange is bound to the authenticated peer, connection generation, listing and request or round. Keep the existing request, forward, candidate, challenge and confirmation messages.

Add a direct-link recheck exchange: the receiver sends `Recheck` with the original request and a fresh per-dial identifier, and the seed replies `Allow` with the original challenge nonce, TCP port and that dial identifier only while that confirmed introduction and its captured consent activation are still live. The seed accepts only increasing dial identifiers for that confirmed introduction so a replayed recheck cannot produce another reply, and a replayed Allow cannot satisfy a later dial. Reject or ignore replies from any other link, generation, request, nonce, port or dial.

Keep one pending lookup per session, at most 128 pending lookups per node, one forwarding target and one candidate in the fixture, eight new requests per authenticated peer per minute and 64 total per minute. Retain quota history across reconnects. Charge invalid and duplicate frames against processing budgets. Consume a forwarded introduction on the first valid direct challenge so a duplicate challenge cannot produce another confirmation.

### Introduction flow

1. An explicit Discover Add or Try again passes the existing local admission, queue, wallet, holding, canonical listing and cache checks. The receiver reserves the grant and admits the lookup atomically. Its exclusive five-second deadline starts after admission.
2. The receiver sends `Request { listing, nonce }` to its configured introduction neighbor using only a live enrolled link. It checks find opt-in, unsuspended catalog, current matching evidence grant, wallet, holdings, session, direct endpoint state and cancellation before sending.
3. The neighbor checks its own help opt-in, live link, canonical trackerless catalog entry and request budgets. It forwards `Forward(requester)` once to its configured publisher target and waits for a matching candidate within its bounded local window. It verifies the candidate's identity and observed address on the publisher link, then returns the candidate to the receiver.
4. The publisher checks its own share opt-in, canonical listing, exact live complete public seed, enabled seed session, active per-listing consent and metadata service. It binds a pending introduction to the request, requester identity, neighbor link generation, consent activation and a local five-second pending window from Forward admission. It returns `Candidate(publisher identity, publisher UDP address)` only while those checks remain true.
5. The receiver treats the candidate as untrusted. It requires a configured enrolled peer other than itself and the neighbor, with the enrolled UDP address. After rechecking local eligibility it opens or reuses an authenticated direct overlay link to that peer and verifies the observed direct address. It sends `Challenge(nonce)` bound to the original request and direct generation.
6. The publisher accepts a challenge only from the authenticated requester identity on a direct link whose observed address matches the enrolled requester address. It requires the live pending introduction, matching request, live neighbor link, current share opt-in, same consent activation, live seed session and live listener. It consumes the pending entry and stores one confirmed introduction for that request, requester and direct generation. It replies `Confirm(nonce, tcp_port)` on the direct link. A duplicate or stale challenge gets no confirmation.
7. The receiver accepts confirmation only from the expected direct link and generation. It requires the echoed challenge, a nonzero TCP port whose IP equals the observed direct IP, the enrolled publisher TCP port, existing public target validation and a still-live local grant, settings, wallet, holdings, session and cancellation state, with the receiver's introduction deadline not reached. The receiver pins the authenticated neighbor link and direct link through confirmation and fails pending work if either link or generation changes. The five-second introduction exchange ends at confirmation. The receiver does not continue enforcing that deadline on later engine dials.
8. Confirming consumes the pending introduction and creates one confirmed record. The publisher retains that record for at most ten minutes from confirmation, with at most 128 confirmed records and one per requester, listing and request. Withdrawal, consent activation change, seed session or listener loss, direct link loss or generation change, requester replacement and shutdown remove it.
9. The confirmed attempt produces one `DiscoveryPeer` bound to the session, grant, introduction nonce, endpoint and cancellation. Before each engine TCP dial, including BEP-9 metadata, payload and encryption fallback, its eligibility callback increments the dial-check count, rechecks the local grant and session state, then performs a direct `Recheck`/`Allow` exchange bounded to five seconds. The publisher requires the stored confirmed record, captured activation, requester and direct generation, share opt-in, seed session and listener. It does not check the original pending-introduction deadline. A timeout, link loss, generation change, expired confirmed record or changed consent activation denies the dial.
10. A valid allowed dial creates one engine attempt with PEX disabled and no saved peer entry. Exact metadata hash, size, strict public encoding and safe paths are verified again before sidecar writes, payload requests, peer exchange or reseeding.

Withdrawal on the publisher stops pending sends and future confirmations and allows. Re-sharing creates a new 16-byte activation, so old pending or confirmed introductions and old rechecks fail. Withdrawal on the receiver cancels its pending lookup and future dials. An established payload connection may finish; pause or remove stops it normally. Link loss, process loss or withdrawal invalidates pending work; a fresh explicit retry needs a fresh introduction.

Because the neighbor enforces only its own help consent, a request may still be forwarded to a withdrawn publisher, and complete metadata already delivered to the neighbor may still be forwarded under its own opt-in. The publisher then withholds the candidate, confirmation and allow. State and test this remote withdrawal limit explicitly.

### Metadata rounds

Keep a selection-independent round every sixty seconds. A publisher with share opt-in starts the round and sends its newest eligible consenting public records to its configured metadata neighbor. The neighbor does not run a forwarding timer. When it receives a complete round batch, it independently verifies the records against its current canonical catalog and its own help opt-in, then forwards the validated records once for that round immediately to its configured receiver. It retains forwarded records only as transient current-round state. It does not store them as forwarding evidence or re-forward them on later rounds. The receiver with find opt-in independently verifies and caches matching records. The fixed topology and one-hop forwarding target prevent loops; the receiver never forwards.

If the neighbor also enables find, its local evidence cache is separate from forwarding and follows the same receiver cache and reconciliation rules. Help forwarding never reads that cache. If the catalog changes or a record stops matching the canonical key before a forward send, the neighbor drops that record instead of forwarding it.

Scheduling, ordering and record choice may not depend on browsing, searches, selections, balances, cache hits, download queues or receiver settings. Before every frame send, the sender rechecks its own role opt-in, consent activation, live seed or forwarded-record state, peer link generation, canonical record validity and cancellation. A complete record already delivered to a forwarding neighbor is not recalled by publisher withdrawal, but forwarding remains limited to the current round and the neighbor's own help opt-in.

Preserve the existing record limits: at most 16 records per round, 64 KiB per `info` dictionary, 256 KiB raw aggregate, 320 frames per round per receiver, 128 queued frames, one assembly for five seconds, at most 256 verified entries retained for ten minutes. Validate exact raw bytes and key by network, block hash, transaction ID, info hash and size using the existing strict public v1 checks. Drop incomplete, conflicting, malformed, mismatched or stale records without repairing them. Clear evidence on opt-out, shutdown, network change or catalog invalidation and reconcile catalog replacement, removal and rollback.

Each node enforces its own discovery bandwidth in each direction, default 8 KiB/s configurable from 1 to 32 KiB/s, lowered to a finite torrent upload or download limit when smaller. Allocate three quarters to metadata and one quarter to controls without borrowing. Count every frame, including invalid and duplicate traffic, and count drops and the last local failure class. Sender pacing and receive checks are cancellable and never block control frames behind metadata waits. A receiver enforces its own incoming limit without requiring the sender to know it.

## Recovery and proof changes

The coordinator process no longer exists to kill. Keep separate interruption and recovery cases for publisher loss, receiver hard kill and receiver wallet lock. Each interrupts after one verified 16,384-byte piece before the first signed receipt, reopens all three profiles with fresh processes, checks the same three-block tips, replays heights 1 to 3 into all three chains and catalogs without new funding or publication, restores the paused Discover download, requires fresh opt-ins and explicit retry, verifies fresh BEP-9 metadata and the owned piece, and proves one payment of 23,651 base units for 507,904 newly served bytes.

The former coordinator-loss retry rejection is retired with the coordinator. Replace it with two separate neighbor checks:

- **Neighbor loss during transfer:** after the first verified piece during an established direct transfer, kill the neighbor. The direct transfer must finish without pause or another introduction, with one payment of 24,414 base units and six confirmations. This control ends after settlement; it does not restart the neighbor after settlement.
- **Neighbor outage recovery:** with fresh profiles, complete a metadata round, then kill the neighbor before the explicit Add. The lookup must fail closed without a candidate or TCP connection. Reopen all three profiles with fresh processes, require the same three-block tips, replay heights 1 to 3 into all three chains and catalogs without new funding or publication, require fresh opt-ins and an explicit retry, and complete a fresh metadata round, lookup, transfer, one payment of 24,414 base units and six confirmations. This stage restarts before settlement, so it replays only heights 1 to 3. It proves the restarted neighbor restores its link and catalog and takes part in a fresh round and successful lookup.

Keep the withdrawal denial sequence at the six existing boundaries and cumulative dial-check/SYN targets: before forwarding, after forwarding before candidate, after candidate, after confirmation, before payload and before the later fallback dial. Move any needed pause hooks into the app runtime with bounded fixture waits. At the before-forwarding boundary, keep the publisher withdrawn until the lookup fails and the receiver shows the paused outcome, then re-share for the next explicit retry. A Forward arriving after a re-share has no earlier activation to compare, so that boundary cannot use the withdraw-and-re-share-before-release sequence. At the after-forwarding, candidate, confirmation, fallback and payload boundaries, the publisher already captured the earlier activation, so withdraw and re-share before release must leave that earlier work denied. Keep the mid-round publisher withdrawal check with a deterministic pre-send fixture pause instead of racing a fast frame.

Keep two separate settlement retry requests, queue-drain checks, account and mempool stability through another worker interval, persisted state after shutdown and the inferred worker-completion wording. Keep the single-desktop funding and republication journey separate from the three-desktop replay proof. Keep initial restored bytes independent of live downloaded bytes.

## Fixture and validation boundaries

Use only the isolated Linux namespace with loopback and `9.9.9.9`, no default route, no bootstrap, DHT, external trackers, external broadcasts or live wallets. Keep public endpoint validation and the existing local HTTP tracker fallback fixture. Keep the pre-bound socket restrictions: the publisher's expected TCP port is in enrollment configuration and direct TCP targets are derived from the authenticated direct session plus existing public-target checks. No file bytes cross the neighbor or overlay.

The packaged proof must verify:

- Three distinct packaged app PIDs, executable paths, command lines, HOME/XDG profiles, download directories, wallets, node identities and UDP endpoints, and a publisher TCP endpoint. No coordinator PID, executable, config or socket exists.
- Separate UI sessions for all three desktops. The neighbor enables only help; publisher uses share and per-seed consent; receiver uses find, inbound seeding, Add, Try again, tracker fallback and Cancel.
- One metadata round reaches the receiver through the neighbor with exact verified listing evidence and edge byte accounting on all three apps.
- Zero TCP attempts before an explicit verified Add; one direct confirmation; direct TCP metadata and payload transfer with exact file bytes, reseeding and one settlement of 24,414 base units.
- Six withdrawal boundaries with no forbidden dial, session, file, sidecar or charge; mid-round withdrawal leaves no evidence or session; withdrawal during transfer stops future work while allowing the established payload to finish and settle once.
- Remote withdrawal limits: a neighbor can still forward a request or already-delivered metadata after publisher withdrawal, but the publisher emits no candidate, confirmation or allow and no TCP transfer starts.
- Publisher, receiver and lock interruptions recover through the three-app replay path. Neighbor outage recovery fails closed before replay and succeeds after fresh opt-ins and retry. Neighbor loss during an established transfer does not interrupt it.
- Independently observed namespace SYNs match the expected count and port, with no dropped observations.
- Settlement retries, queue drains, account/mempool stability, six confirmations, persisted payment state and unchanged terminal per-app status records.
- All three private fixture directories and evidence directories use mode `0700`; sealed evidence files use mode `0400`. No secrets, private keys, file contents or sensitive endpoint details enter logs or proof output.

Keep the existing single-desktop, isolated and host regression tests green. Replace the coordinator-specific multiprocess tests with the peer-owned runtime tests. Add native tests for metadata routing, role settings, withdrawal races, consent activation changes, rechecks, deadlines, quotas, rate limits, malformed and replay frames, link loss, shutdown and absence of coordinator types or agent control operations.

Finish with native TDD, independent review, exact-commit validation, sealed evidence, verified unmerged publication to both remotes and preservation of all earlier branches and sealed records. No merge, release, deployment, seed change or soak.

## Left to the builder

Choose module and type names, the actor or demultiplexer structure, private fixture JSON field names, exact frame variant encoding, clock and barrier helpers, and the test launcher/spec layout. Keep every behavior, limit, trust boundary and proof check above. Reuse existing verified batch, cache, protocol, admission and engine code where it preserves those checks.
