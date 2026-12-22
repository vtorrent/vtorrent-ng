#!/usr/bin/env bash
# Resolve a working Python 3 command into PYTHON when sourced by a script.
_is_python3() {
    "$1" -c 'import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)' >/dev/null 2>&1
}
if [[ -n "${PYTHON:-}" ]]; then
    if ! _is_python3 "$PYTHON"; then
        echo "error: PYTHON is not a working Python 3 interpreter: $PYTHON" >&2
        return 1
    fi
else
    for candidate in python3 python; do
        if command -v "$candidate" >/dev/null 2>&1 && _is_python3 "$candidate"; then
            PYTHON="$candidate"
            break
        fi
    done
    if [[ -z "${PYTHON:-}" ]]; then
        echo "error: Python 3 is required" >&2
        return 1
    fi
fi
