#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Adapt the inode conversion in an isolated PS5 Rust sysroot.
Based on ps5-ai-cli tools/prepare-rust-std.py (eb1d494), via
quer3q/ps5-dump-forge ps5/prepare-rust-std.py (blob
8834108277bb1f08824427b459d47f9fa1420b14).
The caller supplies a private copy; never edit the default rustup sysroot.
"""
import sys
from pathlib import Path

if len(sys.argv) != 2:
    raise SystemExit("usage: prepare-ps5-abi11.py PRIVATE_SYSROOT")
root = Path(sys.argv[1]).resolve(strict=True)
source = root / "lib/rustlib/src/rust/library/std/src/sys/fs/unix.rs"
source = source.resolve(strict=True)
if not source.is_relative_to(root):
    raise SystemExit("std source escapes private toolchain")
before = "d_ino: (*entry_ptr).d_fileno,"
after = "d_ino: (*entry_ptr).d_fileno.into(),"
previous = "d_ino: u64::from((*entry_ptr).d_fileno),"
text = source.read_text()
if text.count(after) + text.count(previous) == 1 and before not in text:
    print("ABI11 std inode conversion already prepared")
elif text.count(before) == 1 and after not in text and previous not in text:
    source.write_text(text.replace(before, after))
    print("ABI11 std inode conversion prepared")
else:
    raise SystemExit("Rust std patch context changed; refusing to patch")
