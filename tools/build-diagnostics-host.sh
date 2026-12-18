#!/usr/bin/env bash
# Build the independent optional host module, not a PS5 PRX.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
mkdir -p target/release
tmp="$(mktemp target/release/.monkey-diagnostics.XXXXXXXX)"
trap 'rm -f -- "$tmp"' EXIT
"${HOST_CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror -fPIC -shared \
    modules/diagnostics.c -o "$tmp"
mv -f -- "$tmp" target/release/monkey-diagnostics.so
printf 'Optional host module: %s\n' "$PWD/target/release/monkey-diagnostics.so"
