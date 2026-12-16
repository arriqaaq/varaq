//! What this storage promises beyond GlueSQL's suite: stores reopen with what they committed, one
//! process at a time, and the two isolation modes behave as documented.

use {
    gluesql_core::{
        error::Error,
        prelude::{Glue, Payload, Value},
    },
    std::{path::PathBuf, time::Duration},
    varaq_gluesql::{Database, Isolation, Options, VaraqStorage},
};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join(format!("varaq-gluesql-semantics-{}", std::process::id()))
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn options(isolation: Isolation) -> Options {
    Options {
        workers: 4,
        pool_pages: 512,
        log_ring_bytes: 1 << 20,
        isolation,
        busy_timeout: Duration::from_millis(100),
        ..Options::default()
    }
}

fn count(glue: &mut Glue<VaraqStorage<'_>>, sql: &str) -> i64 {
    match glue.execute(sql).expect(sql).pop() {
        Some(Payload::Select { rows, .. }) => match rows.first().and_then(|row| row.first()) {
            Some(Value::I64(n)) => *n,
            other => panic!("{sql}: expected a count, got {other:?}"),
        },
        other => panic!("{sql}: expected rows, got {other:?}"),
    }
}

fn storage_message(result: Result<Vec<Payload>, Error>) -> String {
    match result {
        Err(Error::StorageMsg(message)) => message,
        other => panic!("expected a storage error, got {other:?}"),
    }
}

