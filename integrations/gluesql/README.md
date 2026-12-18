# varaq-gluesql

SQL over Varaq. [GlueSQL](https://github.com/gluesql/gluesql) parses, plans and runs the SQL; this
crate is a GlueSQL storage that keeps tables, rows, indexes and transactions in one Varaq store,
in memory or in a directory of files.

```rust
use varaq_gluesql::{Database, FileOptions, Options};

let db = Database::open("data", Options::default(), FileOptions::default())?;
// or Database::in_memory(Options::default())
let mut glue = db.glue()?; // one connection, on one worker
glue.execute("CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT)")?;
glue.execute("CREATE INDEX item_name ON item (name)")?;
glue.execute("BEGIN; INSERT INTO item VALUES (1, 'one'), (2, 'two'); COMMIT;")?;
let rows = glue.execute("SELECT * FROM item WHERE name = 'two'")?;
```

It builds against GlueSQL 0.21 and passes GlueSQL's own storage test suite (the `generate_*_tests!`
macros its redb storage runs) in memory and over files. The same storage is proposed to GlueSQL in
[gluesql/gluesql#2115](https://github.com/gluesql/gluesql/pull/2115); this copy runs on the GlueSQL
core vendored in [`vendor/`](vendor/README.md).

## Configuration

`Options` applies to every store, `FileOptions` only to a store on files. Each field is documented
in `src/database.rs`; change only the ones you need.

| Setting | Default | |
|---|---|---|
| `Options::workers` | 4 | Connections open at once; each runs on its own worker and log. Fixed when a store on files is created. |
| `Options::pool_pages` | 16,384 (64 MiB) | 4 KiB pages in the buffer pool. Varaq allocates as many again for row versions. |
| `Options::isolation` | `Serializable`, 5 s busy timeout | How writers are ordered (below). |
| `FileOptions::log_ring_bytes` | 16 MiB | Each worker's log ring. Fixed when the store is created. |
| `FileOptions::durability` | `Durable` | A commit returns once its log is on the device; `Eventual` once it is written to the OS. |
| `FileOptions::checkpointer` | `Background` | A thread writes pages back; `OnCommit` makes the commit that crosses each step do it. |

A setting that cannot work is refused when the store opens, not on first use: no workers, a pool
under 64 pages, or a worker count or log ring other than the store was created with
(`WorkersMismatch`, `LogRingMismatch`).

## Transactions

GlueSQL runs every statement in a transaction: the one `BEGIN` opened, or its own.

| `Isolation` | Readers | Writers |
|---|---|---|
| `Serializable { busy_timeout }` (default) | read a snapshot, never wait | one at a time, as in SQLite's WAL mode |
| `Snapshot` | read a snapshot, never wait | at the same time; the second to write a key fails with a write conflict |

Under `Serializable` a transaction takes the writer lock at its first write, waiting up to
`busy_timeout`. If another transaction committed after this one's snapshot, the write is refused
with "database changed since this transaction began" (SQLite's `SQLITE_BUSY_SNAPSHOT`): roll back
and retry. `glue.storage.begin_immediate()` takes the lock before the snapshot, as `BEGIN
IMMEDIATE` does.

Under `Snapshot` write skew is possible: GlueSQL checks a `UNIQUE` column that is not the primary
key by reading the table, so two transactions can insert the same value. A schema change conflicts
with every transaction that writes while it runs, so no transaction commits rows laid out for a
schema that has since changed.

## Layout

Everything shares Varaq's one ordered keyspace, under a tag byte per kind of entry (`src/keys.rs`):
schemas by table name; rows by table id and order-preserving key bytes; index entries by table id,
escaped index name, escaped indexed value and row key. The key bytes are GlueSQL's, except for a
`DECIMAL`, which this storage encodes by value: GlueSQL 0.21's bytes for it collide (`1.1` and
`1.01`) and do not sort by value. A store on files is a directory:
Varaq's `catalog`, `log`, `data` and `versions` files, and a `lock` file that keeps out a second
`Database`.

## What GlueSQL decides

These come from GlueSQL's executor and planner, not from this storage:

- The vendored core changes three things, each described in [`vendor/README.md`](vendor/README.md):
  `UPDATE` and `DELETE` read by primary key or index; an index bound is converted to the indexed
  column's type; and `DECIMAL = <number>` compares values.
- A range read through an index from a value up (`>`, `>=`) also returns the rows whose column is
  `NULL`, since storages order `NULL` after every value. A scan does not. GlueSQL's suite expects
  this (`index/null.sql`), so the vendored core keeps it.
- A `UNIQUE` column that is not the primary key is checked by reading the whole table on every
  insert.
- Primary keys and indexes are one column each. An index is used for one comparison (`=`, `<`,
  `<=`, `>`, `>=`). A descending index scan reads its range, then reverses it.

## Tests

```sh
cargo test   # GlueSQL's suite in memory and over files (varaq_storage*.rs), this storage's own
             # tests, and keyed_dml.rs and typed_keys.rs for the changes to GlueSQL's core
```
