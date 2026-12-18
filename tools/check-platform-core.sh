#!/usr/bin/env bash
# Compile-check and generate portable FreeBSD library and collector object code.
# This is not a PS5 executable build, ABI validation, package or deployment.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
target=x86_64-unknown-freebsd
if (( $# != 0 )); then
    printf 'Usage: bash tools/check-platform-core.sh\n' >&2
    exit 2
fi
bash tools/prepare-platform-build.sh
printf '\n=== Target C compiler (zstd-sys) ===\n'
# Use only explicitly supplied target tools; never silently use the Linux
# compiler or assume that a particular SDK wrapper has a compatible ABI.
cc="${CC_x86_64_unknown_freebsd:-}"
ar="${AR_x86_64_unknown_freebsd:-}"
if [[ -z "$cc" || -z "$ar" ]]; then
    printf '%s\n' 'Set CC_x86_64_unknown_freebsd and AR_x86_64_unknown_freebsd to the verified target compiler and archiver (absolute executable paths).' >&2
    printf '%s\n' 'If required, set CFLAGS_x86_64_unknown_freebsd to the matching target/sysroot flags.' >&2
    exit 2
fi
for tool in "$cc" "$ar"; do
    if [[ "$tool" != /* || ! -f "$tool" || ! -x "$tool" ]]; then
        printf 'Invalid target tool: %s\n' "$tool" >&2
        exit 2
    fi
done
"$cc" --version
"$ar" --version
# Keep the portable check separate from host binaries. Do not select a
# linker script or use a platform packaging tool here.
export CARGO_TARGET_DIR="${MONKEY_PLATFORM_CHECK_DIR:-$PWD/target/platform-check}"
cargo check --locked --release --target "$target" --lib
cargo build --locked --release --target "$target" --lib
printf '\n=== Optional collector target object (no loader or PRX) ===\n'
mkdir -p "$CARGO_TARGET_DIR/collector"
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -fPIC -c modules/diagnostics.c -o "$CARGO_TARGET_DIR/collector/diagnostics.o"
printf '\nPortable FreeBSD library and target collector object code generation passed. No final ELF linked.\n'
printf 'Target library: %s/%s/release/libmonkey_engine_core.rlib\n' "$CARGO_TARGET_DIR" "$target"
