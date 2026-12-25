#!/bin/sh
# Stands in for an agent CLI in tests: prints the recorded stream named in its arguments.
for arg in "$@"; do
    case "$arg" in *.jsonl) cat -- "$arg" ;; esac
done
