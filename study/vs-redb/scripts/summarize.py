#!/usr/bin/env python3
"""Summarise a series of runs (scripts/series.sh) as markdown tables.

For each row of redb's table: each engine's median over its runs, with the range, and
varaq against redb (a rate ratio, above 1.00x varaq is faster; for len(), redb's time over
varaq's). Then the files' lengths and allocated bytes at the uncompacted-size measurement,
peak RSS and wall time per run, and how many chunks varaq's big transactions took.

Usage: summarize.py <series dir>
"""
import glob
import os
import re
import statistics
import sys
from collections import defaultdict

ROWS = [
    "bulk load", "individual writes", "small batch writes", "sorted inserts", "nosync writes",
    "len()", "random reads", "random range reads", "random reads (4 threads)",
    "random reads (8 threads)", "random reads (16 threads)", "random reads (32 threads)",
    "removals", "retain", "extract_if", "pop", "uncompacted size", "compacted size",
]
UNITS = {
    "bulk load": "key/s", "individual writes": "txn/s", "small batch writes": "key/s",
    "sorted inserts": "key/s", "nosync writes": "txn/s", "random reads": "key/s",
    "random range reads": "scan/s", "removals": "key/s", "retain": "key/s",
    "extract_if": "key/s", "pop": "key/s", "random reads (4 threads)": "key/s",
    "random reads (8 threads)": "key/s", "random reads (16 threads)": "key/s",
    "random reads (32 threads)": "key/s",
}
# Rows where varaq's large transactions are committed in chunks (see the README).
CHUNKED = {"bulk load", "sorted inserts", "removals", "retain", "extract_if", "pop"}


def rate(v):
    for div, suf in ((1e9, "G"), (1e6, "M"), (1e3, "K")):
        if v >= div:
            v /= div
            break
    else:
        suf = ""
    prec = 2 if v < 10 else 1 if v < 100 else 0
    return f"{v:.{prec}f}{suf}"


def gib(b):
    return f"{b / 2**30:.2f} GiB"


def main(d):
    results = defaultdict(lambda: defaultdict(list))
    files = defaultdict(list)
    runs = []
    for path in sorted(glob.glob(os.path.join(d, "run_*.txt")),
                       key=lambda p: int(re.search(r"run_(\d+)_", p).group(1))):
        engine = re.search(r"run_\d+_(\w+)\.txt", path).group(1)
        chunks = []
        for line in open(path):
            m = re.match(r"\s*[\d.]+ result\t(\w+)\t(.+)\t(\S+)$", line)
            if m:
                results[m.group(1)][m.group(2)].append(None if m.group(3) == "NA" else float(m.group(3)))
            m = re.match(r"\s*[\d.]+ (\w+): all files: length (\d+) bytes, allocated (\d+) bytes", line)
            if m:
                files[m.group(1)].append((int(m.group(2)), int(m.group(3))))
            m = re.match(r"\s*[\d.]+ varaq: one transaction committed as (\d+) chunks", line)
            if m:
                chunks.append(int(m.group(1)))
            m = re.match(r"exit (\d+), peak RSS (\d+) MiB, wall (\d+) s", line)
            if m:
                runs.append((os.path.basename(path), engine, int(m.group(1)), int(m.group(2)),
                             int(m.group(3)), chunks))

    print("| | redb | varaq | varaq ÷ redb |")
    print("|---|---:|---:|---:|")
    for row in ROWS:
        a, b = results["redb"].get(row, []), results["varaq"].get(row, [])
        label = f"{row} ({UNITS[row]})" if row in UNITS else row
        if row in CHUNKED:
            label += " *"

        def cell(vals, fmt):
            vals = [v for v in vals if v is not None]
            if not vals:
                return "N/A", None
            med = statistics.median(vals)
            if len(vals) == 1:
                return fmt(med), med
            return f"{fmt(med)} ({fmt(min(vals))}–{fmt(max(vals))})", med

        if row == "len()":
            fmt = lambda s: f"{s * 1000:.0f} ms"
        elif "size" in row:
            fmt = lambda s: gib(s)
        else:
            fmt = rate
        ca, ma = cell(a, fmt)
        cb, mb = cell(b, fmt)
        ratio = ""
        if ma and mb and "size" not in row:
            r = ma / mb if row == "len()" else mb / ma
            ratio = f"{r:.2f}×" if r >= 0.1 else f"{r:.3f}×"
        print(f"| {label} | {ca} | {cb} | {ratio} |")
    print()
    print("Files at the uncompacted-size measurement, median over runs:")
    print()
    print("| | length (what the harness reports) | allocated on disk |")
    print("|---|---:|---:|")
    for engine in ("redb", "varaq", "redb (compacted)"):
        if files.get(engine):
            ls = statistics.median(x[0] for x in files[engine])
            al = statistics.median(x[1] for x in files[engine])
            print(f"| {engine} | {gib(ls)} | {gib(al)} |")
    print()
    print("| run | engine | exit | peak RSS | wall | varaq chunks per big transaction |")
    print("|---|---|---:|---:|---:|---|")
    for name, engine, rc, rss, wall, chunks in runs:
        print(f"| {name} | {engine} | {rc} | {rss / 1024:.1f} GiB | {wall} s | {', '.join(map(str, chunks))} |")


if __name__ == "__main__":
    main(sys.argv[1])
