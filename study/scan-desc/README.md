# Pop: a descending scan

Branch `claude/scan-desc`, built on `claude/read-path-fixes` at `3385baa`. It adds a descending scan to varaq's tree and transactions, and uses it in the redb benchmark adapter's `pop_last`.

## Result

| measure | before | after |
|---|---:|---:|
| callgrind, 5,000 alternating pops on 100K keys (the benchmark's sample size) | 19,047M Ir | 2,940M Ir (6.5× fewer) |
| callgrind, 1,000 `pop_last` on 100K keys | 2,417M Ir | 288M Ir (8.4× fewer) |
| pop probe, 5,000 alternating pops on 1M keys, one chunk, 2 runs | 1.50 s, 1.58 s | 0.254 s, 0.254 s (about 6× faster) |
| one of the benchmark's commit chunks: 50,000 alternating pops on 1M keys (`VARAQ_CHUNK=50000`) | 231.7 s | 28.5 s, 30.0 s (7.7–8.1× faster) |
| redb benchmark, pop row, default 50,000-change chunks, 2 runs | 3.35K/s, 3.66K/s, **estimated** from the first 5,000 pops | 1.30K/s, 1.31K/s, **all 500,000 pops timed**: not comparable, see below |
| redb benchmark, pop row, 5,000-change chunks, 1 run | 2.98K/s, estimated from the first 5,000 pops | 23.0K/s, all 500,000 pops timed |

`pop_first` is unchanged and serves as the control: 55,794,303 Ir before and 55,793,846 Ir after (500 pops).

## Why pop was slow

Two costs, one of them avoidable.

### 1. `pop_last` had no reverse scan (fixed here)

varaq could only scan forward. The adapter found the last key with forward seeks (`last_key`, `study/vs-redb/harness/src/lib.rs:437-478` on `claude/read-path-fixes`):

1. One seek asks whether any key follows the best key so far.
2. A binary search over seeks to `prefix + [b]` then fixes the last key's next byte.

On random 24-byte keys that comes to about 13 seeks per pop. Each seek near the end steps over the keys the transaction has already popped from there.

Callgrind on the base, 100K keys:

| case | 500 pops | 1,000 pops | fit: per pop | fit: per earlier pop |
|---|---:|---:|---:|---:|
| `pop_first` | 55.8M Ir | 204.6M Ir | 18.6K Ir | 372 Ir |
| `pop_last` | 610.8M Ir | 2,417M Ir | 26K Ir | 4,782 Ir (about 13 seeks, each crossing the tombstones) |

At the benchmark's 5,000 alternating pops, about 92% of the instructions were `pop_last`'s seeks.

### 2. Each pop steps over the earlier pops (by design, not changed)

A remove leaves the entry in its leaf, marked removed, until `Db::collect` purges it after the commit (`txn/db.rs:2037`). A scan in the same transaction decides each entry with `head_visible_remembering` (`txn/visible.rs:74`) and passes over removed ones (`txn/db.rs:1823` forward, `:1960` descending). So within one transaction, pop number *k* from an end steps over the *k* − 1 entries already popped from that end.

LeanStore does the same: `BTreeVI::remove` sets `chain_head.is_removed = true` and leaves the tuple in its leaf (`backend/leanstore/storage/btree/BTreeVI.cpp:527`). A reader that sees a removed head gets `NOT_FOUND` and moves on (`BTreeVI.hpp:455-457`). Garbage collection removes the tuple after the commit.

## Why varaq had no descending scan

It was left out; nothing in the design prevents one.

- It is not in varaq's public history: no commit adds or removes `scan_desc`, `scan_rev` or `scanDesc` (59 commits searched with `git log -S`).
- Every engine varaq draws on has it:
  - PrediCache: `scanDesc`, `btree.hpp:622`.
  - vmcache: `scanDesc`, `vmcache.cpp:1419`.
  - LeanStore: `scan<asc>`, `BTreeVI.hpp:223`, with `seekForPrev`.
  - LeanStore's TPC-C uses it for the last order and delivery (`TPCCWorkload.hpp:447`, `:458`, `:528`, `:539`, `:864`).
- varaq keeps what a descending scan needs:
  - every node keeps its lower fence (`node.rs:402`);
  - a key equal to a separator routes to the left child (`tree.rs:1708-1714`).

  So a descent to a leaf's lower fence lands on the leaf before it. No left links are needed; PrediCache and vmcache have none either.
- Only the forward scan's machinery is one-directional: the right-link hop (`read_leaf_via`), the sub-batches, and the MVCC resume at `key + [0]` (`txn/db.rs:1898`).

## The change

**Tree** (`crates/varaq/src/tree/scan.rs`):

- `Tree::scan_desc(from, visit)` (`:173`) visits keys at or before `from`, last first; with `from` None it starts from the last key. Out-of-line values are read whole by a lookup.
- `Tree::walk_desc` (`:198`) is the walk under it and under the transactional scan. It works as PrediCache's and vmcache's `scanDesc` do:
  1. Descend to `from`, or to a page-long key of `0xFF` bytes (`AFTER_EVERY_KEY`, `:40`) that sorts after every key.
  2. Take the leaf, and visit its entries up to `from` from the last one down.
  3. Descend to the leaf's lower fence and repeat.
  4. Stop at a leaf whose lower fence is empty.
- It differs from vmcache in three ways:
  - **One validated copy per leaf.** The leaf is read as the forward scan reads it: an optimistic copy, then a shared latch after repeated refusals (`retrying_read`, `ReadMode::Optimistic` / `Held`). The visitor runs on the copy, with no latch held. vmcache holds a shared latch while its callback runs.
  - **Progress is checked.** Each move left must go to a strictly smaller key (`:275`); otherwise the walk returns `Livelocked`. Keys therefore come out strictly decreasing, even while leaves split and merge underneath.
  - **The empty key is handled.** A split can choose the empty key as a separator (see "A bug found on the way" below). The leaf to its right then has an empty lower fence that is not the start of the tree, so the walk looks up the empty key there if it has not visited it (`:264-274`).
- The walk borrows the thread's scan buffers, as the forward walk does, so a one-key scan allocates nothing.

**Transactions** (`crates/varaq/src/txn/db.rs`):

- `Transaction::scan_desc` and `scan_desc_limit` (`:1394`, `:1401`).
- `Db::scan_desc_at` (`:1913`) decides each row the way the forward `scan_from` does:
  - removed rows are passed over;
  - a visible row whose value is inline is visited straight from the leaf copy;
  - a row the reader cannot see from its head (a newer version), or whose value is out of line, is read by a lookup through the version chain (`visible`). The walk then resumes strictly before that key: the forward scan resumes at `key + [0]`, the descending one at the key itself, exclusive.

**Adapter** (`study/vs-redb/harness/src/lib.rs:456`): `pop_last` is now `scan_desc_limit(None, 1)` plus a remove, the mirror of `pop_first`. `last_key` and its helper are gone.

## Correctness

| test | what it checks | result |
|---|---|---|
| `study/read-path/harness/bench/src/bin/difftest.rs` phase 1 | `Tree::scan_desc` against `BTreeMap::range(..=k).rev()`, from random keys, from the end and from the empty key, with random limits; and a full descending scan at the end | seeds 1–20, 100K ops: all OK (`results/difftest.txt`) |
| difftest phase 2 | 4 threads racing splits, merges and evictions; each descending scan strictly decreasing, never past its start, and the thread's own keys equal to its model | seeds 1–20: all OK |
| difftest phase 3 (new) | keys up to 1,200 bytes, values up to 1,500 bytes, the empty key: leaves of a few entries, so splits land next to the first and last keys; both scan directions against the model | seeds 1–20: all OK |
| `study/scan-desc/harness/src/bin/txndiff.rs`, modelled | `Transaction::scan_desc_limit` against a model of what the transaction sees: its own writes, writes committed by another worker after its snapshot, uncommitted, committed and aborted writes of a third; one value in eight out of line | seeds 1–10, about 3,000 checks each; 146K–170K rows per seed read through the version chain: all OK (`results/txndiff.txt`) |
| txndiff, concurrent | 2 workers committing without pause (about 26K commits) while a third compares each descending scan with the reverse of a forward scan of the same snapshot | seeds 1–10, 40,000 checks each: all OK |
| `study/vs-redb/harness/tests/adapter.rs` | the adapter against a `BTreeMap`, pops from both ends included | OK |
| `emptysep` | a split that chooses the empty key as separator | the descending scan returns all three keys (`results/emptysep.txt`) |

## Results

### Instructions (callgrind)

`study/vs-redb/harness/examples/pop_cost.rs` loads 100K random 24-byte keys with 150-byte values, then pops in one write transaction. Only `measured_pops` is counted (`--toggle-collect='*measured_pops*'`).

| case | before | after | ratio |
|---|---:|---:|---:|
| `first` ×500 (control) | 55,794,303 | 55,793,846 | 1.00 |
| `first` ×1,000 (control) | 204,584,297 | 204,586,024 | 1.00 |
| `last` ×500 | 610,774,311 | 76,237,634 | 8.0× fewer |
| `last` ×1,000 | 2,417,013,538 | 287,917,790 | 8.4× fewer |
| `alternate` ×1,000 | 738,966,543 | 132,460,289 | 5.6× fewer |
| `alternate` ×5,000 | 19,047,232,191 | 2,940,291,409 | 6.5× fewer |

Fitted to a cost per pop plus a cost per earlier pop:

- **`pop_last`:** 17.3K Ir per pop and 542 Ir per tombstone stepped over, down from 26K and 4,782.
- **`pop_first`:** 18.6K and 372.

The descending scan's 542 against the forward scan's 372 is mostly the walk moving between leaves: each move left is a descent from the root (`Tree::descend`: 35.8M of the 288M), where the forward scan follows a right link. That is the cost of having no left links. PrediCache and vmcache pay it too.

The model accounts for the 5,000-pop total: 2,500 × 18.6K + 372 × 2,500²/2 + 2,500 × 17.3K + 542 × 2,500²/2 ≈ 2.95G Ir, against 2.94G measured. About 97% of what remains is stepping over tombstones: cost 2 above, by design.

A first version read `prefix()` once per entry and `flags_at()` twice per entry. Reading them as the forward `visit_leaf` does (`scan.rs:839`, `:846`) saved 2.7% (`last` ×1,000: 295.8M → 287.9M). It is in the branch.

### Wall clock

The machine: 4 vCPU KVM (Xeon @ 2.10 GHz), 15 GiB. Runs were one process at a time, with nothing else running.

**Pop probe** (`study/vs-redb/harness/examples/pop_probe.rs`): 1M keys, then 5,000 alternating pops in one chunk (`VARAQ_CHUNK=5000`), timed per 1,000 (`results/pop_probe.txt`):

| pops | before, run 1 | before, run 2 | after, run 1 | after, run 2 |
|---|---:|---:|---:|---:|
| 0–1,000 | 93.3 µs | 62.3 µs | 10.6 µs | 11.0 µs |
| 1,000–2,000 | 227.7 µs | 171.9 µs | 28.4 µs | 26.8 µs |
| 2,000–3,000 | 274.6 µs | 281.1 µs | 56.1 µs | 44.0 µs |
| 3,000–4,000 | 431.3 µs | 430.0 µs | 60.1 µs | 65.5 µs |
| 4,000–5,000 | 549.2 µs | 551.0 µs | 98.5 µs | 107.0 µs |
| total | 1.576 s | 1.496 s | 0.254 s | 0.254 s |

**One benchmark chunk** (`study/vs-redb/harness/examples/pop_chunk.rs`, `results/pop_chunk.txt`): 1M keys, then 50,000 alternating pops in one chunk (`VARAQ_CHUNK=50000`), timed per 5,000. This is the scale of each of the ten chunks the benchmark makes when it times all 500,000 pops.

| pops | before | after, run 1 | after, run 2 |
|---|---:|---:|---:|
| 0–5,000 | 274 µs | 42.5 µs | 49.0 µs |
| 20,000–25,000 | 3,958 µs | 521 µs | 551 µs |
| 45,000–50,000 | 9,794 µs | 1,085 µs | 1,022 µs |
| total | 231.7 s | 28.5 s | 30.0 s |

**redb benchmark** (`results/bench/`), varaq only, base and branch alternating:

| run | pop row | how redb measured it | whole run |
|---|---:|---|---:|
| before, 1 | 3.35K/s | first 5,000 pops took 1.49 s; multiplied by 100 | 178 s |
| after, 1 | 1.30K/s | all 500,000 pops timed: 384 s | 560 s |
| before, 2 | 3.66K/s | first 5,000 pops took 1.37 s; multiplied by 100 | 162 s |
| after, 2 | 1.31K/s | all 500,000 pops timed: 383 s | 542 s |
| before, `VARAQ_CHUNK=5000` (`study/vs-redb/results/chunk5000/`) | 2.98K/s | sample of 5,000, multiplied by 100 | 171 s |
| after, `VARAQ_CHUNK=5000` | 23.0K/s | all 500,000 pops timed: 21.7 s | 146 s |

The pop row falls from 3.5K/s to 1.3K/s, but the two numbers measure different things.

- **redb switches method on a 1-second sample.** If the first 5,000 pops take more than a second, it multiplies that time by 100 and stops. Otherwise it times all 500,000 (`crates/redb-bench/src/lib.rs:484-496` at redb `7f4d3d9`).
  - Before, the sample took 1.37–1.49 s, so the row is a linear extrapolation from the start of the first chunk, where pops are cheapest.
  - After, the sample is fast enough that redb times all 500,000 pops. Those run in ten 50,000-change chunks, and late in each chunk a pop steps over up to 25,000 tombstones of its own transaction (cost 2 above).
- **Measured at the same scale, the branch is 7.7–8.1× faster.** The one-chunk run puts both builds on the same 50,000 pops: 231.7 s before, 28.5–30.0 s after. Before, the time per pop rises from 274 µs to 9.8 ms within the chunk, which a ×100 extrapolation of the first 5,000 pops cannot show.
- **With 5,000-change chunks, the branch is 23.0K/s measured, against 2.98K/s estimated before.** Smaller chunks bound the tombstones a pop can meet to 2,500.

The other rows of the whole run do not move beyond run-to-run noise (bulk load 152K–157K/s, removals 48.9K–51.2K/s, and so on); only the pop phase's length changes.

## What is left: the tombstones of the transaction's own pops

After this change, nearly all of a pop's cost is cost 2: stepping over the entries the same transaction has already popped from that end. It grows with the pops made so far in the chunk: about 1 ms per pop after 45,000 pops in the one-chunk run.

It stays because the tombstone has to stay until the commit:

- A reader with an older snapshot finds the old version through the head in the leaf.
- A writer that touches the same key must meet the uncommitted remove, so the conflict is seen.
- An abort puts the head back.

LeanStore keeps its tombstones for the same reasons and skips them the same way, one at a time (see cost 2 above).

What could reduce it, not done here:

- **Smaller commit chunks in the adapter.** This bounds the tombstones a pop can meet. With 5,000-change chunks the benchmark times all 500,000 pops at 23.0K/s. It is a policy of the adapter (and a durability trade), not an engine change. The default stays at 50,000, the setting the vs-redb results were measured with.
- **A cheaper step over a removed row.** Each step builds the full key and decodes the head before passing over the row, 372 Ir forward and 542 descending. Deciding from the head before building the key would lower that constant, but not the growth. I left it out, as one of the over-optimisations not to make without a case that needs it.

## A bug found on the way

**Filed as [arriqaaq/varaq#13](https://github.com/arriqaaq/varaq/issues/13).** It is on `main` (`c1d7378`), not caused by this branch.

An empty fence means "unbounded", but a split can choose the empty key itself as a separator. The separator is the full key before the split point (`node/structure.rs:72-74`), so when a leaf holding the empty key and one more key splits at slot 1, the separator is `""`. The leaf left of it then has an empty upper fence, and the forward walk takes that as the end of the tree (`tree/scan.rs:298-300` on `main`).

- **`scan(b"")` stops early:** it returns only the empty key (`results/emptysep.txt`).
- **After the empty key is removed, it returns nothing at all.** The leaf left of the separator never merges away, because `is_left_of` needs a non-empty upper fence.

Gets are not affected. The issue has three repros:

- `Tree` with keys of 1,880 bytes;
- `Transaction::scan`;
- a tree with `with_separate_above(usize::MAX)`, where 200 ordinary 8-byte keys and a large inline value on the empty key are enough.

This branch's descending scan handles the case; the forward scan is unchanged here.

## Files

| path | what |
|---|---|
| `crates/varaq/src/tree/scan.rs` | `Tree::scan_desc`, `Tree::walk_desc`, `AFTER_EVERY_KEY` |
| `crates/varaq/src/txn/db.rs` | `Transaction::scan_desc`, `scan_desc_limit`, `Db::scan_desc_at` |
| `study/vs-redb/harness/src/lib.rs` | `pop_last` by `scan_desc_limit` |
| `study/vs-redb/harness/examples/pop_chunk.rs` | alternating pops at the scale of one benchmark chunk |
| `study/read-path/harness/bench/src/bin/difftest.rs` | descending scans in phases 1 and 2, and phase 3 with large keys |
| `study/read-path/harness/bench/src/bin/emptysep.rs` | the empty-key separator case |
| `study/scan-desc/harness/src/bin/txndiff.rs` | the MVCC differential test |
| `study/scan-desc/results/` | test outputs, callgrind totals, wall clock |

## Reproduce

Tests:

```bash
cd study/read-path/harness/bench && CARGO_TARGET_DIR=/tmp/desc-bench cargo build --release
```

```bash
for s in $(seq 1 20); do /tmp/desc-bench/release/difftest $s 100000 256; done
```

```bash
/tmp/desc-bench/release/emptysep 1880 200
```

```bash
cd study/scan-desc/harness && CARGO_TARGET_DIR=/tmp/desc-tests cargo build --release
```

```bash
mkdir -p /tmp/txndiff && for s in $(seq 1 10); do /tmp/desc-tests/release/txndiff $s 50 /tmp/txndiff; done
```

```bash
cd study/vs-redb/harness && CARGO_TARGET_DIR=/tmp/vsredb-target cargo test --release
```

Instruction counts (the "before" column comes from the same commands on `claude/read-path-fixes`):

```bash
cd study/vs-redb/harness && CARGO_TARGET_DIR=/tmp/vsredb-target cargo build --release --examples
```

```bash
valgrind --tool=callgrind --collect-atstart=no --toggle-collect='*measured_pops*' /tmp/vsredb-target/release/examples/pop_cost 100000 alternate 5000
```

Wall clock:

```bash
VARAQ_CHUNK=5000 CARGO_TARGET_DIR=/tmp/vsredb-target cargo run --release --example pop_probe
```

```bash
VARAQ_CHUNK=50000 CARGO_TARGET_DIR=/tmp/vsredb-target cargo run --release --example pop_chunk -- 50000 5000
```

```bash
BIN=/tmp/vsredb-target/release/deps/redb_vs_varaq-<hash> DIR=/tmp/vsredb-run ../scripts/run_one.sh varaq /tmp/bench_desc.txt
```
