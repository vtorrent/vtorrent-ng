# Release runbook

This is the ordered procedure for a future approved vTorrent release. It does
not select a candidate or authorize a tag. Mainnet is on hold; read the
[release decision](mainnet-readiness.md#release-decision) first and use this
runbook only after the maintainer records approval for a specific candidate.

Policy and gates live in `docs/mainnet-readiness.md`. A historical path dry
run on 2026-12-03 used a throwaway tag: the desktop matrix, frontend preflight,
and draft asset upload worked, and the two findings from that run were fixed.
The document has not been exercised against a real release.

## 0. Preconditions

Do not start until all are true and have written owners:

- [ ] The current [release decision](mainnet-readiness.md#release-decision)
      and checklist gates are approved and resolved. A checked item for an
      older build is not approval for this candidate.
- [ ] A candidate record names the source SHA and tree, toolchain, reviewed
      lockfile, daemon digest, `btc-state-stage` digest, platform, entrypoint,
      image tag, and soak window. Keep the soak fleet's local image ID and
      per-node start times.
- [ ] The exact candidate image completed a fresh 168-hour soak with the
      continuous checks below. An early `DRY RUN PASS` is not sign-off, and a
      window on a different binary digest does not cover the selected image.
      Use the supporting evidence only under the documented provenance rules.
- [ ] Every decision that cannot be derived from the repository is recorded:
      signing and key custody, security review and findings, platform checks,
      swap approval, and the maintainer's release approval.
- [ ] The selected tree contains the reviewed `release/Cargo.lock` and the
      reviewed `tools/torrent-tools/Cargo.lock`. Confirm the root `Cargo.lock`
      matches `release/Cargo.lock`; the root file is ignored by Git.

## 1. Freeze the approved tree

Run from the checkout for the approved candidate and record the exact commit
and tree. This must be the commit covered by the review and soak, or a
later docs-only commit reviewed under the artifact-identity rule in the
[release decision](mainnet-readiness.md#release-decision).

```bash
git status --porcelain          # must be empty: modified and untracked both block
git log -1 --format='%H %T %s'  # record the commit and tree
scripts/check-toolchain-consistency.sh
cp release/Cargo.lock Cargo.lock
cmp -s release/Cargo.lock Cargo.lock
```

- [ ] Working tree clean. `scripts/release-check.sh` exits before running
      checks if any tracked file is modified or any untracked path exists.
      `ALLOW_DIRTY=1` is for local iteration only.
- [ ] CI is green on the exact commit, not merely on a branch tip. Record the
      workflow run ID. `gh run list --commit "$(git rev-parse HEAD)" --limit 1`
      can locate it.
- [ ] Toolchain consistency passes and the selected commit is on `main`
      (or the approved release branch) before the tag is created.
- [ ] Record the SHA-256 of `release/Cargo.lock`,
      `tools/torrent-tools/Cargo.lock`, and the source tree. Do not update
      either lock for a release without reviewing and re-testing the change.

After this point, a commit touching the shipping daemon or another binary
invalidates the matching image and soak evidence. Return to the candidate
selection and fresh-window steps. Documentation-only commits require review
of the exact tag commit and proof that the binaries are unchanged.

## 2. Prove the image matches the window

Build from a clean export of the exact approved commit, not from an arbitrary
working tree. The Dockerfile copies `release/Cargo.lock` to the build's
`Cargo.lock` and builds with `--locked`.

```bash
W=/mnt/temp/opencode-builds
E=/mnt/temp/vtorrent-ng-evidence/final
mkdir -p "$E" "$W/final"
git archive --format=tar HEAD | tar -xf - -C "$W/final"
tar -cf "$W/final.tar" -C "$W/final" .

docker build --no-cache -f docker/Dockerfile -t vtorrent/node:final \
  - < "$W/final.tar" 2>&1 | tee "$E/docker-build.log"
docker image inspect vtorrent/node:final --format '{{.Id}}' | tee "$E/image-id.txt"
docker run --rm --network none --entrypoint sha256sum \
  vtorrent/node:final /usr/local/bin/vtorrent-daemon /usr/local/bin/btc-state-stage \
  | tee "$E/binary-sha256.txt"
```

Use `scripts/verify-release-image.sh` with both expected values. Do not run it
with only one expected digest; the script enforces a value only when that
value is supplied.

```bash
EXPECTED_DAEMON_SHA256="<recorded-daemon-sha256>" \
EXPECTED_BTC_STAGE_SHA256="<recorded-btc-state-stage-sha256>" \
  scripts/verify-release-image.sh vtorrent/node:final | tee "$E/verify-release-image.txt"
```

- [ ] The image has the expected `linux` platform, entrypoint, and both
      binary SHA-256 digests. The script prints the Docker image ID as
      informational because image IDs are not stable across image stores.
- [ ] Compare the rebuilt daemon and `btc-state-stage` digests with the
      fleet's recorded values and both source/deployment records. If either
      digest differs, stop. The tree changed, the build is not reproducible,
      or the window covers a different artifact.
- [ ] The finalizer separately checks each fleet container's local image ID
      against the local image and checks that each container started at or
      before `SOAK_WINDOW_START`. Do not equate that local check with
      cross-store image IDs.
- [ ] Confirm the release archive contains the expected binaries and that
      `genesis_snapshot.bin` is archived with a recorded checksum for the
      backup policy; it is not implied by an installer hash.

## 3. Confirm the window

The window must cover the exact approved image and have continuous evidence.
Use an explicit `PROM_URL` for that fleet; the finalizer requires it rather
than guessing from another fleet's Prometheus. The observer requires the same
fleet settings and a window start already covered by the containers.

```bash
export SOAK_NAME="<fleet-name>"
export SOAK_RPC_BASE="<rpc-base-port>"
export SOAK_API_KEY_FILE="<path-to-api-key-file>"
export SOAK_EVIDENCE="<evidence-directory>"
export SOAK_WINDOW_START="<window-start-epoch>"
export SOAK_IMAGE="<image-tag>"
export PROM_URL="http://127.0.0.1:<prom-port>"
scripts/soak-observe-candidate.sh
```

The observer reads all three nodes, checks that each started before the
window, requires authentication for RPC, checks restarts and BTC health, and
queries the fleet Prometheus for each node's coverage. It allows at most
**5%** missing Prometheus samples per instance and rejects any down sample or
failed node check. The first startup grace is 300 seconds. The finalizer
also rejects a stale last observation. Keep the raw per-node scrape history;
a summary cannot replace it.

Run the finalizer only after the required 168 hours (`604800` seconds) have
completed and the final observation is fresh:

```bash
SOAK_NAME="$SOAK_NAME" \
SOAK_RPC_BASE="$SOAK_RPC_BASE" \
SOAK_API_KEY_FILE="$SOAK_API_KEY_FILE" \
SOAK_EVIDENCE="$SOAK_EVIDENCE" \
SOAK_WINDOW_START="$SOAK_WINDOW_START" \
SOAK_IMAGE="$SOAK_IMAGE" \
PROM_URL="$PROM_URL" \
EXPECTED_DAEMON_SHA256="<recorded-daemon-sha256>" \
EXPECTED_BTC_STAGE_SHA256="<recorded-btc-state-stage-sha256>" \
  scripts/soak-finalize.sh
```

- [ ] Elapsed time is at least `604800` seconds (168 hours). The default
      minimum is `150` recorded observations, the longest observation gap
      must be at most two hours, and the last observation must be no more
      than two hours old. The finalizer checks all three containers have
      zero restarts, started no later than the window start, run the expected
      local image ID, and pass image content verification. **Both expected
      digest variables are mandatory for a valid sign-off.** `soak-finalize.sh`
      only compares a supplied expected digest; if either
      `EXPECTED_DAEMON_SHA256` or `EXPECTED_BTC_STAGE_SHA256` is missing or
      does not match the recorded image, do not accept a PASS report.
- [ ] Every recorded failure finding is absent. The finalizer counts earlier
      hourly failure findings, so a later healthy observation cannot hide an
      unhealthy hour.
- [ ] The finalizer exits zero and writes `signoff.md` with **PASS**. A
      non-zero exit is a blocker, not a warning. Keep the output and the
      final observation with the release evidence.
- [ ] For an early dry run only, `SOAK_ALLOW_EARLY=1` and
      `SOAK_MIN_OBSERVATIONS=0` cause the tool to write `signoff-dry-run.md`.
      It tests the current checks but is not a soak sign-off and must never
      be treated as release approval.

## 4. Update the candidate records

- [ ] Record the exact source, tree, lock hashes, binary hashes, image tag,
      platform, entrypoint, fleet, window, observations, and final report in
      the selected candidate record. Resolve every outstanding item or carry
      it with the maintainer's written decision.
- [ ] Update the draft release notes: status, source, assets, checksums,
      window, security review, signing status, and known limits. Do not
      describe a retired build or a planned window as current.
- [ ] Update `docs/mainnet-readiness.md` only for gates actually satisfied
      by this candidate. Append the dated result to `docs/soak-log.md`;
      do not rewrite earlier records.
- [ ] Commit only the intended records and get the exact resulting SHA
      reviewed. If any commit changed a binary, return to step 2 and repeat
      the window or apply a documented, reviewed supporting-evidence rule.

## 5. Create the approved tag

Only after the maintainer approves the exact commit and the release records
are updated:

```bash
TAG="<approved-tag>"
git tag -a "$TAG" -m "vTorrent ${TAG#v}"
git push origin "$TAG"
```

- [ ] The tag commit is on `main`. The checksum workflow rejects a tag whose
      commit is not an ancestor of `main`.
- [ ] Never re-point a tag. The benchmark gate resolves its baseline from
      `github.event.before`; a force-updated annotated tag can make that gate
      fail with `invalid reference`. Create a new tag instead of moving one.
- [ ] Pushing a `v*` tag runs `.github/workflows/build.yml`; the desktop
      matrix creates a **draft** release (`releaseDraft: true`) and does not
      publish it. Do not dispatch the workflow from `main`: `tauri-action`
      uses `github.ref_name` and would create a draft named `main`.
- [ ] Confirm all four desktop jobs, frontend checks, Rust suites, audit,
      image build, and asset upload pass on that tag. Use
      `gh run list --limit 3` to find the run; `--branch` takes a branch, not a
      tag.

## 6. Review the draft, then publish

- [ ] The draft contains the expected assets: both macOS **DMG** files
      (Intel and Apple Silicon), the Windows **NSIS** `.exe`, the Linux `.deb`
      and `.AppImage`, and `Cargo.lock`. For a 2.0.0 release the expected names
      are `vTorrent_2.0.0_aarch64.dmg`, `vTorrent_2.0.0_x64.dmg`,
      `vTorrent_2.0.0_x64-setup.exe`, `vTorrent_2.0.0_amd64.deb`,
      `vTorrent_2.0.0_amd64.AppImage`, and `Cargo.lock`; adapt the version for
      an approved future release. Record whether the backup policy's
      `genesis_snapshot.bin` copy and checksum are present as well. Check the
      asset names explicitly; a checksum manifest does not prove that every
      installer was uploaded.
- [ ] Draft release notes match the approved notes and state the signing
      status and any limitations accurately.
- [ ] `scripts/audit-deps.sh` passes for the release lock. `RUN_AUDIT=0` is
      only for an unreachable advisory database; run the audit separately
      before publishing if it was skipped. Confirm `cargo audit` for the
      torrent-tools lock as well.
- [ ] `scripts/check-frontend-dist.sh` passes before packaging. It rejects a
      missing, stale, or sourcemap-containing `vtorrent-ui/dist`.
      `scripts/package-desktop.sh` rebuilds the frontend, stages the locked
      torrent tools, builds the `.deb`, verifies metadata and executable hashes,
      and prints the package SHA-256 and size. The desktop workflow also
      verifies Linux package contents.
- [ ] Install at least one artifact from the draft and launch it on the named
      platform before publishing.

Publishing the draft triggers `.github/workflows/release-checksums.yml`,
which runs in the protected `release` environment, rejects a tag not on
`main`, generates and verifies `SHA256SUMS`, and signs it only when
`MINISIGN_SECRET_KEY` is configured and the signing conditions are met. A
published checksum is integrity evidence, not proof of which job built an
installer. Attach only assets produced by the same tagged workflow run and
record its run ID.

## 7. Verify as a user

```bash
TAG="<approved-tag>"
gh release download "$TAG" --dir ./release-assets
scripts/verify-release.sh ./release-assets
# If signing is enabled and the public key is published:
scripts/verify-release.sh ./release-assets release/minisign.pub --require-signature
```

- [ ] `SHA256SUMS` lists every attached asset and every listed file exists.
      The script fails on an unlisted or missing file.
- [ ] If signing is required, `SHA256SUMS.minisig` is present and verifies
      against `release/minisign.pub`. If the release is unsigned, the notes
      say so rather than implying provenance.
- [ ] Validate the draft or published installer on the stated platform and
      record the artifact checksum. Do not infer platform approval from a
      successful CI build.

## 8. Signing and release decisions

The repository tracks no `release/minisign.pub`, so repository contents alone
cannot show whether the release environment has `MINISIGN_SECRET_KEY` or
whether `VTR_REQUIRE_SIGNING=1` is set. The workflow behavior is defined in
[docs/release-signing.md](release-signing.md): if the public key is tracked or
signing is required, a missing secret fails; otherwise the workflow may
publish unsigned checksums. Confirm the actual environment and record the
decision. Apple code signing and notarization and Windows Authenticode are
separate operator tasks.

The release notes must disclose unsigned artifacts, the exact security-review
scope, and the limits of the 2.0.0 independent-human-review waiver. A waiver
is not a passed human audit.

## 9. Abort criteria

Stop and do not publish if any of these is true:

- the rebuilt daemon or `btc-state-stage` digest differs from the recorded
  image or window;
- either expected binary digest is missing, unverified, or not compared with
  the recorded soak image values;
- the observation reports a down sample, a failed node check, a restart, or
  any recorded failure finding;
- the window is shorter than 168 hours, has fewer than 150 observations, has
  an observation gap over two hours, or has a stale last observation;
- the fleet image ID, platform, entrypoint, or start time does not match;
- the tag is not on `main`, CI on the tagged SHA is not green, or a required
  review or approval is missing;
- an expected asset is missing from the draft, an asset is unsigned without a
  recorded unsigned decision, or a checksum mismatch occurs.

## 10. After publishing

- [ ] Attach or link the soak evidence directory and record the published
      workflow run ID, both binary digests, and release asset checksums.
- [ ] Append the sign-off and publication result to `docs/soak-log.md`; do
      not rewrite historical entries.
- [ ] Announce only if the maintainer approved publication, stating the
      signing status and limitations plainly.
- [ ] Open the next work item from `docs/mainnet-readiness.md` and keep the
      post-launch checkpoint, backup, monitoring, and incident obligations
      visible.
