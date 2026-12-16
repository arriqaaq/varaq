# Why deletes are slow: analysis so far, and what is left

Branch `claude/delete-path`, from `claude/read-path-fixes` (`3385baa`). **Work in progress, stopped
on request.** The analysis below is measured. The one engine change on this branch (a version
store purge a leaf at a time) compiles. It has **not** been tested or measured yet: see "State of
the code change" before using it.

## Summary

- At the redb benchmark's settings a remove writes about **10.3 KB** to disk. Most of that is
  checkpoint churn, not delete work. The benchmark's single writer gets a log ring of 1/33 of the
  log budget, because the adapter opens 33 workers and takes the engine's even split
  (`log_device_ring_for(33)` = 1.29 GB per worker). Each pool sweep then comes every ~646 MB of
  log. After every capture, varaq logs a full page image on a page's next change (torn-page
  protection). So the sweep rate drives the image rate, and the images feed more sweeps.
- Give the same single writer a larger ring (the default for 3 workers, 14.3 GB) and removals
  write **1,375 B/op** and run **2.07× faster** (54.7K/s to 113.3K/s). This is with the same 33
  workers, the same data and the same code. Load, updates, retain and repopulate improve the
  same way. Load writes 6.7 GB instead of 20.1 GB, which is also the bulk-load "20 GB written"
  finding.
- The worker count itself doesn't matter: 3 workers and 33 workers with the same ring give the
  same numbers. Only the writer's ring size matters.
- With the churn out of the way, a remove costs 35.2K instructions against 23.5K for an update.
  The largest part of both is the per-worker **version store**: `Versions::put` plus
  `Versions::purge_with` cost 16.6K per op. That is 47% of a remove and 71% of an update.
  LeanStore's `HistoryTree`, which this design follows, purges a page at a time and inserts
  through a cached rightmost leaf; varaq does a full descent and a single-key latch for each
  version, both ways.

## The checkpoint churn (I/O)

`delete_io` replays the benchmark's write phases: 5M random 24-byte keys with 150-byte values, a
pool of 1,048,576 frames, durable commits every 50,000 changes on worker 0, and the background
checkpointer. Every store file is wrapped in a byte counter.

Removals: the first 2.5M keys, in random order.

| run | removals/s | all B/op | log B/op | data B/op | page images/op | checkpoint increments |
|---|---:|---:|---:|---:|---:|---:|
| 33 workers, default ring (1.29 GB) — the benchmark's setup | 54.7K | 10,348 | 4,840 | 5,404 | 1.398 | 335 |
| 33 workers, default ring, 5,000-change chunks | 74.5K | 7,581 | 3,651 | 3,864 | 1.037 | 218 |
| 33 workers, ring for 3 workers (14.3 GB) | 113.3K | 1,375 | 1,150 | 225 | 0.269 | 4 |
| 3 workers (14.3 GB ring) | 111.0K | 1,376 | 1,150 | 226 | 0.269 | 4 |

The other phases, default ring → ring for 3 workers, both with 33 workers:

| phase | ops | rate | all B/op | increments |
|---|---:|---|---|---|
| load | 5M | 167.0K/s → 219.5K/s | 4,020 → 1,338 (20.1 GB → 6.7 GB) | 165 → 8 |
| updates | 500K | 100.1K/s → 214.9K/s | 6,505 → 633 | 27 → 0 |
| retain (every other key, key order) | 1.25M | 162.2K/s → 205.9K/s | 3,219 → 1,998 | 83 → 3 |
| repopulate | 1.25M | 175.5K/s → 225.4K/s | 4,132 → 1,462 | 46 → 2 |

How the pieces fit (code references are on this branch):

- **Torn-page images.** A change may be logged as a small op only if its page logged an image
  since its partition's last capture (`Tree::op_under`, `tree.rs:1656-1661`). Otherwise
  `mark_part` logs a full image. Recovery rebuilds a torn page from its last image
  (`recovery.rs:796-808`, `calc::torn_start`). This is PostgreSQL's full-page-writes rule and a
  correctness feature; it was not changed.
