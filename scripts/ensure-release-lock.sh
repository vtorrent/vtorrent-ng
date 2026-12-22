#!/usr/bin/env bash
# Ensure the root Cargo.lock exists and matches the reviewed release lockfile.
_ensure_lock_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ ! -f "$_ensure_lock_root/Cargo.lock" ]]; then
    cp "$_ensure_lock_root/release/Cargo.lock" "$_ensure_lock_root/Cargo.lock"
fi
if ! cmp -s "$_ensure_lock_root/release/Cargo.lock" "$_ensure_lock_root/Cargo.lock"; then
    echo "error: Cargo.lock differs from release/Cargo.lock; review the diff before building" >&2
    return 1
fi
