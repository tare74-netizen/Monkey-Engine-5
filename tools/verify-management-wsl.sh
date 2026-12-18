#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Host checks and PS5 management link only. No deployment.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"
export PS5_PAYLOAD_SDK="${PS5_PAYLOAD_SDK:-/opt/ps5-payload-sdk}"
export CC_x86_64_unknown_freebsd="${CC_x86_64_unknown_freebsd:-$PS5_PAYLOAD_SDK/bin/prospero-clang}"
export AR_x86_64_unknown_freebsd="${AR_x86_64_unknown_freebsd:-$PS5_PAYLOAD_SDK/bin/prospero-ar}"
# Stop before a build if the backing filesystem can no longer persist data.
mkdir -p target
python3 - <<'PYTHON'
import os, tempfile
try:
    with tempfile.TemporaryFile(dir="target") as f:
        f.write(b"management verification")
        f.flush()
        os.fsync(f.fileno())
except OSError as error:
    raise SystemExit(f"Storage check failed. Verify the WSL disk before retrying. {error}")
PYTHON
run=$(mktemp -d "$PWD/target/management-check.XXXXXXXX")
printf 'Check logs: %s\n' "$run"
phase=revision
browser="not run"
summary() {
    local code=$?
    trap - EXIT
    set +e
    {
        printf 'Verification exit=%s phase=%s\n' "$code" "$phase"
        printf 'Logs: %s\n' "$run"
        if [[ -s "$run/revision.txt" ]]; then cat "$run/revision.txt"; fi
        if [[ -f "$run/tests.log" ]]; then
            awk '/^test result:/ {p+=$4; f+=$6; n++} END {if(n) printf "Rust completed suites: %d passed, %d failed\n",p,f}' "$run/tests.log"
        fi
        printf 'Browser: %s\n' "$browser"
        if [[ -f "$run/fuse.log" ]]; then grep '^FUSE ' "$run/fuse.log"; fi
        if (( code != 0 )); then
            grep -hE 'error(\[|:)|FAILED|panicked at|undefined symbol|Error:|unavailable:' "$run"/*.log 2>/dev/null | tail -6
        else
            echo 'Host checks, native VFS, PS5 management and client link checks passed.'
        fi
        echo 'Console execution unverified. No deployment.'
    } | tee "$run/summary.txt"
    exit "$code"
}
trap summary EXIT
git rev-parse HEAD | tee "$run/revision.txt"
phase=host
bash tools/probe-platform-link.sh --host --check-management 2>&1 | tee "$run/staged.log"
phase=rust
MONKEY_REQUIRE_READER_SOCKET=1 cargo test --locked --no-fail-fast 2>&1 | tee "$run/tests.log"
phase=native-vfs
MONKEY_REQUIRE_READER_SOCKET=1 bash tools/check-native-vfs.sh 2>&1 | tee "$run/native-vfs.log"
phase=fuse
if command -v pkg-config >/dev/null && pkg-config --exists fuse3; then
    bash tools/check-fuse-mount.sh 2>&1 | tee "$run/fuse.log"
else
    echo 'FUSE mount: SKIP (need pkg-config and libfuse3-dev)' | tee "$run/fuse.log"
fi
phase=browser
if command -v node >/dev/null; then
    browser=failed
    node --check platform/ps5/network_page.js 2>&1 | tee "$run/browser.log"
    for test_file in tests/*.cjs; do
        node "$test_file" 2>&1 | tee -a "$run/browser.log"
    done
    browser=passed
else
    browser=skipped
    echo 'Node.js missing. Browser tests skipped.' | tee "$run/browser.log"
fi
phase=sdk
for tool in "$CC_x86_64_unknown_freebsd" "$AR_x86_64_unknown_freebsd"; do
    if [[ ! -x "$tool" ]]; then
        printf 'SDK tool unavailable: %s\n' "$tool" | tee "$run/sdk.log" >&2
        exit 2
    fi
done
phase=link
bash tools/build-ps5-management.sh --with-vfs-client 2>&1 | tee "$run/link.log"
phase=artifacts
build=$(sed -n 's/^Probe artifacts retained: //p' "$run/link.log" | tail -1)
[[ -n "$build" && -d "$build" ]] || { echo 'Missing link output directory' >&2; exit 1; }
shopt -s nullglob
files=("$build"/monkey-mount-*.elf)
(( ${#files[@]} == 1 )) && [[ -s "${files[0]}" ]] || { echo 'Expected one management ELF' >&2; exit 1; }
sha256sum "${files[0]}" | tee "$run/management.sha256"
(cd "$build" && sha256sum -c client.sha256) | tee "$run/client-check.log"
printf 'PS5 management and VFS client links passed. Console execution remains unverified.\n'
printf 'Management ELF: %s\nClient library: %s/libmonkey_vfs_client.a\n' "${files[0]}" "$build"
phase=complete
