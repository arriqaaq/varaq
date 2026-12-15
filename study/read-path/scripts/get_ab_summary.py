#!/usr/bin/env python3
"""Summarise scripts/get_ab.sh: per engine, the median (min-max) ns per get; per pair, the median
of the per-round throughput ratios (above 1.00x the first is faster), their range, and in how
many rounds the first was faster.
Usage: python3 scripts/get_ab_summary.py <dir> <label> <label> ..."""
import glob
import itertools
import re
import statistics
import sys

d, labels = sys.argv[1], sys.argv[2:]
v = {}
for e in labels:
    v[e] = {}
    for f in glob.glob(f"{d}/get_{e}_*.txt"):
        r = int(re.search(r"_(\d+)\.txt$", f).group(1))
        m = re.search(r"get 1 thread\s+[\d.]+M ops/s\s+([\d.]+) ns/op", open(f).read())
        v[e][r] = float(m.group(1))
n = len(v[labels[0]])
print(f"single-thread gets, {n} rounds in rotating order")
for e in labels:
    xs = sorted(v[e].values())
    print(f"  {e:<10} {statistics.median(xs):7.1f} ns/get ({xs[0]:.1f}–{xs[-1]:.1f})")
for a, b in itertools.combinations(labels, 2):
    rs = [v[b][r] / v[a][r] for r in v[a] if r in v[b]]
    faster = sum(x > 1 for x in rs)
    print(f"  {a} ÷ {b}: {statistics.median(rs):.3f}× ({min(rs):.3f}–{max(rs):.3f}), "
          f"{a} faster in {faster} of {len(rs)} rounds")
