#!/usr/bin/env python3
"""Per-operation counts from scripts/cg_ab.sh, one column per build, and each build's change
against the first. phase_get is 1.2M gets (the 1M-get warm-up and 200K measured), phase_range64
50K scans of 64 keys, phase_full_scan 1M keys, phase_load_tree 1M inserts.
Usage: cg_ab_summary.py <dir> <label>...   (reads <dir>/cg_<label>.out)"""
import os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cg_inclusive import inclusive

OPS = {"phase_get": (1_200_000, "get"), "phase_full_scan": (1_000_000, "full scan, per key"),
       "phase_range64": (50_000, "Range64, per scan"), "phase_load_tree": (1_000_000, "insert")}
PHASE = re.compile(r"^(?:\w+::)?(phase_get|phase_range64|phase_full_scan|phase_load_tree)$")
EV = [("Ir", "instructions"), ("Dr", "data reads"), ("D1m", "L1d misses"), ("DLm", "LL misses")]


def load(path):
    res, summary = inclusive(path, lambda n: (m := PHASE.match(n)) and m[1])
    if sum(c["Ir"] for c in res.values()) != summary["Ir"]:
        print(f"{path}: phases do not add up to the file total", file=sys.stderr)
    for c in res.values():
        c["D1m"] = c["D1mr"] + c["D1mw"]
        c["DLm"] = c["DLmr"] + c["DLmw"]
    return res


d, labels = sys.argv[1], sys.argv[2:]
runs = {l: load(f"{d}/cg_{l}.out") for l in labels}
for ph, (n, unit) in OPS.items():
    print(f"\n{unit} ({ph}, per op)")
    print(f"  {'':14}" + "".join(f"{l:>16}" for l in labels))
    for ev, name in EV:
        vals = [runs[l][ph][ev] / n if ph in runs[l] else float("nan") for l in labels]
        cells = [f"{vals[0]:16.2f}"] + [f"{v:9.2f} {100 * (v / vals[0] - 1):+5.1f}%" for v in vals[1:]]
        print(f"  {name:14}" + "".join(cells))
