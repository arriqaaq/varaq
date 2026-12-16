# varaq-gluesql

SQL over Varaq. [GlueSQL](https://github.com/gluesql/gluesql) parses, plans and runs the SQL; this
crate is a GlueSQL storage that keeps tables, rows, indexes and transactions in one Varaq store,
in memory or in a directory of files.

```rust
use varaq_gluesql::{Database, Options};

let db = Database::open("data", Options::default())?;   // or Database::in_memory(..)
let mut glue = db.glue()?;                               // one connection, on one worker
glue.execute("CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT)")?;
glue.execute("CREATE INDEX item_name ON item (name)")?;
glue.execute("BEGIN; INSERT INTO item VALUES (1, 'one'), (2, 'two'); COMMIT;")?;
let rows = glue.execute("SELECT * FROM item WHERE name = 'two'")?;
```

It is a prototype, built against GlueSQL 0.21. It passes GlueSQL's own storage test suite (the
`generate_*_tests!` macros its redb storage runs) in memory and over files.

## Transactions

GlueSQL runs every statement in a transaction: the one `BEGIN` opened, or its own. Each
connection runs on one of the store's workers, so a store opened with `workers: 4` takes four
connections at once; threads share the `Database` by reference.

| `Isolation` | Readers | Writers |
|---|---|---|
| `Serializable` (default) | read a snapshot, never wait | one at a time, as in SQLite |
| `Snapshot` | read a snapshot, never wait | at the same time; the second to write a key is refused |

Under `Serializable` a transaction takes the writer lock at its first write, waiting up to
`busy_timeout`. If another transaction committed a write after this one's snapshot was taken, the
write is refused with "database changed since this transaction began", as SQLite refuses it with
`SQLITE_BUSY_SNAPSHOT`: roll back and run it again. `VaraqStorage::begin_immediate`, called through
`glue.storage`, takes the lock before the snapshot, as `BEGIN IMMEDIATE` does, so its writes are
never refused.

Under `Snapshot` write skew is possible. GlueSQL checks a `UNIQUE` column that is not the primary
key by reading the table, so two transactions can insert the same value and both commit
(`tests/semantics.rs` shows it). Serializable writers cannot.

A commit is `Durable` (answered once its log record is on the device) unless `Options::durability`
is `Eventual`.

## Layout

Everything shares Varaq's one ordered keyspace, under a tag byte per kind of entry (`src/keys.rs`):
schemas by table name; rows by table id and GlueSQL's order-preserving key bytes; index entries by
table id, index name, the indexed value (escaped, so it stays ordered whatever follows) and the row
key. Tables are filed under ids, so renaming a table rewrites one entry; renaming a column rewrites
none, since rows hold their values by position.

A store on files is a directory: Varaq's catalog, log, data and versions files, and a `lock` file
that keeps a second process out.

## What GlueSQL decides

These come from GlueSQL's executor and planner, not from this storage, and they dominate the
numbers in [`../gluesql-bench`](../gluesql-bench/RESULTS.md):

- `UPDATE` and `DELETE` read rows by primary key or through an index when the `WHERE` allows, as
  `SELECT` does. Released GlueSQL reads the whole table for them whatever the `WHERE` names; this
  crate builds on a copy of GlueSQL's core with that changed, described in
  [`vendor/README.md`](vendor/README.md).
- A `UNIQUE` column that is not the primary key is checked by reading the whole table on every
  insert.
- Primary keys and indexes are one column each; there are no composite keys.
- An index is used for one comparison (`=`, `<`, `<=`, `>`, `>=`) on its expression. A
  descending index scan reads the range and reverses it, since Varaq scans forward only.

## Tests

```sh
cargo test                            # GlueSQL's suite in memory and over files, tests/semantics.rs,
                                      # and tests/keyed_dml.rs for the change to GlueSQL's core
```
