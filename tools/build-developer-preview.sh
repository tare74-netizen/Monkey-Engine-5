#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Build a standalone generated-data diagnostic preview. No deployment.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
product_version="$(<VERSION)"
if [[ ! "$product_version" =~ ^5\.[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?$ ]]; then
    echo 'Invalid Monkey Mount 5 product version.' >&2; exit 2
fi
artifact="monkey-mount-$product_version-diagnostic.elf"
profile=abi11
if (( $# == 1 )) && [[ "$1" == --abi12 ]]; then
    profile=abi12
elif (( $# == 1 )) && [[ "$1" == --abi11 ]]; then
    profile=abi11
elif (( $# != 0 )); then
    echo 'Usage: bash tools/build-developer-preview.sh [--abi11|--abi12]' >&2
    exit 2
fi
# Do not inherit flags from earlier manual ABI experiments.
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_RUSTFLAGS
target_args=(--sdk-std-probe --application-io)
if [[ "$profile" == abi11 ]]; then target_args+=(--abi11); fi
: "${PS5_PAYLOAD_SDK:?Set PS5_PAYLOAD_SDK}"
: "${CC_x86_64_unknown_freebsd:?Set target C compiler}"
: "${AR_x86_64_unknown_freebsd:?Set target archiver}"
if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
    echo 'Tracked working tree must be clean for a revision-labelled preview.' >&2
    exit 1
fi
revision="$(git rev-parse HEAD)"
mkdir -p target/developer-preview
out="$(mktemp -d "$PWD/target/developer-preview/preview.XXXXXXXX")"
printf '%s\n' "$revision" > "$out/revision.txt"
printf '%s\n' "$profile" > "$out/abi-profile.txt"
printf '%s\n' "$product_version" > "$out/product-version.txt"
echo "Preview evidence directory: $out"
echo '=== Host execution of generated-data diagnostic ==='
timeout 300 bash tools/probe-platform-link.sh --host --application-io 2>&1 | tee "$out/host.log"
grep -Fxq 'Host C-to-archive delivery: PASS (generated fixture, shared controller)' "$out/host.log"
echo '=== Target diagnostic link (no native application actions) ==='
bash tools/probe-platform-link.sh "${target_args[@]}" 2>&1 | tee "$out/target.log"
grep -Fxq 'SDK std link-only gate: PASS (runtime not executed)' "$out/target.log"
# Use the exact artifact directory emitted by this invocation, not the
# newest file in a shared directory.
probe="$(sed -n 's/^Probe artifacts retained: //p' "$out/target.log")"
[[ "$probe" == "$PWD/target/platform-link-probe/target."* && -d "$probe" && ! -L "$probe" ]]
[[ -f "$probe/monkey-platform-probe.elf" && ! -L "$probe/monkey-platform-probe.elf" ]]
[[ "$(git rev-parse HEAD)" == "$revision" && -z "$(git status --porcelain --untracked-files=no)" ]]
cp -- "$probe/monkey-platform-probe.elf" "$out/$artifact"
cmp -- "$probe/monkey-platform-probe.elf" "$out/$artifact"
readelf -h -l -d "$out/$artifact" > "$out/elf.txt"
(
    cd "$out"
    sha256sum "$artifact" > SHA256SUMS
    sha256sum -c SHA256SUMS
)
cat > "$out/status.txt" <<'STATUS'
HOST_DIAGNOSTIC=PASS
TARGET_LINK=PASS
TARGET_EXECUTION=UNVERIFIED
NATIVE_HOME_LAUNCH=UNVERIFIED
NATIVE_GAME_DATA_ABI=UNVERIFIED
PACKAGING=UNVERIFIED
STATUS
cat "$out/status.txt"
echo "DEVELOPER DIAGNOSTIC BUILD PASS: $out"
