#!/usr/bin/env python3
"""Read-only structural audit of documented archive metadata.
No payload reads, extraction, platform integration, or archive writes.
Output uses ordinal dataset labels, not paths or names.
"""
import argparse
import contextlib
import io
import pathlib
import struct
import sys
import time
from legacy_index_probe import inspect, require

BLOCK = 262144

def audit(path, label, *, verify_envelope=True):
    started = time.monotonic()
    if path.is_dir():
        path = path / "ampr_zstd.index"
    if verify_envelope:
        with contextlib.redirect_stdout(io.StringIO()):
            inspect(path)
    with path.open("rb") as records, path.open("rb") as table:
        header = records.read(128)
        require(len(header) == 128 and header[:8] == b"AMPRZPK1", "invalid header")
        files, chunks, files_off, chunks_off, volumes_off, strings_off, strings_len, logical, _ = struct.unpack_from("<9Q", header, 40)
        volumes = struct.unpack_from("<I", header, 20)[0]
        require(volumes <= 4096 and chunks <= 0xffffffff, "invalid count")
        require(files_off == 128 and chunks_off == files_off + files*32 and
                volumes_off == chunks_off + chunks*8 and strings_off == volumes_off + volumes*8 and
                strings_off+strings_len == path.stat().st_size, "invalid table bounds")
        table.seek(volumes_off)
        raw_sizes = table.read(volumes*8)
        require(len(raw_sizes) == volumes*8, "truncated volume table")
        sizes = [v[0] for v in struct.iter_unpack("<Q", raw_sizes)]
        records.seek(files_off)
        table.seek(chunks_off)
        current_volume = 0
        expected_offset = 64
        number = raw_count = zstd_count = total_bytes = stored_bytes = 0
        for i in range(files):
            record = records.read(32)
            require(len(record) == 32, f"truncated file record {i}")
            _, length, first, _, _, flags, reserved = struct.unpack("<QQIIHHI",record)
            count = (length+BLOCK-1)//BLOCK
            require(first == number and number+count <= chunks and flags & ~1 == 0 and reserved == 0,
                    f"invalid logical range at record {i}")
            remaining = length
            for _ in range(count):
                record = table.read(8)
                require(len(record) == 8, f"truncated chunk {number}")
                word = struct.unpack("<Q",record)[0]
                offset = word & 0xffffffff
                volume = (word >> 32) & 0xfff
                stored = ((word >> 44) & 0x3ffff)+1
                codec = word >> 62
                decoded = min(BLOCK,remaining)
                while current_volume < volumes and expected_offset == sizes[current_volume]:
                    current_volume += 1
                    expected_offset = 64
                require(volume < volumes and volume == current_volume and offset == expected_offset,
                        f"unexpected physical range at chunk {number}")
                require(offset+stored <= sizes[volume],f"volume boundary exceeded at chunk {number}")
                require((codec == 0 and stored == decoded) or
                        (codec == 1 and stored < decoded and not flags & 1),
                        f"invalid codec or size at chunk {number}")
                raw_count += int(codec == 0)
                zstd_count += int(codec == 1)
                expected_offset += stored
                remaining -= decoded
                stored_bytes += stored
                number += 1
            total_bytes += length
        while current_volume < volumes and expected_offset == sizes[current_volume]:
            current_volume += 1
            expected_offset = 64
        require(current_volume == volumes and number == chunks and total_bytes == logical,
                "incomplete chunk coverage or logical size mismatch")
        require(stored_bytes == sum(s-64 for s in sizes),"stored byte count mismatch")
    print(f"{label}: PASS files={files:,} chunks={chunks:,} volumes={volumes}")
    print(f"  raw={raw_count:,} zstd={zstd_count:,} packed_bytes={stored_bytes} logical_bytes={logical}")
    print(f"  elapsed={time.monotonic()-started:.3f}s; metadata ranges only; payload NOT verified")

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", nargs="+", type=pathlib.Path)
    args = parser.parse_args()
    failed = False
    for i, path in enumerate(args.index, 1):
        label=f"Dataset {i:03d}"
        try:
            audit(path,label)
        except OSError as exc:
            print(f"{label}: FAIL I/O error (errno={exc.errno})",file=sys.stderr)
            failed=True
        except (ValueError, struct.error) as exc:
            print(f"{label}: FAIL {exc}",file=sys.stderr)
            failed=True
    return int(failed)

if __name__ == "__main__":
    sys.exit(main())
