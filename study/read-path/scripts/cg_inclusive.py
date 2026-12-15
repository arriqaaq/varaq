#!/usr/bin/env python3
"""Exact inclusive cost of named functions, read straight from a callgrind output file.

callgrind_annotate --inclusive splits a function into one row per source file. When a phase
inlines its work from another crate, the row for the phase's own file can hold only a few
instructions (bbtree-store's full scan showed 8). Here the cost of a function is every cost
line recorded while that function is current, whatever file the line came from, plus the
inclusive cost of every call it makes. The phase functions are not recursive, so this does
not double count.

Usage as a script: cg_inclusive.py <callgrind.out> <function name>...
"""
import sys

EVENTS = ["Ir", "Dr", "Dw", "I1mr", "D1mr", "D1mw", "ILmr", "DLmr", "DLmw"]


def _name(table, value):
    # "(id) name" defines a compressed name; "(id)" refers back to it.
    value = value.strip()
    if value.startswith("("):
        end = value.index(")")
        key, rest = value[1:end], value[end + 1:].strip()
        if rest:
            table[key] = rest
        return table[key]
    return value


def inclusive(path, wanted):
    """Return {key: {event: count}} and the file's summary line. wanted is a list of function
    names, or a function mapping a function name to the key to add its cost to (None: skip)."""
    if callable(wanted):
        key_of = wanted
    else:
        names = set(wanted)
        key_of = lambda n: n if n in names else None  # noqa: E731
    fns = {}
    events = EVENTS
    out = {}
    summary = None
    cur = None
    with open(path) as f:
        for raw in f:
            line = raw.rstrip("\n")
            if not line:
                continue
            c = line[0]
            if c.isdigit() or c in "+-*":
                # A self cost, or the inclusive cost of the call named by the "calls=" line above.
                if cur is not None:
                    acc = out.setdefault(cur, [0] * len(EVENTS))
                    for i, v in enumerate(line.split()[1:]):
                        acc[i] += int(v)
                continue
            if line.startswith("fn="):
                cur = key_of(_name(fns, line[3:]))
            elif line.startswith("cfn="):
                _name(fns, line[4:])
            elif line.startswith("events:"):
                events = line.split()[1:]
            elif line.startswith("summary:"):
                summary = dict(zip(events, map(int, line.split()[1:])))
    return {k: dict(zip(events, v)) for k, v in out.items()}, summary


if __name__ == "__main__":
    res, summary = inclusive(sys.argv[1], sys.argv[2:])
    print("summary", summary)
    for name, ev in res.items():
        print(name, ev)
