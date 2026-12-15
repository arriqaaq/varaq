#!/usr/bin/env python3
"""Summarise scripts/rotate.sh: varaq main and this branch (raw Tree), vmcache and cbtree's Db
on cbtree's in-memory phases. Each round ran all four back to back (order rotating), so each
round gives one ratio per pair. Ratio cells are throughput ratios (above 1.00x: the first engine
is faster), the median of the per-round ratios with their range.
With a fifth engine (rotate.sh's PREV, files layers_round3_*), its column and the branch's ratio to
it come first among the ratios. Labels for the branch and that engine can be given.
Usage: python3 scripts/rotate_summary.py <dir> [branch label] [round3 label]
"""
import os, re, statistics, sys
from glob import glob

D = sys.argv[1]
BRANCH = sys.argv[2] if len(sys.argv) > 2 else "varaq branch"
PREV = sys.argv[3] if len(sys.argv) > 3 else "varaq round 3"
ENGINES = [("cbtree", "cbtree Db"), ("vmcache", "vmcache"), ("main", "varaq main"), ("branch", BRANCH)]
HAS_PREV = bool(glob(os.path.join(D, "layers_round3_*.txt")))
if HAS_PREV:
    ENGINES.append(("round3", PREV))
METRICS = [
    ("load (ns/insert)", r"^[^:]+: load \d+ ops/s \(([\d.]+) ns/op\)"),
    ("get, 1 thread (ns/get)", r"^[^:]+: get 1 thread\s+[\d.]+M ops/s\s+([\d.]+) ns/op"),
    ("get, 4 threads (ns/get)", r"^[^:]+: get\s+4 threads\s+[\d.]+M ops/s\s+([\d.]+) ns/op"),
    ("get, 16 threads (ns/get)", r"^[^:]+: get 16 threads\s+[\d.]+M ops/s\s+([\d.]+) ns/op"),
    ("full scan (ns/key)", r"^[^:]+: full scan \d+ keys\s+[\d.]+M keys/s\s+([\d.]+) ns/key"),
    ("Range64 (ns/scan)", r"^[^:]+: range64\s+\d+K scans/s\s+([\d.]+) ns/scan"),
]
CHECKS = [("get sink", r"get 1 thread.*sink=(\d+)"), ("full scan keys", r"full scan (\d+) keys"),
          ("range avg keys", r"range64.*avg ([\d.]+) keys")]
PAIRS = [("branch", "main"), ("branch", "vmcache"), ("branch", "cbtree"), ("main", "vmcache"), ("main", "cbtree")]
if HAS_PREV:
    PAIRS.insert(0, ("branch", "round3"))


def per_round(e, rx):
    out = {}
    for f in glob(os.path.join(D, f"layers_{e}_*.txt")):
        r = int(re.search(r"_(\d+)\.txt$", f).group(1))
        m = re.search(rx, open(f).read(), re.M)
        if m:
            out[r] = float(m.group(1))
    return out


def cell(d):
    v = list(d.values())
    return f"{statistics.median(v):.1f} ({min(v):.1f}–{max(v):.1f})" if v else "—"


def ratio(fast_ns, slow_ns):
    rs = [slow_ns[r] / fast_ns[r] for r in sorted(fast_ns) if r in slow_ns and fast_ns[r]]
    return f"{statistics.median(rs):.2f}× ({min(rs):.2f}–{max(rs):.2f})" if rs else "—"


n = len(glob(os.path.join(D, "layers_branch_*.txt")))
print(f"cbtree's in-memory phases, 1M keys (20 B keys, 32 B values), 400k gets per thread; {n} rounds")
print("Engine cells: median (min–max) ns. Ratio cells: median of per-round throughput ratios (min–max).\n")
print("| metric | " + " | ".join(l for _, l in ENGINES) + " |")
print("|---|" + "---:|" * len(ENGINES))
data = {}
for label, rx in METRICS:
    data[label] = {e: per_round(e, rx) for e, _ in ENGINES}
    print(f"| {label} | " + " | ".join(cell(data[label][e]) for e, _ in ENGINES) + " |")
names = dict(ENGINES)
print("\n| metric | " + " | ".join(f"{names[a]} ÷ {names[b]}" for a, b in PAIRS) + " |")
print("|---|" + "---:|" * len(PAIRS))
for label, _ in METRICS:
    d = data[label]
    print(f"| {label} | " + " | ".join(ratio(d[a], d[b]) for a, b in PAIRS) + " |")
print("\nChecks (same answer from every engine and round):")
for label, rx in CHECKS:
    vals = {e: sorted(set(per_round(e, rx).values())) for e, _ in ENGINES}
    print(f"  {label}: " + "; ".join(f"{e} {v}" for e, v in vals.items()))
