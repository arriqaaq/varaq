#!/usr/bin/env python3
"""Sums a varaq phase profile from `perf script` into the categories the README reports.

  perf script -i cpu.data -F comm,ip,sym > cpu.txt
  scripts/perf_agg.py cpu cpu.txt
  perf script -i offcpu.data -F comm,tid,time,trace,ip,sym > offcpu.txt
  scripts/perf_agg.py offcpu offcpu.txt

Frames are matched by a piece of their (v0-mangled) symbol, which perf leaves mangled.
"""
import collections
import sys

HARNESS = "redb_vs_varaq"
CHECKPOINTER = "varaq-checkpoin"

# cpu mode: share of the harness thread's samples whose stack holds the frame (inclusive, so the
# shares overlap).
CPU = [
    ("Tree::insert_staged: install the removal in the leaf and log it", "13insert_staged"),
    ("Transaction::read_stored_into: read the stored tuple for the undo log", "16read_stored_into"),
    ("Ack::wait: the chunk commits", "3Ack4wait"),
    ("  Db::collect: purge the acknowledged removals from the leaves", "2Db7collect"),
    ("the harness's own loop (fastrand)", "fastrand"),
]
CHECKPOINTER_CPU = [
    ("Db::checkpoint_increment", "20checkpoint_increment"),
    ("  Tree::write_back_every_page: visit the pool's frames, write the dirty ones", "21write_back_every_page"),
    ("    BufferFrame::page_id, as the visit checks each frame", "11BufferFrame7page_id"),
    ("    pwrite of the pages (FileExt::write_at)", "7FileExt8write_at"),
    ("  crc32c (page checksums)", "crc32"),
]

# offcpu mode: each switch-out of the harness thread goes to the first category whose frame its
# stack holds.
OFFCPU = [
    ("Db::make_room: wait for a checkpoint to free log-ring space", "9make_room"),
    ("fdatasync of the log (Wal::flush)", "datasync"),
    ("wait for the log ring's mutex", "4RingE4lock"),
    ("wait for another thread's log sync (SharedBarrier::park)", "SharedBarrier4park"),
    ("buffer pool's retired-frame mutex", "owe_retired"),
]


def samples(path):
    cur = None
    for line in open(path, errors="replace"):
        if not line.strip():
            continue
        if not line[0].isspace():
            if cur is not None:
                yield cur
            cur = (line.strip(), [])
        else:
            parts = line.split(None, 1)
            cur[1].append(parts[1].strip() if len(parts) > 1 else "")
    if cur is not None:
        yield cur


def has(frames, piece):
    return any(piece in f for f in frames)


def cpu(path):
    all_ = list(samples(path))
    main = [f for h, f in all_ if h.startswith(HARNESS)]
    ck = [f for h, f in all_ if h.startswith(CHECKPOINTER)]
    print(f"{len(all_)} samples at 199 Hz: harness thread {len(main)} "
          f"({len(main) / 199:.1f} CPU-s), checkpointer {len(ck)} ({len(ck) / 199:.1f} CPU-s)")
    print(f"harness samples whose unwind stops before main (truncated): "
          f"{sum(not has(f, 'benchmark') for f in main) / len(main) * 100:.1f}%")
    print("harness thread, inclusive:")
    for name, piece in CPU:
        print(f"  {sum(has(f, piece) for f in main) / len(main) * 100:5.1f}%  {name}")
    print("checkpointer thread, inclusive:")
    for name, piece in CHECKPOINTER_CPU:
        print(f"  {sum(has(f, piece) for f in ck) / len(ck) * 100:5.1f}%  {name}")


def offcpu(path):
    outs = []
    for head, frames in samples(path):
        if not head.startswith(HARNESS):
            continue
        fields = head.split()
        outs.append((float(fields[2].rstrip(":")), frames))
    outs.sort(key=lambda o: o[0])
    span = outs[-1][0] - outs[0][0]
    count = collections.Counter()
    gap = collections.Counter()
    for i, (t, frames) in enumerate(outs):
        name = next((n for n, piece in OFFCPU if has(frames, piece)), "other")
        count[name] += 1
        gap[name] += (outs[i + 1][0] - t) if i + 1 < len(outs) else 0.0
    print(f"harness thread: {len(outs)} switch-outs over {span:.1f} s")
    print("switch-outs | time to the thread's next switch-out (the wait plus the run after it) | where")
    for name, n in sorted(count.items(), key=lambda kv: -gap[kv[0]]):
        print(f"  {n:6d} | {gap[name]:6.1f} s | {name}")


if __name__ == "__main__":
    {"cpu": cpu, "offcpu": offcpu}[sys.argv[1]](sys.argv[2])
