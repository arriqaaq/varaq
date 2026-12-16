#!/usr/bin/env python3
"""Self cost of a callgrind phase by inline chain: who the instructions are really for.

Needs a callgrind file written with --dump-instr=yes --compress-pos=no and a binary with line
tables. Each instruction address of the binary is resolved with `addr2line -i -f -a`, which
gives the whole chain of inlined functions at that address (innermost first). An instruction
is charged by the first frame of its chain, innermost first, that is one of a category's
anchor functions, so std code inlined into, say, predict() counts as translation. Addresses outside the
binary (libc's memmove) are charged by their symbol name.

Usage: cg_inline.py <callgrind.out> <binary> <ops> get|scan [--fns N] [--remap FROM=TO] [--event E]
--event charges another of the file's events (D1mr, DLmr, ...) in place of instructions (Ir).
"""
import os, re, subprocess, sys
from collections import defaultdict

FN = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:unsafe\s+)?(?:extern\s+\"C\"\s+)?fn\s+(\w+)")
_src = {}
# --remap FROM=TO: read the source of a binary built from another tree (main) at TO, so each
# line is labelled by the function that held it in that tree.
REMAP = [tuple(a.split("=", 1)) for i, a in enumerate(sys.argv) if i and sys.argv[i - 1] == "--remap"]


def label(name, loc):
    """'varaq/src/tree.rs:predict' for local code (the fn enclosing that line, so closures land in
    their function), 'std:<name>' for the standard library, the bare name otherwise."""
    m = re.match(r"(.*?):(\d+)", loc)
    if not m or m.group(1) == "??":
        return name
    path, line = m.group(1), int(m.group(2))
    if "/library/" in path:
        return "std:" + re.sub(r"[<>]", "", name).split("::")[-1]
    if path not in _src:
        try:
            real = path
            for frm, to in REMAP:
                if real.startswith(frm):
                    real = to + real[len(frm):]
            _src[path] = open(real).read().split("\n")
        except OSError:
            _src[path] = None
    src = _src[path]
    short = path.split("/crates/")[-1] if "/crates/" in path else os.path.basename(path)
    if src:
        for i in range(min(line, len(src)) - 1, -1, -1):
            f = FN.match(src[i])
            if f:
                return f"{short}:{f.group(1)}"
    return f"{short}:{name}"

# Anchors: the first frame of an instruction's inline chain (innermost first) that matches one
# of these decides its category, so helpers (peek_words, wide_from_words, std code) count for the
# function that called them. Labels are 'file:fn' (local code) or a bare name (no location).
CATS = {
    "get": [
        ("harness loop (key pick, sink)", r"layers\.rs:|^read_one$|^xorshift64$"),
        ("hot-frame promotion (maybe_promote)", r"(^|:)(maybe_promote|promote_roll|promote_into)$"),
        ("parent hint (note_parent)", r"(^|:)note_parent$|frame\.rs:record$"),
        ("page-id translation: predict, confirm, hash table, frame checks",
         r"(^|:)(predict|predict_latched|predict_then_confirm|confirm|lookup_noted|resolve|warm_if_cooling|lookup_hashed|mix|bucket_of_hash|preferred_frame_of)$|bufmgr/|frame\.rs:"),
        ("fence checks (covers)", r"(^|:)covers$"),
        ("in-node search (child_of, lower_bound)", r"(^|:)(child_of|child_at|lower_bound|lower_bound_counted|lower_bound_slot|count_and_prefix|lower_bound_by|hinted_range|wide_at|equals_at)$"),
        ("node header (kind)", r"(^|:)kind$"),
        ("latch: optimistic version, recheck", r"latch\.rs:(optimistic|recheck|unchanged_since|sampled)$"),
        ("leaf value copy out (read_entry, sink)", r"(^|:)(read_entry|read_into|lookup_into|payload_sized)$|value\.rs:"),
        ("descent loop, retry and error plumbing", r"tree\.rs:"),
    ],
    "vmget": [  # vmcache (harness/vmcache_layers.cpp), C++ names
        ("harness loop (key pick, sink)", r"phase_get|xs\("),
        ("in-node search (lowerBound, searchHint, lookupInner)", r"lowerBound|searchHint|lookupInner|getChild|BTreeNode::head|(^|:)head\("),
        ("optimistic latch + page addressing (GuardO, toPtr)", r"GuardO|checkVersionAndRestart|getPageState|toPtr|PageState"),
        ("leaf value copy out", r"getPayload|BTree::lookup"),
        ("descent loop (findLeafO)", r"findLeafO|BTree::"),
    ],
    "scan": [
        ("harness visitor (count, checksum)", r"layers\.rs:"),
        ("leaf copy (words_into) and row check (rows_in_copy)", r"(^|:)(words_into|rows_in_copy)$"),
        ("visit rows from the copy (visit_snapshot)", r"(^|:)visit_snapshot$"),
        ("copy each row into the batch (entry_into, slots_into)", r"(^|:)(entry_into|slots_into|prefix_into)$"),
        ("batch bookkeeping (value_of, Batch, LineBuf)", r"scan\.rs:(value_of|get|push|restart|clear|widen|narrow|len)$|linebuf\.rs:"),
        ("chunk loop and recheck (copy_chunk, rest_of_leaf)", r"(^|:)(copy_chunk|rest_of_leaf|next_chunk|chunk_end)$|latch\.rs:(recheck|optimistic|unchanged_since)$"),
        ("leaf hop and descent (read_leaf_via, read_one_leaf, walk)", r"scan\.rs:|tree\.rs:|bufmgr/|frame\.rs:|node/"),
    ],
}


