#!/usr/bin/env bash
# Resolve a working Python 3 command into PYTHON when sourced by a script.
if [[ -n "${PYTHON:-}" ]]; then
    if ! "$PYTHON" --version >/dev/null 2>&1; then
        echo "error: PYTHON is set but not usable: $PYTHON" >&2
        return 1
    fi
else
    for candidate in python3 python; do
        if command -v "$candidate" >/dev/null 2>&1 && "$candidate" --version >/dev/null 2>&1; then
            PYTHON="$candidate"
            break
        fi
    done
    if [[ -z "${PYTHON:-}" ]]; then
        echo "error: Python 3 is required" >&2
        return 1
    fi
fi
