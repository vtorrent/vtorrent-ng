# Release runbook

The ordered procedure for cutting a vTorrent release. Policy and gates live in
`docs/mainnet-readiness.md`; this file is the sequence of commands an operator
runs, and what to check between them.

Written 2026-12-03 against the RC23 cycle.

**Dry run, 2026-12-03.** The tag path was exercised end to end with a throwaway
tag: all four desktop builds passed (Linux, both macOS targets, Windows), the
frontend preflight ran on every platform, and the workflow produced a draft
release with `Cargo.lock` and the five installers. The tag and draft were then
deleted. Two findings came out of it and are fixed: `pnpm audit` rejected the
frontend over react-router advisories, and it ran only in the tag-gated job.
The rest of this document has not been executed against a real release.

---

## 0. Preconditions

Do not start until all of these are true. Each has a written owner elsewhere.

- [ ] `docs/mainnet-readiness.md` gates are green except items explicitly waived.
- [ ] The candidate record (`docs/release-candidate-rcNN.md`) names the SHA, the
      toolchain, the daemon digest, the image id, and the soak window.
- [ ] The soak window for **the exact image being shipped** has run 168 hours.
      A window on a different daemon digest does not count, even if the source
      is identical — see `docs/toolchain-192-binary-identity.md`.
- [ ] Every decision that cannot be re-derived from the repo is written down:
      signing, independent review, platform coverage.

## 1. Freeze the tree

```bash
cd /home/pnoch/Development/vtorrent-ng
git status --porcelain          # must be empty: modified and untracked both block
git log --oneline -1            # record this SHA; it is the release SHA
```

- [ ] Working tree clean. `scripts/release-check.sh` exits before running
      anything if any tracked file is modified or any untracked path exists.
      Move the known scratch dirs (`checkpoint.md`, `graft/`, `research/`) out
      of the tree. `ALLOW_DIRTY=1` exists for local iteration, not for release.
- [ ] CI on that SHA is green: `gh run list --branch main --limit 1`.
- [ ] `scripts/check-toolchain-consistency.sh` passes.

From here, no commit may touch `vtorrent-node`, `vtorrent-core`,
`vtorrent-store`, `vtorrent-p2p`, `vtorrent-rpc/src/server.rs`, or
`vtorrent-daemon`. Any such change invalidates step 2 and restarts step 4.

## 2. Prove the image matches the window

```bash
W=/mnt/temp/opencode-builds
E=/mnt/temp/vtorrent-ng-evidence/final
mkdir -p "$E" "$W/final"
# git archive, not the working tree: the build context is then exactly what is
# committed, with no stray files, and 16 MB instead of gigabytes.
git archive --format=tar HEAD | tar -xf - -C "$W/final"
tar -cf "$W/final.tar" -C "$W/final" .

docker build --no-cache -f docker/Dockerfile -t vtorrent/node:final \
  - < "$W/final.tar" 2>&1 | tee "$E/docker-build.log"
docker image inspect vtorrent/node:final --format '{{.Id}}' | tee "$E/image-id.txt"
docker run --rm --network none --entrypoint sha256sum \
  vtorrent/node:final /usr/local/bin/vtorrent-daemon | tee "$E/daemon.sha256"
```

- [ ] `daemon.sha256` **equals** the digest recorded in the soak fleet's
      `deployment.txt`.
- [ ] If it does not match, stop. Either the tree changed or the build is not
      reproducible; both invalidate the window.

## 3. Confirm the window

```bash
SOAK=review-rcNN                       # the fleet that ran the window
E=/mnt/temp/vtorrent-ng-evidence/${SOAK#review-}
SOAK_NAME=$SOAK SOAK_RPC_BASE=<base> \
SOAK_API_KEY_FILE=target/$SOAK-secrets/api-key \
SOAK_EVIDENCE=$E SOAK_WINDOW_START=$(cat $E/window-start) \
PROM_URL=http://127.0.0.1:<prom-port> \
  scripts/soak-observe-candidate.sh
```

- [ ] Elapsed ≥ 168 h, and `window-end` has passed.
- [ ] Every node on one tip; 3/3 Prometheus targets up; zero down samples;
      zero gaps; zero restarts; zero errors across the window.
- [ ] The observation exits 0. A non-zero exit is a blocker, not a warning.

Run the sign-off report and keep its output with the release evidence.

## 4. Update the records

- [ ] `docs/release-candidate-rcNN.md`: outstanding items resolved or carried
      with a written decision.
- [ ] `docs/release-notes-v2.0.0.md`: status line names this SHA, image, daemon
      digest and window end.
