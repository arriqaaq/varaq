# GlueSQL's benchmark on each storage

This harness runs GlueSQL's own benchmark on several of GlueSQL's storages. It exists to back the numbers in the GlueSQL pull request that adds `gluesql-varaq-storage`.

The benchmark is GlueSQL's `storages/sled-storage/benches/sled_benchmark.rs`, which was removed along with the sled storage in gluesql/gluesql#2066. Its table, statements, `ITEM_SIZE` of 5,000 and criterion's default settings are kept. Only the storage changes. The original used criterion 0.3; this harness uses 0.5.1, also at its defaults.

The three `_pk` benchmarks are additions: the same statements on a table whose `id` is the primary key.

Every storage is opened with its defaults:

| Name | Storage | Commit is durable? |
|---|---|---|
| `memory` | `MemoryStorage::default()` | no |
| `varaq-memory` | `Database::in_memory(Options::default())` | no |
| `sqlite-memory` | `SqliteStorage::in_memory()` | no |
| `redb` | `RedbStorage::new(path)` | yes |
| `sqlite-file` | `SqliteStorage::new(path)` | yes |
| `varaq-file` | `Database::open(dir, Options::default(), FileOptions::default())` | yes |
| `varaq-file-eventual` | the same, with `durability: Durability::Eventual` | no: once written to the OS, not on the device |

GlueSQL comes from `arriqaaq/gluesql` at the commit that adds the Varaq storage (`Cargo.toml` pins it). `Cargo.lock` pins everything else, including `varaq` 0.3.0, `redb` 2.6.0 and SQLite 3.54.1 (bundled by `libsqlite3-sys` 0.39.1).

## Running it

```bash
cargo bench --bench gluesql_benchmark
```

```bash
BACKENDS=redb,varaq-file cargo bench --bench gluesql_benchmark
```

```bash
python3 table.py bench.log
```

`bench.log` holds the full criterion output of the run below.

## Machine

- Intel Xeon @ 2.10 GHz, 4 vCPUs (1 thread per core), under KVM
- 15 GiB of RAM
- Linux 6.18, x86_64
- ext4 on a virtio disk, 92% full
- Rust 1.95.0

`dd bs=4k oflag=dsync` writes 4 KiB blocks at about 34 MB/s on this disk, or about 121 µs per synchronous write.

This is a shared cloud VM. Its disk and CPU are not isolated from other tenants.

## Results

Criterion's median estimate per iteration, from one run (`bench.log`):

| benchmark | memory | varaq-memory | sqlite-memory | redb | sqlite-file | varaq-file | varaq-file-eventual |
|---|---:|---:|---:|---:|---:|---:|---:|
| `insert_one` | 10.5 µs | 14.8 µs | 81 µs | 185 µs | 999 µs | 85.7 µs | 15.1 µs |
| `select_one` | 2.3 ms | 1.91 ms | 171 µs | 3.06 ms | 175 µs | 1.92 ms | 2.09 ms |
| `select_many` | 2.39 ms | 2.38 ms | 211 µs | 3.01 ms | 204 µs | 2.27 ms | 2.46 ms |
| `select_one_tainted` | 2.31 ms | 2.02 ms | 165 µs | 3.15 ms | 175 µs | 2.01 ms | 1.96 ms |
| `select_many_tainted` | 2.73 ms | 2.39 ms | 216 µs | 3.76 ms | 235 µs | 2.29 ms | 2.35 ms |
| `insert_one_pk` | 10.4 µs | 15.2 µs | 123 µs | 230 µs | 1.2 ms | 88.3 µs | 17.2 µs |
| `select_one_pk` | 11.1 µs | 12.1 µs | 80.1 µs | 96.8 µs | 87.7 µs | 12.2 µs | 12.7 µs |
| `select_many_pk` | 2.51 ms | 2.33 ms | 103 µs | 3.6 ms | 109 µs | 2.27 ms | 2.4 ms |

## Second run

A second run of redb and `varaq-file` alone (`bench-run2.log`), next to the first:

