# varaq-gluesql-bench

Benchmarks of [`varaq-gluesql`](../gluesql) against GlueSQL's other storages and SQLite itself.
[RESULTS.md](RESULTS.md) has the numbers and what they show.

```sh
# GlueSQL's own benchmark (from its sled storage), on every storage; then the table of medians.
cargo bench --bench gluesql
python3 scripts/criterion_table.py
BACKENDS=redb,varaq-file cargo bench --bench gluesql      # some of them

# The TPC-C-derived workload.
cargo run --release --bin tpcc -- --scale tiny --seconds 30
cargo run --release --bin tpcc -- --engines sqlite-wal-full,varaq-file-si \
    --warehouses 4 --threads 4 --seconds 30
cargo run --release --bin tpcc -- --engines varaq-memory --seconds 5 --profile on
```

`tpcc` flags: `--engines` (comma-separated; all by default), `--scale` (`tiny`, `small`, `spec`),
`--warehouses`, `--threads` (terminals; only SQLite's WAL engines and Varaq take more than one),
`--seconds`, `--seed`, `--profile on` (time spent per statement verb, one terminal), and for
Varaq: `--pool-pages` (its buffer pool, 4 KiB pages; 65,536 by default), `--workers` (as many as
terminals by default) and `--checkpointer on|off` (whether a store on files writes pages back
from a thread of its own; on by default). Each run prints the Varaq setup it used.

Every GlueSQL 0.21 storage here runs on the vendored GlueSQL core, whose `UPDATE` and `DELETE`
read by primary key or index ([`../gluesql/vendor/README.md`](../gluesql/vendor/README.md));
`gluesql-sled` runs on GlueSQL 0.20, which scans for them.

Engines: `sqlite-memory`, `sqlite-wal-full` and `sqlite-wal-normal` are SQLite through rusqlite;
`gluesql-memory`, `gluesql-sqlite-memory`, `gluesql-sqlite-file`, `gluesql-redb` and
`gluesql-sled` are GlueSQL over its own storages; `varaq-memory`, `varaq-file`,
`varaq-file-eventual` are GlueSQL over Varaq with one writer at a time, and `varaq-memory-si`,
`varaq-file-si` with Varaq's snapshot isolation.

Stores on files go under `$BENCH_DIR`, or the system's temporary directory.
