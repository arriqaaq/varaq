# varaq-gluesql: benchmark results

Two comparisons of [`varaq-gluesql`](../gluesql) (GlueSQL over a Varaq store) with GlueSQL's
other storages and with SQLite itself:

1. **GlueSQL's benchmark**: the only one GlueSQL has, from its deprecated sled storage, run on
   every storage.
2. **A TPC-C-derived workload**: TPC-C's tables, transactions and mix, the same SQL on every
   engine, native SQLite included.

All numbers are from one machine and one run each; treat differences under about 30% as noise.

**Machine.** 4 vCPU (Intel Xeon @ 2.30 GHz), 15 GiB RAM, Linux 6.18, ext4 on a virtio disk. A
synchronous 4 KiB write (`dd oflag=dsync`) takes about 105 µs here, so the host is caching
writes: forcing a commit costs far less than on a physical disk, and the durable rows below are
optimistic for every engine alike.

**Versions.** GlueSQL 0.21.0 with its memory, redb (redb 2.6) and SQLite (rusqlite 0.41, bundled
SQLite) storages; GlueSQL 0.20.0 with sled 0.34 (sled was dropped in 0.21); Varaq at this commit.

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

## 1. GlueSQL's benchmark

`benches/gluesql.rs`. The first five rows are GlueSQL's benchmark as written
(`gluesql_sled_storage` 0.20, `benches/sled_benchmark.rs`): a 5,000-row table **without a primary
key**, so `WHERE id = n` reads the whole table; each `INSERT` is its own transaction. The `_pk`
rows are additions: the same statements on a table whose `id` is the primary key. Criterion
median per statement.

| benchmark | memory | sqlite-memory | varaq-memory | redb | sqlite-file | varaq-file | varaq-file-eventual | sled-0.20 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| insert_one | 7.4 µs | 57.4 µs | 11.1 µs | 120.1 µs | 651.8 µs | 80.1 µs | 14.6 µs | 161.5 µs |
| select_one | 1.83 ms | 136.0 µs | 2.20 ms | 2.08 ms | 134.3 µs | 1.69 ms | 2.38 ms | 2.79 ms |
| select_many | 2.44 ms | 199.6 µs | 1.77 ms | 2.27 ms | 181.9 µs | 1.77 ms | 2.62 ms | 3.96 ms |
| select_one_tainted | 2.03 ms | 175.8 µs | 1.85 ms | 3.15 ms | 127.9 µs | 1.51 ms | 1.86 ms | 2.80 ms |
| select_many_tainted | 2.56 ms | 172.5 µs | 1.86 ms | 2.26 ms | 180.6 µs | 2.09 ms | 1.95 ms | 2.97 ms |
| insert_one_pk | 9.8 µs | 100.3 µs | 11.6 µs | 166.7 µs | 825.6 µs | 70.8 µs | 13.2 µs | 150.4 µs |
| select_one_pk | 8.4 µs | 66.3 µs | 9.7 µs | 71.9 µs | 71.1 µs | 9.6 µs | 9.8 µs | 127.6 µs |
| select_many_pk | 1.84 ms | 81.2 µs | 1.86 ms | 2.32 ms | 85.6 µs | 1.82 ms | 2.36 ms | 3.02 ms |

What it shows:

