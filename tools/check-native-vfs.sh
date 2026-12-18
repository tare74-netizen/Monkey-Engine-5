#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
run=$(mktemp -d "$PWD/target/vfs-client.XXXXXXXX")
trap 'rm -rf "$run"' EXIT
cargo build --locked --target-dir "$PWD/target" --example monkey_vfs_client
cc -std=gnu11 -Wall -Wextra -Werror native/client_link.c \
    target/debug/examples/libmonkey_vfs_client.a -ldl -lpthread -lm -o "$run/abi"
"$run/abi"
printf 'Native client ABI and host link: PASS\n'
cc -std=c11 -Wall -Wextra -Werror native/reader_smoke.c \
    target/debug/examples/libmonkey_vfs_client.a -ldl -lpthread -lm -o "$run/reader"
MONKEY_VFS_SMOKE="$run/reader" cargo test --locked --test native_boundary \
    live_reader_lists_packed_and_loose_files_and_rejects_stale_pages -- --exact --nocapture
