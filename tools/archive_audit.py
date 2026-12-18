#!/usr/bin/env python3
"""Read-only combined archive structural diagnostic and optional comparison.
For stable, caller-authorized archives. No extraction, source scheduling or
runtime integration. Reports omit paths, filenames and archive identifiers.
Metadata equality is not payload identity or authorization.
"""
import argparse
import contextlib
import io
import json
import pathlib
import struct
import sys
import time

from legacy_index_probe import inspect
from file_record_audit import audit as audit_files
from chunk_range_audit import audit as audit_chunks

def audit(path, label):
    started = time.monotonic()
    with contextlib.redirect_stdout(io.StringIO()):
        summary = inspect(path)
        audit_files(path, verify_envelope=False)
        audit_chunks(path, label, verify_envelope=False)
    return {
        "dataset": label, "status": "PASS",
        "files": summary["files"], "chunks": summary["chunks"],
        "volumes": summary["volumes"], "logical_bytes": summary["logical_bytes"],
        "packed_bytes": summary["packed_bytes"],
        "elapsed_seconds": round(time.monotonic() - started, 3),
        "payload_verified": False,
    }, summary

def compare(a, b):
    if a is None or b is None:
        return {"metadata": "Incomplete", "payload_verified": False}
    different = [k for k in sorted(a) if a[k] != b[k]]
    return {"metadata": "Mismatch" if different else "Match",
            "different_fields": different, "payload_verified": False}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", nargs="+", type=pathlib.Path)
    parser.add_argument("--compare", action="store_true", help="compare two metadata summaries only")
    args = parser.parse_args()
    if args.compare and len(args.index) != 2:
        parser.error("--compare requires exactly two archive paths")
    if len(args.index) > 64:
        parser.error("maximum 64 datasets")
    reports, summaries = [], []
    for i, path in enumerate(args.index, 1):
        label = f"Dataset {i:03d}"
        try:
            report, summary = audit(path, label)
        except (OSError, ValueError, struct.error) as exc:
            # Do not publish exception text, as it may contain private paths.
            report = {"dataset": label, "status": "FAIL",
                      "error_type": type(exc).__name__, "payload_verified": False}
            summary = None
        reports.append(report)
        summaries.append(summary)
    result = {"datasets": reports, "scope": "metadata_structure_only"}
    if args.compare:
        result["comparison"] = compare(*summaries)
    print(json.dumps(result, indent=2))
    return int(any(s is None for s in summaries)
               or (args.compare and result["comparison"]["metadata"] != "Match"))

if __name__ == "__main__":
    sys.exit(main())
