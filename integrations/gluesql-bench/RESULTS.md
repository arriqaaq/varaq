# varaq-gluesql: benchmark results

Two comparisons of [`varaq-gluesql`](../gluesql) (GlueSQL over a Varaq store) with GlueSQL's
other storages and with SQLite itself, and a check of how Varaq is set up for them:

1. **GlueSQL's benchmark**: the only one GlueSQL has, from its deprecated sled storage, run on
   every storage.
2. **A TPC-C-derived workload**: TPC-C's tables, transactions and mix, the same SQL on every
   engine, native SQLite included.
3. **Varaq's setup**: whether its workers, buffer pool or checkpointing hold it back.

Each table comes from one run. The machine's speed drifts between sessions by up to about 30%
(SQLite's own rows move that much), so compare rows within a table, and treat differences under
about 30% between tables as noise.

**Machine.** 4 vCPU (Intel Xeon @ 2.30 GHz), 15 GiB RAM, Linux 6.18, ext4 on a virtio disk. A
synchronous 4 KiB write (`dd oflag=dsync`) takes about 105 µs here, so the host is caching
writes: forcing a commit costs far less than on a physical disk, and the durable rows below are
optimistic for every engine alike.

**Versions.** GlueSQL 0.21.0 with its memory, redb (redb 2.6) and SQLite (rusqlite 0.41, bundled
SQLite) storages; GlueSQL 0.20.0 with sled 0.34 (sled was dropped in 0.21); Varaq and the adapter at
commit 8d0abb8. Since then the adapter has taken the reviewed storage of
[gluesql/gluesql#2115](https://github.com/gluesql/gluesql/pull/2115) and the vendored core a second
change (index bounds and `DECIMAL` keys); these tables were not measured again after them. Every GlueSQL 0.21 storage runs on GlueSQL's core as vendored in
[`../gluesql/vendor`](../gluesql/vendor/README.md), patched so that `UPDATE` and `DELETE` read
rows by primary key or index instead of scanning the table; section 2 also shows the runs on
GlueSQL as released. GlueSQL 0.20 for sled is as released.

## How durable each storage is

| Storage | A commit returns once |
|---|---|
| `memory`, `sqlite-memory` (GlueSQL and native), `varaq-memory`, `varaq-memory-si` | nothing is on disk |
| `redb` | redb's default: the commit is fsynced |
| `sqlite-file` (GlueSQL) | SQLite's defaults: rollback journal, `synchronous=FULL` |
| `sqlite-wal-full` / `sqlite-wal-normal` (native) | WAL, fsync per commit / WAL, fsync at checkpoints |
| `varaq-file`, `varaq-file-si` | its log record is forced (`Durability::Durable`) |
| `varaq-file-eventual` | its log record is written, not forced (`Durability::Eventual`) |
| `sled-0.20` | sled's `HighThroughput` mode, as GlueSQL's benchmark ran it: flushed in the background |

Varaq stores on files write their pages back from a checkpointer thread of their own.

## 1. GlueSQL's benchmark

`benches/gluesql.rs`. The first five rows are GlueSQL's benchmark as written
(`gluesql_sled_storage` 0.20, `benches/sled_benchmark.rs`): a 5,000-row table **without a primary
key**, so `WHERE id = n` reads the whole table; each `INSERT` is its own transaction. The `_pk`
rows are additions: the same statements on a table whose `id` is the primary key. Criterion
median per statement. The benchmark has no `UPDATE` or `DELETE`, so the patched core runs it as
the released one does. The two `varaq-file` columns were measured again once the adapter started
Varaq's checkpointer thread (section 3); the other columns are from the first run.

| benchmark | memory | sqlite-memory | varaq-memory | redb | sqlite-file | varaq-file | varaq-file-eventual | sled-0.20 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| insert_one | 7.4 µs | 57.4 µs | 11.1 µs | 120.1 µs | 651.8 µs | 87.4 µs | 12.9 µs | 161.5 µs |
| select_one | 1.83 ms | 136.0 µs | 2.20 ms | 2.08 ms | 134.3 µs | 1.50 ms | 2.18 ms | 2.79 ms |
| select_many | 2.44 ms | 199.6 µs | 1.77 ms | 2.27 ms | 181.9 µs | 1.76 ms | 2.53 ms | 3.96 ms |
| select_one_tainted | 2.03 ms | 175.8 µs | 1.85 ms | 3.15 ms | 127.9 µs | 1.51 ms | 1.64 ms | 2.80 ms |
| select_many_tainted | 2.56 ms | 172.5 µs | 1.86 ms | 2.26 ms | 180.6 µs | 1.91 ms | 1.89 ms | 2.97 ms |
| insert_one_pk | 9.8 µs | 100.3 µs | 11.6 µs | 166.7 µs | 825.6 µs | 77.8 µs | 12.7 µs | 150.4 µs |
| select_one_pk | 8.4 µs | 66.3 µs | 9.7 µs | 71.9 µs | 71.1 µs | 10.0 µs | 9.6 µs | 127.6 µs |
| select_many_pk | 1.84 ms | 81.2 µs | 1.86 ms | 2.32 ms | 85.6 µs | 1.83 ms | 2.21 ms | 3.02 ms |

What it shows:

- **Varaq is not the bottleneck.** A primary-key lookup through Varaq on files takes 10.0 µs,
  about the same as GlueSQL's in-memory storage (8.4 µs) and 7× faster than redb (72 µs) or
  GlueSQL over SQLite (66–71 µs). Durable inserts take 78–87 µs against redb's 120–167 µs and
  SQLite's 650–830 µs (its rollback journal forces several writes per commit).
- **Scans cost the same on every GlueSQL storage** (1.5–4.0 ms for 5,000 rows) except SQLite's:
  GlueSQL's executor evaluates the `WHERE` once per row, and that is most of the time. GlueSQL's
  SQLite storage pushes filters down into SQLite, so it scans 10× faster.
- `select_many_pk` is a scan too: GlueSQL turns only `pk = n` into a lookup, not a range.

## 2. TPC-C-derived workload

`src/tpcc.rs` and `src/bin/tpcc.rs`. TPC-C's nine tables and five transactions in TPC-C's mix
(45% New-Order, 43% Payment, 4% each Order-Status, Delivery, Stock-Level), with these
departures:

- GlueSQL has no composite keys, so composite keys are packed into one integer and secondary
  lookups use one indexed column. Native SQLite runs the same schema and the same statements, so
  every engine does the same work; SQLite could do better with its own composite keys and with
  prepared statements.
- Statements carry their values as literals and are parsed every time, on every engine.
- No think or keying time: terminals run back to back, so the figures are throughput, not
  TPC-C-compliant tpmC.
- After every run, TPC-C's first two consistency conditions are checked (warehouse YTD equals the
  sum of its districts'; each district's next order id follows its newest order). Every run
  below passed.
- Scales: `tiny` is 1,000 items, 300 customers and 300 orders per district; `spec` is TPC-C's
  100,000 / 3,000 / 3,000.

Columns: load time; whether the engine took the secondary indexes (GlueSQL's memory and SQLite
storages have none, so they scan for every lookup by a column that is not the key); committed
transactions per second; committed New-Orders per minute; New-Order latency, median and 99th
percentile; transactions run again after a busy or conflict refusal; New-Orders rolled back by
design (TPC-C's 1%); whether the consistency checks passed. Engines named `sqlite-*` are SQLite
itself; `gluesql-*` and `varaq-*` are GlueSQL over a storage. Varaq runs with one worker per
terminal, a 256 MiB buffer pool and a 64 MiB log ring per worker.

### One terminal, `tiny`, 1 warehouse, 30 s

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-memory | 0.1 | yes | 7840 | 210511 | 0.16 | 0.47 | 0 | 1058 | yes |
| sqlite-wal-full | 0.1 | yes | 2270 | 61093 | 0.40 | 4.25 | 0 | 302 | yes |
| sqlite-wal-normal | 0.1 | yes | 4193 | 112523 | 0.20 | 6.27 | 0 | 560 | yes |
| gluesql-memory | 0.9 | no | 57 | 1530 | 0.86 | 2.02 | 0 | 12 | yes |
| gluesql-sqlite-memory | 2.5 | no | 58 | 1566 | 6.87 | 14.22 | 0 | 12 | yes |
| gluesql-sqlite-file | 2.3 | no | 53 | 1444 | 8.77 | 17.31 | 0 | 11 | yes |
| gluesql-redb | 1.2 | yes | 570 | 15401 | 2.03 | 4.58 | 0 | 74 | yes |
| gluesql-sled | 1.7 | yes | 37 | 1035 | 17.02 | 41.72 | 0 | 9 | yes |
| varaq-memory | 0.7 | yes | 993 | 26816 | 1.11 | 2.44 | 0 | 128 | yes |
| varaq-file | 0.9 | yes | 811 | 21957 | 1.35 | 3.30 | 0 | 104 | yes |
| varaq-file-eventual | 0.7 | yes | 980 | 26503 | 1.14 | 2.38 | 0 | 125 | yes |
| varaq-memory-si | 0.9 | yes | 1030 | 27806 | 1.09 | 2.59 | 0 | 131 | yes |
| varaq-file-si | 0.7 | yes | 814 | 22037 | 1.36 | 3.10 | 0 | 104 | yes |

- **Varaq is the fastest GlueSQL storage**: 811 transactions/s on files with every commit forced,
  993 in memory, against 570 for redb, 53–58 for GlueSQL's memory and SQLite storages (no
  secondary indexes, so they scan) and 37 for sled (GlueSQL 0.20, which scans for every `UPDATE`
  and `DELETE`).
- **SQLite itself is still faster with one terminal**: 2.8× Varaq on files when both force every
  commit (2,270 against 811), 7.9× Varaq in memory (7,840 against 993).
- Forcing each commit costs Varaq 17% (811 against 980 with `Durability::Eventual`); the rest of
  the time is GlueSQL's.
- New-Orders are fast on GlueSQL's memory storage (0.86 ms median) but its other transactions
  scan, so it completes few of them.

### What keyed `UPDATE` and `DELETE` changed

Released GlueSQL reads the whole table for every `UPDATE` and `DELETE` (`executor/fetch.rs` calls
`scan_data`), even when the `WHERE` names the primary key; only `SELECT` got lookups. TPC-C
updates rows by key all the time, so nine-tenths of every GlueSQL engine's run went to those
scans, and they grew longer as the run added orders. The patch plans an `UPDATE` or `DELETE`
whose `WHERE` pins the primary key, or bounds an indexed column, as a lookup, the same way
`SELECT` is planned, and still checks the whole `WHERE` against every row it reads.

The same run on GlueSQL as released and on the patched core, back to back (both before the
adapter started Varaq's checkpointer thread; `tiny`, one terminal, 30 s), in transactions per
second:

| engine | released | keyed `UPDATE`/`DELETE` | |
|---|---:|---:|---:|
| sqlite-memory | 6,599 | 6,720 | |
| sqlite-wal-full | 1,855 | 1,897 | |
| sqlite-wal-normal | 3,116 | 2,903 | |
| gluesql-memory | 41 | 54 | 1.3× |
| gluesql-sqlite-memory | 32 | 53 | 1.7× |
| gluesql-sqlite-file | 26 | 39 | 1.5× |
| gluesql-redb | 29 | 417 | 14× |
| gluesql-sled (0.20, released) | 29 | 30 | |
| varaq-memory | 52 | 701 | 13× |
| varaq-file | 50 | 525 | 10× |
| varaq-file-eventual | 58 | 622 | 11× |
| varaq-memory-si | 61 | 719 | 12× |
| varaq-file-si | 60 | 527 | 9× |

The storages with secondary indexes gain 9–14×. GlueSQL's memory and SQLite storages gain far
less: their `UPDATE`s by key are lookups now, but without secondary indexes every lookup of a
customer by last name, of a customer's orders, of a district's oldest new order or of an order's
lines still scans a table.

### Where the time goes

From `--profile on`: statement time by verb, `tiny`, one terminal, 5 s.

| | SELECT | INSERT | UPDATE | DELETE | COMMIT |
|---|---:|---:|---:|---:|---:|
| varaq-memory, share of run | **50.7%** | 17.6% | 24.1% | 1.7% | 3.5% |
| varaq-memory, per statement | 21 µs | 26 µs | 28 µs | 38 µs | 31 µs |
| gluesql-redb, share of run | 34.1% | 14.4% | 18.5% | 1.2% | **29.6%** |
| gluesql-redb, per statement | 28 µs | 41 µs | 42 µs | 51 µs | 506 µs |
| sqlite-memory, per statement | 2.7 µs | 3.7 µs | 3.2 µs | 3.3 µs | 3.9 µs |
| varaq-memory on GlueSQL as released (first run), per statement | 44 µs | 73 µs | **1,769 µs** | 384 µs | 59 µs |

On GlueSQL as released, `UPDATE` took 90% of the run. With keyed `UPDATE`s it costs about what a
`SELECT` and an `INSERT` cost, and the run is spread over statements the way SQLite's is. What is
left is GlueSQL's cost per statement: a keyed `SELECT` through GlueSQL over Varaq takes 21 µs,
8× SQLite's 2.7 µs, and a TPC-C transaction runs about 21 of them. That time is GlueSQL's (parsing,
planning, evaluating), not the storage's: in GlueSQL's own benchmark a keyed `SELECT` takes about
as long on GlueSQL's in-memory storage as on Varaq (8.4 µs and 9.7 µs, section 1).

### Four warehouses: one terminal, then four, 30 s

One terminal:

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-wal-full | 0.5 | yes | 2808 | 75187 | 0.39 | 3.53 | 0 | 350 | yes |
| sqlite-wal-normal | 0.6 | yes | 3893 | 103879 | 0.21 | 6.97 | 0 | 493 | yes |
| varaq-memory | 2.9 | yes | 965 | 25893 | 1.17 | 2.80 | 0 | 127 | yes |
| varaq-file | 3.2 | yes | 769 | 20610 | 1.46 | 3.31 | 0 | 97 | yes |
| varaq-file-eventual | 3.1 | yes | 923 | 24722 | 1.21 | 2.73 | 0 | 118 | yes |
| varaq-memory-si | 2.9 | yes | 1095 | 29342 | 1.06 | 2.03 | 0 | 142 | yes |
| varaq-file-si | 3.2 | yes | 794 | 21257 | 1.41 | 3.40 | 0 | 100 | yes |

Four terminals, one per warehouse:

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-wal-full | 0.6 | yes | 2814 | 75858 | 0.40 | 3.93 | 0 | 374 | yes |
| sqlite-wal-normal | 0.6 | yes | 3967 | 106944 | 0.25 | 18.85 | 0 | 523 | yes |
| varaq-memory | 2.7 | yes | 868 | 23396 | 4.56 | 13.58 | 0 | 109 | yes |
| varaq-file | 3.6 | yes | 736 | 19795 | 5.42 | 14.83 | 0 | 89 | yes |
| varaq-file-eventual | 3.0 | yes | 908 | 24466 | 4.35 | 13.09 | 0 | 115 | yes |
| varaq-memory-si | 3.1 | yes | 3725 | 100472 | 1.22 | 2.86 | 159 | 477 | yes |
| varaq-file-si | 3.5 | yes | 2789 | 75199 | 1.53 | 4.98 | 104 | 355 | yes |

- **With four terminals, Varaq on files keeps up with SQLite on files**: 2,789 transactions/s
  under snapshot isolation, every commit forced, against 2,814 for SQLite with WAL and
  `synchronous=FULL`. Varaq's snapshot isolation runs 3.5× as fast with four terminals as with
  one (794 → 2,789), with 104 conflicts in about 84,000 transactions, and the consistency checks
  pass: each terminal mostly writes its own warehouse, so concurrent writers rarely touch the
  same key.
- **SQLite does not scale with terminals** (2,808 → 2,814 with `FULL`), because it lets one
  transaction write at a time. Varaq's default `Serializable` mode copies that model and does not
  scale either (769 → 736 on files), but its writers wait their turn in order.
- The tables are four times the size of one warehouse's and the one-terminal figures barely move
  from the `tiny` table above: every keyed statement is a lookup now. On GlueSQL as released, where
  each of those statements scanned a table four times as large, one terminal fell from about 50
  to 12–15 transactions/s here, and four terminals under snapshot isolation reached 54–60.

### TPC-C's own scale, one terminal, 60 s

1 warehouse, 100,000 items, 3,000 customers and 3,000 orders per district.

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-memory | 1.2 | yes | 5216 | 140616 | 0.20 | 1.11 | 0 | 1366 | yes |
| sqlite-wal-full | 2.0 | yes | 2435 | 65630 | 0.42 | 5.66 | 0 | 628 | yes |
| sqlite-wal-normal | 1.6 | yes | 3137 | 84464 | 0.26 | 8.32 | 0 | 811 | yes |
| gluesql-memory | 5.9 | no | 7 | 203 | 0.90 | 1.73 | 0 | 1 | yes |
| gluesql-sqlite-file | 33.4 | no | 13 | 365 | 8.12 | 15.70 | 0 | 3 | yes |
| gluesql-redb | 10.9 | yes | 433 | 11682 | 2.30 | 4.75 | 0 | 121 | yes |
| varaq-file | 11.2 | yes | 614 | 16548 | 1.40 | 3.10 | 0 | 177 | yes |
| varaq-file-eventual | 9.8 | yes | 636 | 17144 | 1.27 | 3.06 | 0 | 182 | yes |

On GlueSQL as released, each New-Order's ten or so stock `UPDATE`s each scanned 100,000 rows, and
Varaq on files ran 2 transactions/s here, redb 1. With keyed `UPDATE`s, Varaq on files runs 614,
about three-quarters of its rate at the `tiny` scale, and a quarter of SQLite's with every commit
forced (2,435). GlueSQL's memory and SQLite storages, which have no secondary indexes, still
cannot run TPC-C at this scale: every Payment by last name and every Stock-Level reads a whole
table.

## 3. Is Varaq set up right for this?

Each Varaq store has a fixed number of workers, and each worker has its own log ring, snapshot slot
and commit list; the adapter gives each connection a worker of its own. The TPC-C driver opens one
worker per terminal, a 256 MiB buffer pool (65,536 pages) and a 64 MiB log ring per worker, and
prints that setup with every run. One thing was wrong in the first round of results: the adapter
never started Varaq's checkpointer thread, so the commit that crossed each checkpoint step wrote
pages back itself before returning. `FileOptions::checkpointer` now starts it for every store on
files (`Checkpointer::Background`, the default). The runs below change one setting at a time, on
the keyed `UPDATE`/`DELETE` core, 30 s each unless marked. They were made in another session from
section 2's tables, so compare them with each other.

**The checkpointer thread** (varaq-file and varaq-file-eventual: tiny, one terminal; varaq-file-si:
4 warehouses, 4 terminals), two runs each:

| engine | off: tx/s | on: tx/s | off: NO p99 ms | on: NO p99 ms |
|---|---|---|---|---|
| varaq-file | 643, 692 | 694, 604 | 5.81, 4.78 | 3.64, 4.69 |
| varaq-file-eventual | 820, 810 | 839, 739 | 4.12, 4.06 | 3.02, 3.55 |
| varaq-file-si, 4 terminals | 2,223, 2,319 | 2,302, 1,809 | 9.08, 8.18 | 5.87, 7.99 |

Throughput moves within run-to-run noise; the slowest New-Orders get faster, as they should when
a commit no longer writes back pages. A 10 s profile puts a durable `COMMIT` at 480 µs without
the thread and 454 µs with it.

**Workers.** More workers than terminals changes nothing:

| run | workers | varaq-file tx/s | varaq-memory tx/s |
|---|---:|---:|---:|
| tiny, one terminal | 1 | 563 | 753 |
| tiny, one terminal | 4 | 615 | 774 |

and with 4 warehouses and 4 terminals, varaq-file-si ran 2,028 transactions/s with 8 workers
against 1,809–2,302 with 4.

**Buffer pool**, at TPC-C's own scale (one terminal, 60 s), where the data file reaches about
370 MiB:

| pool | varaq-file tx/s | NO p50 ms | NO p99 ms |
|---|---:|---:|---:|
| 64 MiB | 408 | 2.11 | 5.35 |
| 256 MiB (the default here) | 474 | 1.85 | 4.48 |
| 1 GiB, the whole store | 463 | 1.89 | 4.54 |

A pool of two-thirds of the store already runs as fast as one that holds all of it; a pool of a
sixth of it costs about 14%.

**Forced writes per commit.** Under `strace` for 8 s, varaq-file made 5,360 `fdatasync` calls for
about 5,260 committed transactions (the rest are the load and checkpoints), and SQLite with WAL
and `synchronous=FULL` 3,246 `fsync` calls for about 3,090: both force the log once per commit.
A durable commit costs about 450 µs against 31–46 µs in memory, so nearly all of it is that one
forced write.

So the setup is not what holds Varaq back here: more workers, a larger pool or the checkpointer
thread leave throughput within noise. On files, about three-quarters of a run is GlueSQL
running statements and a quarter is the one forced write per commit.

## What it means

- **As a storage, Varaq does its part.** Wherever the storage is what is measured (keyed lookups,
  durable inserts), Varaq matches GlueSQL's in-memory storage and beats redb, sled and GlueSQL's
  SQLite storage, in memory and on files. On TPC-C it is the fastest GlueSQL storage, and the
  only one whose writers run concurrently.
- **GlueSQL's scans for `UPDATE` and `DELETE` were the first thing to fix, and the vendored core
  fixes them**: 9–14× on every storage with secondary indexes, and at TPC-C's own scale Varaq on
  files went from 2 to 614 transactions/s. An earlier estimate from the profile put the gain at
  about 8×, some 400 transactions/s; it measured higher.
- **Concurrency is where Varaq leads.** With four terminals, Varaq on files under snapshot
  isolation matches SQLite with WAL and `synchronous=FULL` (2,789 against 2,814 transactions/s),
  both forcing every commit: SQLite allows one writer, Varaq's snapshot isolation let four run
  side by side. Where write skew matters, the `Serializable` default keeps SQLite's semantics
  instead, and SQLite's throughput with it.
- **With one terminal, GlueSQL's cost per statement is what is left**: about 21 µs a keyed
  `SELECT` against SQLite's 2.7 µs, so SQLite runs 2.8× as many durable transactions and 7.9× as
  many in memory. Varaq's setup is not the cause (section 3). Closing that gap is work in
  GlueSQL: a cheaper path per statement (reusing parsed and planned statements is one place to
  look), composite keys, and `UNIQUE` checks that do not scan.
