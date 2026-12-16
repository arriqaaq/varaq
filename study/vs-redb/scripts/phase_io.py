#!/usr/bin/env python3
"""Bytes the disk wrote during each step of a sampled run: pairs a run's output (from
scripts/run_one.sh, each line stamped with seconds since start) with scripts/sampler.py's
samples, and for each step (the time between two output lines) prints its length, the MB
written to vda, and the write rate.

  scripts/phase_io.py <run.txt> <samples.jsonl>
"""
import bisect
import json
import re
import sys

lines = [l for l in open(sys.argv[1]).read().splitlines()
         if re.match(r"\s+[\d.]+ \w+: ", l) and "file " not in l and "result" not in l]
rows = [json.loads(l) for l in open(sys.argv[2])]
times = [r["t"] for r in rows]


def written(t):
    i = min(bisect.bisect_left(times, t), len(rows) - 1)
    return rows[i]["disk"][1] * 512


prev = 0.0
for l in lines:
    t = float(l.split()[0])
    label = re.sub(r"^\s+[\d.]+ \w+: ", "", l)[:60]
    mb = (written(t) - written(prev)) / 1e6
    print(f"{t - prev:6.1f} s {mb:8.0f} MB {mb / max(t - prev, 1e-9):6.0f} MB/s  {label}")
    prev = t