#[test]
fn a_reopened_store_has_what_was_committed() {
    let dir = scratch("reopen");
    {
        let db = Database::open(&dir, options(Isolation::Serializable)).unwrap();
        let mut glue = db.glue().unwrap();
        glue.execute("CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
        glue.execute("CREATE INDEX item_name ON item (name)").unwrap();
        glue.execute("INSERT INTO item VALUES (1, 'one'), (2, 'two'), (3, 'three')").unwrap();
        glue.execute("BEGIN; INSERT INTO item VALUES (4, 'four'); ROLLBACK;").unwrap();
    }
    let db = Database::open(&dir, options(Isolation::Serializable)).unwrap();
    let mut glue = db.glue().unwrap();
    assert_eq!(count(&mut glue, "SELECT COUNT(*) FROM item"), 3);
    assert_eq!(count(&mut glue, "SELECT COUNT(*) FROM item WHERE name = 'two'"), 1);
    drop(glue);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_second_open_of_the_same_directory_is_refused() {
    let dir = scratch("second-open");
    let first = Database::open(&dir, options(Isolation::Serializable)).unwrap();
    let second = Database::open(&dir, options(Isolation::Serializable));
    assert!(matches!(second, Err(varaq_gluesql::StorageError::Locked(_))));
    drop(first);
    assert!(Database::open(&dir, options(Isolation::Serializable)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn connections_are_limited_to_the_store_workers() {
    let db =
        Database::in_memory(Options { workers: 2, ..options(Isolation::Serializable) }).unwrap();
    let a = db.connect().unwrap();
    let _b = db.connect().unwrap();
    assert!(db.connect().is_err());
    drop(a);
    assert!(db.connect().is_ok());
}

#[test]
fn readers_see_their_snapshot_while_a_writer_holds_the_lock() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let (mut writer, mut reader) = (db.glue().unwrap(), db.glue().unwrap());
    writer.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    writer.execute("INSERT INTO t VALUES (1)").unwrap();

    writer.execute("BEGIN; INSERT INTO t VALUES (2);").unwrap();
    // The reader is not blocked by the open write transaction, and does not see it.
    assert_eq!(count(&mut reader, "SELECT COUNT(*) FROM t"), 1);
    writer.execute("COMMIT").unwrap();
    assert_eq!(count(&mut reader, "SELECT COUNT(*) FROM t"), 2);
}

#[test]
fn serializable_writers_wait_for_each_other() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();

    a.execute("BEGIN; INSERT INTO t VALUES (1);").unwrap();
    // b waits the busy timeout for a's write transaction, then gives up.
    let message = storage_message(b.execute("INSERT INTO t VALUES (2)"));
    assert!(message.contains("locked"), "{message}");
    a.execute("COMMIT").unwrap();
    b.execute("INSERT INTO t VALUES (2)").unwrap();
    assert_eq!(count(&mut a, "SELECT COUNT(*) FROM t"), 2);
}

#[test]
fn a_write_on_a_stale_snapshot_is_refused() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE account (id INTEGER PRIMARY KEY, balance INTEGER)").unwrap();
    a.execute("INSERT INTO account VALUES (1, 100), (2, 100)").unwrap();

    // a reads, b commits a write, then a writes on what it read: refused, as SQLite refuses it.
    a.execute("BEGIN").unwrap();
    assert_eq!(count(&mut a, "SELECT SUM(balance) FROM account"), 200);
    b.execute("UPDATE account SET balance = 0 WHERE id = 1").unwrap();
    let message = storage_message(a.execute("UPDATE account SET balance = 50 WHERE id = 2"));
    assert!(message.contains("changed since"), "{message}");
    a.execute("ROLLBACK").unwrap();

    // Run again, it reads b's write and succeeds.
    a.execute("BEGIN; UPDATE account SET balance = 50 WHERE id = 2; COMMIT;").unwrap();
    assert_eq!(count(&mut b, "SELECT SUM(balance) FROM account"), 50);
}

#[test]
fn serializable_keeps_a_unique_column_unique() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE person (name TEXT, email TEXT UNIQUE)").unwrap();

    a.execute("BEGIN").unwrap();
    b.execute("BEGIN").unwrap();
    a.execute("INSERT INTO person VALUES ('a', 'x@example.com')").unwrap();
    // b's unique check reads a snapshot without a's row; its write is then refused.
    assert!(b.execute("INSERT INTO person VALUES ('b', 'x@example.com')").is_err());
    a.execute("COMMIT").unwrap();
    b.execute("ROLLBACK").unwrap();
    assert!(b.execute("INSERT INTO person VALUES ('b', 'x@example.com')").is_err());
    assert_eq!(count(&mut a, "SELECT COUNT(*) FROM person"), 1);
}

#[test]
fn snapshot_isolation_refuses_the_second_writer_of_a_key() {
    let db = Database::in_memory(options(Isolation::Snapshot)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)").unwrap();
    a.execute("INSERT INTO t VALUES (1, 0)").unwrap();

    a.execute("BEGIN; UPDATE t SET n = 1 WHERE id = 1;").unwrap();
    b.execute("BEGIN").unwrap();
    let message = storage_message(b.execute("UPDATE t SET n = 2 WHERE id = 1"));
    assert!(message.contains("conflict"), "{message}");
    b.execute("ROLLBACK").unwrap();
    a.execute("COMMIT").unwrap();
}

#[test]
fn snapshot_isolation_allows_write_skew_on_a_unique_column() {
    // The hazard Isolation::Snapshot documents: GlueSQL checks a UNIQUE column that is not the
    // primary key by reading the table, and two snapshots can both miss the other's row.
    let db = Database::in_memory(options(Isolation::Snapshot)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE person (name TEXT, email TEXT UNIQUE)").unwrap();

    a.execute("BEGIN").unwrap();
    b.execute("BEGIN").unwrap();
    a.execute("INSERT INTO person VALUES ('a', 'x@example.com')").unwrap();
    b.execute("INSERT INTO person VALUES ('b', 'x@example.com')").unwrap();
    a.execute("COMMIT").unwrap();
    b.execute("COMMIT").unwrap();
    assert_eq!(count(&mut a, "SELECT COUNT(*) FROM person"), 2);
}

#[test]
fn threads_share_a_store() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    db.glue().unwrap().execute("CREATE TABLE t (id INTEGER PRIMARY KEY, w INTEGER)").unwrap();
    let per_thread = 200;
    std::thread::scope(|s| {
        for w in 0..4 {
            let db = &db;
            s.spawn(move || {
                let mut glue = db.glue().unwrap();
                for i in 0..per_thread {
                    let sql = format!("INSERT INTO t VALUES ({}, {w})", w * per_thread + i);
                    // A writer can wait out the busy timeout; it then runs the statement again.
                    while glue.execute(&sql).is_err() {}
                }
            });
        }
    });
    let mut glue = db.glue().unwrap();
    assert_eq!(count(&mut glue, "SELECT COUNT(*) FROM t"), 4 * per_thread);
}

#[test]
fn rows_larger_than_a_page_round_trip() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let mut glue = db.glue().unwrap();
    glue.execute("CREATE TABLE blob (id INTEGER PRIMARY KEY, body TEXT)").unwrap();
    let body = "x".repeat(100_000);
    glue.execute(format!("INSERT INTO blob VALUES (1, '{body}')")).unwrap();
    match glue.execute("SELECT body FROM blob WHERE id = 1").unwrap().pop() {
        Some(Payload::Select { rows, .. }) => assert_eq!(rows[0][0], Value::Str(body)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn renaming_onto_an_existing_table_is_refused() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let mut glue = db.glue().unwrap();
    glue.execute(
        "CREATE TABLE a (id INTEGER PRIMARY KEY); CREATE TABLE b (id INTEGER PRIMARY KEY);",
    )
    .unwrap();
    glue.execute("INSERT INTO a VALUES (1); INSERT INTO b VALUES (2), (3);").unwrap();
    let message = storage_message(glue.execute("ALTER TABLE a RENAME TO b"));
    assert!(message.contains("already exists"), "{message}");
    assert_eq!(count(&mut glue, "SELECT COUNT(*) FROM b"), 2);
    glue.execute("ALTER TABLE a RENAME TO c").unwrap();
    assert_eq!(count(&mut glue, "SELECT COUNT(*) FROM c"), 1);
}

#[test]
fn begin_immediate_waits_for_the_lock_and_is_never_stale() {
    let db = Database::in_memory(options(Isolation::Serializable)).unwrap();
    let (mut a, mut b) = (db.glue().unwrap(), db.glue().unwrap());
    a.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)").unwrap();
    a.execute("INSERT INTO t VALUES (1, 0)").unwrap();

    a.storage.begin_immediate().unwrap();
    // b cannot take the lock while a holds it.
    assert!(matches!(b.storage.begin_immediate(), Err(varaq_gluesql::StorageError::Busy)));
    a.execute("UPDATE t SET n = 1 WHERE id = 1; COMMIT;").unwrap();

    // Its snapshot follows the lock, so it reads a's write and its own write is accepted.
    b.storage.begin_immediate().unwrap();
    assert_eq!(count(&mut b, "SELECT n FROM t WHERE id = 1"), 1);
    b.execute("UPDATE t SET n = 2 WHERE id = 1; COMMIT;").unwrap();
    assert_eq!(count(&mut a, "SELECT n FROM t WHERE id = 1"), 2);
}
