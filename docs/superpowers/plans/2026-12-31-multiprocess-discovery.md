# Multi-process isolated discovery proof plan

**Goal:** Demonstrate cross-process UDP authentication, metadata distribution, direct TCP transfer and settlement between two packaged desktop clients.

**Spec:** `docs/superpowers/specs/2026-12-31-multiprocess-discovery-design.md`

## Tasks

- [x] Extend fixture overlay transport enrollment for explicit remote peers and inbound connection generations.
- [x] Add coordinator/agent protocol, app agent server and remote discovery service backend with local queue and consent enforcement.
- [x] Add coordinator binary: enrollment, block synchronization, one metadata round, introduction flow, confirmation mining and status output.
- [x] Add two-process packaged launcher and concurrent WebDriver publisher/receiver specs; verify distinct PIDs, exact files and settlement.
- [ ] Run formatting, Clippy, affected suites, existing journeys, independent review, exact-commit seal and dual-remote publication.
