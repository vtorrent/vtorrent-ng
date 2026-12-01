#!/usr/bin/env bash
# Fail if the release toolchain drifts between the three places that pin it.
#
# The 1.90/1.92 mismatch happened because docker/Dockerfile moved to 1.92 while
# rust-toolchain.toml and CI stayed on 1.90. Nothing noticed, and the soak image
# silently stopped covering the release image. This check makes that impossible.
#
#   ./scripts/check-toolchain-consistency.sh
set -euo pipefail

cd "$(dirname "$0")/.."

# Compare at major.minor: the Dockerfile tags `rust:1.92-slim` while the
# toolchain file may name a patch (`1.92.0`). They are the same channel.
minor() { printf '%s\n' "$1" | cut -d. -f1,2; }

toml_version=$(sed -n 's/^channel *= *"\([0-9][0-9.]*\)".*/\1/p' rust-toolchain.toml | head -1)
if [ -z "$toml_version" ]; then
    echo "error: rust-toolchain.toml has no numeric channel" >&2
    exit 1
fi

docker_version=$(sed -n 's/^FROM rust:\([0-9][0-9.]*\)-.*/\1/p' docker/Dockerfile | head -1)
if [ -z "$docker_version" ]; then
    echo "error: docker/Dockerfile does not pin a numeric rust base image" >&2
    exit 1
fi

# Every workflow pin except the audit tool, which is deliberately built on
# stable because it is not part of the shipped graph.
mapfile -t ci_versions < <(
    grep -A3 'dtolnay/rust-toolchain' .github/workflows/build.yml \
        | sed -n 's/^ *toolchain: *"\{0,1\}\([0-9][0-9.]*\)"\{0,1\}.*/\1/p' \
        | sort -u
)

echo "rust-toolchain.toml : $toml_version"
echo "docker/Dockerfile   : $docker_version"
echo "ci workflow pins    : ${ci_versions[*]:-none}"

status=0
if [ "$(minor "$toml_version")" != "$(minor "$docker_version")" ]; then
    echo "error: rust-toolchain.toml ($toml_version) != Dockerfile ($docker_version)" >&2
    status=1
fi
for version in "${ci_versions[@]}"; do
    if [ "$(minor "$version")" != "$(minor "$toml_version")" ]; then
        echo "error: CI pins $version but the release toolchain is $toml_version" >&2
        status=1
    fi
done

exit "$status"