- **Pacing.** `Db::pace` asks for one increment (a tenth of the pool's partitions) each time a
  worker's ring position crosses `capacity / 2 / 10`. So a full sweep comes every half ring of
  the busiest worker. For removals at 1.29 GB that predicts ~187 increments (12.1 GB of log ÷
  64.6 MB). 335 were taken.
- **Forced increments.** About 148 increments come from `make_room` after `reserve_change` gets
  `LogFull`. Each change keeps 12.4 KB of undo reservation (`compensation_for`, three page images)
  until commit, so a 50,000-remove chunk holds ~620 MB. Add the half-ring sweep lag (~646 MB) and
  that's the whole 1.29 GB ring. The 12.4 KB is tight per change: restoring a removed tuple can
  split a leaf that has since filled. It was left alone. Smaller chunks cut the forced increments
  (335 → 218) but not the paced ones.
- **Read-only transactions write no log** (`precommit` → `commit_read_only`). The adapter hands
  connections the lowest free worker, so all benchmark writes go to worker 0's ring, and the 32
  reader workers' rings stay unused.
- The catalog stores a single `ring_capacity` for every worker (`catalog.rs:42`), and ring
  offsets are `base + worker × ring_pages` (`wal/worker.rs:349`). So per-worker ring sizes would
  be an on-disk format change.

The 1M-key run (`results/io_1m.txt`, an earlier phase order) shows the same shape at a smaller
scale.

## The instructions of a remove (CPU)

`delete_cg`, under callgrind: 200K keys loaded, then 100K removes or 100K updates in 50,000-change
chunks. 33 workers with the 3-worker ring, so no checkpoint ran in the measured phase. Only
`measured_phase` is collected. This is the base code, before the change below.

| | remove | update |
|---|---:|---:|
| total Ir | 3,520,632,543 (35.2K/op) | 2,346,407,947 (23.5K/op) |
| `Versions::put` | 748M (7.5K/op) | 748M (7.5K/op) |
| `Versions::purge_with` (in `collect`) | 910M (9.1K/op) | 910M (9.1K/op) |
| `try_merge`, both trees | 689M, 47,732 calls | 325M, 40,005 calls (5,031 merges) |
| `compare_stored_and_insert_logged` | 529M | 433M |

- A remove is two logged changes: the tombstone, then `collect`'s purge of the leaf entry after
  commit. It also does a version put and a version purge. LeanStore does the same: a per-worker
  remove-history tree, then a GC `todo()` that removes the tuple. So two changes per remove are
  by design.
- **Version purge** removes one key per call, and each call costs a full descent, an exclusive
  latch, a 4 KB copy in and out (`ExclusiveGuard::update`), and a slot shift with a hint rebuild.
  The tree drains from the left, so once a leaf is under 40% full, every further removal retries
  a merge. The retry takes the parent and child latches and copies whole nodes (`guard.get()`)
  before `merge_into`'s bound check rejects it. That's about 8K Ir per failed attempt; 35K of
  the 40K attempts in the update run failed.
- **Version put** does a full descent for a key that always lands at the right end.
- The remove run also logged 24,011 page images with no checkpoint. They are most likely the
  data tree's merge records (each merge logs 3–4 full page images). I did not check this.

## State of the code change (unverified)

Commit "Version store: purge a leaf at a time" adds three pieces:

- `Node::remove_range(from, to)` (`node/remove.rs`): one slot move and one hint pass for a run
  of slots.
- `Tree::remove_run` (`tree/remove.rs`): removes, in the leaf that holds `from`, the keys in
  `[from, upto)`, at most `most`. That is one descent, one latch, one node update and at most one
  merge attempt per leaf. It returns `Then::Next(fence + 0x00)` to continue in the next leaf, or
  `Then::Separated(key)` for an out-of-line entry, which the caller removes with `Tree::remove`.
- `Versions::purge_with` (`txn/versions.rs`) loops over `remove_run` instead of a scan followed
  by a `remove` per key. Blob tokens are copied under the latch and retired after it.

A bug was caught while writing it, and fixed before the commit: on a tree with no log, the first
draft never called `mark_part`, so the leaf's frame would not have been marked modified.

**Not done:** the varaq test suite; the difftest and txndiff harnesses from the read-path and
scan-desc studies; a unit test for the `Next` and `Separated` paths and out-of-line versions;
callgrind A/B and wall-clock A/B. The expected saving (most of the 9.1K/op purge) is an estimate,
not a measurement.

## What is left

Deletes:

1. **Verify the version purge change**:
   - run `cargo test -p varaq`;
   - run `difftest` and `txndiff` (seeds 1–20 / 1–10, as in `study/scan-desc`);
   - add a version-store test with keys spanning several leaves, a limit that ends mid-leaf, and
     a version above `separate_above`;
   - then measure: `delete_cg remove|update` under callgrind against `3385baa`, and `delete_io`
     at 5M keys.
2. **Version put through a cached rightmost leaf** (LeanStore `HistoryTree::insertVersion`,
   `rightmost_bf`/`rightmost_version`). `Tree::descend_from` already reuses a leaf. What's
   missing is keeping the leaf's frame, child and version per worker between calls. This would
   save the descent, about 2.5K of the 7.5K per put.
3. **Ring sizing.** Have the vs-redb adapter size the ring for the workers that write. The
   benchmark has one writer, so the ring should be the default for 1–3 workers; the log file is
   sparse and reader workers never write. Then rerun the redb benchmark and report the before
   and after rows. Raise the design question with varaq's author: an even per-worker split
   starves a lone writer, and per-worker ring sizes or a shared budget would need the catalog
   format change above.
4. **Failed merge attempts.** Check the merge bound on the held guards before `try_merge` and
   `merge_with_*` copy whole nodes. Count how many data-tree merges a 50%-delete leaves, and what
   their 3–4 images per merge cost in log bytes.
5. **Chunk size** in the adapter (50,000): it sets the undo reservation a transaction holds.
   Measured above (5K chunks: 10.3 → 7.6 KB/op at the default ring). Not changed.

Other cases from the original list, not started on this branch:

6. **Bulk load (0.60×, 20 GB written).** The bytes are the same ring effect: 6.7 GB with a
   writer-sized ring, 167K/s → 219.5K/s in `delete_io`. That still needs confirming in the redb
   benchmark. Sorted inserts (0.25×) need an append path, like redb's; not analysed.
7. **`len()` and range reads (0.90×).** The adapter copies 16 entries per 10-entry scan; not
   analysed.
8. **Issues.** arriqaaq/varaq#13 (scans from the empty key) is filed. Still an open lead: `Db`
   returning `Full { capacity }` from `pool.acquire` with a 256-frame pool and busy writers. It
   is not confirmed and not filed.

## Files

- `harness/src/bin/delete_io.rs`: per-file byte, write and sync counts per phase, page images
  against changes, and checkpoint increments.
  Usage: `delete_io <dir> [keys] [pool frames] [chunk] [workers] [ring for this many workers]`.
- `harness/src/bin/delete_cg.rs`: one measured remove or update phase for callgrind.
  Usage: `delete_cg <dir> <remove|update> [keys] [ops] [chunk] [workers] [ring for this many workers]`.
- `results/io_5m_w33.txt`, `io_5m_w33_chunk5k.txt`, `io_5m_w33_ring3.txt`, `io_5m_w3.txt`,
  `io_1m.txt`: the runs in the tables.
- `results/callgrind/`: inclusive summaries and calling trees for both phases.

## Reproduce

```bash
cd study/delete-path/harness && CARGO_TARGET_DIR=/tmp/del-target cargo build --release
```

```bash
/tmp/del-target/release/delete_io /tmp/delio 5000000 1048576 50000 33
```

```bash
/tmp/del-target/release/delete_io /tmp/delio 5000000 1048576 50000 33 3
```

```bash
valgrind --tool=callgrind --toggle-collect='*measured_phase*' /tmp/del-target/release/delete_cg /tmp/delcg remove 200000 100000 50000 33 3
```

Remove the store directory between runs. The 5M-key runs write up to ~50 GB.
