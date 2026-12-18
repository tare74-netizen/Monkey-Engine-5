#!/usr/bin/env python3
"""Read-only host diagnostic for documented AMPRZPK1 archive metadata.
No extraction, runtime integration, executable handling, or writes.
Reference: RC8 bundled zstd-format.md at bf51bfcc9251b747425b26dfd167f3dafa535c59.
"""
import argparse
import pathlib
import struct
import sys
import time
import zlib

MAX_INDEX = 512 * 1024 * 1024
MAX_VOLUME = 4294901760

def require(condition, message):
    if not condition:
        raise ValueError(message)

def inspect(path):
    if path.is_dir():
        path = path / "ampr_zstd.index"
    start = time.monotonic()
    with path.open("rb") as f:
        size = path.stat().st_size
        require(128 <= size <= MAX_INDEX, "index size outside documented bounds")
        header = f.read(128)
        require(len(header) == 128 and header[:8] == b"AMPRZPK1", "unknown index format")
        version, hsize = struct.unpack_from("<II", header, 8)
        shift, level, reserved, volumes = struct.unpack_from("<BBHI", header, 16)
        archive_id = header[24:40]
        files, chunks, files_off, chunks_off, volumes_off, strings_off, strings_len, logical, reserved2 = struct.unpack_from("<9Q", header, 40)
        body_crc, header_crc, reserved3 = struct.unpack_from("<IIQ", header, 112)
        require(version == 1 and hsize == 128 and shift == 18 and 1 <= level <= 22,
                "unsupported index version, chunk size or compression level")
        require(reserved == reserved2 == reserved3 == 0, "nonzero reserved fields")
        require(volumes <= 4096 and chunks <= 0xffffffff and bool(chunks) == bool(volumes), "invalid counts")
        require(files_off == 128 and chunks_off == files_off + files * 32 and
                volumes_off == chunks_off + chunks * 8 and strings_off == volumes_off + volumes * 8 and
                strings_off + strings_len == size, "inconsistent table layout")
        require(zlib.crc32(header[:112] + b"\0" * 8 + header[120:]) == header_crc, "header CRC mismatch")
        crc = 0
        remaining = size - 128
        while remaining:
            block = f.read(min(1024 * 1024, remaining))
            require(bool(block), "truncated index")
            crc = zlib.crc32(block, crc)
            remaining -= len(block)
        require(crc == body_crc, "index body CRC mismatch")
        require(not f.read(1), "index grew during read")
        f.seek(volumes_off)
        volume_table = f.read(volumes * 8)
        require(len(volume_table) == volumes * 8, "truncated volume table")
    packed = 0
    volume_headers = []
    for i, (expected_size,) in enumerate(struct.iter_unpack("<Q", volume_table)):
        p = path.parent / f"ampr_zstd-{i:03d}.pak"
        require(64 <= expected_size <= MAX_VOLUME, f"invalid volume size: {i}")
        with p.open("rb") as v:
            h = v.read(64)
        require(p.stat().st_size == expected_size, f"volume size mismatch: {i}")
        require(len(h) == 64 and h[:8] == b"AMPRZDT1", f"volume magic mismatch: {i}")
        ver, hs, vid, count = struct.unpack_from("<4I", h, 8)
        require((ver, hs, vid, count) == (1, 64, i, volumes), f"volume header mismatch: {i}")
        require(h[24:40] == archive_id, f"archive identifier mismatch: {i}")
        require(struct.unpack_from("<Q", h, 40)[0] == expected_size - 64, f"payload size mismatch: {i}")
        require(h[48:60] == b"\0" * 12, f"volume reserved fields: {i}")
        require(zlib.crc32(h[:60] + b"\0" * 4) == struct.unpack_from("<I", h, 60)[0], f"volume header CRC mismatch: {i}")
        packed += expected_size - 64
        volume_headers.append((expected_size, struct.unpack_from("<I", h, 60)[0]))
    print(f"PASS metadata: {path}")
    print(f"  version={version} chunk_bytes={1 << shift} level={level} files={files} chunks={chunks} volumes={volumes}")
    print(f"  index_bytes={size} logical_bytes={logical} packed_payload_bytes={packed}")
    print(f"  elapsed={time.monotonic()-start:.3f}s; index CRC and all volume headers verified")
    print("  Payload bytes NOT verified. No full volume scan, no extraction.")
    return {"version": version, "shift": shift, "level": level,
            "archive_id": archive_id.hex(), "index_bytes": size,
            "index_body_crc": body_crc, "index_header_crc": header_crc,
            "files": files, "chunks": chunks, "volumes": volumes,
            "logical_bytes": logical, "packed_bytes": packed,
            "volume_headers": volume_headers}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", nargs="+", type=pathlib.Path, help="index path or archive directory")
    args = parser.parse_args()
    failed = False
    for p in args.index:
        try:
            inspect(p)
        except (OSError, ValueError, struct.error) as exc:
            print(f"FAIL {p}: {exc}", file=sys.stderr)
            failed = True
    return int(failed)

if __name__ == "__main__":
    sys.exit(main())
