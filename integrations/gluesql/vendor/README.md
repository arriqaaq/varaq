# Vendored GlueSQL

`gluesql-core/` is GlueSQL's core crate, version 0.21.0, as published on crates.io. The
`.crate` file it was unpacked from has SHA-256
`7181bbbbbd34522ff701761284b027bf1942370c409126c425692feab7c4b686`, the checksum crates.io
records for it. `.cargo_vcs_info.json` names the GlueSQL commit it was packaged from,
`9d3540152844c117e38454549ac166b1b6d59b2a` (the v0.21.0 release).

Both `integrations/gluesql` and `integrations/gluesql-bench` build against this copy through
`[patch.crates-io]`, so every GlueSQL 0.21 storage in the benchmarks runs on the same core.

Two changes are applied, in this order. Each patch file is the whole change, against the copy
before it.

## 1. `UPDATE` and `DELETE` read by key

Released GlueSQL turns `WHERE id = 1` on a primary key into a lookup, and a comparison on an
indexed column into an index scan, for `SELECT` only. `UPDATE` and `DELETE` read every row of
the table and test the `WHERE` on each, so changing one row costs a full scan. In the TPC-C
workload of `../gluesql-bench` that was about 90% of the run time.

[`gluesql-core-keyed-dml.patch`](gluesql-core-keyed-dml.patch), against GlueSQL v0.21.0's
`core/` directory.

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
  Change 2 converts the bound first, so this now happens only when it cannot be converted.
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

## 2. Index bounds and `DECIMAL` keys compare by value

[`gluesql-core-typed-keys.patch`](gluesql-core-typed-keys.patch). It fixes three bugs that
CodeRabbit's review of [gluesql/gluesql#2115](https://github.com/gluesql/gluesql/pull/2115) found
or that its tests exposed. They are GlueSQL's, so redb has them too.

- **An index bound is converted to the indexed column's type** (`executor/fetch.rs`,
  `executor/query/source/table.rs`). A primary key was converted, an index bound was not: `5`
  became an `I64`, `5.5` an `F64`, `'2024-01-03'` a string. Key bytes carry no type, so on an
  `INT32`, `UINT8` or `DATE` column the storage sought the wrong bytes, and `WHERE v = 5`
  returned nothing.
  Now the bound is converted as a primary key is. When it does not convert (`v = 5.5` on
  `INT32`, `u > -1` on `UINT8`), the whole index is read and each row compared as the `WHERE`
  clause would compare it. An index on an expression keeps the bound as it is, as before.
- **`DECIMAL` keys sort by value** (`data/key.rs`). The key bytes held the integer part and the
  fraction's digits without their scale, so `1.1` and `1.01` were one key (the second insert
  failed as a duplicate), `0.25` sorted after `0.5`, and `-0.5` before `-1.5`. Now the fraction is
  counted in units of 10^-28, the finest scale a `Decimal` has, and a negative value's magnitude
  is inverted. `1.1` and `1.10` are one key, as `Decimal`'s own `Ord` says. Stores written with
  the old bytes would need rewriting; no released store of this crate has any.
- **`DECIMAL = <number>` compares values** (`executor/evaluate/evaluated/eq.rs`). It was false
  for every row, though `<` and `>` worked.

A range read through an index from a value up (`>`, `>=`) still returns the rows whose column is
`NULL`: storages order `NULL` after every value, and GlueSQL's suite expects those rows
(`index/null.sql`). A scan returns none, so the result depends on whether the column has an
index. That is left for GlueSQL to decide.

`../tests/typed_keys.rs` runs each query on an indexed table and on the same rows without
indexes, for `INT32`, `UINT8`, `DATE`, `DECIMAL` and `TEXT` columns, and checks `DECIMAL`
primary keys; three of its four tests fail on change 1 alone. The core's unit tests, with new
ones for the key bytes and the comparison, and GlueSQL's suite on this crate pass.

## Updating

GlueSQL 0.21.0 has neither change; `main` had no equivalent of change 1 as of 2026-12-16. To
carry them onto a later GlueSQL, unpack its `gluesql-core` crate here and apply the patch files
in order with `git apply --directory=integrations/gluesql/vendor/gluesql-core` from the
repository root.
