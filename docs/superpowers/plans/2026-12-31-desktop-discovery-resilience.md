# Desktop discovery resilience acceptance implementation plan

**Goal:** Prove packaged desktop failure and recovery paths through real UI journeys in an isolated namespace.

**Spec:** `docs/superpowers/specs/2026-12-31-desktop-discovery-resilience-design.md`

## Tasks

- [x] Extend fixture config with explicit scenarios, one-slot limit and crash threshold; expose session/rate/invalidation status fields.
- [x] Add missing, replace, expire, fallback, queue/restore, crash and withdrawal fixture behaviors while preserving default journeys.
- [x] Add WebDriver specs and extend the namespace launcher for all resilience journeys, including expected hard-kill failure handling.
- [x] Verify package build/verification, new journeys, existing journeys, Rust/UI suites, formatting, Clippy and ordinary builds.
- [ ] Obtain independent review, seal exact-commit evidence and publish unmerged to both remotes.