| benchmark | redb, run 1 | redb, run 2 | varaq-file, run 1 | varaq-file, run 2 | redb ÷ varaq-file |
|---|---:|---:|---:|---:|---:|
| `insert_one` | 185 µs | 244 µs | 85.7 µs | 104 µs | 2.2–2.3 |
| `select_one` | 3.06 ms | 2.82 ms | 1.92 ms | 1.78 ms | 1.6 |
| `select_many` | 3.01 ms | 3.71 ms | 2.27 ms | 2.17 ms | 1.3–1.7 |
| `select_one_tainted` | 3.15 ms | 2.75 ms | 2.01 ms | 2.02 ms | 1.4–1.6 |
| `select_many_tainted` | 3.76 ms | 3.14 ms | 2.29 ms | 2.13 ms | 1.5–1.6 |
| `insert_one_pk` | 230 µs | 201 µs | 88.3 µs | 94 µs | 2.1–2.6 |
| `select_one_pk` | 96.8 µs | 96.6 µs | 12.2 µs | 12.1 µs | 7.9–8.0 |
| `select_many_pk` | 3.6 ms | 3.16 ms | 2.27 ms | 2.15 ms | 1.5–1.6 |

Between the two runs, the same benchmark moved by up to about 30% (redb's `insert_one`: 185 µs, then 244 µs). Varaq was faster than redb in every benchmark in both runs.

## Syncs per commit

`src/bin/syncs.rs` runs the `insert_one` statement 1,000 times on one storage. Under `strace -f -c -e trace=fsync,fdatasync,sync_file_range,msync,syncfs`:

| Storage | Sync calls for 1,000 inserts |
|---|---|
| `redb` | 1,012 `fdatasync` |
| `sqlite-file` | 4,004 `fsync` |
| `varaq-file` | 1,005 `fdatasync` |
| `varaq-file-eventual` | 3 `fdatasync` |

The rest of each count comes from creating the store and the table. `redb` and `varaq-file` each sync once per commit. GlueSQL's SQLite storage sets no journal mode, so SQLite uses its defaults: a rollback journal with `synchronous=FULL`, which syncs four times per commit here. SQLite in WAL mode was not measured.

## Reading the results

- **Inserts on files.**
  - Varaq at its defaults commits in 86–104 µs, against 185–244 µs for redb: 2.1 to 2.6 times faster over the two runs. Both make one sync per commit.
  - SQLite at GlueSQL's defaults takes about 1 ms, with four syncs per commit.
  - `varaq-file-eventual` is not comparable to the durable storages: it does not wait for the device.
- **Point lookups by primary key (`select_one_pk`).**
  - Varaq takes 12 µs, on files or in memory. redb takes 97 µs and SQLite 88 µs.
  - GlueSQL's planner makes this a primary-key lookup on all three.
- **Every other select scans the table**, on every storage except SQLite:
  - There is no index on `id`, or the filter is a range. GlueSQL's primary-key planner uses the key only for `id = value`.
  - Scanning 5,000 rows takes about 2 ms on Varaq and 3 ms on redb: Varaq is 1.3 to 1.7 times faster.
  - The memory storage, which does no I/O, takes 2.3–2.7 ms. Varaq's scans are at about the same level, so their time goes mostly to GlueSQL evaluating the filter on each row.
- **SQLite is much faster than every other storage on these scans**: about 10 to 21 times faster than Varaq and 15 to 33 times faster than redb. GlueSQL's SQLite storage hands the `WHERE` clause to SQLite (`planner/native_filter.rs`), which filters the rows before GlueSQL decodes them. Varaq and redb return every row to GlueSQL.
- **In memory, the memory storage inserts faster than Varaq** (10 µs against 15 µs). On scans, Varaq in memory is as fast as the memory storage, or up to 17% faster.
- **This was measured on a shared VM.** The [second run](#second-run) shows how far the redb and Varaq numbers moved between two runs.

Not measured:
- sled: GlueSQL removed it.
- SlateDB: it keeps its data in an object store, and its commits wait for an object-store flush.
- Concurrent writers: this benchmark has one connection.
