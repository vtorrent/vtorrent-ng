# Installed desktop discovery acceptance design

## Intent

Exercise the packaged Linux desktop application through its real UI for the opt-in trackerless discovery journey. The acceptance run uses synthetic wallets, a private network namespace and local fixture data. It does not activate discovery in ordinary builds or use public infrastructure.

## Scope

- A non-default `e2e-discovery-fixture` Tauri feature and a private fixture configuration file activate the fixture only when the namespace contains only loopback and `9.9.9.9`.
- The fixture attaches to the application's live RPC state as the receiver or publisher. Synthetic publisher, neighbor and receiver states use the same chain and the existing in-process discovery fixture.
- The packaged binary is extracted from a generated `.deb` and driven by `tauri-driver` and WebKitWebDriver.
- Receiver journey: create a wallet, enable inbound seeding and discovery, wait for verified metadata, add a trackerless listing, cancel during a throttled transfer, restart with the same profile, enable discovery again, retry the paused session, verify exact bytes and reseeding, then confirm incentive settlement.
- Publisher journey: create a wallet, announce a fixture-prepared public seed through the catalog UI, enable sharing and per-seed consent, trigger one metadata round and let a synthetic receiver complete the transfer and verify exact bytes.
- Both journeys write private status files for synchronization and assertions. No test-only Tauri command injects a lookup grant.

## Non-goals

- Two independent installed app processes talking over production discovery.
- Public networking, NAT, deployment, installed macOS or Windows acceptance, release tags or soak operation.

A later fixture-only proof (`docs/superpowers/specs/2026-12-31-multiprocess-discovery-design.md`) supersedes the single-role limitation for packaged Linux processes while keeping the experiment isolated and non-production.

## Approaches

1. **Attach the existing in-process fixture to the live Tauri state (selected).** This keeps the production discovery path, real UI and packaged binary while reusing the proven fixture coordinator. The limitation is one installed role at a time with synthetic peers.
2. **Distributed fixture coordinator across two app processes.** This would prove two installed processes but requires a new cross-process enrollment, scheduling and engine-control protocol before the UI can be tested.
3. **WebDriver-only browser simulation.** This would be fast but would not prove the packaged WebView, Tauri command adapter or bundled frontend.

## Boundary and failure rules

- The fixture feature is absent from ordinary and release builds. All-feature builds without a valid private fixture file and isolated namespace do nothing.
- The fixture file is a regular owner-only file in an owner-only directory. Status writes stay in that directory.
- External bootstrap, trackers, DHT and public seed dialing are disabled. Only loopback/TCP fixture traffic and `9.9.9.9` fixture sockets are used.
- A failed assertion stops the journey; no public activation or merge is part of acceptance.