- [ ] `docs/mainnet-readiness.md`: tick the gates this release satisfies.
- [ ] Commit these, and record the resulting SHA. **That** commit is what gets
      tagged; if any of these changes touched the daemon, return to step 2.

## 5. Tag

```bash
git tag -a v2.0.0 -m "vTorrent 2.0.0"
git push origin v2.0.0
```

- [ ] The tag commit is on `main` (`release-checksums.yml` enforces this).
- [ ] **Never re-point a tag.** Bench-gate resolves its baseline from
      `github.event.before`; on a force-updated annotated tag that is the old tag
      object, which a shallow clone does not contain, and the gate fails with
      `invalid reference`. A newly created tag falls back to `HEAD^` and works.
- [ ] `.github/workflows/build.yml` runs the desktop matrix on the tag and
      creates a **draft** release (`releaseDraft: true`). It does not publish.

Watch the run:

```bash
gh run list --limit 3          # --branch takes branches, not tags
```

## 6. Review the draft, then publish

- [ ] Draft contains the expected assets: macOS (Intel + Apple Silicon) DMG,
      Windows NSIS `.exe`, Linux `.deb` and `.AppImage`, plus `Cargo.lock`.
- [ ] Release notes in the draft match `docs/release-notes-v2.0.0.md`.
- [ ] `./scripts/audit-deps.sh` passes. `scripts/release-check.sh` runs it by
      default; `RUN_AUDIT=0` is only for an unreachable advisory database, and
      the skipped audit must be run separately before publishing.
- [ ] Before packaging, `./scripts/check-frontend-dist.sh` passes. It fails if
      `vtorrent-ui/dist` is missing, older than any source file, or still
      contains sourcemaps — the failure mode is a bundle built around a stale
      frontend, which nothing else would catch. The one-step path,
      `./scripts/package-desktop.sh`, rebuilds the frontend first, runs this
      check, restages the locked torrent tools with target/mode/hash
      verification, builds the `.deb`, verifies package version/architecture,
      AppStream metadata, all three executable tools and their staged hashes,
      and prints the package SHA-256 and size. AppImage AppStream metadata is
      validated from the extracted bundle, and the desktop workflow verifies
      both Linux package contents after building.
- [ ] Install at least one artifact from the draft and launch it before
      publishing.

Publish the draft in the GitHub UI. Publishing triggers
`.github/workflows/release-checksums.yml`, which:

1. verifies the tag is an ancestor of `main`;
2. generates and verifies `SHA256SUMS`;
3. signs it **only if** `MINISIGN_SECRET_KEY` is configured.

## 7. Verify as a user

```bash
gh release download v2.0.0 --dir ./release-assets
scripts/verify-release.sh ./release-assets
# With signing enabled:
scripts/verify-release.sh ./release-assets release/minisign.pub --require-signature
```

- [ ] `SHA256SUMS` covers every attached asset (the script fails if an asset is
      unlisted).
- [ ] If `SHA256SUMS.minisig` is expected, it is present and verifies.

## 8. Known gaps in the current setup

These are real, and the release notes must not imply otherwise.

| Gap | State | Consequence |
|---|---|---|
| **Releases are unsigned** | `MINISIGN_SECRET_KEY` unset, `release/minisign.pub` not committed | `SHA256SUMS` gives integrity only; anyone who can replace an asset can replace the checksum |
| ~~No `release` environment~~ | **Configured 2026-12-03**: `release` accepts deployments only from tags matching `v*`, with admin bypass disabled | The guard described in `docs/release-signing.md` is now in force. It restricts *when* the checksum job may run; it does not add human approval |
| **Desktop builds unsigned** | No Apple Developer ID, no Windows code-signing cert | macOS Gatekeeper blocks the DMG until quarantine is cleared; Windows SmartScreen warns |
| **Windows journey unverified** | Never run on a Windows host | The installer is built but its end-to-end behaviour is unproven |
| **Independent review** | Waived for this release | Recorded as waived, not passed |

## 9. Abort criteria

Stop and do not publish if any of these is true:

- the rebuilt daemon digest differs from the soaked one;
- the observation reports any down sample, gap, restart, or error;
- the window is shorter than 168 hours, or the fleet's start time is later than
  the recorded `window-start` (the observation now enforces this);
- the tag is not on `main`, or CI on the tagged SHA is not green;
- an expected asset is missing from the draft release.

## 10. After publishing

- [ ] Attach or link the soak evidence directory.
- [ ] Update `docs/soak-log.md` with the sign-off block.
- [ ] Announce, stating plainly that the installers are unsigned.
- [ ] Open the next cycle's first task from `docs/mainnet-readiness.md`.