- **Varaq is not the bottleneck.** A primary-key lookup through Varaq on files takes 9.6 µs,
  the same as GlueSQL's in-memory storage (8.4 µs) and 7× faster than redb (72 µs) or GlueSQL
  over SQLite (66–71 µs). Durable inserts take 71–80 µs against redb's 120–167 µs and SQLite's
  650–830 µs (its rollback journal forces several writes per commit).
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
storages have none, so they scan); committed transactions per second; committed New-Orders per
minute; New-Order latency, median and 99th percentile; transactions run again after a busy or
conflict refusal; New-Orders rolled back by design (TPC-C's 1%); whether the consistency checks
passed. Engines named `sqlite-*` are SQLite itself; `gluesql-*` and `varaq-*` are GlueSQL over a
storage.

### One terminal, `tiny`, 1 warehouse, 30 s

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-memory | 0.1 | yes | 6760 | 181326 | 0.18 | 0.52 | 0 | 921 | yes |
| sqlite-wal-full | 0.2 | yes | 2087 | 56196 | 0.53 | 4.06 | 0 | 279 | yes |
| sqlite-wal-normal | 0.1 | yes | 2977 | 80114 | 0.27 | 8.70 | 0 | 391 | yes |
| gluesql-memory | 0.5 | no | 34 | 954 | 7.44 | 19.54 | 0 | 8 | yes |
| gluesql-sqlite-memory | 2.8 | no | 31 | 874 | 18.58 | 34.31 | 0 | 8 | yes |
| gluesql-sqlite-file | 3.7 | no | 26 | 766 | 22.51 | 46.65 | 0 | 8 | yes |
| gluesql-redb | 1.1 | yes | 34 | 964 | 15.71 | 29.88 | 0 | 8 | yes |
| gluesql-sled | 2.3 | yes | 29 | 836 | 22.44 | 47.11 | 0 | 8 | yes |
| varaq-memory | 1.0 | yes | 58 | 1568 | 7.55 | 15.31 | 0 | 12 | yes |
| varaq-file | 1.3 | yes | 47 | 1299 | 9.96 | 20.54 | 0 | 10 | yes |
| varaq-file-eventual | 1.2 | yes | 52 | 1420 | 8.71 | 18.34 | 0 | 11 | yes |

- **Varaq is the fastest GlueSQL storage** here: 47–58 transactions/s against 26–34 for GlueSQL's
  memory, SQLite, redb and sled storages.
- **SQLite itself is far faster**: 44× Varaq on files when both force every commit (2,087
  transactions/s with WAL and `synchronous=FULL` against 47), and 117× Varaq in memory (6,760
  against 58).
- Durability barely matters for the GlueSQL engines: in memory, forced or not, Varaq runs within
  20% of itself, because almost all the time is spent in GlueSQL.

Where the time goes, from `--profile on` (statement time by verb, one terminal, 5 s):

| | SELECT | INSERT | UPDATE | DELETE | COMMIT |
|---|---:|---:|---:|---:|---:|
| varaq-memory, share of run | 5.5% | 3.0% | **89.8%** | 1.0% | 0.4% |
| varaq-memory, per statement | 44 µs | 73 µs | 1,769 µs | 384 µs | 59 µs |
| gluesql-redb, share of run | 3.8% | 2.2% | **89.3%** | 0.7% | 3.7% |
| gluesql-redb, per statement | 63 µs | 100 µs | 3,277 µs | 538 µs | 1,014 µs |
| sqlite-memory, per statement | 3.5 µs | 4.9 µs | 4.2 µs | 4.1 µs | 4.7 µs |

GlueSQL answers every `UPDATE` and `DELETE` by reading the whole table and filtering it
(`executor/fetch.rs` calls `scan_data`), even when the `WHERE` names the primary key; only
`SELECT` gets primary-key lookups. TPC-C updates rows by key all the time, so nine-tenths of every
GlueSQL engine's run is table scans, and the scans get longer as the run adds orders. A keyed
`SELECT` through GlueSQL over Varaq costs 44 µs, 12× SQLite's 3.5 µs: that is parsing, planning
and executing in GlueSQL, since the same lookup in GlueSQL's own benchmark costs 9.6 µs.

### Four warehouses: one terminal, then four, 30 s

One terminal:

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-wal-full | 0.7 | yes | 2059 | 55082 | 0.53 | 4.33 | 0 | 262 | yes |
| sqlite-wal-normal | 0.6 | yes | 2921 | 78183 | 0.26 | 9.58 | 0 | 364 | yes |
| varaq-memory | 3.9 | yes | 14 | 362 | 28.16 | 52.96 | 0 | 6 | yes |
| varaq-file | 5.0 | yes | 14 | 372 | 31.64 | 70.31 | 0 | 5 | yes |
| varaq-file-eventual | 4.1 | yes | 14 | 388 | 26.01 | 55.03 | 0 | 7 | yes |
| varaq-memory-si | 3.1 | yes | 14 | 384 | 26.34 | 53.80 | 0 | 7 | yes |
| varaq-file-si | 4.8 | yes | 15 | 416 | 26.39 | 51.78 | 0 | 7 | yes |

Four terminals, one per warehouse:

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-wal-full | 0.8 | yes | 1985 | 53430 | 0.54 | 4.95 | 0 | 250 | yes |
| sqlite-wal-normal | 0.7 | yes | 3116 | 83918 | 0.32 | 19.19 | 0 | 417 | yes |
| varaq-memory | 3.3 | yes | 13 | 331 | 116.54 | 1196.56 | 0 | 0 | yes |
| varaq-file | 4.9 | yes | 12 | 326 | 115.85 | 1410.79 | 0 | 0 | yes |
| varaq-file-eventual | 4.2 | yes | 13 | 341 | 115.63 | 1204.20 | 0 | 0 | yes |
| varaq-memory-si | 3.1 | yes | 58 | 1591 | 26.88 | 52.32 | 0 | 14 | yes |
| varaq-file-si | 4.6 | yes | 60 | 1652 | 26.04 | 48.60 | 2 | 14 | yes |

- **Varaq's snapshot isolation scales with terminals**: 15 → 60 transactions/s on 4 cores, with
  2 conflicts in 1,800 transactions, and the consistency checks pass. Each terminal mostly writes
  its own warehouse, so concurrent writers rarely touch the same key.
- **SQLite does not**: 2,059 → 1,985 (WAL, `FULL`), because SQLite lets one transaction write at
  a time. Varaq's default `Serializable` mode copies that model, and does not scale either
  (14 → 13), but writers wait their turn in order: the 4-terminal New-Order p99 is 1.2–1.4 s.
  Before the writer lock served waiters in arrival order, it was 4.8 s.
- The tables are four times larger than with one warehouse, so each GlueSQL `UPDATE` scans four
  times as much: one terminal drops from about 50 to 14 transactions/s. SQLite's per-transaction
  cost does not depend on table size.

### TPC-C's own scale, one terminal

1 warehouse, 100,000 items, 3,000 customers and 3,000 orders per district; SQLite for 30 s, the
GlueSQL engines for 60 s.

| engine | load s | indexes | tx/s | New-Order/min | NO p50 ms | NO p99 ms | retries | rollbacks | consistent |
|---|---:|---|---:|---:|---:|---:|---:|---:|---|
| sqlite-memory | 1.6 | yes | 4913 | 132405 | 0.23 | 0.89 | 0 | 631 | yes |
| sqlite-wal-full | 3.1 | yes | 1695 | 45927 | 0.60 | 6.90 | 0 | 237 | yes |
| sqlite-wal-normal | 2.0 | yes | 2467 | 66980 | 0.31 | 10.90 | 0 | 333 | yes |
| varaq-file | 18.6 | yes | 2 | 70 | 675.87 | 1228.68 | 0 | 0 | yes |
| gluesql-redb | 19.7 | yes | 1 | 34 | 1496.18 | 2902.24 | 0 | 0 | yes |

With 100,000 stock rows, each New-Order's ten or so stock `UPDATE`s each scan 100,000 rows:
GlueSQL engines fall to 1–2 transactions/s, while SQLite runs 17–27% slower than at the tiny
scale. **GlueSQL, on any storage, cannot run TPC-C at its own scale.**

## What it means

- **As a storage, Varaq does its part.** Wherever the storage is what is measured (keyed lookups,
  durable inserts), Varaq matches GlueSQL's in-memory storage and beats redb, sled and GlueSQL's
  SQLite storage, in memory and on files. On TPC-C it is the fastest GlueSQL storage, and the
  only one whose writers run concurrently.
- **GlueSQL is what separates this from SQLite.** It scans for every `UPDATE` and `DELETE`
  (about 90% of a TPC-C run), checks non-key `UNIQUE` columns with a scan, has no composite keys,
  and spends about 40 µs to parse, plan and run a keyed `SELECT` that SQLite runs in 3.5 µs.
- **The first fix belongs in GlueSQL**: planning `UPDATE`/`DELETE` with a primary-key `WHERE` as
  a lookup, as it already does for `SELECT`. A rough estimate from the profile above, not a
  measurement: at 18.8 `SELECT`s, 6.2 `INSERT`s and 8.1 `UPDATE`/`DELETE`s per transaction, with
  a keyed update costing about a `SELECT` plus an `INSERT` (≈ 120 µs), a transaction would take
  about 2.3 ms, some 400 transactions/s for one terminal: 8× today, still about 5× behind SQLite
  with WAL.
- **Concurrency is where Varaq can lead.** SQLite allows one writer; Varaq's snapshot isolation
  let four TPC-C terminals run 4× as fast as one. Where write skew matters, the `Serializable`
  default keeps SQLite's semantics instead.
