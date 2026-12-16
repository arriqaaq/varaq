#!/usr/bin/env python3
"""Samples a running process and the machine from /proc, 10 times a second, as JSON lines.

  scripts/sampler.py <pid> <out.jsonl> [interval seconds]

Per tick: for each thread of the process, its state, the CPU it used since the last tick,
its wchan, the syscall it sits in, and (for threads in uninterruptible sleep) its kernel
stack; for the machine, CPU time by kind (steal included), memory, dirty and writeback pages,
reclaim and stall counters, pressure (PSI), and the disk's writes. Reading /proc costs little
CPU, so the run can go on as usual; it ends when the process does.
"""
import json
import os
import sys
import time

pid, out = int(sys.argv[1]), sys.argv[2]
interval = float(sys.argv[3]) if len(sys.argv) > 3 else 0.1
VMSTAT = ("nr_dirty", "nr_writeback", "nr_dirty_threshold", "nr_dirty_background_threshold",
          "pgscan_kswapd", "pgscan_direct", "allocstall_normal", "allocstall_movable",
          "pgmajfault", "workingset_refault_file", "compact_stall", "thp_fault_alloc")
MEMINFO = ("MemFree", "MemAvailable", "Cached", "Dirty", "Writeback", "AnonPages", "Shmem")


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""


def disk():
    for line in read("/proc/diskstats").splitlines():
        f = line.split()
        if len(f) > 13 and f[2] == "vda":
            # writes completed, sectors written, ms writing, in flight, ms doing io
            return [int(f[7]), int(f[9]), int(f[10]), int(f[11]), int(f[12])]
    return None


start = time.monotonic()
with open(out, "w") as o:
    while os.path.exists(f"/proc/{pid}"):
        t = time.monotonic() - start
        threads = {}
        for tid in os.listdir(f"/proc/{pid}/task") if os.path.exists(f"/proc/{pid}/task") else []:
            base = f"/proc/{pid}/task/{tid}"
            stat = read(f"{base}/stat")
            if not stat:
                continue
            comm = stat[stat.index("(") + 1:stat.rindex(")")]
            rest = stat[stat.rindex(")") + 2:].split()
            state, cpu = rest[0], int(rest[11]) + int(rest[12])
            entry = {"c": comm, "s": state, "cpu": cpu, "w": read(f"{base}/wchan"),
                     "sc": read(f"{base}/syscall").split(" ")[0].strip()}
            if state == "D":
                entry["k"] = [l.split(" ", 1)[1].split("+")[0] for l in read(f"{base}/stack").splitlines()[:8]]
            threads[tid] = entry
        cpu = read("/proc/stat").splitlines()[0].split()[1:9]
        mem = {}
        for line in read("/proc/meminfo").splitlines():
            k, v = line.split(":", 1)
            if k in MEMINFO:
                mem[k] = int(v.split()[0])
        vm = {}
        for line in read("/proc/vmstat").splitlines():
            k, v = line.split()
            if k in VMSTAT:
                vm[k] = int(v)
        psi = {}
        for kind in ("cpu", "io", "memory"):
            for line in read(f"/proc/pressure/{kind}").splitlines():
                f = line.split()
                psi[f"{kind}_{f[0]}"] = int(f[4].split("=")[1])
        o.write(json.dumps({"t": round(t, 2), "th": threads, "cpu": [int(x) for x in cpu],
                            "mem": mem, "vm": vm, "psi": psi, "disk": disk()}) + "\n")
        time.sleep(max(0.0, interval - ((time.monotonic() - start) - t)))
