#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Read-only SDK inventory; symbol presence is not an ABI or runtime guarantee.
set -euo pipefail
sdk="${PS5_PAYLOAD_SDK:?Set PS5_PAYLOAD_SDK}"
test -d "$sdk/target/lib"
command -v readelf >/dev/null
python3 - "$sdk" <<'PY'
import pathlib
import re
import subprocess
import sys
sdk = pathlib.Path(sys.argv[1]).resolve(strict=True)
lib = sdk / "target/lib"
pattern = re.compile(r"(SystemService|AppInst|AppMgr|AppContent|PlayGo|Ampr|Usb|Bgft|UserService)", re.I)
seen = set()
errors = 0
count = 0
for path in sorted(lib.iterdir()):
    if not path.is_file() or not (path.name.endswith((".so", ".a")) or ".so." in path.name):
        continue
    if not pattern.search(path.name):
        continue
    real = path.resolve(strict=True)
    if not real.is_relative_to(sdk) or real in seen:
        continue
    seen.add(real)
    try:
        result = subprocess.run(["readelf", "-Ws", str(real)], capture_output=True,
                                text=True, errors="replace", timeout=20)
    except (OSError, subprocess.TimeoutExpired) as exc:
        print(f"{path.name}: unreadable ({exc})")
        errors += 1
        continue
    if result.returncode:
        print(f"{path.name}: readelf failed")
        errors += 1
        continue
    symbols = set()
    for line in result.stdout.splitlines():
        fields = line.split()
        if (len(fields) >= 8 and fields[3] == "FUNC"
                and fields[4] in ("GLOBAL", "WEAK") and fields[6] != "UND"):
            symbols.add(fields[7])
    print(f"\n{path.name}: {len(symbols)} defined function symbols")
    for name in sorted(symbols):
        print("  " + name)
    count += len(symbols)
print(f"\nSDK inventory: {len(seen)} libraries inspected, {count} function entries, {errors} unreadable.")
print("Inventory only: no signatures, runtime availability, permission or compatibility established.")
PY
