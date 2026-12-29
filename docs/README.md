# Documentation index

Start here. Each entry says what the document is for and whether it is current.

## Release status and procedures

**Mainnet is on hold.** Start with the [release decision](mainnet-readiness.md#release-decision).
No replacement for the [retired December candidate](release-candidate-final.md)
has a counted window in these records.

| Document | Purpose |
|---|---|
| [Readiness checklist](mainnet-readiness.md) | Open gates, decisions, and the evidence for completed checks. |
| [Testnet vision](testnet-vision.md) | Product goals, release sequence, and acceptance criteria. |
| [Public testnet](public-testnet.md) | Existing test infrastructure and dated client checks. |
| [Release runbook](release-runbook.md) | Verify a future approved candidate, its window, and its release assets. |
| [Mainnet launch runbook](mainnet-launch-runbook.md) | Network procedure after separate launch approval. |
| [Release signing](release-signing.md) | Checksum signatures, installer signing, and verification. |
| [Post-quantum migration](post-quantum-migration.md) | Implemented rules, remaining exposure, and measured ML-DSA costs. |
| [Draft 2.0.0 notes](release-notes-v2.0.0.md) | Historical build results and disclosures to update before publication. |
| [Soak log](soak-log.md) | Dated observations, retirements, and sign-offs. |
| [Consensus parameters](consensus-parameters.md) | Frozen values, genesis verification, and the production timestamp floor. |

## Security and review records

| Document | Purpose |
|---|---|
| `2026-11-26_ai-security-review-4ce7d31.md` | The adversarial review that produced the Critical and High findings, plus the disposition of each. |
| [2.0.0 review policy](release-candidate-rc4.md#review-policy-for-200) | Exact-source review and the limits of the human review waiver. |
| `security-review-cover-note.md`, `security-review-request-2026-10-27.md` | Historical review scope. The RC14 target is obsolete. |
| `2026-11-30-audit-pass.md` | Readiness audit of RC18. |
| `frontier-review-2026-10-23.md`, `2026-10-29_codebase-wide-review.md` | Earlier whole-tree reviews. |

## Operations

| Document | Purpose |
|---|---|
| `oncall-runbook.md` | Restart, reorg, ban, and recovery procedures. |
| `backup-policy.md` | Seed node backups and genesis archival. |
| `dns-seeds.md` | DNS seed deployment. |
| `macos-remote-screenshots.md`, `macos-ui-automation-findings.md` | Driving the macOS test host over SSH and VNC. |

## Design records

Design documents live beside the feature they describe and are not listed exhaustively here:
`governance-*.md`, `state-rent-*.md`, `cold-staking-p2cs-design.md`, `atomic-swap-protocol.md`,
`incentive-*.md`, `torrent-adoption.md`, `totp-replay.md`, `network-upgrade-design.md`,
`parallel-fetch-design.md`, and the `superpowers/specs/` and `superpowers/plans/` trees.

## Superseded material

The numbered `release-candidate-rc*.md` reports and the December 4 PQ handover
describe earlier builds. [RC23](release-candidate-rc23.md) covers the ECDSA
baseline only. The file named `release-candidate-final.md` records `bf0c6800`,
[retired on December 14](soak-log.md#2026-12-14-retirement-of-release-bf0c6800).
Do not use these reports to select a release, finalize a window, or create a tag.

The pass records `2026-11-*_ai-supplementary-review-pass*.md` and `handoff-2026-11-25-pass15.md`
describe earlier candidates. They are the audit trail and should not be read as current. When a
pass is superseded, add a line at the top saying so rather than deleting it.

## Point-in-time records

Files dated `2026-11-29-*` and `2026-11-30-*` record what was observed on that date: the fault
injection pass, the macOS journey, the macOS UI review, and the audit. They are evidence, not
instructions.
