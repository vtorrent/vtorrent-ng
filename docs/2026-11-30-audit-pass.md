# Audit pass — 2026-11-30

Evidence-first pass over the RC18 candidate and the release surface. Read-only; no code changed
except documentation corrections.

## Release surface

- Candidate `4372f46` (`v2.0.0-rc18`), daemon `39900f5e…`, byte-identical to the soaked RC15/RC16
  image.
- Window `review-rc15`, `2026-11-29T13:38:13Z` to `2026-12-06T13:38:13Z`, **3.6 hours elapsed**.
- Fleet: three nodes at height 209, identical tip `a593f6e78af0`, zero restarts.
- Prometheus at +3.6h: 426 samples per instance, 0 down, longest gap 30.0 s.

## What is healthy

- Workspace suite **1,597 passed**, UI **56 passed**, Clippy and formatting clean.
- No `TODO`, `FIXME`, `todo!()` or `unimplemented!()` in Rust or TypeScript.
- Every `.unwrap()` in the RPC handlers is inside a test module; none is on a request path.
- All 20 UI test files pass; every page except two handles its own errors, and those two delegate
  to a hook that does.
- Every user-facing action has an authorization gate: passphrase plus TOTP where enrolled, and the
  new governance and cold-stake paths follow the same rule.

## Findings

### 1. The release docs had drifted from the candidate (high, fixed)

The runbook and readiness checklist still named RC14, its commit, and `review-rc14`, which never
existed as a running window. Both now name RC18, `4372f46`, and `review-rc15`. `docs/release-candidate-rc18.md`
records the image, digest, window, and outstanding gates.

### 2. Documentation sprawl (medium, not fixed)

`docs/` holds 146 markdown files, 54 of them review or pass records. Several still describe
superseded candidates as if current. Each new reader, human or agent, has to work out which
document is authoritative.

Recommendation: add `docs/README.md` as an index with one line per document and one "current
candidate" banner, then archive superseded reviews under `docs/archive/`. Do not delete them; they
are the audit trail.

### 3. Release notes still describe the pre-feature build (medium, not fixed)

`docs/release-notes-v2.0.0.md` covers the beta.3-era build. It does not mention governance
activation, state rent, cold-stake recovery, authenticated DEX orders, or the security fixes from
RC5 through RC18. Publishing 2.0.0 with these notes would misdescribe the release.

Recommendation: rewrite them from the RC18 record, with an explicit "security fixes" section
listing the two Critical and four High findings and their fixes, and an "unsigned installers"
disclosure.

### 4. Unsigned macOS build is a real user-facing block (high, decision needed)

Gatekeeper rejects the DMG (`no usable signature`) until quarantine is cleared. This is not a code
defect, but it will stop ordinary users on macOS.

Recommendation: either an Apple Developer ID with notarization, or a documented bypass in the
install instructions. The current runbook does not mention either.

### 5. Windows installed-app journey still unrun (medium)

Linux and Intel macOS were exercised. Windows was built by CI but never installed and launched.

Recommendation: one smoke run on a Windows host: install, launch, confirm the window renders and
the version reads 2.0.0.

### 6. Soak coverage is regtest-fast (medium, accepted)

The window runs `--regtest-fast-stake`, producing blocks roughly every second rather than every
60 s. It proves availability and restart resilience, not mainnet cadence or real peer churn.

Recommendation: keep as accepted evidence, and state the limitation in the soak sign-off rather
than implying mainnet timing was exercised.

## Not found

No new Critical or High code defect surfaced in this pass. The previously accepted residuals
(filter-header trust, scan-progress loss on a long pass, eclipse stalling, proof-service inline
await, torrent path collisions on Windows, unsigned installers) remain as documented.

## Next action

Rewrite the 2.0.0 release notes from the RC18 record; that is the largest remaining gap between
the shipped software and the documents a user will read.
