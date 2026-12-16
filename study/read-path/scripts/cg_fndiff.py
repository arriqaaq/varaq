#!/usr/bin/env python3
"""Per-function difference of two instruction-level callgrind runs (--dump-instr=yes).

Each instruction's cost goes to the innermost varaq function in its inline chain (as
cg_inline.py reads it from the binary's line tables). An instruction with no source line is
labelled with the machine-code function's own name, e.g. lower_bound_slot<512>: register moves
and spills the compiler added.

Usage: cg_fndiff.py <ops> <out A> <binary A> <out B> <binary B>
"""
import os
import sys
from collections import defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cg_inline as C  # noqa: E402


def agg(path, binary):
    cost = C.parse(path)
    name = os.path.basename(binary)
    mine = [a for (o, a) in cost if o and o.endswith(name)]
    chains = C.chains(binary, mine, 0)
    per, total = defaultdict(int), 0
    for (o, a), ir in cost.items():
        total += ir
        if not (o and o.endswith(name)):
            per["(outside)"] += ir
            continue
        chain = chains.get(a, [])
        fn = next((f for f, loc in chain if "/varaq/src/" in loc), chain[-1][0] if chain else "?")
        per[fn] += ir
    return per, total


if __name__ == "__main__":
    ops = int(sys.argv[1])
    a, ta = agg(sys.argv[2], sys.argv[3])
    b, tb = agg(sys.argv[4], sys.argv[5])
    print(f"total per op: {ta / ops:.2f} vs {tb / ops:.2f} ({(ta - tb) / ops:+.2f})")
    diffs = sorted(((a.get(k, 0) - b.get(k, 0), k) for k in set(a) | set(b)), key=lambda x: -abs(x[0]))
    for d, k in diffs[:14]:
        print(f"  {d / ops:+8.2f}  {k[:110]}")
