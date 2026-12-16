# Read-path fixes: a prototype, measured

This branch prototypes the fixes that `study/perf-vs-cbtree` section 13 (branch
`claude/perf-study-vs-cbtree`) traced varaq's slow gets and scans to. That section ran vmcache,
the LeanStore group's own B-tree with the same design (4 KiB slotted pages read in place under
optimistic latches), on the same phases. vmcache came within 0.83–1.12× of cbtree, while varaq
spent 3,857 instructions per get against vmcache's 856, with about the same cache misses. So the
gap was in varaq's code, not in the design. This branch removes most of that code.

The base is `origin/main` at `12f187d`, whose `crates/varaq` is 0.3.0 (`8fe0a58`). Each fix has a
`rp_off_*` cfg that switches it back to main's code. So one source builds both ways, and every
number below is an A/B of the same source:

```bash
RUSTFLAGS="--cfg rp_off_snapshot" cargo build --release
```

| switch | fix |
|---|---|
| `rp_off_innerfence` | 1. An inner node's fences are checked only when this descent just read the page from storage |
| `rp_off_leaffence` | 2. A leaf's fences are checked on the same terms |
| `rp_off_onecheck` | 3. Page-id translation checks the frame once, with the page latch sampled inside that check |
| `rp_off_search` | 4. A cheaper in-node search: header, key head, hints, tie compare, child pointer, value copy |
| `rp_off_snapshot` | 5. A scan visits each leaf it reaches by a right link from one validated copy of that leaf |

With every switch on (`final`), against main, in instructions per operation (callgrind):

| phase (per op) | main | this branch | change | vmcache | cbtree |
|---|---:|---:|---:|---:|---:|
| get | 3,857.4 | **2,380.7** | **−38.3%** | 856.4 | 724.7 |
| full scan, per key | 411.8 | **147.8** | **−64.1%** | 78.5 | 53.3 |
| Range64, per scan | 37,230 | **21,740** | **−41.6%** | | |
| insert (tree load) | 7,771.1 | **6,410.2** | **−17.5%** | | |

The vmcache and cbtree columns are section 13's numbers, from the same harnesses and phases.