# Helpers charged at their call sites. A bare hex name is a PLT stub (memcmp@plt in vmcache).
HELPER = re.compile(r"::peek_words$|::copy_bytes$|latch::fixed|::peek$|^__mem(cpy|move|cmp|set)|^mem(cpy|move|cmp|set)|^0x[0-9a-f]+$")


def _intern(table, value):
    value = value.strip()
    if value.startswith("("):
        end = value.index(")")
        key, rest = value[1:end], value[end + 1:].strip()
        if rest:
            table[key] = rest
        return table.get(key, "")
    return value


def parse(path, event="Ir"):
    """{(ob, addr): Ir} of self cost; positions are absolute (--compress-pos=no).
    Small helpers that are real calls (HELPER: peek_words, copy_bytes, libc's memcpy) are
    charged at their call sites, with the call's inclusive cost, so they count for the code
    that called them; their own self cost is then skipped. A helper's calls to other helpers
    are inside its inclusive cost already and are not charged again."""
    obs, fns = {}, {}
    cost = defaultdict(int)
    col = 2
    ob = fn = cfn = callee = None
    skip = False
    with open(path) as f:
        for raw in f:
            if not raw or raw == "\n":
                continue
            if raw.startswith("events:"):
                col = 2 + raw.split()[1:].index(event)
                continue
            if raw.startswith("0x"):
                p = raw.split()
                ir = int(p[col]) if len(p) > col else 0
                if skip:
                    skip = False
                    if callee and HELPER.search(callee) and not (fn and HELPER.search(fn)):
                        cost[(ob, int(p[0], 16))] += ir
                    continue
                if fn and HELPER.search(fn):
                    continue
                cost[(ob, int(p[0], 16))] += ir
                continue
            key, _, val = raw.rstrip("\n").partition("=")
            if key == "ob":
                ob = _intern(obs, val)
            elif key == "cob":
                _intern(obs, val)
            elif key == "fn":
                fn = _intern(fns, val)
            elif key == "cfn":
                cfn = _intern(fns, val)
            elif key == "calls":
                skip, callee = True, cfn
    return cost


def chains(binary, addrs, base):
    out = {}
    addrs = sorted(addrs)
    for i in range(0, len(addrs), 4000):
        part = addrs[i:i + 4000]
        res = subprocess.run(["addr2line", "-i", "-f", "-C", "-a", "-e", binary] + [hex(a - base) for a in part],
                             capture_output=True, text=True, check=True).stdout.split("\n")
        cur, j = None, 0
        while j < len(res):
            line = res[j]
            if line.startswith("0x"):
                cur = int(line, 16) + base
                out[cur] = []
                j += 1
                continue
            if cur is not None and j + 1 < len(res) and line:
                out[cur].append((label(line, res[j + 1]), res[j + 1]))
                j += 2
                continue
            j += 1
    return out


def main():
    path, binary, ops, mode = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
    nfns = int(sys.argv[sys.argv.index("--fns") + 1]) if "--fns" in sys.argv else 25
    event = sys.argv[sys.argv.index("--event") + 1] if "--event" in sys.argv else "Ir"
    cost = parse(path, event)
    total = sum(cost.values())
    mine = [a for (o, a) in cost if o and o.endswith(binary.split("/")[-1])]
    base = 0  # callgrind writes addresses relative to the object (phase_get = its nm address)
    ch = chains(binary, mine, base)
    cats = [(n, re.compile(p)) for n, p in CATS[mode]]
    per_cat, per_fn = defaultdict(int), defaultdict(int)
    unresolved = 0
    for (o, a), ir in cost.items():
        if not (o and o.endswith(binary.split("/")[-1])):
            name = f"outside the binary: {o.split('/')[-1] if o else '?'}"
            per_cat[name] += ir; per_fn[name] += ir
            continue
        chain = ch.get(a, [])
        if not chain or chain[0][0] == "??":
            unresolved += ir
            per_cat["unresolved"] += ir
            continue
        names = [fn for fn, _ in chain]
        varaq = next((fn for fn, loc in chain if "/varaq/src/" in loc or "/src/bin/" in loc), names[-1])
        per_fn[varaq[:90]] += ir
        hit = None
        for fn in names:
            bare = fn if "/" in fn else re.sub(r"<[^<>]*>", "", re.sub(r"<[^<>]*>", "", fn)).split("::")[-1]
            hit = next((n for n, rx in cats if rx.search(bare) or rx.search(fn)), None)
            if hit:
                break
        if hit:
            per_cat[hit] += ir
        else:
            per_cat["other: " + varaq[:70]] += ir
    unit = "instructions" if event == "Ir" else event
    print(f"{path.split('/')[-1]}: {total / ops:.2f} {unit} per op over {ops:,} ops")
    print("\nBy category (first match in the inline chain, innermost first):")
    least, fmt = (1, "8.1f") if event == "Ir" else (0.02, "8.2f")
    for n, v in sorted(per_cat.items(), key=lambda kv: -kv[1]):
        if v / ops >= least:
            print(f"  {v / ops:{fmt}}  {100 * v / total:5.1f}%  {n}")
    rest = sum(v for v in per_cat.values() if v / ops < least)
    print(f"  {rest / ops:{fmt}}  {100 * rest / total:5.1f}%  (smaller rows)")
    print(f"\nBy innermost varaq function ({nfns} largest):")
    for n, v in sorted(per_fn.items(), key=lambda kv: -kv[1])[:nfns]:
        print(f"  {v / ops:8.1f}  {100 * v / total:5.1f}%  {n}")


if __name__ == "__main__":
    main()
