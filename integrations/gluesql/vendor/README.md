# Vendored GlueSQL

`gluesql-core/` is GlueSQL's core crate, version 0.21.0, as published on crates.io. The
`.crate` file it was unpacked from has SHA-256
`7181bbbbbd34522ff701761284b027bf1942370c409126c425692feab7c4b686`, the checksum crates.io
records for it. `.cargo_vcs_info.json` names the GlueSQL commit it was packaged from,
`9d3540152844c117e38454549ac166b1b6d59b2a` (the v0.21.0 release).

Both `integrations/gluesql` and `integrations/gluesql-bench` build against this copy through
`[patch.crates-io]`, so every GlueSQL 0.21 storage in the benchmarks runs on the same core.

## The change: `UPDATE` and `DELETE` read by key

Released GlueSQL turns `WHERE id = 1` on a primary key into a lookup, and a comparison on an
indexed column into an index scan, for `SELECT` only. `UPDATE` and `DELETE` read every row of
the table and test the `WHERE` on each, so changing one row costs a full scan. In the TPC-C
workload of `../gluesql-bench` that was about 90% of the run time.

[`gluesql-core-keyed-dml.patch`](gluesql-core-keyed-dml.patch) is the whole change, against the
`core/` directory of GlueSQL v0.21.0. The commit after the pristine copy applies it.

- `StatementPlanKind::Update` and `::Delete` gain `access: TableAccessPlan`, as a `SELECT`'s
  table has. It starts as `FullScan`.
- `plan_primary_key` sets it to `PrimaryKey` when a conjunct of the `WHERE` is `key = value`,
  and the value names no column, holds no subquery, and gives the same result every time it is
  evaluated (no `RAND()`, `NOW()`). `plan_index` sets it to `Index` from the same matching
  `SELECT` uses, for the planners that run it (this crate's, redb's).
- The `WHERE` clause is not reduced: the executor tests all of it on every row the lookup
  returns. The lookup only narrows which rows are read.
- When the key or bound cannot be used safely, the statement reads every row, as before. That
  happens when the key does not convert to the primary key's type (`id = 3.5`), or when the
  index bound's type is not the indexed column's (`v = 5.5` on an `INTEGER` column).
  Storages order index entries of different types apart, so such a scan could miss rows.
  GlueSQL's `SELECT` hands such a bound to the storage unchanged, and on this storage it fails.
- The later planner passes (aggregates, custom functions, scan columns, schemaless tables)
  visit the new expression. `SELECT` and the executor share one routine for evaluating a key
  and an index bound.

What changes for a user:

- Only the rows the lookup returns are evaluated. A `WHERE` that would fail on some other row
  (`10 / v > 0 AND id = 3`, with `v = 0` elsewhere) no longer fails, as with `SELECT`.
- Every row a scan would change is still changed. `../tests/keyed_dml.rs` runs each statement on
  a keyed, indexed table and on the same rows without key or index, and compares the two. It
  also shows the lookups run, and that statements fall back to a scan where they should.
- GlueSQL's own suites pass on the change: the core's unit tests, with new planner tests among
  them; the memory, shared-memory, SQLite and redb storages; and this crate's.

GlueSQL's `main` had no equivalent as of 2026-12-16. To carry the patch onto a later GlueSQL,
unpack its `gluesql-core` crate here and apply the patch file with
`git apply --directory=integrations/gluesql/vendor/gluesql-core` from the repository root.
