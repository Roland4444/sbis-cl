#!/usr/bin/env bash
# Compatibility entry point. Keep relative arguments relative to caller.
exec bash "$(dirname -- "${BASH_SOURCE[0]}")/run-pdf-test.sh" "$@"
