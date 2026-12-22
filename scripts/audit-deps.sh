#!/usr/bin/env bash
# Dependency audit for the release graph.
#
# Runs `cargo audit` against the reviewed release lockfile and additionally
# guards the one advisory we ignore, so the ignore cannot silently outlive the
# condition that justified it.
#
#   ./scripts/audit-deps.sh
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/ensure-release-lock.sh
source scripts/ensure-release-lock.sh

echo "== advisory scan (release/Cargo.lock) =="
cargo audit --file release/Cargo.lock

# RUSTSEC-2026-0620 is ignored in .cargo/audit.toml because curve25519-dalek
# 4.1.3's affected AVX-512 backend needs a nightly compiler and our only
# consumer is x25519-dalek's x-only path. If a second consumer appears — in
# particular ed25519-dalek, which the advisory says *is* affected — the ignore
# is no longer justified and this check fails.
echo "== consumer check for the ignored advisory =="
# Direct normal-dependency consumers only: --depth 1 lists the crates that
# depend on curve25519-dalek itself, not the whole workspace above them.
consumers=$(cargo tree --locked -i curve25519-dalek --edges normal --depth 1 --prefix none 2>/dev/null \
  | tail -n +2 | grep -oE '^[a-zA-Z0-9_-]+ v[0-9]+' | sort -u || true)
if [ -z "$consumers" ]; then
  echo "curve25519-dalek is no longer in the graph; drop the ignore from .cargo/audit.toml" >&2
  exit 1
fi
echo "$consumers"
if echo "$consumers" | grep -qv 'x25519-dalek'; then
  echo "error: curve25519-dalek has a consumer other than x25519-dalek." >&2
  echo "Re-evaluate RUSTSEC-2026-0620 before keeping the ignore." >&2
  exit 1
fi
if ! echo "$consumers" | grep -q 'x25519-dalek'; then
  echo "error: expected x25519-dalek as the only consumer." >&2
  exit 1
fi

echo "audit passed"
