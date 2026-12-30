#!/usr/bin/env bash
# Prints a chain spec in the raw format. Zombienet needs a command for this, and the collator binary
# no longer has one. Arguments other than the path of the spec are ignored.
out=$(mktemp)
chain-spec-builder -c "$out" convert-to-raw "$1" >/dev/null && cat "$out"
