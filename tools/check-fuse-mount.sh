#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The synthetic native_boundary owner provides the socket and generation.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# == 0 ]]; then
    pkg-config --exists fuse3 || { echo 'Missing libfuse3-dev' >&2; exit 2; }
    cargo build --locked --target-dir "$PWD/target" --example monkey_vfs_client
    cc -std=gnu11 -Wall -Wextra -Werror $(pkg-config --cflags fuse3) native/mount_fuse.c \
        target/debug/examples/libmonkey_vfs_client.a $(pkg-config --libs fuse3) \
        -ldl -lpthread -lm -o target/monkey-vfs-mount
    echo 'FUSE host build: PASS'
    [[ -c /dev/fuse && -r /dev/fuse && -w /dev/fuse ]] && command -v fusermount3 >/dev/null ||
        { echo 'FUSE mount: SKIP (need accessible /dev/fuse and fusermount3)'; exit 0; }
    MONKEY_REQUIRE_READER_SOCKET=1 MONKEY_VFS_SMOKE="$PWD/tools/check-fuse-mount.sh" \
        cargo test --locked --test native_boundary \
        live_reader_lists_packed_and_loose_files_and_rejects_stale_pages -- --exact --nocapture
    exit 0
fi
[[ $# == 2 ]]
point=$(mktemp -d "$PWD/target/mount-test.XXXXXXXX")
pid=
cleanup() {
    if mountpoint -q "$point"; then fusermount3 -u "$point" || true; fi
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" || true; fi
    rmdir "$point"
}
trap cleanup EXIT
target/monkey-vfs-mount "$2" "$1" PPSA12345 "$point" &
pid=$!
for i in {1..100}; do
    mountpoint -q "$point" && break
    kill -0 "$pid" || { echo 'FUSE mount process stopped' >&2; exit 1; }
    sleep 0.05
done
mountpoint -q "$point"
python3 - "$point" <<'PY'
import errno, os, pathlib, sys
root = pathlib.Path(sys.argv[1])
names = os.listdir(root)
assert len(names) > 32 and len(names) == len(set(names)) and 'a' in names
assert (root/'eboot.bin').read_bytes().startswith(b'synthetic')
with (root/'a/b.bin').open('rb') as f:
    f.seek(262142)
    assert f.read(4) == bytes([262142%251,262143%251,9,9])
    f.seek(267143)
    assert f.read(8) == bytes([9])
try:
    (root/'write-test').touch(exist_ok=False)
except OSError as e:
    assert e.errno in (errno.EROFS, errno.EACCES)
else:
    raise RuntimeError("Unexpected write access")
PY
fusermount3 -u "$point"
wait "$pid"
pid=
if mountpoint -q "$point"; then exit 1; fi
echo 'FUSE mount: PASS (listing, loose, packed, EOF, read-only, unmount)'
