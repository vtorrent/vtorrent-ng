# Documentation index

Start here. Each entry says what the document is for and whether it is current.

## Current release

| Document | Purpose |
|---|---|
| `release-candidate-rc23.md` | The candidate being shipped: SHA, image, digest, soak window, outstanding gates. **Authoritative for release identity.** |
| `release-runbook.md` | The ordered procedure for cutting a release: freeze, prove the image, confirm the window, tag, publish, verify. |
| `mainnet-launch-runbook.md` | Launch-day procedure for the network itself. |
| `release-signing.md` | Checksums and minisign signing; currently unsigned. |
| `post-quantum-migration.md` | Quantum exposure, measured ML-DSA costs, and the staged migration plan. |
| `pq-handover-2026-12-04.md` | Start here for the PQ work: branch, stash, blocker, failing tests, environment traps. |
| `mainnet-readiness.md` | Checklist of every gate, with evidence. |
| `release-notes-v2.0.0.md` | User-facing notes for 2.0.0, including known limitations. |
| `soak-log.md` | Every soak window and its sign-off. |
| `consensus-parameters.md` | Frozen consensus values, including the launch-time floor. |

## Security and review records

| Document | Purpose |
|---|---|
| `2026-11-26_ai-security-review-4ce7d31.md` | The adversarial review that produced the Critical and High findings, plus the disposition of each. |
| `security-review-cover-note.md`, `security-review-request-2026-10-27.md` | The package for an independent human reviewer. |
| `2026-11-30-audit-pass.md` | Latest readiness audit. |
| `frontier-review-2026-10-23.md`, `2026-10-29_codebase-wide-review.md` | Earlier whole-tree reviews. |

## Operations

| Document | Purpose |
|---|---|
| `oncall-runbook.md` | Restart, reorg, ban, and recovery procedures. |
| `backup-policy.md` | Seed node backups and genesis archival. |
| `dns-seeds.md` | DNS seed deployment. |
| `release-signing.md` | Signing process, currently unused. |
| `macos-remote-screenshots.md`, `macos-ui-automation-findings.md` | Driving the macOS test host over SSH and VNC. |

## Design records

Design documents live beside the feature they describe and are not listed exhaustively here:
`governance-*.md`, `state-rent-*.md`, `cold-staking-p2cs-design.md`, `atomic-swap-protocol.md`,
`incentive-*.md`, `torrent-adoption.md`, `totp-replay.md`, `network-upgrade-design.md`,
`parallel-fetch-design.md`, and the `superpowers/specs/` and `superpowers/plans/` trees.

## Superseded material

The pass records `2026-11-*_ai-supplementary-review-pass*.md` and `handoff-2026-11-25-pass15.md`
describe earlier candidates. They are the audit trail and should not be read as current. When a
pass is superseded, add a line at the top saying so rather than deleting it.

## Point-in-time records

Files dated `2026-11-29-*` and `2026-11-30-*` record what was observed on that date: the fault
injection pass, the macOS journey, the macOS UI review, and the audit. They are evidence, not
instructions.
