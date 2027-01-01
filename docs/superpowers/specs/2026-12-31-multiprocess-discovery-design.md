# Multi-process isolated discovery proof design

## Intent

Prove two independent packaged desktop processes can complete the trackerless discovery journey through a private local coordinator. Each app keeps its own node, wallet, chain, catalog, queue, seeder and UI.

## Architecture

- The coordinator is a feature-gated Rust binary. It owns the middle overlay node, schedules a metadata round, drives introduction control frames, synchronizes accepted blocks, records combined status and serves bounded `Introduce`/`Eligibility` RPCs over a private Unix socket.
- Each packaged desktop app runs a private Unix-socket agent around its live RPC state. Agents own the publisher or receiver overlay transport and expose bounded fixture operations: enrollment, links, frame send/receive, state snapshots, publisher records/consent checks, verified cache insertion, receiver checks, block append/mine, seeding preparation and incentive retry.
- App discovery attaches a remote fixture handle for availability, wall-clock cache time, role identity and introduction. Local queue grants, wallet and holding checks, session eligibility, direct-link observations and per-dial endpoint checks remain in the app; the coordinator rechecks fresh app snapshots and publisher consent for every round packet and introduction step.
- Cross-process overlay frames use real UDP on `9.9.9.9`; payload transfers use TCP from the publisher app's fixture seeder to the receiver app's engine.
- The coordinator mines fixture blocks through one app agent, has the other app agent accept them, and applies the same blocks to its middle chain so catalog, holding, receipts and settlement observe the same chain.

## Boundaries

- Only loopback and literal `9.9.9.9` in a private namespace; no bootstrap, DHT, public trackers or external access.
- Feature-gated; ordinary builds and all-feature builds without a private fixture remain inactive.
- The coordinator is the trusted fixture authority for introduction and verified cache insertion, but it cannot bypass local queue grants, wallet/holding checks, session state, direct-link observations or per-dial endpoint checks. It checks fresh app snapshots for settings, roles, unlocked wallets, consent, canonical keys, cache grants and observed direct links before continuing, and rechecks consent before inserting receiver evidence.
- Two installed processes must have distinct PIDs, executable paths, HOME/XDG profiles, wallets, data/download directories, node IDs and UDP endpoints; the acceptance checks those identities, process command lines, exact payload equality, edge traffic counters and settlement between them.
- The withdrawal pair proves cancellation of a pending pre-grant metadata round and fail-closed behavior before evidence or a session exists. It does not prove revocation of an already-granted or in-flight transfer.
- This remains an injected fixture topology, not production peer negotiation, NAT traversal or a public pilot. Agent and coordinator sockets rely on owner-only directories and 0600 socket permissions within the same-UID fixture boundary.
