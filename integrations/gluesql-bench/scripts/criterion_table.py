#!/usr/bin/env python3
"""Prints criterion's median time per benchmark and backend as a markdown table."""
import json
import pathlib
import sys

root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "target/criterion")
groups = ["insert_one", "select_one", "select_many", "select_one_tainted",
          "select_many_tainted", "insert_one_pk", "select_one_pk", "select_many_pk"]
backends = ["memory", "sqlite-memory", "varaq-memory", "redb", "sqlite-file",
            "varaq-file", "varaq-file-eventual", "sled-0.20"]


def fmt(ns):
    if ns is None:
        return "-"
    if ns >= 1e6:
        return f"{ns / 1e6:.2f} ms"
    return f"{ns / 1e3:.1f} µs"


def median(group, backend):
    path = root / group / backend / "new" / "estimates.json"
    if not path.exists():
        return None
    return json.loads(path.read_text())["median"]["point_estimate"]


print("| benchmark | " + " | ".join(backends) + " |")
print("|---|" + "---:|" * len(backends))
for group in groups:
    print(f"| {group} | " + " | ".join(fmt(median(group, b)) for b in backends) + " |")
