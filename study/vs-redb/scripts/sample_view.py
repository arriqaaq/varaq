#!/usr/bin/env python3
"""Shows scripts/sampler.py's samples as a timeline, one row per step.

  scripts/sample_view.py <samples.jsonl> [from s] [to s] [step s]

Columns: per thread of interest (the benchmark's main thread and the checkpointer), the share of
the step it ran (CPU), the share of samples it was runnable (R), sleeping (S) or in
uninterruptible sleep (D), and its most common syscall (202 futex, 75 fdatasync, 18 pwrite64,
17 pread64) and wchan; for the machine, CPU steal and iowait (share of all CPUs), disk writes
(MB/s), dirty and writeback (MB), direct-reclaim stalls, and PSI some-stall time for io and
memory (ms per second).
"""
import collections
import json
import sys

path = sys.argv[1]
lo = float(sys.argv[2]) if len(sys.argv) > 2 else 0.0
hi = float(sys.argv[3]) if len(sys.argv) > 3 else 1e9
step = float(sys.argv[4]) if len(sys.argv) > 4 else 1.0
HZ = 100  # USER_HZ
THREADS = (("main", "redb_vs_varaq"), ("ckpt", "varaq-checkpoin"))

rows = [json.loads(l) for l in open(path)]


def thread(sample, prefix):
    for tid, th in sample["th"].items():
        if th["c"].startswith(prefix):
            return tid, th
    return None, None


print(f"{'t':>6} | " + " | ".join(f"{n:>4} cpu R/S/D  sc:wchan" for n, _ in THREADS)
      + " | steal iowait | wMB/s dirtyMB wbMB | dstall | psi io mem")
bucket = []
start = None
for i, r in enumerate(rows):
    if r["t"] < lo or r["t"] > hi:
        continue
    if start is None:
        start = r
    bucket.append(r)
    if r["t"] - start["t"] >= step:
        first, last = start, r
        dt = last["t"] - first["t"]
        parts = []
        for name, prefix in THREADS:
            tid0, a = thread(first, prefix)
            tid1, b = thread(last, prefix)
            if a is None or b is None:
                parts.append(f"{name:>4} {'-':>21}")
                continue
            cpu = (b["cpu"] - a["cpu"]) / HZ / dt * 100
            states = collections.Counter(thread(x, prefix)[1]["s"] for x in bucket if thread(x, prefix)[1])
            n = sum(states.values())
            where = collections.Counter(
                (thread(x, prefix)[1]["sc"], thread(x, prefix)[1]["w"]) for x in bucket if thread(x, prefix)[1])
            (sc, w), _ = where.most_common(1)[0]
            parts.append(f"{name:>4} {cpu:3.0f}% {states['R']*100//n:3d}/{states['S']*100//n:3d}/{states['D']*100//n:3d} {sc}:{w[:18]}")
        c0, c1 = first["cpu"], last["cpu"]
        total = sum(c1) - sum(c0)
        steal = (c1[7] - c0[7]) / total * 100 if total else 0
        iow = (c1[4] - c0[4]) / total * 100 if total else 0
        d0, d1 = first["disk"], last["disk"]
        wmb = (d1[1] - d0[1]) * 512 / 1e6 / dt if d0 and d1 else 0
        dirty = last["mem"].get("Dirty", 0) / 1024
        wb = last["mem"].get("Writeback", 0) / 1024
        stall = sum(last["vm"].get(k, 0) - first["vm"].get(k, 0) for k in ("allocstall_normal", "allocstall_movable"))
        pio = (last["psi"]["io_some"] - first["psi"]["io_some"]) / 1000 / dt
        pmem = (last["psi"]["memory_some"] - first["psi"]["memory_some"]) / 1000 / dt
        print(f"{first['t']:6.1f} | " + " | ".join(parts)
              + f" | {steal:4.1f}% {iow:5.1f}% | {wmb:5.0f} {dirty:6.0f} {wb:5.0f} | {stall:6d} | {pio:4.0f} {pmem:4.0f}")
        bucket = [r]
        start = r
