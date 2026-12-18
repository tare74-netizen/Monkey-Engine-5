#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# One portable integration group, with explicit host/target evidence boundaries.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if (( $# != 0 )); then
    echo 'Usage: bash tools/check-platform-integration.sh' >&2
    exit 2
fi
: "${PS5_PAYLOAD_SDK:?Set PS5_PAYLOAD_SDK}"
: "${CC_x86_64_unknown_freebsd:?Set target C compiler}"
: "${AR_x86_64_unknown_freebsd:?Set target archiver}"
cc="$CC_x86_64_unknown_freebsd"
for tool in "$cc" "$AR_x86_64_unknown_freebsd"; do
    [[ "$tool" == /* && -x "$tool" && -f "$tool" ]] || {
        echo "Invalid target tool: $tool" >&2
        exit 2
    }
done
unset RUSTC_BOOTSTRAP CARGO_UNSTABLE_BUILD_STD CARGO_UNSTABLE_BUILD_STD_FEATURES
mkdir -p target/platform-integration
work="$(mktemp -d "$PWD/target/platform-integration/check.XXXXXXXX")"
echo "Integration evidence: $work"
git rev-parse HEAD | tee "$work/revision.txt"
git status --short | tee "$work/changes.txt"

echo '=== 0: Read-only SDK native service inventory ==='
bash tools/inspect-native-services.sh 2>&1 | tee "$work/native-services.log"

echo '=== Forge: combined archive lifecycle regression ==='
forge_test=forge_combined_library_fixed_map_delivery_and_close
forge_list="$(cargo test --locked --release --test archive_prepare "$forge_test" -- --list)"
printf '%s\n' "$forge_list" | tee "$work/forge-test-list.txt"
if ! grep -Fxq "$forge_test: test" <<< "$forge_list"; then
    echo 'Missing combined Forge integration test' >&2
    exit 1
fi
timeout 300 cargo test --locked --release --test archive_prepare "$forge_test" -- --exact 2>&1 | tee "$work/forge-combined.log"

echo '=== 1: Full Linux regression ==='
bash tools/check-batches-3-7.sh 2>&1 | tee "$work/host-regression.log"

echo '=== 2: Shared runtime / system / C archive delivery host execution ==='
timeout 300 bash tools/probe-platform-link.sh --host --application-io 2>&1 | tee "$work/host-system.log"

echo '=== 3: C collector and ordinary socket I/O host execution ==='
"${HOST_CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror tools/platform-io-probe.c -o "$work/platform-io-host"
timeout 30 "$work/platform-io-host" | tee "$work/host-io.log"
"${HOST_CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror tools/native-actions-probe.c platform/ps5/native_actions.c -o "$work/native-actions-host"
timeout 30 "$work/native-actions-host" | tee "$work/native-actions-host.log"

"${HOST_CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror -DMONKEY_ACTIVITY_MOCK tools/native-activity-probe.c platform/ps5/native_activity.c -o "$work/native-activity-host"
timeout 30 "$work/native-activity-host" | tee "$work/native-activity-host.log"

echo '=== 4: Shared runtime / archive delivery / native observation PS5 link ==='
bash tools/build-ps5-diagnostic.sh 2>&1 | tee "$work/target-system.log"
grep -Fxq 'Diagnostic ABI profile: freebsd11' "$work/target-system.log"

echo '=== 5: C collector and ordinary socket I/O PS5 link ==='
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -c tools/platform-io-probe.c -o "$work/platform-io-target.o"
"$cc" "$work/platform-io-target.o" -Wl,--no-undefined -o "$work/platform-io-target.elf"
readelf -h -l -d "$work/platform-io-target.elf" | tee "$work/target-io-elf.txt"
sha256sum "$work/platform-io-target.elf" | tee "$work/target-io.sha256"

echo 'PORTABLE PLATFORM INTEGRATION BUILD GATES PASS'
echo 'Target execution, native Home/launch, complete native lifecycle provider, AMPR compatibility, physical eject and packaging remain unverified.'
echo "Evidence retained: $work"
