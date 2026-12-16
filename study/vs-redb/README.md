# varaq (this branch) against redb, on redb's own benchmark

This runs redb's comparison workload, `redb_bench::benchmark` (the one behind
`crates/redb-bench-compare/benches/lmdb_benchmark.rs`), against redb and against varaq as it
is on `claude/read-path-fixes` (round 6, `99f9ccc`). redb is pinned at
`7f4d3d907ccc53992e19bb06369f4a271dadc88a` (redb 5.0.1). The workload is unchanged. varaq
runs behind an adapter for redb's benchmark traits (`harness/src/lib.rs`).

## Results

Each engine ran 3 times, each run in its own process, in the order redb varaq varaq redb redb
varaq (`results/series/`). Cells give the median and the range. In the last column, above
1.00× means varaq is faster. A star (*) marks the rows where varaq could not run the workload
as written: it committed every 50,000 changes instead of in one transaction (see
[below](#varaq-cannot-run-the-big-transactions-as-written)).

| | redb | varaq | varaq ÷ redb |
|---|---:|---:|---:|
| bulk load (key/s) * | 220K (149K–221K) | 132K (110K–142K) | 0.60× |
| individual writes (txn/s) | 3.85K (2.72K–5.17K) | 4.01K (3.09K–4.14K) | 1.04× |
| small batch writes (key/s) | 23.9K (19.3K–24.6K) | 106K (90.8K–108K) | 4.44× |
| sorted inserts (key/s) * | 1.54M (1.29M–1.59M) | 384K (77.2K–414K) | 0.25× |
| nosync writes (txn/s) | 36.9K (25.4K–37.7K) | 50.5K (45.2K–51.2K) | 1.37× |
| len() | 0 ms | 757 ms (672–849 ms) | — |
| random reads (key/s) | 411K (331K–425K) | 511K (460K–567K) | 1.24× |
| random range reads (scan/s) | 198K (179K–206K) | 178K (167K–198K) | 0.90× |
| random reads, 4 threads (key/s) | 1.40M (1.36M–1.49M) | 2.14M (2.09M–2.18M) | 1.53× |
| random reads, 8 threads (key/s) | 1.33M (1.24M–1.54M) | 2.22M (1.97M–2.23M) | 1.67× |
| random reads, 16 threads (key/s) | 1.42M (1.36M–1.51M) | 2.24M (2.04M–2.27M) | 1.58× |
| random reads, 32 threads (key/s) | 1.42M (1.37M–1.52M) | 2.29M (2.02M–2.40M) | 1.61× |
| removals (key/s) * | 142K (116K–154K) | 44.2K (43.8K–44.4K) | 0.31× |
| retain (key/s) * | 781K (459K–861K) | 117K (110K–119K) | 0.15× |
| extract_if (key/s) * | 610K (608K–648K) | 97.6K (79.7K–113K) | 0.16× |
| pop (key/s) * | 826K (599K–857K) | 3.41K (2.92K–3.46K) | 0.004× |
| files on disk, before compaction | 2.70 GiB | 2.91 GiB | |
| after compaction | 0.46 GiB | no compaction | |
| peak RSS | 2.8 GiB | 8.6 GiB | |
| wall time per run | 104–133 s | 180–242 s | |

In short:

- **Faster:**
  - point reads, 1.24× on one thread and 1.5–1.7× on 4–32 threads;
  - small durable batches, 4.4×;
  - commits without sync, 1.37×.
- **About even:** single durable writes, where each commit is one fdatasync on both engines; range reads, at 0.90×.
- **Slower:**
  - bulk load, 0.60×;
  - sorted inserts, 0.25×, because redb uses its append path and varaq has none;
  - everything that deletes: removals 0.31×, retain and extract_if 0.15×, pop 0.004×;
  - `len()`, which varaq has to scan for.
- varaq cannot run the workload's large transactions at all.
- varaq uses about 3× the memory.

The causes are below, each with the code or the run that shows it.

All numbers come from this machine: 4 vCPUs (Intel Xeon @ 2.10 GHz, KVM), 15 GiB RAM, ext4
on a virtio disk. They are not comparable with the table in redb's README. Both engines were
built by rustc 1.97.0 with redb's bench profile (release plus `debug = true`).

## Setup

- **Workload:** redb's `benchmark`, unchanged:
  - 5M random pairs with 24-byte keys and 150-byte values;
  - 1M reads, and 500K × 10-entry scans, each the median of 3;
  - 5,151,000 reads over 4/8/16/32 threads;
  - removals, retain and extract_if over a third of the keys, and 500K alternating pops;
  - the file sizes, compaction, and 1M sorted inserts.

  The cache is 4 GiB for both. For varaq that means a pool of 1,048,576 pages.
- **varaq store:**
  - 33 workers, one per reader thread plus one;
  - the engine's default log ring for 33 workers (`txn::db::log_device_ring_for`, `crates/varaq/src/txn/db.rs:9-14`): 1,291,845,632 bytes per worker;
  - the background checkpointer running.
- **Durability:**
  - The workload's synced commits run as `Durability::Durable` on varaq and redb's default (`Immediate`) on redb.
  - `set_sync(false)` runs as `Durability::Eventual` on varaq and `Durability::None` on redb (redb-bench `lib.rs:1053`).
  - Neither engine waits for the disk on a nosync commit.
  - varaq's `Eventual` log still becomes durable shortly afterwards. redb's `None` commit stays non-durable until a later durable commit.
- **Adapter (`harness/src/lib.rs`):** a connection owns one varaq worker.
  - `get` is `Transaction::lookup`.
  - `range_from` is a pull iterator over the push-style `scan_limit`. It copies 16 entries first, then refills from the last key returned, doubling the batch up to 1,024. The 10-entry scans therefore copy 16.
  - `len` counts the keys with `scan_keys`, because varaq stores no count. redb returns its stored length.
  - `pop_first` reads the first entry and removes it.
  - `pop_last` found the last key with forward seeks (`last_key`), because varaq had no reverse scan. The results here were measured that way. On branch `claude/scan-desc`, `pop_last` reads the last entry with a descending scan instead (see `study/scan-desc/README.md`).
  - `insert_sorted` makes ordinary inserts. redb's adapter uses its appending cursor, which splices packed leaves into the tree (redb-bench `lib.rs:1205-1217`). varaq has no such path.
  - `compact` is not supported, and the harness reports N/A.
  - `harness/tests/adapter.rs` checks the adapter against a `BTreeMap`: ranges, `len`, pops from both ends, retain and extract_if, with and without small chunks.

### varaq cannot run the big transactions as written

The workload puts 5M inserts in one transaction, and later 2.6M removes in another.
Unmodified, varaq refuses the bulk load after 6.9 s (`results/unchunked_varaq_fails.txt`):

```
varaq insert: a log record needing 1019415541 bytes does not fit: 1019412821 free of 1291845632
```

**Why: every change reserves the room to undo it.**

1. Each change adds a compensation unit to the worker's `undo_owed` (`wal/worker.rs:944-946`).
2. Every reservation checks `record + SMO + undo_reserve_owed(owed + unit)` against the free space in the ring (`wal/worker.rs:836-852`).
3. The unit is the worst case for undoing the change, as page images:
   - an insert of a new key: `COMPENSATION_BYTES`, 52 + 4,100 = 4,152 bytes (`wal/worker.rs:9-10`, `compensation_of` at `:43-47`);
   - a remove or an update: `compensation_for`, 52 + 3 × 4,116 = 12,400 bytes (`:28-33`).

The records already written take ring space too. So one transaction holds fewer than
ring ÷ 4,152 new keys, or ring ÷ 12,400 removes.

**What that means here:**

- With 33 workers the ring is 1.2 GiB.
- The bulk load stopped at about 245K inserts: 1,019,415,541 bytes owed ÷ 4,152. The records written so far held the rest of the ring.
- 5M inserts owe 20.8 GB, and 2.6M removes owe 31.9 GB.
- The default sizing gives each worker 2 × 20 GiB ÷ workers (`txn/db.rs:8-14`). Only a single-worker store would have a ring large enough.
- The benchmark needs 33 workers, one for each of its 32 reader threads plus the main connection.

**What the adapter does instead (rows marked \*):** it commits and begins again every
50,000 changes, with the same durability (`VARAQ_CHUNK`, default 50,000). Each run prints how
many chunks each big transaction took: 101, 52, 26, 26, 9, 9, 11, 11 and 21. These rows
therefore measure a different, weaker operation than redb's single atomic transaction.

## Why the write side is slow

### Bytes written

In five sampled runs (`scripts/sampler.py`, `scripts/phase_io.py`; `results/stall/`), varaq
wrote 15–20× more bytes than redb in the timed write phases. Medians: redb over 2 runs, varaq
over 5.

| phase (timed part only) | redb | varaq | varaq ÷ redb |
|---|---:|---:|---:|
| bulk load (5M keys, 870 MB of keys and values) | 1.38 GB | 20.07 GB | 14.5× |
| individual writes | 0.05 GB | 0.17 GB | 3.7× |
| small batch writes | 0.78 GB | 0.57 GB | 0.7× |
| nosync writes | 0.00 GB | 0.48 GB | — |
| removals | 1.33 GB | 25.81 GB | 19.5× |
| retain | 0.26 GB | 4.34 GB | 16.8× |
| sorted inserts | 0.20 GB | 1.17 GB | 5.9× |

### Removals, retain and extract_if: waiting for checkpoints

The removals phase was profiled in two separate runs (`scripts/perf_phase.sh`). No benchmark
numbers come from these runs. Their removals rate stayed at 45–47K/s, the same as the series.

- **CPU time** (`MODE=cpu`, `results/perf/removals_cpu.txt`, `perf_agg.py cpu`):
  - The 57 s phase holds 31.5 s of CPU on the harness thread and 26.4 s on the checkpointer.
  - The harness thread splits into:
    - installing the removal in the leaf and logging it (`Tree::insert_staged`, called from `compare_stored_and_insert_logged`), 33%;
    - purging the acknowledged removals from the leaves, 35%. This is `Db::collect`, which runs inside every chunk commit's `Ack::finish` (`txn/db.rs:1294`);
    - reading the stored tuple for the undo record (`read_stored_into`), 19%.
  - The checkpointer spends:
    - 73% in `write_back_every_page`. Each increment visits every frame of the 4 GiB pool, so `BufferFrame::page_id` alone is 16%;
    - 35% in `pwrite`.
- **Off-CPU** (`MODE=offcpu`: every context switch with its stack; `results/perf/removals_offcpu.txt`, `perf_agg.py offcpu`):
  - The CPU run puts the harness thread off the CPU for about 45% of the phase: 31.5 CPU-s in 57 s. This run shows where it waits. Its 6,214 switch-outs break down as:
    - **193 in `Db::make_room`.** A remove's reservation failed with `LogFull`, so `write_displaced` (`txn/db.rs:1547-1554`) asked the checkpointer for one more checkpoint and waited for it (`make_room`, `txn/db.rs:668-691`);
    - 2,287 in the log's `fdatasync`;
    - 1,805 waiting for the log ring's mutex.
  - The file also gives the time from each switch-out to the thread's next one, which is the wait plus the run after it:
    - `make_room`: 21.8 s;
    - ring mutex: 17.1 s;
    - fdatasync: 13.5 s.

    The waits themselves are shorter than these figures.

**Chain of causes:**

1. Each remove owes 12,400 bytes of ring.
2. A 50,000-remove chunk therefore owes 620 MB, about half the 1.2 GiB ring.
3. So the writer keeps running out of room and forces checkpoints.
4. Each forced checkpoint walks the whole pool and writes the dirty pages.

**Test:** one run with 5,000-change chunks (`results/chunk5000/run_1_varaq.txt`; a single run):

| row | 50,000-change chunks | 5,000-change chunks |
|---|---:|---:|
| removals | 44.2K/s | 59.5K/s |
| retain | 117K/s | 131K/s |
| extract_if | 97.6K/s | 127K/s |
| bulk load | 132K/s | 129K/s |
| sorted inserts | 384K/s | 334K/s |

- Smaller chunks owe less ring and help the deletes: removals +35%, retain +12%, extract_if +30%.
- They do not help the inserts, whose reservation is a third the size: bulk load and sorted inserts were not faster.
- Even then, removals reach 0.42× of redb. The CPU work per remove remains: installing and logging the removal, the purge in `collect`, and reading the old tuple for undo.

Bulk load was not profiled.

### Pop: each pop walks over every earlier pop in the transaction

A remove in varaq leaves the entry in its leaf, marked as removed, until `collect` purges it
after the commit. A transaction's own scans have to step over its removed entries. So
`pop_first`, which scans from the start, walks over every key the transaction has already
popped from the front. `pop_last`'s seeks near the end do the same for the back.

`harness/examples/pop_probe.rs` times 5,000 alternating pops on 1M keys
(`results/pop_probe.txt`):

| pops | one chunk (`VARAQ_CHUNK=5000`) | commit every 50 (`VARAQ_CHUNK=50`) |
|---|---:|---:|
| 0–1,000 | 58.7 µs per pop | 32.8 µs |
| 1,000–2,000 | 167.0 µs | 24.4 µs |
| 2,000–3,000 | 291.1 µs | 23.2 µs |
| 3,000–4,000 | 414.0 µs | 28.8 µs |
| 4,000–5,000 | 577.2 µs | 26.0 µs |

- **Inside one chunk:** the cost per pop grows with the number of pops already made, so the total grows with the square of the pop count. The benchmark's 5,000-pop sample is a single chunk, and it extrapolates from it.
- **With a commit every 50 pops:** the cost stays flat at about 25 µs. That figure includes a durable commit every 50 pops and `pop_last`'s seeks. redb pops in about 1.2 µs.

This follows from the design, not from a bug. The removed entry stays in its leaf until
`Db::collect` purges it (`txn/db.rs:1899`). That happens only after the commit is
acknowledged, and only below the oldest snapshot's watermark.

### Other rows

- **Sorted inserts, 0.25×:** redb uses its appending cursor and varaq does ordinary inserts (see Setup).
- **Run-to-run variance:** varaq's run 2 stalled; see [below](#the-stalled-run-varaq-run-2).
- **`len()`:** a scan of 5M keys on varaq, and a stored count on redb.
- **Size:**
  - The harness adds up file lengths, so it reports 41.4 GiB for varaq. The log file holds 33 worker rings side by side, and only what has been written is allocated.
  - Allocated, varaq holds 2.91 GiB against redb's 2.70 GiB: data 1.80 GB, log 1.29 GB, versions and catalog 22 MB.
  - redb compacts to 0.46 GiB. varaq has no compaction.
- **Memory:**
  - Each varaq worker's version tree has a pool of pool pages ÷ workers, so the store holds about twice the pool in memory (README, "Pool pages").
  - That makes about 8 GiB here, plus each worker's log buffer, for a peak RSS of 8.6 GiB. redb peaks at 2.8 GiB with the same 4 GiB cache setting.

### The stalled run (varaq run 2)

**What happened.** Run 2 is slow in one continuous window, about 176–235 s into the run:
- the pop transaction took 9.8 s (other runs 5.1–6.6 s);
- the repopulate after it took 36.3 s (other runs 3.6–4.9 s);
- the sorted inserts took 13.1 s (other runs 2.3–3.7 s).

Every phase before that window ran at its usual speed (`results/stall/steps.txt`).

**Not reproduced.** Five more runs had `scripts/sampler.py` attached. 10 times a second, it
reads every thread's state, syscall, wchan and, when blocked on I/O, kernel stack, plus the
machine's CPU steal, dirty pages, PSI and disk counters. Three runs were varaq alone, and two
followed a redb run, as run 2 did. All ran normally: repopulate 3.6–4.9 s, sorted inserts
2.3–3.7 s.

**What points to the disk:**
1. **Both slow phases imply the same write rate.** In the sampled runs, the repopulate writes 2.07–2.34 GB at 500–575 MB/s, and the sorted inserts write 1.0–1.26 GB (`scripts/phase_io.py`). At run 2's durations, both come to about 60–90 MB/s, 6–9× below normal. That is what a device capped on throughput would produce. Extra engine work would not slow two different phases to the same byte rate.
2. **The virtual disk holds I/O without answering.** Every sampled run has stretches of 0.3–1.3 s with requests in flight, the device busy, and nothing completing (`scripts/device_stalls.py`). In run v2, the main thread sat in `fdatasync` (`folio_wait_writeback`) for 0.8 s with 4 writes in flight and none completing (180.0–180.8 s into the run, during the sorted inserts).
3. **The run before was slow too.** The redb run that came just before it (series run 1) was slow across the board: bulk load 149K/s against 220K/s, and reads 331K/s against 411–425K/s.
4. **The mount.** The filesystem is ext4 mounted with `discard` and `nobarrier`. Deleting a run's files therefore issues discards that take seconds (`submit_bio_wait` under `unlinkat`, at the end of every sampled run).

**Conclusion.** The most likely cause is the disk throttling for about a minute. That is not
proven, because the original run had no sampler attached. The engine does make varaq far more
exposed to this than redb, because it writes 15–20× more bytes in the same phases (see
[Bytes written](#bytes-written)).

## Files

| path | what |
|---|---|
| `harness/` | the adapter crate: `src/lib.rs` (adapter), `benches/redb_vs_varaq.rs` (runs redb's `benchmark` on one engine or both), `tests/adapter.rs`, `examples/pop_probe.rs` |
| `scripts/run_one.sh` | one run of one engine, with timestamps, peak RSS and wall time |
| `scripts/series.sh` | the 6-run series |
| `scripts/summarize.py` | medians, ratios and the size, RSS and chunk tables |
| `scripts/perf_phase.sh` | profiles one phase of a varaq run (`MODE=cpu` or `MODE=offcpu`) |
| `scripts/perf_agg.py` | sums such a profile into the categories above |
| `results/series/` | the 6 runs; `results/summary.md` is `summarize.py`'s output |
| `results/unchunked_varaq_fails.txt` | varaq without chunks |
| `results/chunk5000/` | the run with 5,000-change chunks |
| `results/perf/` | the removals profiles, summed |
| `results/pop_probe.txt` | the pop probe |
| `scripts/sampler.py`, `scripts/sampled_run.sh` | a run with /proc sampled 10 times a second |
| `scripts/sample_view.py`, `scripts/phase_io.py`, `scripts/device_stalls.py` | that sampling as a timeline, as bytes written per step, and as the disk's unanswered stretches |
| `results/stall/` | the five sampled varaq runs and two redb runs (`.jsonl.gz` samples), and `steps.txt` |
| `harness/examples/pop_cost.rs` | pops for callgrind |

## Reproduce

From `study/vs-redb/harness`. The harness needs network access to fetch redb at the pinned
revision. Build once, outside the repository:

```bash
CARGO_TARGET_DIR=/tmp/vsredb-target cargo bench --bench redb_vs_varaq --no-run
```

Then use the bench binary that cargo prints (`.../deps/redb_vs_varaq-<hash>`).

The series takes about 17 minutes. It needs about 9 GiB of RAM and about 5 GB of disk. The
varaq log file is 42.6 GB long, but sparse:

```bash
BIN=/tmp/vsredb-target/release/deps/redb_vs_varaq-<hash> DIR=/tmp/vsredb-run OUT=/tmp/vsredb-out ../scripts/series.sh
```

```bash
python3 ../scripts/summarize.py /tmp/vsredb-out
```

One varaq run with smaller chunks:

```bash
VARAQ_CHUNK=5000 BIN=/tmp/vsredb-target/release/deps/redb_vs_varaq-<hash> DIR=/tmp/vsredb-run ../scripts/run_one.sh varaq /tmp/chunk5000.txt
```

The pop probe:

```bash
VARAQ_CHUNK=5000 CARGO_TARGET_DIR=/tmp/vsredb-target cargo run --release --example pop_probe
```

The adapter test:

```bash
CARGO_TARGET_DIR=/tmp/vsredb-target cargo test --release
```

The removals profile. Run it on its own, not alongside timing runs:

```bash
MODE=offcpu BIN=/tmp/vsredb-target/release/deps/redb_vs_varaq-<hash> DIR=/tmp/vsredb-run PERF=perf ../scripts/perf_phase.sh 'Random read \(32 threads\)' 'Removed [0-9]+ items' /tmp/offcpu
```

```bash
perf script -i /tmp/offcpu.data -F comm,tid,time,trace,ip,sym > /tmp/offcpu.txt
```

```bash
python3 ../scripts/perf_agg.py offcpu /tmp/offcpu.txt
```

For the CPU profile, use `MODE=cpu`, then `perf script -F comm,ip,sym` and `perf_agg.py cpu`.
