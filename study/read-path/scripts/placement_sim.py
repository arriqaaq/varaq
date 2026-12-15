#!/usr/bin/env python3
"""How many of a run of page ids cannot sit in their preferred frame, under varaq's `mix` (murmur
fmix64) and under one multiply by 2^64/phi (`spread`, round 4's switch 15). The preferred frame is
the hash's high bits scaled to the pool (`preferred_frame_of`). Pages whose preferred frame another
page already claims are found only through the translation table.

    python3 scripts/placement_sim.py
"""
from collections import Counter

M = (1 << 64) - 1


def mix(h):
    h ^= h >> 33
    h = (h * 0xFF51AFD7ED558CCD) & M
    h ^= h >> 33
    h = (h * 0xC4CEB9FE1A85EC53) & M
    h ^= h >> 33
    return h


def spread(h):
    return (h * 0x9E3779B97F4A7C15) & M


CASES = [
    (65536, 21416, "the layers bench: 21,416 pages, 65,536 frames"),
    (65536, 60000, ""),
    (65536, 65536, "as many pages as frames"),
    (1000, 900, ""),
    (256, 200, ""),
    (4096, 21416, "more pages than frames"),
]
print(f"{'frames':>7} {'pages':>7} | {'mix: displaced':>16} {'most/frame':>10} | "
      f"{'spread: displaced':>17} {'most/frame':>10}")
for frames, pages, note in CASES:
    row = []
    for f in (mix, spread):
        used = Counter((f(p) * frames) >> 64 for p in range(1, pages + 1))
        shut_out = pages - len(used)
        row.append(f"{shut_out:>8} ({shut_out / pages:6.2%}) {max(used.values()):>10}")
    print(f"{frames:>7} {pages:>7} | {row[0]} | {row[1]:>28}  {note}")
