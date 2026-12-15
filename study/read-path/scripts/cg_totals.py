#!/usr/bin/env python3
"""Per-op totals of callgrind runs: instructions, data reads, simulated L1d and LL read misses.
Usage: cg_totals.py <ops> label=<cg.out> ..."""
import sys

ops = int(sys.argv[1])
print(f"{'':>16} {'instructions':>12} {'data reads':>10} {'L1d misses':>10} {'LL misses':>9}")
for arg in sys.argv[2:]:
    label, path = arg.split("=", 1)
    ev = tot = None
    for line in open(path):
        if line.startswith("events:"):
            ev = line.split()[1:]
        if line.startswith("totals:"):
            tot = [int(x) for x in line.split()[1:]]
    d = dict(zip(ev, tot))
    print(f"{label:>16} {d['Ir'] / ops:12.2f} {d['Dr'] / ops:10.2f} {d['D1mr'] / ops:10.2f} "
          f"{d['DLmr'] / ops:9.2f}")
