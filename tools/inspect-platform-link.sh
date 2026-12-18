#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Read-only SDK inventory and local C link control. No Rust rebuild or deploy.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if (( $# == 0 )); then
    echo "Usage: bash tools/inspect-platform-link.sh target/platform-link-probe/target.XXXX [...]" >&2
    exit 2
fi
sdk="${PS5_PAYLOAD_SDK:?Set PS5_PAYLOAD_SDK}"
cc="${CC_x86_64_unknown_freebsd:-$sdk/bin/prospero-clang}"
nm="$sdk/bin/llvm-nm"
test -x "$cc" && test -x "$nm"
for probe in "$@"; do
    test -s "$probe/unresolved.txt"
    test -s "$probe/link-driver.log"
    printf '\n=== Existing probe: %s ===\n' "$probe"
    cat "$probe/unresolved.txt"
    cat "$probe/link-driver.log"
done
printf '\n=== SDK search paths ===\n'
"$cc" --version
"$cc" -print-search-dirs
"$cc" -print-resource-dir
printf '\n=== Rust installation ===\n'
rustc --version
rustc --print sysroot
rustup toolchain list
rustup component list --installed
printf '\n=== SDK symbol providers (inventory only) ===\n'
python3 - "$sdk" "$nm" "$@" <<'PY'
import os
import pathlib
import subprocess
import sys
sdk = pathlib.Path(sys.argv[1]).resolve(strict=True)
nm = sys.argv[2]
wanted = set()
for p in sys.argv[3:]:
    wanted.update(pathlib.Path(p, "unresolved.txt").read_text().split())
providers = {name: set() for name in sorted(wanted)}
seen = set()
errors = []
for root, dirs, names in os.walk(sdk, followlinks=False):
    for name in names:
        if not (name.endswith((".a", ".so", ".prx", ".sprx", ".o"))
                or ".so." in name):
            continue
        path = pathlib.Path(root, name)
        try:
            real = path.resolve(strict=True)
            if not real.is_relative_to(sdk) or real in seen or not real.is_file():
                continue
        except OSError:
            continue
        seen.add(real)
        commands = [[nm, "-g", "--defined-only", "--format=posix", str(real)]]
        if ".so" in name:
            commands.append([nm, "-D", "-g", "--defined-only", "--format=posix", str(real)])
        success = False
        for cmd in commands:
            try:
                result = subprocess.run(cmd, capture_output=True, text=True,
                                        errors="replace", timeout=15)
            except (OSError, subprocess.TimeoutExpired):
                continue
            success |= result.returncode == 0
            for line in result.stdout.splitlines():
                fields = line.split()
                if len(fields) >= 2 and fields[0] in wanted and fields[1] not in ("U", "w", "v"):
                    providers[fields[0]].add(str(real.relative_to(sdk)))
        if not success:
            errors.append(str(real.relative_to(sdk)))
print(f"Inspected {len(seen)} SDK files; {len(errors)} unreadable by nm.")
for symbol, paths in providers.items():
    print(symbol + ": " + (", ".join(sorted(paths)) if paths else "NOT FOUND by this scan"))
if errors:
    print("Unreadable examples:", ", ".join(errors[:12]))
print("SDK-only scan: external compiler runtimes, encoded imports and linker scripts require separate verification.")
PY
printf '\n=== Minimal C link control ===\n'
mkdir -p target/platform-link-probe
work="$(mktemp -d "$PWD/target/platform-link-probe/c-control.XXXXXXXX")"
cat > "$work/control.c" <<'C'
#include <stdio.h>
int main(void) {
    puts("C-only control");
    return 0;
}
C
if "$cc" -O2 "$work/control.c" -Wl,--no-undefined -o "$work/control.elf" 2>&1 | tee "$work/link.log"; then
    readelf -h -l -d "$work/control.elf"
    echo "C-only link: PASS (not executed)"
else
    echo "C-only link: FAIL"
    exit 1
fi
echo "No Rust rebuild, package, installation or deployment performed."
