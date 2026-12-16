#!/usr/bin/env python3
"""Finds the stretches in scripts/sampler.py's samples where the disk (vda) had requests in
flight and was busy, yet completed no request: time the device held I/O without answering.

  scripts/device_stalls.py <samples.jsonl> [shortest s, default 0.3]

Prints each stretch (start, length, requests in flight, and what the main thread was doing),
then the total.
"""
import json
import sys

rows = [json.loads(l) for l in open(sys.argv[1])]
shortest = float(sys.argv[2]) if len(sys.argv) > 2 else 0.3
total, start, flight, main = 0.0, None, 0, ""
for prev, r in zip(rows, rows[1:]):
    d0, d1 = prev["disk"], r["disk"]
    if not d0 or not d1:
        continue
    held = d1[0] == d0[0] and d1[3] > 0 and d1[4] > d0[4]
    if held and start is None:
        start, flight = prev["t"], d1[3]
        m = [t for t in r["th"].values() if t["c"].startswith("redb_vs")]
        main = f"main {m[0]['s']} syscall {m[0]['sc']} {m[0]['w']}" if m else ""
    elif not held and start is not None:
        length = prev["t"] - start
        if length >= shortest:
            print(f"{start:7.1f} s: {length:4.1f} s with {flight} in flight, no completions ({main})")
            total += length
        start = None
print(f"total {total:.1f} s")
