#!/usr/bin/env bash
# Read-only preparation for the future native build. No compilation or deployment.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
sdk="${PS5_PAYLOAD_SDK:-/opt/ps5-payload-sdk}"
target=x86_64-unknown-freebsd
missing=0
for tool in git rustc cargo rustup clang cmake; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'MISSING: %s\n' "$tool" >&2
        missing=1
    fi
done
if (( missing )); then exit 1; fi
printf '=== Revision ===\n'
git status -sb
git log -1 --oneline
printf '\n=== Host toolchain ===\n'
rustc --version
cargo --version
clang --version
cmake --version
printf '\n=== Rust target ===\n'
if ! rustup target list --installed | grep -Fx "$target"; then
    printf 'MISSING: %s\n' "$target" >&2
    missing=1
fi
printf '\n=== SDK directory ===\n'
if [[ ! -d "$sdk" ]]; then
    printf 'MISSING: %s\n' "$sdk" >&2
    missing=1
else
    printf '%s\n' "$sdk"
    for dir in bin target toolchain ldscripts; do
        if [[ ! -d "$sdk/$dir" ]]; then
            printf 'MISSING: %s/%s\n' "$sdk" "$dir" >&2
            missing=1
        fi
    done
    printf '\n=== Toolchain entries (inspection only) ===\n'
    for dir in bin toolchain; do
        if [[ -d "$sdk/$dir" ]]; then
            find "$sdk/$dir" -maxdepth 2 -type f -print | sort
        fi
    done
fi
printf '\n=== Portable engine inputs ===\n'
for file in Cargo.toml Cargo.lock src/lib.rs src/home_lifecycle.rs src/application_runtime.rs src/platform_activity.rs src/home_recovery.rs; do
    if [[ ! -f "$file" ]]; then
        printf 'MISSING: %s\n' "$file" >&2
        missing=1
    fi
done
if (( missing )); then exit 1; fi
printf '\nPreflight: required directories and tools found.\n'
printf 'FreeBSD Rust target is not a validated PS5 application ABI.\n'
printf 'Native application adapter and link configuration still require verification.\n'
printf 'No compile, package, installation or deployment performed.\n'
