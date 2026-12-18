#!/usr/bin/env python3
"""Stress the read-only metadata envelope diagnostic using sparse synthetic files.

The dummy record bodies are NOT real archive records and there is no payload.
This isolates count/offset arithmetic, CRC streaming, memory and size limits.
Only a private temporary directory is written; existing archives are untouched.
"""
import pathlib
import struct
import tempfile
import time
import zlib
import resource
import subprocess
import sys

from legacy_index_probe import MAX_INDEX, inspect

MIB = 1024 * 1024
ZERO = bytes(MIB)
ARCHIVE = bytes(range(16))

def envelope(root, files, chunks, volumes, strings, oversize=False):
    index = root / "ampr_zstd.index"
    chunks_off = 128 + 32 * files
    volumes_off = chunks_off + 8 * chunks
    strings_off = volumes_off + 8 * volumes
    size = strings_off + strings
    header = bytearray(128)
    header[:8] = b"AMPRZPK1"
    struct.pack_into("<IIBBHI", header, 8, 1, 128, 18, 22, 0, volumes)
    header[24:40] = ARCHIVE
    struct.pack_into("<9Q", header, 40, files, chunks, 128, chunks_off,
                     volumes_off, strings_off, strings, chunks * 262144, 0)
    if oversize:
        with index.open("wb") as f:
            f.truncate(size)
        return index
    # Sparse dummy tables; CRC computed exactly over zero bytes and volume table.
    volume_table = struct.pack("<Q", 64) * volumes
    def crc_zeros(n, crc=0):
        while n:
            count = min(n, MIB)
            crc = zlib.crc32(ZERO[:count], crc)
            n -= count
        return crc
    crc = crc_zeros(volumes_off - 128)
    crc = zlib.crc32(volume_table, crc)
    crc = crc_zeros(strings, crc)
    struct.pack_into("<I", header, 116, zlib.crc32(header))
    struct.pack_into("<I", header, 112, crc)
    with index.open("wb") as f:
        f.write(header)
        f.seek(volumes_off)
        f.write(volume_table)
        f.truncate(size)
    for i in range(volumes):
        h = bytearray(64)
        h[:8] = b"AMPRZDT1"
        struct.pack_into("<4I", h, 8, 1, 64, i, volumes)
        h[24:40] = ARCHIVE
        struct.pack_into("<I", h, 60, zlib.crc32(h))
        (root / f"ampr_zstd-{i:03d}.pak").write_bytes(h)
    return index

def run_case(files, chunks, volumes, strings):
    with tempfile.TemporaryDirectory(prefix="monkey-meta-scale-") as tmp:
        path = envelope(pathlib.Path(tmp), files, chunks, volumes, strings)
        start = time.monotonic()
        # Separate process measures just the diagnostic, not fixture generation.
        result = subprocess.run([sys.executable, "-c",
            "import sys,resource; from pathlib import Path; from legacy_index_probe import inspect; "
            "inspect(Path(sys.argv[1])); print('peak RSS KiB:',resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)",
            str(path)], cwd=pathlib.Path(__file__).resolve().parent, check=True)
        assert result.returncode == 0
        print(f"PASS envelope scale: files={files:,} chunks={chunks:,} volumes={volumes:,} "
              f"index={path.stat().st_size/MIB:.2f} MiB elapsed={time.monotonic()-start:.3f}s", flush=True)

def main():
    run_case(1_000_000, 4_000_000, 128, 24_000_000)
    run_case(2_000_000, 16_000_000, 512, 64_000_000)
    # Exact documented maximum index envelope; dummy record bodies.
    files, chunks, volumes = 4_000_000, 20_000_000, 4096
    overhead = 128 + files*32 + chunks*8 + volumes*8
    run_case(files, chunks, volumes, MAX_INDEX-overhead)
    with tempfile.TemporaryDirectory(prefix="monkey-meta-limit-") as tmp:
        path = envelope(pathlib.Path(tmp), files, chunks, volumes, MAX_INDEX-overhead+1, True)
        try:
            inspect(path)
        except ValueError as exc:
            assert "index size" in str(exc)
            print("PASS: oversized index rejected")
        else:
            raise AssertionError("oversized index accepted")
    print("PASS metadata envelope only; no individual record validation, payload decoding, or runtime claim.")

if __name__ == "__main__":
    main()
