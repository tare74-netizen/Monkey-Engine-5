#!/usr/bin/env python3
"""Read-only structural audit of documented archive metadata.
Checks every file record, relative path, and logical chunk range.
Does not read or extract packed payloads, change archives, or integrate a runtime.
Run only against ordinary archives you are authorized to inspect.
"""
import argparse
import pathlib
import struct
import sys
import time
from legacy_index_probe import inspect, require

BLOCK = 256 * 1024
MAX_INDEX = 512 * 1024 * 1024

def fnv1a(path):
    value = 14695981039346656037
    for byte in path:
        value = ((value ^ byte) * 1099511628211) & 0xffffffffffffffff
    return value

def audit(path, *, verify_envelope=True):
    if path.is_dir():
        path = path / "ampr_zstd.index"
    if verify_envelope:
        inspect(path)
    started = time.monotonic()
    with path.open("rb") as f, path.open("rb") as strings:
        header = f.read(128)
        require(len(header) == 128 and header[:8] == b"AMPRZPK1", "invalid header")
        files, chunks, files_off, chunks_off, volumes_off, strings_off, strings_len, logical, _ = struct.unpack_from("<9Q", header, 40)
        size = path.stat().st_size
        require(128 <= size <= MAX_INDEX and files_off == 128 and chunks_off == files_off + files*32
                and volumes_off == chunks_off+chunks*8 and strings_off+strings_len == size,
                "invalid table bounds")
        f.seek(files_off)
        strings.seek(strings_off)
        expected_chunk = expected_path = total_size = max_depth = empty_files = 0
        previous = None
        for i in range(files):
            record = f.read(32)
            require(len(record) == 32, f"truncated file record {i}")
            path_hash, length, first, path_off, path_len, flags, reserved = struct.unpack("<QQIIHHI",record)
            require(0 < path_len < 1024 and path_off == expected_path and path_off+path_len <= strings_len,
                    f"invalid string range at record {i}")
            raw = strings.read(path_len)
            require(len(raw) == path_len and b"\0" not in raw and b"\\" not in raw, f"invalid path bytes at record {i}")
            raw.decode("utf-8", errors="strict")
            parts = raw.split(b"/")
            require(all(p not in (b"",b".",b"..") for p in parts), f"invalid relative path at record {i}")
            require(fnv1a(raw) == path_hash, f"path hash mismatch at record {i}")
            current = (path_hash, raw)
            require(previous is None or previous < current, f"duplicate or unordered record {i}")
            previous = current
            count = (length + BLOCK - 1) // BLOCK
            require(first == expected_chunk and first+count <= chunks,
                    f"invalid logical chunk range at record {i}")
            require(flags & ~1 == 0 and reserved == 0, f"unsupported record flags {i}")
            expected_chunk += count
            expected_path += path_len
            total_size += length
            max_depth = max(max_depth, len(parts)-1)
            empty_files += int(length == 0)
        require(expected_chunk == chunks and expected_path == strings_len and total_size == logical,
                "file totals do not match index header")
    print(f"PASS all file records: files={files:,} logical_chunks={chunks:,} empty={empty_files:,} max_directory_depth={max_depth}")
    print(f"  path hashes, UTF-8 paths, record order and logical chunk ranges checked; elapsed={time.monotonic()-started:.3f}s")
    print("  Does not validate physical chunk records, directory tree conflicts, lookup performance, payloads, or loose files.")

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", nargs="+", type=pathlib.Path)
    args = parser.parse_args()
    failed = False
    for p in args.index:
        try:
            audit(p)
        except (OSError, ValueError, struct.error) as exc:
            print(f"FAIL {p}: {exc}",file=sys.stderr)
            failed=True
    return int(failed)

if __name__ == "__main__":
    sys.exit(main())