Cache misses per get, full-scan key and insert are unchanged (LL misses 7.44 against 7.33 per
get; 1.09 against 1.09 per scanned key). Range64 has 14% more LL misses: see
[What it costs](#what-it-costs).

Wall clock, the median of 7 rounds in rotating order (details in [Wall clock](#wall-clock)):

| phase | main | this branch | branch ÷ main | branch ÷ vmcache | branch ÷ cbtree |
|---|---:|---:|---:|---:|---:|
| get, 1 thread (ns) | 1,369.3 | 1,187.3 | 1.16× | 0.51× | 0.48× |
| get, 16 threads (ns) | 277.6 | 257.6 | 1.07× | 0.51× | 0.43× |
| full scan (ns/key) | 53.4 | 27.2 | 1.91× | 0.73× | 0.62× |
| Range64 (ns/scan) | 5,710 | 4,083 | 1.34× | 0.55× | 0.36× |

Ratios are throughput: above 1.00× the branch is faster. Scans keep most of their instruction
cut as time. Gets keep little of theirs: they are now bound by cache misses, and the misses that
vmcache does not have are in page-id translation (the hash bucket and the frame), which these
fixes leave in place. [Not done](#not-done) has the change that would remove them.

[Round 2](#round-2-translation-without-the-table-probe) then removes the hash-table probe from
each level of a descent, and moves the page latch's version onto the frame's cache line: a get
drops to 2,170 instructions, with 17% fewer simulated L1d misses and 11% fewer LL misses.

[Round 3](#round-3-the-search-and-its-plumbing) cuts the search and its plumbing: a get drops to
1,726 instructions (−20.6% on round 2, −55.3% on main), inserts lose 5.0% and Range64 2.9%.
Misses don't move.

[Round 4](#round-4-pages-in-their-preferred-frame) puts a page in its preferred frame when it is
created or faulted in, as PrediCache does, so a get no longer probes the translation table at
the leaf. With a one-multiply placement hash and a binary search over the hints, a get drops to
1,563 instructions (−9.6% on round 3, −59.5% on main), with 16% fewer simulated L1d misses and
21% fewer LL misses, now at vmcache's level. [How low a get can go](#how-low-a-get-can-go) sets
what is left against vmcache, and which of it the design or safe Rust needs. In wall clock
([Wall clock after round 4](#wall-clock-after-round-4)), round 4 against main: gets 1.16× faster
on one thread and 1.34× on sixteen, full scans 2.48×, Range64 1.63×. Against round 3 alone, the
change is inside this VM's noise.

[Round 5](#round-5-the-descents-checks-and-the-leaf-slot) checks each inner node once per level,
after the child's latch is sampled, where round 4 checked it twice. LeanStore and PrediCache check
twice because in C++ a torn child pointer is a wild pointer. In safe Rust, nothing read from the
child is acted on before the one check. Round 5 also decodes a leaf hit's slot once. A get drops to
1,471 instructions (−5.9% on round 4, −61.9% on main), and inserts by 1.3%. Misses do not move.
Five further cuts tried in round 5 all added instructions.

[Round 6](#round-6-equality-first-at-a-head-tie) has a leaf hit ask whether the keys are equal,
eight bytes at a time, before it asks for their order. A get drops to 1,407 instructions (−4.3% on
round 5, −63.5% on main), and Range64 by 0.3%. Inserts take 0.6% more: a new key that ties on a
head pays for the failed check, and for register moves around the larger search. Misses do not
move. A cut that only steered the compiler's register allocation was not kept.

Correctness checks (details in [Correctness](#correctness-round-1)):
- three exhaustive unit tests;
- a differential test against `BTreeMap` that exercises both scan paths;
- Tahqiq: the final code on the four configs that drive eviction, contention and I/O errors (200
  of 200 runs valid), and an earlier build on every varaq config (all runs as expected).

## The fixes, and why each one is sound

### 1. Inner fences: checked only when the descent just read the page (`tree.rs:1284`)

Main checks every inner node's fences on every descent (`covers`: two full-key compares per
level). That check can only fail if the node's key range changed after the descent read its
parent's child pointer. Every change to a node's key range holds that node's parent's exclusive
latch:
- `split_below` upgrades parent and child (`tree/insert.rs:779`, `:785`);
- the leaf rebalance upgrades parent and child (`:453`, `:459`) and takes its sibling from the
  same parent (`sibling_under(&parent_node, …)`, `:468`);
- a root split holds the root (`:685`);
- merges hold parent and child (`tree/merge.rs:60–61`) and take their siblings from the parent
  (`:151`, `:219`). `latch_predecessor` (`:97–113`) only sets the predecessor's right link
  (`set_right`), never its fences;
- root collapses hold the root latch (`tree.rs:1877`, `:1907`).

The descent samples the child's latch before it rechecks the parent (`still_routed`). So a range
change after the child pointer was read fails that recheck, and the fence compare is redundant.
LeanStore, vmcache and PrediCache all descend this way, without per-level fence checks. The
check stays for a page this descent faulted in (`just_read`), where the page came from storage
rather than from a parent that was checked.

### 2. Leaf fences, on the same terms (`tree.rs:1266`)

A leaf's range changes only by the same operations (split, rebalance with a same-parent sibling,
merges), all under its parent's exclusive latch. So the same argument covers the leaf, and its
check stays only for a leaf that was just read. This is a separate switch because it is a
separate claim. The scan's right-link hop (`read_leaf_via`) reaches a leaf without its parent,
so it keeps its own fence check (`covers_from_start`), unchanged.

### 3. One-pass translation (`tree.rs:537`, `predict_latched`; `frame.rs:146`, `names`)

Main resolves each page in two passes:
- `predict`: sample the predicted frame, look up the table, check the frame;
- `confirm`, after the page latch is sampled: sample the frame state again, read its page id
  again, and recheck.

`predict_latched` does it in one pass. It samples the frame, looks up the table, samples the page
latch, and then rechecks the frame. A recheck that passes proves the frame held `page` from before
the lookup until after the latch sample, so the latch version is `page`'s and the second pass has
nothing left to prove. When the table names a frame other than the predicted one, that frame is
sampled after the lookup, and the table is probed again after the recheck, as main's `predict`
does. `names` reads the frame's page id without sampling the state a second
time. It means something only between a readable `sample()` and a `recheck` of it that passes,
which is how `predict_latched` uses it.

When the page sits in its preferred frame, `maybe_promote`'s rehash is skipped, since there is
nothing to promote.

The hash-table probe stays. `name_loaded` (`tree.rs:549–575`) can leave a freshly loaded frame
readable and holding the page while the table names another frame. Only the table says which of
the two is live, so checking the predicted frame alone would not be enough.

### 4. In-node search (`node/reader.rs`, `tree.rs:1605`, `tree/value.rs:349`)

- `count_and_prefix` (`reader.rs:240`) reads the slot count and prefix length as two header
  words, replacing two byte-field reads.
- `wide_at` (`reader.rs:478`) loads a key's next sixteen bytes in one load, where main calls
  `wide_of`, a variable-length copy. When fewer than sixteen remain, it loads the key's last
  sixteen and shifts. The key head (`head_of`) is the top four bytes of the same value, because
  both zero-pad the same bytes. A unit test checks both identities for every split of keys of
  length 0–39.
- `hinted_range` (`reader.rs:250`) counts the hints below the head and the hints at or below it,
  in place of two position scans. `make_hints` samples the heads of sorted slots, so the hints
  are sorted and the two counts are the two positions. A torn read gives other counts, still in
  range, and its recheck fails.
- `cmp_key`'s tail compare (`reader.rs:291`) uses `wide_at` on the needle.
- `child_at` (`reader.rs:413`) reads an inner node's 8-byte child pointer from the one or two
  words it spans, where main called a generic `peek` into a buffer. `child_of` takes the slot
  count from the search (`lower_bound_counted`), where main read it a second time.
- `copy_entry` (`value.rs:349`) decodes the leaf slot once (`payload_sized`), not twice.

### 5. Scans: one validated copy per hopped leaf (`tree/scan.rs:439`, `visit_snapshot` `:671`)

Main copies a scan's rows into a batch in chunks (8, then 16, 32, …):
1. copy a chunk's slots;
2. copy each row (prefix, key, payload) with `entry_into`;
3. recheck;
4. visit the rows with no latch held.

A leaf reached by its left neighbour's right link is one the scan is walking through. On such a
leaf, this branch copies, in one pass, the leaf's slots for the rows to visit and its heap
(`data_offset` to the page's end, where inserts put every key, payload and fence). The copy is
rechecked once with the rest of the read. `visit_snapshot` then gives the visitor each key
(prefix plus suffix) and payload from the copy.

The visitor still runs with no latch held: a visitor may re-enter the tree, as on main. The free
space between the slots and the heap is not copied. Copying the whole page read about 1 KiB of
free space per leaf and cost +30% LL misses per scanned key; this way the misses match main.

Two kinds of leaf go through the chunked path, as before (`rows_in_copy`):
- a leaf with a row whose value is stored out of line, because that row needs `value_of`;
- a leaf with a row below `data_offset`, which no insert makes but `is_well_formed` does not
  exclude.

The first leaf of a scan, found by a descent, is also still read in chunks, so a scan that stops
early copies little. `copy_suffix` copies a 16–32-byte suffix as two overlapping 16-byte moves,
not through `memcpy`.

### Tried and dropped: shift-combined `peek_words`

The prototype also rewrote `peek_words`' long path: each eight output bytes built from the two
words they span, with no byte copies for an unaligned head. Measured against all other fixes,
it saved 16 instructions per get (0.7%), but cost 228 per Range64 scan (+1.0%) and was neutral on
the full scan, where chunked reads still use it. It is removed. The exhaustive unit test written
for it now covers main's `peek_words` (`latch.rs:691`).

## Per-fix A/B (callgrind)

Each fix switched off alone (`--cfg rp_off_<fix>`), against all fixes on. A larger number means
the fix saves that much. Runs: `results/callgrind/cg_*.out`. The `none` build has every switch
off; it lands within 0.4% of main on every phase, which checks that the switches give back main's
code.

Instructions per operation:

| switched off | get | full scan /key | Range64 /scan | insert |
|---|---:|---:|---:|---:|
| none (all fixes on) | 2,380.7 | 147.8 | 21,739.6 | 6,410.2 |
| inner fences | 2,827.1 (+18.8%) | 147.8 | 22,186.1 (+2.1%) | 6,810.9 (+6.3%) |
| leaf fences | 2,590.0 (+8.8%) | 147.8 | 21,948.7 (+1.0%) | 6,626.4 (+3.4%) |
| one-pass translation | 2,770.7 (+16.4%) | 147.8 | 22,129.6 (+1.8%) | 6,783.9 (+5.8%) |
| search | 2,766.4 (+16.2%) | 147.8 | 22,071.2 (+1.5%) | 6,732.7 (+5.0%) |
| scan snapshot | 2,380.7 | 411.9 (+178.7%) | 35,917.3 (+65.2%) | 6,410.2 |
| all (`none`) | 3,873.5 (+62.7%) | 411.9 (+178.7%) | 37,356.1 (+71.8%) | 7,781.7 (+21.4%) |
| main | 3,857.4 | 411.8 | 37,230.1 | 7,771.1 |

LL misses per get are 7.44 with all fixes, against 7.33 on main and in the `none` build. No
single switch brings that back: each build with one fix off has 7.44 or 7.49. The difference is
0.11 misses per get (1.5%). Inserts gain because a writer descends through the same code.

## Where a get's instructions go now

Self cost by inline chain (`scripts/cg_inline.py`), per get. Main and this branch:
`results/callgrind/attribution_*.txt`. vmcache: section 13.

| | main | this branch | vmcache |
|---|---:|---:|---:|
| in-node search | 1,538.6 | 1,205.9 | 553.4 |
| page-id translation + latch | 801.4 | 517.4 | 185 |
| fence checks | 672.1 | 0 | 0 |
| descent loop, retry and error plumbing | 353.0 | 302.0 | 42 |
| leaf value copy | 318.2 | 259.2 | 39.9 |
| hot-frame promotion + parent hint | 126.0 | 48.0 | 0 |
| node kind, harness | 48.0 | 48.0 | 36 |
| **total** | **3,857.4** | **2,380.7** | **856.4** |

Search is still about twice vmcache's. Per level, varaq still pays for these, all reached through
the `Through` enum dispatch:
- `hinted_range` reading 8 hint words;
- the tie compare's `key_wide` and `wide_from_words`;
- `slot_fields` decoding five fields where vmcache reads two.

Translation is the hash table plus frame sample and recheck, against vmcache's
`base + pid * 4096`. That is PrediCache's design; the rest of the gap is the table probe that
section 3 keeps.

Per scanned key: 147.8 here against main's 411.8. Of the 147.8:
- 37.9: key assembly in `visit_snapshot`, mostly `LineBuf`'s `as_slice`, `as_mut_slice`,
  `resize` and `reserve`;
- 34.7: the copy (`words_into`) and `rows_in_copy`'s check;
- 29.4: the visit loop;
- 29.7: hop and descent;
- 11.0: the harness visitor.

## Wall clock

Four engines on cbtree's in-memory phases: cbtree's Db, vmcache, varaq main and this branch (raw
`Tree`). The keys, seeds, op counts and phases are the same as in section 13; there are 7 rounds,
and each round runs all four back to back in a rotating order (`scripts/rotate.sh`), on this 4-vCPU
VM. Each run file starts with the load average and the two busiest processes; nothing but the
harness was busy, and no Tahqiq run overlapped the rotation. Engine cells: median (min–max) ns.
Ratio cells: the median of the per-round throughput ratios (min–max); above 1.00× the first engine
is faster. Every engine, every round: get sink 47,200,000, full scan 1,000,000 keys, Range64 64.0
keys on average. Runs: `results/wallclock/`.

| metric | cbtree Db | vmcache | varaq main | varaq branch |
|---|---:|---:|---:|---:|
| load (ns/insert) | 1247.0 (1030.0–1390.0) | 450.0 (396.0–641.0) | 1362.0 (1226.0–1526.0) | 1256.0 (1119.0–1407.0) |
| get, 1 thread (ns/get) | 572.3 (418.6–684.8) | 623.5 (494.0–960.3) | 1369.3 (1265.5–1518.5) | 1187.3 (1082.0–1333.2) |
| get, 4 threads (ns/get) | 129.0 (112.9–170.1) | 151.3 (105.6–201.4) | 295.6 (282.7–334.1) | 266.7 (258.0–328.4) |
| get, 16 threads (ns/get) | 111.8 (102.3–120.2) | 140.2 (119.6–154.9) | 277.6 (260.6–349.0) | 257.6 (240.3–282.5) |
| full scan (ns/key) | 17.0 (15.1–23.7) | 20.6 (19.0–26.3) | 53.4 (50.1–86.1) | 27.2 (21.1–41.2) |
| Range64 (ns/scan) | 1559.0 (1431.0–2102.0) | 2468.0 (1743.0–2921.0) | 5710.0 (5370.0–7319.0) | 4083.0 (3544.0–6689.0) |

| metric | branch ÷ main | branch ÷ vmcache | branch ÷ cbtree | main ÷ vmcache | main ÷ cbtree |
|---|---:|---:|---:|---:|---:|
| load | 1.02× (0.87–1.36) | 0.36× (0.29–0.51) | 1.01× (0.82–1.24) | 0.34× (0.29–0.47) | 0.95× (0.74–1.01) |
| get, 1 thread | **1.16×** (1.03–1.39) | 0.51× (0.45–0.80) | 0.48× (0.32–0.63) | 0.45× (0.33–0.66) | 0.40× (0.28–0.46) |
| get, 4 threads | **1.11×** (0.92–1.23) | 0.59× (0.41–0.76) | 0.49× (0.34–0.59) | 0.51× (0.33–0.68) | 0.42× (0.37–0.60) |
| get, 16 threads | **1.07×** (1.00–1.42) | 0.51× (0.48–0.60) | 0.43× (0.39–0.49) | 0.51× (0.34–0.59) | 0.40× (0.34–0.43) |
| full scan | **1.91×** (1.43–3.55) | 0.73× (0.50–1.09) | 0.62× (0.46–0.90) | 0.38× (0.31–0.49) | 0.33× (0.18–0.44) |
| Range64 | **1.34×** (0.92–1.79) | 0.55× (0.35–0.77) | 0.36× (0.31–0.56) | 0.44× (0.24–0.49) | 0.27× (0.21–0.35) |

**Scans show the instruction cut.** A full scan takes half the time it did (53.4 → 27.2 ns per
key), and is now within 0.73× of vmcache. Range64 is 1.34× faster.

**Gets show much less of it.** 38% fewer instructions buys 13% less time on one thread, and less
on more threads. The insert's 17.5% fewer instructions does not show at all (1.02×, inside the
noise): an insert takes 103 L1d and 51 LL misses in callgrind's simulation, which outweigh its
instructions.

A get's misses did not change, and the simulation shows where they are. Here are data-read
misses per get, by the same categories as above (`results/callgrind/misses_*`):

| simulated misses per get | main | branch | vmcache |
|---|---:|---:|---:|
| L1d read misses | 18.72 | 18.84 | 13.12 |
| … in translation: varaq hash bucket + frame; vmcache latch + `toPtr` | 5.33 | 5.33 | 1.49 |
| … in the rest (search, header, value; varaq also its latch, fences) | 13.38 | 13.51 | 11.63 |
| LL read misses | 7.33 | 7.44 | 6.01 |
| … in translation, as above | 1.44 | 1.44 | 0.02 |
| … in the rest | 5.88 | 5.99 | 5.98 |

vmcache's translation row includes its latch reads, while varaq's latch reads (1.88 L1d, 0.59 LL per
get) sit in "the rest", so the table understates the translation gap. Without them, varaq's page
reads miss 11.50 (L1d) and 5.29 (LL) times per get on main and 11.63 and 5.40 on the branch,
against vmcache's 11.63 and 5.98: a get reads about the same lines of about the same pages. The difference is translation. At each level varaq
must read a hash bucket and the frame's state before it can touch the page: 3.8 more L1d misses and
1.4 more LL misses per get than vmcache. Those reads sit on the descent's dependent path, so
out-of-order execution cannot hide them as it hides arithmetic. Fixes 1–4 removed instructions
around them but left them in place; the table probe is the one fix 3 keeps. The lever is the frame
"named" bit under [Not done](#not-done).

These are callgrind's simulated caches (48 KiB L1d, 8 MiB LL), not measured counts. This VM
exposes no hardware counters (`perf stat` reports cycles, instructions and misses as not
supported), so IPC and real miss counts could not be checked here.

## What it costs

- **Range64 has +14% L1d and LL misses** (93.15 against 81.72 LL misses per scan). A 64-key scan
  starting at a random key ends partway through its second leaf, and the snapshot copies that
  whole leaf's heap. Main copies rows only as it visits them. The wall clock above weighs this
  against the 41.6% fewer instructions.

  Copying only after a scan has visited one whole leaf would remove this, at the cost of most of
  Range64's gain. The other option is copying only the heap lines the visited rows touch, which
  needs a sorted heap.
- **Fixes 1 and 2 rest on a protocol argument:** every key-range change holds the parent's
  exclusive latch. The list above is complete for the code on main; a new structure-modifying
  operation that skips the parent latch would break it. The `just_read` check keeps the guard
  for pages from storage.
- **Fix 3 keeps the table probe.** It removes the second pass, not the protocol.

## Round 2: translation without the table probe

The first round left gets bound by translation's misses (see [Wall clock](#wall-clock)). At each
level a get read four separate lines before searching the page:
1. the hash bucket;
2. the frame's state word and page id;
3. the page latch's version word;
4. the page header.

vmcache reads one state word, which is also its latch, and then the page. Two changes close most
of that, each with its own switch.

| switch | change |
|---|---|
| `rp_off_named` | 6. A `NAMED` bit in the frame word lets a reader skip the hash-table probe |
| `rp_off_latchline` | 7. The page latch's version word moves onto the frame's cache line |

**6. `NAMED` (frame.rs, bufmgr/translate.rs, bufmgr/pool.rs, tree.rs `named_for`).**

The invariant: while a frame's word has `NAMED` set, the tree's translation table maps the
frame's page id to that frame.
- Every table insert and remove now takes a `Names` (the pool) and calls it under the bucket
  latch: `named` after a mapping is made, `unnamed` before one is dropped or moved away. The
  compiler found all five writers (`allocate_as`, `name_loaded`, `promote_into`, `demote`, the
  evictor's `forget`), since each must now pass the pool.
- The bit is set only on a readable frame that holds the page.
- It is cleared only for the page the frame holds, and the clear moves the frame version on. So
  it can't be cleared and set again inside one sample-and-recheck window.
- Freeing a frame drops the bit; cool and warm keep it.

A reader that samples `NAMED` in a readable word, finds its page id, and rechecks the word
unchanged after sampling the page latch, knows the table named that frame the whole time. It
skips the probe on the preferred frame, and skips the second lookup on any other frame. The frame
`name_loaded` can leave loaded but unnamed (a duplicate) never has the bit, so readers of it still
probe the table: that is the case the probe exists for.

Each `Tree` owns its pool and table, so a frame's bit always refers to its own table. The parent
hint (`bufmgr/parent.rs`) reads the frame version: a clear makes a recorded hint stale, which
falls back as before.

**7. Latch line (latch.rs `repr(C)`, pool.rs `Slot` `repr(C, align(64))`).**

Without `repr(C)`, rustc put `HybridLatch`'s version after its 4 KiB of words, at slot byte 4152,
on a line of its own. With it, the version is slot byte 56, on the line of the frame word and page
id, and the page starts on a line boundary at byte 64. `pool.rs`
`latch_version_shares_the_frame_line` asserts this layout.

Callgrind per get (`results/round2/`). `prev` has both switches off; it is 29 instructions under
`final` because `Sample::state` now masks two bits, so the compiler drops its panic branch.

| per get | prev | `NAMED` only | latch line only | both | vmcache |
|---|---:|---:|---:|---:|---:|
| instructions | 2,351.7 | 2,148.6 | 2,357.7 | **2,169.6** (−7.7%) | 856.4 |
| L1d misses | 18.84 | 17.60 | 16.85 | **15.62** (−17%) | 13.12 |
| LL misses | 7.44 | 7.43 | 6.64 | **6.64** (−11%) | 6.01 |

Inserts lose about 190 instructions. Scans barely move, since they translate once per leaf.

Translation is now 225 instructions per get, down from 431. Its misses are now 4.16 L1d and 1.31
LL, against vmcache's 1.49 and 0.02. Most of what is left is reading the frame word and page id
(`frame.rs:sample`, 2.8 L1d and 0.8 LL per get).

Correctness of round 2:
- unit tests for the bit's rules (`frame.rs` `named_mark_follows_its_rules`) and for when the
  table calls `Names`, checked to be under the held bucket latch (`translate.rs`
  `names_are_told_inside_each_change`);
- the differential test, seeds 1–20 at a 256-frame pool, all OK (`results/round2/difftest.txt`);
- a counting build of seed 1 (`results/round2/difftest_coverage.txt`):
  - 1.24M probes skipped on preferred frames, and 1.03M second lookups skipped;
  - 539K bits set;
  - 12,520 cleared, exactly the 6,309 promotions plus the 6,211 demotions (an eviction frees
    the frame, dropping the bit, before the table forgets the page);
  - 2 readers who saw the bit then failed their recheck;
- Tahqiq on stress-evict, stress-contended, stress-large and io-error-evict, 50 runs each: 200 of
  200 valid (`results/round2/tahqiq.txt`).

## Round 3: the search and its plumbing

After round 2 a get spent 2,170 instructions, 1,305 of them in the in-node search. Round 3 cuts
instructions only; it changes no format and no protocol. Six switches:

| switch | change |
|---|---|
| `rp_off_search2` | 8. The search reads the latch's words directly: no per-read dispatch, one-shift slot decode |
| `rp_off_peek` | 9. Value-sized copies (17 to 64 bytes) by funnel shifts |
| `rp_off_hintreuse` | 10. The parent hint is recorded from values the descent already holds |
| `rp_off_slotonce` | 11. The leaf decodes the found slot once |
| `rp_off_lbinline` | 12. The search is inlined into the descent and into the get's leaf |
| `rp_off_headskip` | 13. On a head tie, keys are compared from byte four |

**8. Direct latch reads (`node/reader.rs` `Through`, `lower_bound_counted`, `slot_fields`).**
`Through` wrapped the three guard kinds (optimistic, held, shared) and matched on the kind for
every word it read. All three read the same `HybridLatch` words, so `Through` now keeps the latch
and reads it directly. Validation is unchanged: the caller rechecks the optimistic version, or
holds the latch. The binary search reads each probe's head straight from the words and decodes
the slot only on a head tie. `slot_fields` brings the slot to bit 0 with one shift and masks out
the five fields, where it extracted each with its own shift.

**9. Funnel-shift copies (`latch.rs` `peek_words`, `peek_funnel`).** A copy of 17 to 64 bytes (a
value) builds each eight output bytes from the two words they span: one `shrd` on x86-64, with
the high word carried to the next step. Round 1 tried this for every length and dropped it
([Tried and dropped](#tried-and-dropped-shift-combined-peek_words)), because long copies (a run
of 12-byte slots, mostly unaligned, or a leaf's heap) are cheaper as one partial head and then
aligned words. Capped at 64 bytes, long copies keep that path. `peek_words_matches_the_bytes`
now covers all three paths (up to 16 bytes, up to 64, longer) at every offset and length of a
192-byte page.

**10. Parent hint from the descent (`tree.rs` `descend_trailed`).** `note_parent` looked up both
frames in the pool and reloaded the parent frame's version at each level. Translation already
returns the child's frame, and the parent's frame version was sampled when the parent was
translated, so the hint is recorded from those. A version older than the frame's current one only
makes the hint stale: `locate` (`bufmgr/parent.rs`) checks the version, then checks that the
parent's slot still names this child, and falls back otherwise.

**11. One slot decode at the leaf (`tree.rs` `read_entry`, `NodeRef::payload_decoded`).** The leaf
decoded the found slot for its flags, and `payload_sized` decoded it again to copy the value. An
inline value is now copied from the first decode.

**12. Inlined search (`lower_bound_counted`, `hinted_range`, `child_of`).** These were calls at
every level: each saved and restored six registers and returned its result through memory. With
`inline(always)` the search is part of the descent loop, and the get's leaf calls the inlined
search directly. `lower_bound` keeps one out-of-line copy for every other caller.

**13. Compare past the head (`node/reader.rs` `cmp_key_past_head`).** A tie means the slot's
four-byte head (zero-padded) equals the needle's. When both keys are at least four bytes, those
bytes are equal, so the compare starts at byte four. A key of up to 20 bytes then takes one
16-byte step, where it took two. Shorter keys compare from byte zero, since padding lets `ab` tie
with `ab\0`. `search_tests::lower_bound_agrees_with_a_sorted_list` checks the latch-read search
against a sorted list and `Node::lower_bound`, on keys built to tie at the head, at byte 16 and
at byte 20, with lengths 1 to 40. Started at byte five on purpose, the test fails.

Callgrind (`results/round3/summary.txt`). `prev3` has the six switches off; it is 5 instructions
per get over round 2's `t2`, because `peek_words`' long path is now a call (`peek_any`) on both
sides of the switch.

| per op | prev3 | round 3 | change |
|---|---:|---:|---:|
| get | 2,174.6 | **1,726.1** | **−20.6%** |
| full scan, per key | 143.8 | 143.2 | −0.5% |
| Range64, per scan | 21,334.6 | 20,709.5 | −2.9% |
| insert (tree load) | 6,204.7 | 5,892.0 | −5.0% |

Simulated misses don't move: 15.56 L1d and 6.57 LL per get, against 15.64 and 6.64.

Each switch turned off alone, against all on (`results/round3/ablation.txt`):

| off alone | get | full scan | Range64 | insert |
|---|---:|---:|---:|---:|
| `rp_off_search2` | +345.4 | +0.2 | +382.9 | +313.2 |
| `rp_off_peek` | +34.7 | +0.5 | +223.9 | 0 |
| `rp_off_hintreuse` | +7.1 | 0 | +7.1 | +6.3 |
| `rp_off_slotonce` | +62.1 | 0 | 0 | 0 |
| `rp_off_lbinline` | +191.5 | 0 | +176.9 | +175.8 |
| `rp_off_headskip` | +21.0 | 0 | +32.0 | −20.5 |

The rows overlap, so they don't add up to the total. Comparing past the head costs inserts 20.5
instructions (0.35%), for 21 per get.

Where a get's instructions go now (`results/round3/attribution_t3_get.txt`). Inlining moves some
lines between rows (the leaf's search now sits inside `read_entry`), so compare totals across
rounds rather than single rows.

| per get | round 2 | round 3 | vmcache |
|---|---:|---:|---:|
| in-node search | 1,305.2 | 839.9 | 553.4 |
| descent loop, retry and error plumbing | 345.0 | 343.4 | 42 |
| page-id translation + latch | 272.3 | 276.0 | 185 |
| leaf value copy | 121.0 | 192.8 | 39.9 |
| parent hint | 69.0 | 30.0 | 0 |
| node kind, harness | 57.0 | 44.0 | 36 |
| **total** | **2,169.6** | **1,726.1** | **856.4** |

From main's 3,857.4, gets are now down 55.3%.

Tried in round 3 and dropped (all measured with callgrind, as above):
- vectorized hint counting: more instructions than the scalar count (about 240 against 214 per
  get when measured), and the words stored for it risk a store-forwarding stall;
- a branch-free two-pass search over the heads (2,204.6 against about 2,100 per get);
- copying up to 64 bytes through a stack buffer of covering words: no change;
- funnel copies at every length: Range64 +0.9% to +2.2%;
- a dedicated `child_at` reading two unaligned eight-byte words: +5.6 per get;
- `peek_words` always inlined: get −6, insert −39, but Range64 +3.0%;
- only the get's value copy always inlined: +19 per get, from register pressure in `lookup_into`.

Correctness of round 3:
- unit tests: the new search test, and `peek_words_matches_the_bytes` widened to all three copy
  paths; both pass with every switch on and with all six off;
- the differential test, seeds 1–20 at a 256-frame pool, all OK (`results/round3/difftest.txt`);
- Tahqiq on stress-evict, stress-contended, stress-large and io-error-evict, 50 runs each, since
  10 changes what eviction and merges read: 200 of 200 valid (`results/round3/tahqiq.txt`);
- `cargo fmt` and `cargo clippy --workspace --all-targets` clean.

## Round 4: pages in their preferred frame

After round 3 a get spent 1,726 instructions. Its attribution still showed a translation-table
probe on almost every get: `lookup_noted` ran about once per get, for about 42 instructions and
a bucket read that misses. The probe was at the leaf. varaq gives a new or faulted page whatever
frame the free list hands out, and promotes a page into its preferred frame only when it is an
inner node, on 1 in 32 visits. A leaf stays where the free list put it, so the prediction misses
on every read of it. PrediCache places a page in its intended frame when it allocates or faults
the page in (`buffer_manager.hpp:264`, `:290`), and uses the free list only when that frame is
taken. Round 4 does the same, makes the preferred frame cheaper to compute and better spread,
and binary-searches the hints. Three switches:

| switch | change |
|---|---|
| `rp_off_hintsearch` | 14. The hints are binary-searched |
| `rp_off_fasthash` | 15. The preferred frame comes from one multiply (Fibonacci hashing); the table's buckets keep `mix` |
| `rp_off_placehome` | 16. A page is created or faulted into its preferred frame when that frame is free |

**14. Hint binary search (`node/reader.rs` `hinted_range`).** The hints are sorted, because
`make_hints` samples the heads of sorted slots. Round 3 counted, over all 16, the hints below
the needle's head and the hints at or below it. Round 4 finds the first count with a branch-free
binary search (four halvings and a compare), then the second with a short scan over the hints
equal to the head. As before, a torn read gives other counts inside 0..=16, and the caller's
recheck fails. `search_tests::lower_bound_agrees_with_a_sorted_list` now builds 24 groups of
keys with different heads (groups of 1, 2, 3 or 40 keys, a third of them sharing one head),
so the hints differ and some fall on ties. Each of three mutations fails it: `<=` for `<` in the
halving, no scan over equal hints, and round 3's compare past the head starting at byte five.
The old test, whose keys nearly all shared one head, passed the first of these.

**15. One-multiply placement hash (`bufmgr/translate.rs` `spread`).** The preferred frame is the
high bits of a 64-bit hash, scaled to the pool (`preferred_frame_of`). The hash was `mix`,
murmur's fmix64: two multiplies and three shift-xors. `spread` multiplies the page id by
2^64/φ. Page ids are handed out in runs, and k·φ mod 1 spreads a run evenly (the three-gap
theorem), so fewer pages share a preferred frame (`scripts/placement_sim.py`):

| frames | pages | pages shut out of their preferred frame, `mix` | `spread` |
|---:|---:|---:|---:|
| 65,536 | 21,416 (this bench) | 14.7% | 0% |
| 65,536 | 65,536 | 36.9% | 10.8% |
| 1,000 | 900 | 34.2% | 8.7% |
| 4,096 | 21,416 | 81.0% | 80.9% |

The table's buckets stay on `mix`. The pages the table holds are the ones that share a preferred
frame, and under `spread` they would also share a bucket. The bucket hash is now computed only
when the table is probed (`lookup_noted`). The promotion and displacement rolls stay on `mix`
too. `spread_tests::a_run_of_pages_spreads_over_the_frames` checks that every preferred frame is
in range, and that when there are as many consecutive pages as frames, no frame is preferred by
more than three of them (the three-gap bound); `mix` puts up to eight on one. PrediCache's own
hash is murmur-like (`hashPID`, `buffer_manager.hpp:53`). Its design needs a frame predicted from
the page id, not a particular hash.

**16. Placement on load (`bufmgr/pool.rs` `acquire`).** `acquire` first claims the page's
preferred frame if that frame is free, with the same `begin_load` transition the free list uses,
and otherwise pops the free list as before. The claimed frame's entry stays in its free list
until a pop finds the frame taken and drops it. varaq's free list already tolerates such
entries: `pop_and_claim` skips a frame whose `begin_load` fails, and `push_compacting` drops
them when the list fills. It has to, because a promotion already claims the preferred frame
directly (`promote_into`, `Pool::claim`). PrediCache's free list works the same way
(`getFreePageHTCache`). Two consequences:
- A frame can now be claimed between eviction freeing it and eviction removing the old page from
  the table. For that moment the old entry names a frame that is loading or holds another page.
  A reader checks `names(page)` and the frame's version, so it goes to the table or retries.
  `clear_named` checks which page the frame holds before it clears the mark. Eviction's
  `release` fails on a frame that is no longer free, and leaves it alone. A promotion already
  opens this window; placement opens it more often, which is why Tahqiq ran again (below).
- A free list's count includes such entries, so the page provider's `free_frames_in` can
  overstate free frames and evict later. An `acquire` that finds only stale entries pops all of
  them, and `make_room` then evicts. Under eviction (below), gets cost no more than without
  placement.

Callgrind (`results/round4/summary.txt`). `prev4` has the three switches off. It is 3
instructions per get over round 3's `t3`, because `lookup_noted` now computes the bucket hash
itself.

| per op | prev4 | round 4 | change |
|---|---:|---:|---:|
| get | 1,729.1 | **1,563.3** | **−9.6%** |
| full scan, per key | 143.4 | 141.2 | −1.5% |
| Range64, per scan | 20,724.4 | 20,423.2 | −1.5% |
| insert (tree load) | 5,894.4 | 5,708.2 | −3.2% |

This time misses move too. Per get, simulated L1d misses go from 15.57 to 13.01 (−16.4%) and LL
misses from 6.57 to 5.16 (−21.4%): the table's bucket is no longer read. Range64 has 5.0% fewer
L1d and 5.2% fewer LL misses, the full scan 4.5% and 4.1%, the insert 1.9% and 4.1%.

Each switch turned off alone, against all on (`results/round4/ablation.txt`):

| off alone | get | full scan | Range64 | insert |
|---|---:|---:|---:|---:|
| `rp_off_hintsearch` | +33.1 | 0 | +26.6 | +46.5 |
| `rp_off_fasthash` | +45.5 | +0.6 | +80.7 | +41.1 |
| `rp_off_placehome` | +86.4 | +1.9 | +213.6 | +91.1 |

Without placement a get takes 2.51 more L1d misses and 1.48 more LL misses; under `mix` it takes
0.44 and 0.17 more, from the 14.7% of pages that `mix` shuts out of their frame.

**Under eviction** (`results/round4/smallpool/`). The same get phase with a 16,384-frame pool,
for the 21,416-page tree, so gets fault pages in and evict others. Per get:

| | instructions | L1d misses | LL misses |
|---|---:|---:|---:|
| `prev4` | 3,732.8 | 37.92 | 24.46 |
| round 4 | 3,648.0 | 37.88 | 24.47 |
| round 4, placement off | 3,649.8 | 37.89 | 24.51 |

Round 4 takes 2.3% fewer instructions and the same misses. Placement makes no difference here,
because in a full pool a faulted page's preferred frame is almost always taken.

Where a get's instructions go now (`results/round4/attribution_t4_get.txt`):

| per get | round 3 | round 4 | vmcache |
|---|---:|---:|---:|
| in-node search | 839.9 | 794.6 | 553.4 |
| descent loop, retry and error plumbing | 343.4 | 309.1 | 42 |
| page-id translation + latch | 276.0 | 192.0 | 185 |
| leaf value copy | 192.8 | 193.6 | 39.9 |
| parent hint | 30.0 | 30.0 | 0 |
| node kind, harness | 44.0 | 44.0 | 36 |
| **total** | **1,726.1** | **1,563.3** | **856.4** |

And its simulated data-read misses (`results/round4/misses_t4_get_*.txt`), in the categories of
round 1's table:

| per get | round 3 | round 4 | vmcache |
|---|---:|---:|---:|
| L1d read misses | 15.56 | 13.01 | 13.12 |
| … in translation | 4.16 | 1.82 | 1.49 |
| LL read misses | 6.57 | 5.16 | 6.01 |
| … in translation | 1.30 | 0.40 | 0.02 |

From main's 3,857.4 instructions, gets are now down 59.5%. Translation and the latch now cost
about what vmcache's do, and a get's simulated misses are at vmcache's level or below it.

Tried in round 4 and dropped:
- **Leaf promotion** (`results/round4/dropped/leafpromote.txt`). A leaf found outside its
  preferred frame rolled for a promotion, as inner nodes do, and as PrediCache does for every
  page (`guards.hpp:96`, `:147`). With the tree in memory it adds nothing on top of placement
  (+3.0 instructions per get, misses equal). With the 16,384-frame pool it costs 214.3 more
  instructions (+5.9%) and 2.57 more LL misses per get. A promotion copies the leaf under two
  exclusive latches, and may first move the frame's resident out. Under eviction the leaf is
  often evicted again before the move pays back. varaq's main promotes inner nodes only, and
  this supports that choice. Of two forms tried, rolling after the get's read was validated
  (through a flag on `Leaf`) cost +9.9 per get in memory; the measured form rolls in the descent,
  as for inner nodes.
- `maybe_promote` out of line and `#[cold]`: +6.6 per get.

Correctness of round 4:
- unit tests: the strengthened search test (three mutations each fail it) and the new spread
  test. All lib tests pass with every switch on (8) and with all of them off (7: the latch-line
  layout test needs its switch on);
- the differential test, seeds 1–20 at a 256-frame pool, all OK (`results/round4/difftest.txt`).
  At a 64-frame pool the single-threaded phase passes for seeds 1–5. The four-thread phase stops
  with `StoreFull`, because the harness sizes its store at 16 pages per frame (1,024 pages), too
  few for four threads' keys. Round 3's code stops the same way (`results/round4/difftest_p64.txt`);
- Tahqiq on stress-evict, stress-contended, stress-large and io-error-evict, 50 runs each,
  because placement changes which frame a page is loaded into and opens a race with eviction
  more often. The final build: 200 of 200 valid (`results/round4/tahqiq.txt`). The build with leaf
  promotion: 200 of 200 valid;
- `cargo fmt` and `cargo clippy --workspace --all-targets` clean.

## Round 5: the descent's checks and the leaf slot

After round 4, [How low a get can go](#how-low-a-get-can-go) found about 390 of a get's instructions
in plumbing and in the value sink that were neither the 32-byte copy nor a check that varaq's design
needs. Round 5 sets the descent's checks against LeanStore's and PrediCache's, and drops the ones
that only C++ needs. It also stops a leaf read from decoding the hit's slot a second time. Four
switches:

| switch | change |
|---|---|
| `rp_off_searchcheck` | 17. The plain descent checks each inner node once, not twice |
| `rp_off_stamp` | 18. The per-level check reads one latch word and version, with no match on whether the parent is the root |
| `rp_off_leafslot` | 19. A leaf read uses the slot the search decoded for the hit |
| `rp_off_rootcheck` | 20. The root's latch is checked twice per descent, not three times |

**17. One check of each inner node (`tree.rs` `descend_trailed`, `Trail::RECHECK_SEARCH`).** Up to
round 4, each inner node was checked twice. The first check came right after `child_of` read the
child's id and slot. The second was the next level's `still_routed`, after the child's latch was
sampled. LeanStore and PrediCache also check the parent twice:
- LeanStore checks it before it follows the swip (`tryFastResolveSwip`'s `swip_guard.recheck()`,
  `backend/leanstore/storage/buffer-manager/BufferManager.hpp:116`), and again once the child's
  latch is taken (the `HybridPageGuard` constructor's `p_guard.recheck()`,
  `sync-primitives/PageGuard.hpp:94`).
- PrediCache checks it before `init()` reads the child's frame (`GuardO(pid, parent)` calls
  `parent.checkVersionAndRestart()`, `guards.hpp:26`), and again when the move-assignment releases
  the parent's guard (`guards.hpp:92-94`).

In C++ the first check is needed: a swip or page id from a torn read, used unchecked, is a wild
pointer or an index past the pool. Here is what varaq's plain descent does with a child id before
the next level's check:
- `page_id()` decodes it; a malformed id is an `Unwind`.
- Translation computes the page's preferred frame. It reads that frame's state, page id and latch
  version, or probes the translation table. Every lookup is bounds-checked: `pool.slot` returns
  `None` past the pool.
- A frame in the cooling stage is warmed, and the descent restarts. If the id was wrong, an
  unrelated page stays cached a little longer.
- A latch found held is noted (`refused_by`) only so the retry loop can count refusals toward its
  livelock bound. The plain descent never waits on it.
- A page that is not found is faulted in only after `still_routed` passes.
- Nothing read from the child is acted on, and the parent hint is not recorded, until
  `still_routed` passes.

So a torn read costs at most a wasted translation and a restart, as a descent that lost a race
already did. The trails that act on what translation reports keep the first check: `Announced` (a
held read, which registers as a waiter on a refused latch) and `Vec<Level>` (an insert, which keeps
the path). They set `Trail::RECHECK_SEARCH` to `true`, and the plain trail `()` sets it to `false`.
Under `rp_off_searchcheck`, every descent checks twice.

**18. One recheck for the root and the inner nodes (`latch.rs` `Stamp`).** The per-level
`still_routed` matched on `above` to recheck either the root's latch (whose value is a child
reference) or the parent node's latch. These are two latch types, so there were two code paths. A
`Stamp` is a guard's latch word and sampled
version, without the value type. Either guard gives one (`stamp()`). `Stamp::recheck` is
`unchanged_since`'s check: an acquire fence, then an acquire load, not exclusive, same version. The
descent keeps the stamp of the latch that routed it to the current level, and a fault's route takes
its version from that stamp. The checks and their order are unchanged, with one code path.

**19. The hit's slot, decoded once (`node/reader.rs` `lower_bound_slot`).** When a probe's head ties
the key's, the search decodes that slot to compare the rest of the key. On a hit, that slot is the
hit's, and `read_entry` decoded it again for the value's offset, length and flags. Now
`lower_bound_slot` returns the decoded slot and `read_entry` uses it. Both reads came from the same
optimistic guard, and the same recheck validates them before the value is returned, so one read is
as safe as two were. `search_tests::lower_bound_agrees_with_a_sorted_list` now also checks that the
decoded slot equals `slot(at)` on every hit. Each of three mutations fails it: the slot dropped, the
slot decoded from another index, and one of its fields changed.

**20. Two checks of the root, not three (`descend_trailed`).** `OptimisticGuard::read` rechecks the
latch after it loads the value (`latch.rs` `read`), and the descent rechecked it again on the next
line, with nothing in between. The first level's `still_routed` checks it once more, after the
child's latch is sampled.

Callgrind (`results/round5/summary.txt`). `prev5` is round 4's commit, `c3eba14`. Round 5 built
with its four switches off (`off5`, `results/round5/off5/`) takes 1,590.5 per get, 27.1 more than
`prev5`. The switches put round 4's checks back, but not all of its code: under them the descent
still keeps the stamp for a fault's route, and the search still returns a slot, always `None`. So
the table compares with round 4's own code, which gives the smaller cut. Against `off5`, the same
source, a get's cut is 119.4 (−7.5%).

| per op | prev5 | round 5 | change |
|---|---:|---:|---:|
| get | 1,563.3 | **1,471.1** | **−5.9%** |
| full scan, per key | 141.2 | 141.2 | 0 |
| Range64, per scan | 20,423.2 | 20,344.6 | −0.4% |
| insert (tree load) | 5,708.2 | 5,633.7 | −1.3% |

Misses do not change: a get takes 13.01 L1d and 5.16 LL misses either way. Data reads per get fall
from 298.0 to 276.2 (−7.3%). The full scan makes one descent in all, so it does not move. Range64
makes one descent per scan, and saves what a get saves at the inner levels.

Each switch turned off alone, against all on (`results/round5/ablation.txt`), in instructions per
op:

| off alone | get | full scan | Range64 | insert |
|---|---:|---:|---:|---:|
| `rp_off_searchcheck` | +26.3 | 0 | +26.3 | +21.1 |
| `rp_off_stamp` | +59.3 | 0 | +59.3 | +56.1 |
| `rp_off_leafslot` | +12.9 | 0 | 0 | 0 |
| `rp_off_rootcheck` | +4.9 | 0 | +4.9 | +8.3 |

The four add up to more than the total (103.4 against 92.3), because each was measured with the
other three on, and they interact. One oddity:
the `rp_off_rootcheck` build's insert takes 4.2% more L1d misses (102.69 against 98.53). They are
all on lines of the descent inlined into `try_insert`: 466,115 misses against 21,659 in round 5 and
21,076 in `prev5`. LL misses are equal. `prev5` also checks the root three times and does not have
these misses, so they come from how that one build compiled `try_insert`, not from the check.

**Under eviction** (`results/round5/smallpool/`). The get phase with a 16,384-frame pool, as in
round 4, per get:

| | instructions | L1d misses | LL misses |
|---|---:|---:|---:|
| `prev5` | 3,648.0 | 37.87 | 24.47 |
| round 5 | 3,548.8 | 37.92 | 24.47 |

That is 2.7% fewer instructions, with the same misses. Each switch off alone adds 29.2
(`searchcheck`), 65.1 (`stamp`), 12.8 (`leafslot`) and 7.6 (`rootcheck`).

Where a get's instructions go now (`results/round5/attribution_t5_get.txt`):

| per get | round 4 | round 5 | vmcache |
|---|---:|---:|---:|
| in-node search | 794.6 | 800.0 | 553.4 |
| descent loop, retry and error plumbing | 309.1 | 229.4 | 42 |
| page-id translation + latch | 192.0 | 187.0 | 185 |
| leaf value copy | 193.6 | 180.6 | 39.9 |
| parent hint | 30.0 | 30.0 | 0 |
| node kind, harness | 44.0 | 44.0 | 36 |
| **total** | **1,563.3** | **1,471.1** | **856.4** |

The search gains 5.4 because the hit's slot is now decoded there, once, and no longer in the value
copy. A get's simulated misses by category (`results/round5/misses_t5_get_*.txt`) are round 4's:
13.01 L1d read misses (1.82 in translation) and 5.16 LL read misses (0.40 in translation).

Tried in round 5 and dropped (`results/round5/dropped/notes.txt`, get phase, against round 5 before
change 20, 1,475.96 per get):
- **A first try outside the retry loop.** The get ran its optimistic read once, and entered
  `retrying`'s loop only on an unwind. Passed as a closure, it stayed out of line: +29.5. With the
  loop in a `#[cold]` function, `descend` had two call sites and was no longer inlined into either:
  +17.3.
- **A branch-free head search for inner nodes**, then a walk over head ties: +34.3. Inner nodes
  rarely tie on a head (about 0.07 tie compares per get), so the walk bought nothing.
- **The descent inlined into the get** (`#[inline(always)]` on `descend_trailed`): +125.7. The
  descent's loop state and the get's sink are live at once, and the spills cost more than the
  call.
- **`peek_words` inlined**: +4.9 alone, +27.7 with the descent inlined.
- **The parent hint's frame and slot in one `AtomicU64`**: 4.0 fewer data reads per get, but 3.0 more
  instructions to pack and unpack.

Correctness of round 5:
- unit tests: the search test's new decoded-slot check, which each of three mutations fails. All lib
  tests pass with every switch on (8) and with all 20 off (7) (`results/round5/libtests.txt`);
- the differential test, seeds 1–20 at a 256-frame pool, all OK (`results/round5/difftest.txt`);
- Tahqiq on stress-evict, stress-contended, stress-large and io-error-evict, 50 runs each, because
  round 5 changes when a descent's reads are checked, and these configs drive concurrent writes,
  eviction and restarts: 200 of 200 valid (`results/round5/tahqiq.txt`);
- the measured binaries' machine code (`.text`) is byte for byte that of a build of the committed
  library source (`cargo fmt` ran after they were built);
- `cargo fmt` and `cargo clippy --workspace --all-targets` clean, with the switches on and with the
  four round-5 switches off.

Round 5 was not timed. A 6% cut in instructions is inside this VM's ±25% single-thread noise (see
[Wall clock after round 4](#wall-clock-after-round-4)).

## Round 6: equality first at a head tie

A get searches its leaf for a key that is there, so the probe that finds it ties on the 4-byte
head. Up to round 5, that tie went to the ordered compare. It builds the rest of both keys as
big-endian 16-byte words (`key_wide`, `wide_at`) and compares them as numbers (`cmp_wide`). At the
hit, the answer is nearly always "equal", and equality does not need the byte order. Round 6 asks
for equality first. One switch:

| switch | change |
|---|---|
| `rp_off_eqfirst` | 21. On a head tie, keys of the same length are first compared for equality, eight bytes at a time |

**21. Equality first (`node/reader.rs:398` `cmp_key_past_head`; `latch.rs:238` `equals_at`).**
After a head tie, when the stored key and the needle have the same length, the search asks
`equals_at` whether the stored bytes past the head equal the needle's. It reads them eight bytes
at a time, each read one funnel shift of two latch words (as `peek` does). The last eight bytes
overlap the ones before them, so there is no mask and no partial word. The bytes are compared as
stored, with no swap. If every chunk matches, the keys are equal and the search returns `Equal`.
Otherwise, or if the rest is under eight bytes, or past the page (`equals_at` returns `None`), the
search falls back to the ordered compare, unchanged.

Why this is sound:
- **Same invariant.** `cmp_key_past_head` has one caller, `lower_bound_slot` (`reader.rs:281`). It
  runs only after the slot's head field equals the needle's head, with both keys at least four
  bytes long. The ordered path it skips relies on the same invariant: that the head field holds
  the stored key's first four bytes. So "lengths equal, heads equal, bytes four onward equal"
  means the keys are equal, as the ordered compare would have found.
- **Torn reads.** A torn read can give a wrong answer either way. A wrong one misplaces the
  search's result, as a torn read in the ordered compare already could. The caller's recheck of
  the latch then fails, and the read restarts.
- **Reads stay in the page.** `equals_at` checks its range against the page and returns `None`
  past it. Its words come from `word_or_zero`, as the head reads do. It adds no `unsafe`.
- **Tests.** `latch::peek_tests::equals_at_matches_the_bytes` checks every offset and length on a
  six-word page:
  - a length under eight gives `None`;
  - equal bytes give `Some(true)`;
  - each single changed byte gives `Some(false)`;
  - a range past the page gives `None`.

  The first draft's loop needed sixteen bytes left to take a chunk, so a 9 to 15-byte rest
  compared only its last eight; the test fails on it.
  `search_tests::lower_bound_agrees_with_a_sorted_list` fails on two mutations of the fast path:
  - `Equal` whenever `equals_at` answers at all;
  - the length check dropped.

  Both are in `results/round6/libtests.txt`.

Callgrind (`results/round6/summary.txt`). `prev6` is round 5's run (`results/round5/cg_t5.out`,
copied as `cg_prev6.out`). Round 6 built with `rp_off_eqfirst` (`no_eqfirst`) matches round 5
exactly in the get, full-scan and insert phases, and within 2.0 instructions per Range64 scan.

| per op | round 5 | round 6 | change |
|---|---:|---:|---:|
| get | 1,471.1 | **1,407.2** | **−63.9 (−4.3%)** |
| full scan, per key | 141.2 | 141.2 | 0 |
| Range64, per scan | 20,344.6 | 20,281.7 | −63.0 (−0.3%) |
| insert (tree load) | 5,633.7 | 5,665.8 | **+32.2 (+0.6%)** |

Misses do not move: a get takes 13.02 L1d and 5.16 LL misses (13.01 and 5.16 in round 5). Data
reads per get fall from 276.2 to 269.0. Range64's seek ties at its start key, as a get does, and
saves the same 63.

Most of a get's saving is at the leaf. Counted by machine-code function, inlined code included
(instruction-level runs, `cgi_t6_get.out` against round 5's `cgi_t5_get.out`):
- `lookup_into`, which holds the leaf's search and value copy, falls from 423.6 to 345.8 per get.
- `descend`, which holds the inner levels' search, grows from 936.9 to 946.7. An inner node rarely
  ties on a head (about 0.07 tie compares per get), so there the fast path is code that seldom
  runs, and it costs a little in the code around it.

**Inserts pay 32.2 more** (`results/round6/insert_diff.txt`, instruction-level runs of the load
phase, `cgi_t6_load.out` against `cgi_no_eqfirst_load.out`). A new key's search ties on a head only
when a neighbour shares it. Then the equality check fails and the ordered compare runs as before.
The check's own lines are 5.7 per insert (`equals_at` 2.4, its word reads 1.1, the funnel 0.4,
`cmp_key_past_head` 1.8), and the code around them moves a few instructions each way, −4.4 in
all. The other 30.9 are instructions with no source line in the inlined leaf search
(`lower_bound_slot<512>`): register moves and spills, because the tie branch grew. Taking those back would mean steering the compiler's register allocation, which
round 6 does not do (see below). So the trade is 63.9 fewer instructions per get and per range
seek, for 32.2 more per insert.

**Under eviction** (`results/round6/smallpool/`), the get phase with a 16,384-frame pool, per get:

| | instructions | L1d misses | LL misses |
|---|---:|---:|---:|
| round 5 | 3,548.8 | 37.92 | 24.47 |
| round 6 | 3,485.7 | 37.92 | 24.48 |

That is the same 63 saved (−1.8%), with the same misses. `no_eqfirst` takes 3,548.8.

Where a get's instructions go now (`results/round6/attribution_t6_get.txt`):

| per get | round 5 | round 6 | vmcache |
|---|---:|---:|---:|
| in-node search | 800.0 | 732.3 | 553.4 |
| descent loop, retry and error plumbing | 229.4 | 233.1 | 42 |
| page-id translation + latch | 187.0 | 187.0 | 185 |
| leaf value copy | 180.6 | 180.7 | 39.9 |
| parent hint | 30.0 | 30.0 | 0 |
| node kind, harness | 44.0 | 44.0 | 36 |
| **total** | **1,471.1** | **1,407.2** | **856.4** |

The get's misses by category (`results/round6/misses_t6_get_*.txt`) are round 5's.

Tried in round 6 and not kept (`results/round6/dropped/notes.txt`):
- **The inner node's child lookup in a `#[cold]`, never-inlined helper**: 16.8 fewer per get. It
  changes no work; the gain came from how the helper's call boundary steered the register
  allocation of the inlined descent. A gain like that can vanish with the next compiler or the next
  edit, so it was dropped as an over-optimisation.
- **A tighter `peek_words` loop** for the value copy: not tried, for the same reason.

Correctness of round 6:
- unit tests: the new `equals_at` test, and the search test against two mutations, as above. All
  lib tests pass with every switch on (9) and with all 21 off (8) (`results/round6/libtests.txt`);
- the differential test, seeds 1–20 at a 256-frame pool, all OK (`results/round6/difftest.txt`);
- Tahqiq on stress-evict, stress-contended, stress-large and io-error-evict, 50 runs each, because
  the change is in what every read and write searches with: 200 of 200 valid
  (`results/round6/tahqiq.txt`);
- the measured binaries' machine code (`.text`) is byte for byte that of a build of the committed
  source;
- `cargo fmt --check` and `cargo clippy --workspace --all-targets` clean, with the switches on and
  with `rp_off_eqfirst`.

Round 6 was not timed: a 4% cut in a get's instructions is inside this VM's ±25% single-thread
noise.

## How low a get can go

Six rounds took a get from main's 3,857 instructions to 1,407 (−63.5%). vmcache, with the same
node design, takes 856. Here is what is left after round 6, by category, and what closing each gap
would take (`results/round6/attribution_t6_get.txt`; the splits inside a row are round 5's, from
`results/round5/attribution_t5_get.txt`, where round 6 did not change that row):

| per get | round 6 | vmcache | gap | what the gap is |
|---|---:|---:|---:|---|
| page-id translation + latch | 187 | 185 | +2 | At the floor of PrediCache's design: a hash, one frame-word check and a version sample per level. vmcache pays for translation in the TLB instead, which callgrind does not count. |
| in-node search | 732 | 553 | +179 | Same node layout and hints. Safe Rust's cost per read: every word is an atomic load with a bounds check (`word_or_zero`, `pair_at`, `checked_slot`: 119 of the 732), and a 4-byte head comes out of an 8-byte word by shift. Unchecked reads need `unsafe`, which the crate denies outside `latch.rs` and `pool.rs`; SIMD over the heads needs `core::arch`, also `unsafe`. This row also holds the leaf hit's slot decode (round 5) and, since round 6, the hit's equality check (`equals_at`, 20.5) in place of the ordered compare. |
| leaf value copy | 181 | 40 | +141 | The 32-byte copy itself is about 77 (`peek`: atomic word loads joined by funnel shifts). vmcache calls `memcpy`, which Rust cannot use on a page another thread may be writing. Of the other 103, about 64 are in `lookup_into` (its entry and exit, register saves, and the sink's std code inlined there) and about 34 are `read_entry`'s own steps. |
| descent loop, retry and error plumbing | 233 | 42 | +191 | The out-of-line descent's entry and exit, with its `Result<Leaf, Stop>` returned through memory: 61. The per-level loop: 125, about 30 a level (decode the child id, recheck the route, record the parent hint, branch on leaf or inner, the fence flag, the promotion test). The retry loop and its error path: 31. The named-frame check: 12, which lets translation skip the table (round 2). Round 6 adds 4 here, register moves around the grown search. |
| parent hint | 30 | 0 | +30 | varaq's own: eviction finds a page's parent through it. vmcache and PrediCache keep no parent hint. |
| node kind, harness | 44 | 36 | +8 | |

Round 5 removed the descent's checks that only C++ needs. What remains is what LeanStore and
PrediCache also do: one recheck of the parent per level after the child's latch, the frame check,
and the version samples. Round 5 also showed that the remaining plumbing is not call overhead or a
missing inline. Inlining the descent into the get costs 126 more, a first try outside the retry loop
17 to 30 more, and packing the hint 3 more. Round 6 took the one cut left in the search that changes
what the code does, not how it compiles: the hit asks for equality, not order. What is left, by
size:
- The search's bounds-checked reads and the copy's atomic loads need `unsafe` to go further.
- The descent's 61 of entry and exit and its 30 or so a level are implementation. A smaller `Leaf`,
  returned in registers, might cut the first; that was not tried. Each cut tried in rounds 5 and 6
  beyond the kept ones either added instructions or only steered the compiler's register
  allocation (the cold helper, −16.8, not kept).
- The parent hint (30) and the named-frame check (12) are varaq's design.

## Wall clock after round 4

Five engines on the same phases and harnesses as [Wall clock](#wall-clock): cbtree's Db,
vmcache, varaq main (built from `12f187d`'s own source), round 4, and round 3's code (round 4
built with its three switches off). There were 7 rounds, each running all five back to back in
an order that rotates (`scripts/rotate.sh` with `PREV`). vmcache was rebuilt from `1157828`
with section 13's flags. No callgrind or Tahqiq run overlapped. Every engine gave the same get
sink, scan count and Range64 average in every round. Engine cells: median (min–max) ns. Ratio
cells: the median of the per-round throughput ratios (min–max); above 1.00× the first engine is
faster. Runs: `results/round4/wallclock/runs/`.

| metric | cbtree Db | vmcache | varaq main | varaq round 4 | varaq round 3 |
|---|---:|---:|---:|---:|---:|
| load (ns/insert) | 943.0 (880.0–1125.0) | 342.0 (323.0–405.0) | 1170.0 (1029.0–1398.0) | 1074.0 (832.0–1158.0) | 1040.0 (828.0–1269.0) |
| get, 1 thread (ns/get) | 373.6 (337.0–628.0) | 442.5 (398.7–537.3) | 1117.1 (902.0–1406.4) | 1006.3 (765.9–1107.7) | 849.1 (646.7–962.6) |
| get, 4 threads (ns/get) | 129.2 (87.6–134.1) | 132.0 (88.1–152.8) | 285.7 (244.1–326.4) | 233.6 (194.3–250.5) | 245.9 (173.3–271.6) |
| get, 16 threads (ns/get) | 91.5 (75.9–101.6) | 104.4 (84.7–121.6) | 250.2 (211.4–271.2) | 185.7 (172.0–195.0) | 196.6 (150.7–218.5) |
| full scan (ns/key) | 15.5 (12.8–19.7) | 16.9 (12.1–21.0) | 53.2 (36.3–57.4) | 22.5 (20.0–24.8) | 20.7 (19.0–24.3) |
| Range64 (ns/scan) | 1324.0 (1151.0–1475.0) | 1928.0 (1327.0–2280.0) | 5478.0 (5132.0–5768.0) | 3329.0 (3114.0–3670.0) | 3366.0 (2793.0–3997.0) |

| metric | varaq round 4 ÷ varaq round 3 | varaq round 4 ÷ varaq main | varaq round 4 ÷ vmcache | varaq round 4 ÷ cbtree Db | varaq main ÷ vmcache | varaq main ÷ cbtree Db |
|---|---:|---:|---:|---:|---:|---:|
| load (ns/insert) | 0.94× (0.79–1.31) | 1.19× (1.01–1.36) | 0.36× (0.28–0.40) | 0.88× (0.81–1.09) | 0.29× (0.28–0.33) | 0.81× (0.63–0.94) |
| get, 1 thread (ns/get) | 0.88× (0.75–1.26) | 1.16× (0.91–1.52) | 0.46× (0.36–0.61) | 0.39× (0.34–0.60) | 0.40× (0.31–0.49) | 0.37× (0.26–0.45) |
| get, 4 threads (ns/get) | 1.07× (0.69–1.26) | 1.30× (1.04–1.42) | 0.57× (0.38–0.69) | 0.54× (0.35–0.61) | 0.48× (0.29–0.54) | 0.42× (0.27–0.53) |
| get, 16 threads (ns/get) | 1.08× (0.87–1.12) | 1.34× (1.08–1.56) | 0.56× (0.45–0.69) | 0.49× (0.41–0.58) | 0.45× (0.34–0.53) | 0.37× (0.31–0.44) |
| full scan (ns/key) | 0.96× (0.77–1.15) | 2.48× (1.49–2.78) | 0.77× (0.50–1.05) | 0.69× (0.52–0.96) | 0.33× (0.24–0.39) | 0.30× (0.25–0.39) |
| Range64 (ns/scan) | 1.00× (0.78–1.19) | 1.63× (1.41–1.85) | 0.53× (0.38–0.73) | 0.39× (0.32–0.46) | 0.34× (0.23–0.40) | 0.23× (0.20–0.28) |

**Against main**, round 4 is 1.16× faster on one thread, 1.30× on four and 1.34× on sixteen.
Full scans are 2.48× faster and Range64 1.63×. Round 1's run, on another day, measured 1.16×,
1.11×, 1.07×, 1.91× and 1.34× (compare ratios across days, not nanoseconds).

**Against round 3**, the effect of round 4 alone is inside this VM's noise:
- Gets on four and sixteen threads are 1.07× and 1.08× faster.
- The rotation's single-thread get phase gives 0.88× (0.75–1.26). Yet the one-thread run of the
  `mt` phase, in the same files a second later, has round 4 faster in all seven rounds (median
  817 against 1,046 ns).
- A finer A/B of single-thread gets alone (`scripts/get_ab.sh`, 15 rounds, 2M gets per run,
  `results/round4/wallclock/gets/`) gives round 4 1.035× faster than round 3 (0.75–1.73), faster
  in 10 of 15 rounds, and 1.14× faster than main.

Single-thread runs on this 4-vCPU VM vary by ±25% from round to round, so a change of 10% or less
in a get does not resolve in wall clock here. For round 4 alone, callgrind's counts are the
evidence: 9.6% fewer instructions and 21% fewer LL misses per get.

**Against vmcache**, gets are 0.46× on one thread and 0.57× and 0.56× on four and sixteen (main:
0.40×, 0.48×, 0.45×). Full scans are 0.77× and Range64 0.53×. A get's simulated misses are now
level with vmcache's, and the time gap, about 2×, is close to the instruction gap (1,563 against
856). In round 1 gets were bound by misses; now further instruction cuts should show in time.

## Correctness (round 1)

- **Unit tests** (`cargo test -p varaq --release --lib`: 3 passed):
  - `latch.rs` `words_into_copies_the_words_in_place` checks that the snapshot's copy fills
    exactly bytes 8·from..8·to with the page's bytes for every word range, and that a range past
    the page or past the buffer is refused with nothing written;
  - `latch.rs` `peek_words_matches_the_bytes` checks main's `peek_words`, which the scan's
    fallback and the value copy use, at every start and length in a page against the plain
    bytes, and that a read past the end is refused;
  - `node/reader.rs` `wide_at_is_wide_of_the_rest` checks `wide_at(key, from) ==
    wide_of(&key[from..])` and `head_of` is its top four bytes, for every split of keys of length
    0–39.
- **Differential test** (`harness/bench/src/bin/difftest.rs`, written for this branch): varaq's
  `Tree` against `std::collections::BTreeMap`.
  - Keys come from a 4-letter alphabet with shared prefixes and lengths 0–40, so prefix
    truncation, head ties and short keys are all common.
  - Values are 0–40 bytes, or 300–500 (some stored out of line).
  - A single-thread phase compares every get, scan and remove with the model.
  - A 4-thread phase races each thread's own keys against the others' splits, merges and
    evictions, and checks every scan's order.
  - Seeds 1–5, 100K ops per phase, 256-frame pool: all OK (`results/difftest.txt`).
  - In a counting build of seed 1, the snapshot path ran at least 32,768 times and the chunked
    fallback at least 16,384 times, so both scan paths are covered.
- **Tahqiq** (`tahqiq/configs/varaq-*.toml`), against this branch's crate under kills, power
  loss and I/O errors on Tahqiq's FUSE disk. Every run came out as its config expects
  (`results/tahqiq/summary.txt`):
  - the final code, on the four configs that drive eviction, contention and I/O errors through
    descents and scans (stress-evict, stress-contended, stress-large, io-error-evict): 200 of 200
    runs valid;
  - all five fixes plus the dropped `peek_words` rewrite, on every config: 650 of 650 runs valid,
    and both control configs invalid as they must be (50 of 50, and 33 of 33);
  - fixes 1 and 3 alone, on the same four configs, 100 runs each: 400 of 400 valid.

  Tahqiq checks correctness only. None of its runs overlapped a reported timing.
- **Not run:** the Veil models (`verify/`), which model the latch and buffer protocols rather than
  this code; and a loom-style schedule search.

## Reproduce

Callgrind needs `valgrind`. The wall clock also needs the cbtree and vmcache harnesses from
`study/perf-vs-cbtree` (`harness/cbtree_layers.c`, `harness/vmcache_layers.cpp`).

```bash
cd study/read-path
BIN=/tmp/rp KIND=vg scripts/build_ab.sh final no_innerfence=rp_off_innerfence \
  no_leaffence=rp_off_leaffence no_onecheck=rp_off_onecheck no_search=rp_off_search \
  no_snapshot=rp_off_snapshot \
  none=rp_off_innerfence,rp_off_leaffence,rp_off_onecheck,rp_off_search,rp_off_snapshot
```

Round 2's builds:

```bash
BIN=/tmp/rp KIND=vg scripts/build_ab.sh t2 no_named=rp_off_named no_latchline=rp_off_latchline \
  prev=rp_off_named,rp_off_latchline
```

Round 3's builds:

```bash
BIN=/tmp/rp KIND=vg scripts/build_ab.sh t3 \
  prev3=rp_off_search2,rp_off_peek,rp_off_hintreuse,rp_off_slotonce,rp_off_lbinline,rp_off_headskip \
  no_search2=rp_off_search2 no_peek=rp_off_peek no_hintreuse=rp_off_hintreuse \
  no_slotonce=rp_off_slotonce no_lbinline=rp_off_lbinline no_headskip=rp_off_headskip
```

Round 4's builds:

```bash
BIN=/tmp/rp KIND=vg scripts/build_ab.sh t4 \
  prev4=rp_off_hintsearch,rp_off_fasthash,rp_off_placehome \
  no_hintsearch=rp_off_hintsearch no_fasthash=rp_off_fasthash no_placehome=rp_off_placehome
```

Round 5's builds. `prev5` is round 4's commit, built from a checkout of `c3eba14` with the same
script. `off5` is round 5 with its four switches off, which is not quite round 4's code (see
[Round 5](#round-5-the-descents-checks-and-the-leaf-slot)):

```bash
BIN=/tmp/rp KIND=vg scripts/build_ab.sh t5 \
  off5=rp_off_searchcheck,rp_off_stamp,rp_off_leafslot,rp_off_rootcheck \
  no_searchcheck=rp_off_searchcheck no_stamp=rp_off_stamp no_leafslot=rp_off_leafslot \
  no_rootcheck=rp_off_rootcheck
```

```bash
git worktree add /tmp/r4 c3eba14
```

```bash
cd /tmp/r4/study/read-path && BIN=/tmp/rp KIND=vg scripts/build_ab.sh prev5
```

Round 6's builds. `prev6` is round 5's `t5` run, copied into `results/round6/`:

```bash
BIN=/tmp/rp KIND=vg scripts/build_ab.sh t6 no_eqfirst=rp_off_eqfirst
```

```bash
OUT=results/round6 scripts/cg_ab.sh t6=/tmp/rp/layers_t6_vg no_eqfirst=/tmp/rp/layers_no_eqfirst_vg
```

```bash
python3 scripts/cg_ab_summary.py results/round6 prev6 t6 no_eqfirst
```

The insert phase's instruction-level runs, and their per-function diff:

```bash
for b in t6 no_eqfirst; do valgrind --tool=callgrind --dump-instr=yes --compress-pos=no \
  --collect-atstart=no --toggle-collect=layers::phase_load_tree \
  --callgrind-out-file=/tmp/rp/cgi_${b}_load.out /tmp/rp/layers_${b}_vg --mode tree --phases get \
  --ops 1 --threads 1; done
```

```bash
python3 scripts/cg_fndiff.py 1000000 /tmp/rp/cgi_t6_load.out /tmp/rp/layers_t6_vg \
  /tmp/rp/cgi_no_eqfirst_load.out /tmp/rp/layers_no_eqfirst_vg
```

Round 4's wall clock adds round 3's code as a fifth engine, and a single-thread get A/B. vmcache
is `harness/vmcache_layers.cpp` from branch `claude/perf-study-vs-cbtree`, built with its
`results/vmcache/README.md` line; main is the layers bench built against `12f187d`'s own
`crates/varaq`:

```bash
BIN=/tmp/rp KIND=native scripts/build_ab.sh t4 prev4=rp_off_hintsearch,rp_off_fasthash,rp_off_placehome
```

```bash
OUT=/tmp/rp/wall CB=<cbtree_layers> VM=<vmcache_layers> MAIN=<layers built from main> \
  BRANCH=/tmp/rp/layers_t4_native PREV=/tmp/rp/layers_prev4_native scripts/rotate.sh
```

```bash
python3 scripts/rotate_summary.py /tmp/rp/wall "varaq round 4" "varaq round 3"
```

```bash
OUT=/tmp/rp/gets scripts/get_ab.sh round3=/tmp/rp/layers_prev4_native \
  round4=/tmp/rp/layers_t4_native main=<layers built from main>
```

```bash
python3 scripts/get_ab_summary.py /tmp/rp/gets round4 round3 main
```

Round 4's run under eviction takes the get phase with `--pool 16384`, and its totals come from
`scripts/cg_totals.py`:

```bash
valgrind --tool=callgrind --cache-sim=yes --D1=49152,12,64 --LL=8388608,16,64 \
  --collect-atstart=no --toggle-collect=layers::phase_get --callgrind-out-file=/tmp/rp/cg_t4_p16384.out \
  /tmp/rp/layers_t4_vg --mode tree --phases get --ops 200000 --threads 1 --pool 16384
```

```bash
python3 scripts/cg_totals.py 1200000 t4=/tmp/rp/cg_t4_p16384.out prev4=/tmp/rp/cg_prev4_p16384.out
```

```bash
OUT=/tmp/rp/cg scripts/cg_ab.sh final=/tmp/rp/layers_final_vg none=/tmp/rp/layers_none_vg  # ... one per build
```

```bash
python3 scripts/cg_ab_summary.py /tmp/rp/cg final no_innerfence no_leaffence no_onecheck no_search no_snapshot none
```

```bash
for s in 1 2 3 4 5; do /tmp/rp/difftest_final_vg $s 100000 256; done
```

```bash
BIN=/tmp/rp KIND=native scripts/build_ab.sh final
```

```bash
OUT=/tmp/rp/wall CB=<cbtree_layers> VM=<vmcache_layers> MAIN=<layers built from main> \
  BRANCH=/tmp/rp/layers_final_native scripts/rotate.sh
```

```bash
python3 scripts/rotate_summary.py /tmp/rp/wall
```

To attribute a get's instructions and simulated misses:

```bash
valgrind --tool=callgrind --cache-sim=yes --D1=49152,12,64 --LL=8388608,16,64 \
  --dump-instr=yes --compress-pos=no --collect-atstart=no \
  --toggle-collect=layers::phase_get --callgrind-out-file=/tmp/rp/cgi_get.out \
  /tmp/rp/layers_final_vg --mode tree --phases get --ops 200000 --threads 1
```

```bash
python3 scripts/cg_inline.py /tmp/rp/cgi_get.out /tmp/rp/layers_final_vg 1200000 get
```

```bash
python3 scripts/cg_inline.py /tmp/rp/cgi_get.out /tmp/rp/layers_final_vg 1200000 get --event D1mr
```

`--event DLmr` gives LL misses. For main's binary, add `--remap <this worktree>/crates=<main's
checkout>/crates`: its line tables name this worktree's paths, which hold the branch's source.
vmcache's run (`results/callgrind/cgi_vmcache_get.*`) toggles on `phase_get` in
`harness/vmcache_layers.cpp`, and takes mode `vmget` in place of `get`.

## Layout

- `harness/bench/`: the layers bench and the differential test, built against this branch's
  `crates/varaq`. `layers.rs` is section 13's bench, unchanged.
- `scripts/build_ab.sh`: builds one binary per switch set.
- `scripts/cg_ab.sh`, `cg_ab_summary.py`: callgrind A/B, with exact phase toggles.
- `scripts/cg_inline.py`, `cg_inclusive.py`: attribution by inline chain.
- `scripts/rotate.sh`, `rotate_summary.py`: wall clock, four engines, rotating order.
- `results/callgrind/`: every A/B run (`cg_*.out`, `.log`) and `summary.txt`; the
  instruction-level runs (`cgi_*`), with their attribution (`attribution_*`) and the get's
  simulated misses by category (`misses_*`), vmcache's included.
- `results/wallclock/`: every round's output, and the summary.
- `results/tahqiq/`: per-config results.
- `results/round2/`: round 2's A/B runs and summary, the get's attribution and misses, the
  difftest (seeds 1–20) and its coverage counts, and Tahqiq.
- `results/round3/`: round 3's A/B runs, summary and one-switch-off table (`ablation.txt`), the
  get's attribution and misses, the difftest (seeds 1–20), and Tahqiq.
- `results/round4/`: round 4's A/B runs, summary and one-switch-off table, the run under eviction
  (`smallpool/`), the get's attribution and misses, the difftest (seeds 1–20), Tahqiq, and the
  measurements of the leaf promotion it dropped (`dropped/`).
- `results/round5/`: round 5's A/B runs, summary and one-switch-off table, the switches-off build
  (`off5/`), the run under eviction (`smallpool/`), the get's attribution and misses, the difftest
  (seeds 1–20), the lib tests, Tahqiq, and the changes it dropped (`dropped/`, with `notes.txt`).
- `results/round6/`: round 6's A/B runs and summary (with `no_eqfirst`), the run under eviction
  (`smallpool/`), the get's attribution and misses, the insert phase's instruction-level runs and
  their per-function diff (`insert_diff.txt`), the difftest (seeds 1–20), the lib tests and
  mutations, Tahqiq, and the cut it did not keep (`dropped/`, with `notes.txt`).
- `scripts/placement_sim.py`: pages shut out of their preferred frame, `mix` against `spread`.
- `scripts/cg_totals.py`: per-op totals of callgrind runs that cover one phase.
- `scripts/cg_fndiff.py`: per-function difference of two instruction-level runs.
- `results/round4/wallclock/`: the five-engine rotation (`runs/`, `summary.txt`) and the
  single-thread get A/B (`gets/`, `gets_summary.txt`).
- `scripts/get_ab.sh`, `get_ab_summary.py`: single-thread get A/B in rotating order.
- `results/difftest.txt`.

## Not done

- **Translation without the table probe**: done in [Round 2](#round-2-translation-without-the-table-probe).
  It needs a "named" bit in the frame state, set and cleared under the frame's state word when
  the table names or unnames the frame. That is a buffer-manager protocol change, and its
  Veil model would need the same change.
- **Search.** `Through` dispatch and `slot_fields`: done in
  [Round 3](#round-3-the-search-and-its-plumbing); the hint scan, in
  [Round 4](#round-4-pages-in-their-preferred-frame); the hit's equality check, in
  [Round 6](#round-6-equality-first-at-a-head-tie). What is left of the search's gap to vmcache
  (732 against 553 per get) is mostly safe Rust's per-read bounds checks, which only unchecked
  reads would remove (see [How low a get can go](#how-low-a-get-can-go)).
- **Plumbing and the value sink**: round 5 removed 80 instructions of plumbing and 13 of the value
  sink per get. What is left, and what of it is design, is in
  [How low a get can go](#how-low-a-get-can-go).
- **Wall clock for rounds 5 and 6**: not run (cuts of 6% and 4% in a get's instructions are
  inside this VM's noise).
- **Round 6's insert cost** (+32.2 per insert, mostly register moves in the inlined leaf search):
  left as it is, since taking it back means steering the compiler.
- **The first leaf of a scan** still goes through the chunked path, and so does a leaf whose hop
  fails (sibling not resident), which happens under memory pressure.
- **Range64's extra misses** (see [What it costs](#what-it-costs)).
- **The `Db` layer:** this branch measures the raw `Tree`, whose read path the `Db` uses.
