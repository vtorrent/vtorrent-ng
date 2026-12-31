# Installed desktop discovery acceptance implementation plan

**Goal:** Run the real packaged Linux desktop UI through publisher and receiver discovery journeys using private synthetic fixture peers.

**Spec:** `docs/superpowers/specs/2026-12-31-installed-discovery-acceptance-design.md`

## Tasks

- [x] Add a discovery-lab helper that builds a trackerless single-file metainfo fixture.
- [x] Add the `e2e-discovery-fixture` Tauri feature, private fixture config validation and lifecycle hooks in `start_node`/`shutdown_node`.
- [x] Implement receiver and publisher fixture scenarios with private status output, shared-chain block persistence, seeded data, consent and settlement helpers.
- [x] Add WebDriver receiver stage-one, receiver stage-two restart and publisher specs, plus a configurable application path in `wdio.conf.js`.
- [x] Add `scripts/desktop-discovery-e2e.sh`: build a feature-enabled `.deb`, verify its metadata, extract it into a private directory and run all journeys inside an isolated Linux network namespace.
- [ ] Verify formatting, Clippy, affected Rust tests, frontend tests/typecheck/lint, ordinary builds, the new packaged journeys and existing isolated journeys.
- [ ] Obtain independent review, seal evidence and publish the unmerged branch to both remotes.

Development debugging found and fixed the fixture's initial IPv6 route false positive, a double chain-lock deadlock after mining the first listing, and WebKitGTK text/driver readiness issues. Stage one paused at 49,152 bytes; stage two settled 24,414 base units with the same session; the publisher served the exact file and reseeded.
