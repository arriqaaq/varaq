//! A connection to any engine compared: native SQLite, or GlueSQL over one of its storages.

// GlueSQL 0.20's sled storage is deprecated; it is here because GlueSQL's benchmark used it.
#![allow(deprecated)]

use {
    gluesql_redb_storage::RedbStorage,
    gluesql_sqlite_storage::SqliteStorage,
    std::{path::Path, time::Duration},
    varaq_gluesql::{
        Checkpointer, Database, Durability, FileOptions, Isolation, Options, VaraqStorage,
    },
};

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

impl Val {
    pub fn int(&self) -> i64 {
        match self {
            Self::Int(i) => *i,
            Self::Float(f) => *f as i64,
            Self::Text(t) => t.parse().unwrap_or_else(|_| panic!("not an integer: {t}")),
            Self::Null => 0,
        }
    }

    pub fn float(&self) -> f64 {
        match self {
            Self::Int(i) => *i as f64,
            Self::Float(f) => *f,
            Self::Text(t) => t.parse().unwrap_or_else(|_| panic!("not a number: {t}")),
            Self::Null => 0.0,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Text(t) => t.clone(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::Null => String::new(),
        }
    }
}

pub type Rows = Vec<Vec<Val>>;

/// An error the transaction can be run again after: another writer held or changed the data.
#[derive(Debug)]
pub enum Failure {
    Retry(String),
    Fatal(String),
}

pub type Outcome<T> = Result<T, Failure>;

fn classify(message: String) -> Failure {
    let retry = ["locked", "changed since", "conflict", "busy", "BUSY"];
    if retry.iter().any(|word| message.contains(word)) {
        Failure::Retry(message)
    } else {
        Failure::Fatal(message)
    }
}

pub trait Conn {
    fn exec(&mut self, sql: &str) -> Outcome<()>;
    fn query(&mut self, sql: &str) -> Outcome<Rows>;
    /// Begins a transaction; `writes` says it will write, for engines that lock up front.
    fn begin(&mut self, writes: bool) -> Outcome<()>;
    fn commit(&mut self) -> Outcome<()>;
    fn rollback(&mut self);
}

// GlueSQL 0.21 storages.
pub struct Glue21<
    T: gluesql_core::store::GStore + gluesql_core::store::GStoreMut + gluesql_core::store::Planner,
> {
    pub glue: gluesql_core::prelude::Glue<T>,
    pub transactions: bool,
}

fn glue21_rows(payload: Option<gluesql_core::prelude::Payload>) -> Rows {
    use gluesql_core::prelude::{Payload, Value};
    let Some(Payload::Select { rows, .. }) = payload else { return Vec::new() };
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| match value {
                    Value::Null => Val::Null,
                    Value::I8(v) => Val::Int(v.into()),
                    Value::I16(v) => Val::Int(v.into()),
                    Value::I32(v) => Val::Int(v.into()),
                    Value::I64(v) => Val::Int(v),
                    Value::U8(v) => Val::Int(v.into()),
                    Value::F32(v) => Val::Float(v.into()),
                    Value::F64(v) => Val::Float(v),
                    Value::Str(s) => Val::Text(s),
                    other => Val::Text(String::from(&other)),
                })
                .collect()
        })
        .collect()
}

impl<T> Glue21<T>
where
    T: gluesql_core::store::GStore + gluesql_core::store::GStoreMut + gluesql_core::store::Planner,
{
    pub fn new(storage: T, transactions: bool) -> Self {
        Self { glue: gluesql_core::prelude::Glue::new(storage), transactions }
    }

    fn run(&mut self, sql: &str) -> Outcome<Option<gluesql_core::prelude::Payload>> {
        self.glue
            .execute(sql)
            .map(|mut payloads| payloads.pop())
            .map_err(|e| classify(e.to_string()))
    }
}

macro_rules! glue_conn {
    ($ty:ty, $rows:ident, $begin:expr) => {
        impl Conn for $ty {
            fn exec(&mut self, sql: &str) -> Outcome<()> {
                self.run(sql).map(|_| ())
            }

            fn query(&mut self, sql: &str) -> Outcome<Rows> {
                self.run(sql).map($rows)
            }

            fn begin(&mut self, writes: bool) -> Outcome<()> {
                if !self.transactions {
                    return Ok(());
                }
                #[allow(clippy::redundant_closure_call)]
                ($begin)(self, writes)
            }

            fn commit(&mut self) -> Outcome<()> {
                if !self.transactions {
                    return Ok(());
                }
                self.run("COMMIT").map(|_| ())
            }

            fn rollback(&mut self) {
                if self.transactions {
                    let _ = self.run("ROLLBACK");
                }
            }
        }
    };
}

glue_conn!(Glue21<gluesql_memory_storage::MemoryStorage>, glue21_rows, |c: &mut Self, _| c
    .run("BEGIN")
    .map(|_| ()));
glue_conn!(Glue21<SqliteStorage>, glue21_rows, |c: &mut Self, _| c.run("BEGIN").map(|_| ()));
glue_conn!(Glue21<RedbStorage>, glue21_rows, |c: &mut Self, _| c.run("BEGIN").map(|_| ()));
glue_conn!(Glue21<VaraqStorage<'_>>, glue21_rows, |c: &mut Self, writes: bool| {
    if writes {
        // SQLite's BEGIN IMMEDIATE: wait for the writer lock before taking the snapshot.
        c.glue.storage.begin_immediate().map_err(|e| classify(e.to_string()))
    } else {
        c.run("BEGIN").map(|_| ())
    }
});

// GlueSQL 0.20 over sled.
pub struct Glue20Sled {
    pub glue: gluesql_core_020::prelude::Glue<gluesql_sled_storage::SledStorage>,
    pub transactions: bool,
}

fn glue20_rows(payload: Option<gluesql_core_020::prelude::Payload>) -> Rows {
    use gluesql_core_020::prelude::{Payload, Value};
    let Some(Payload::Select { rows, .. }) = payload else { return Vec::new() };
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| match value {
                    Value::Null => Val::Null,
                    Value::I32(v) => Val::Int(v.into()),
                    Value::I64(v) => Val::Int(v),
                    Value::F64(v) => Val::Float(v),
                    Value::Str(s) => Val::Text(s),
                    other => Val::Text(String::from(&other)),
                })
                .collect()
        })
        .collect()
}

impl Glue20Sled {
    fn run(&mut self, sql: &str) -> Outcome<Option<gluesql_core_020::prelude::Payload>> {
        self.glue
            .execute(sql)
            .map(|mut payloads| payloads.pop())
            .map_err(|e| classify(e.to_string()))
    }
}

glue_conn!(Glue20Sled, glue20_rows, |c: &mut Self, _| c.run("BEGIN").map(|_| ()));

/// Native SQLite.
pub struct NativeSqlite(pub rusqlite::Connection);

impl NativeSqlite {
    pub fn open(path: Option<&Path>, synchronous: &str) -> Self {
        let connection = match path {
            Some(path) => rusqlite::Connection::open(path),
            None => rusqlite::Connection::open_in_memory(),
        }
        .expect("sqlite");
        connection.busy_timeout(Duration::from_secs(5)).expect("busy timeout");
        if path.is_some() {
            connection
                .execute_batch(&format!(
                    "PRAGMA journal_mode=WAL; PRAGMA synchronous={synchronous};"
                ))
                .expect("pragmas");
        }
        Self(connection)
    }
}

impl Conn for NativeSqlite {
    fn exec(&mut self, sql: &str) -> Outcome<()> {
        self.0.execute_batch(sql).map_err(|e| classify(e.to_string()))
    }

    fn query(&mut self, sql: &str) -> Outcome<Rows> {
        use rusqlite::types::ValueRef;
        let mut statement = self.0.prepare(sql).map_err(|e| classify(e.to_string()))?;
        let columns = statement.column_count();
        let mut rows = statement.query([]).map_err(|e| classify(e.to_string()))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| classify(e.to_string()))? {
            out.push(
                (0..columns)
                    .map(|i| match row.get_ref(i) {
                        Ok(ValueRef::Integer(v)) => Val::Int(v),
                        Ok(ValueRef::Real(v)) => Val::Float(v),
                        Ok(ValueRef::Text(t) | ValueRef::Blob(t)) => {
                            Val::Text(String::from_utf8_lossy(t).into_owned())
                        }
                        Ok(ValueRef::Null) | Err(_) => Val::Null,
                    })
                    .collect(),
            );
        }
        Ok(out)
    }

    fn begin(&mut self, writes: bool) -> Outcome<()> {
        self.exec(if writes { "BEGIN IMMEDIATE" } else { "BEGIN" })
    }

    fn commit(&mut self) -> Outcome<()> {
        self.exec("COMMIT")
    }

    fn rollback(&mut self) {
        let _ = self.exec("ROLLBACK");
    }
}

/// Each worker's share of the log in the stores these benchmarks make.
pub const LOG_RING_BYTES: usize = 64 << 20;

/// How a Varaq store is set up for a run.
#[derive(Clone, Copy, Debug)]
pub struct VaraqConfig {
    pub workers: usize,
    pub pool_pages: usize,
    pub checkpointer: bool,
}

pub fn varaq_options(config: VaraqConfig, isolation: Isolation) -> Options {
    Options { workers: config.workers, pool_pages: config.pool_pages, isolation }
}

pub fn varaq_files(config: VaraqConfig, durability: Durability) -> FileOptions {
    FileOptions {
        log_ring_bytes: LOG_RING_BYTES,
        durability,
        checkpointer: if config.checkpointer {
            Checkpointer::Background
        } else {
            Checkpointer::OnCommit
        },
    }
}

pub fn varaq(
    dir: Option<&Path>,
    config: VaraqConfig,
    durability: Durability,
    isolation: Isolation,
) -> Database {
    let options = varaq_options(config, isolation);
    match dir {
        Some(dir) => Database::open(dir, options, varaq_files(config, durability)),
        None => Database::in_memory(options),
    }
    .expect("varaq store")
}

/// Wraps a connection and adds up the time its statements take, by their first word.
pub struct Timed<C> {
    pub inner: C,
    pub spent: std::collections::BTreeMap<String, (u64, Duration)>,
}

impl<C> Timed<C> {
    pub fn new(inner: C) -> Self {
        Self { inner, spent: std::collections::BTreeMap::new() }
    }

    fn add(&mut self, sql: &str, took: Duration) {
        let verb = sql.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
        let entry = self.spent.entry(verb).or_default();
        entry.0 += 1;
        entry.1 += took;
    }
}

impl<C: Conn> Conn for Timed<C> {
    fn exec(&mut self, sql: &str) -> Outcome<()> {
        let started = std::time::Instant::now();
        let result = self.inner.exec(sql);
        self.add(sql, started.elapsed());
        result
    }

    fn query(&mut self, sql: &str) -> Outcome<Rows> {
        let started = std::time::Instant::now();
        let result = self.inner.query(sql);
        self.add(sql, started.elapsed());
        result
    }

    fn begin(&mut self, writes: bool) -> Outcome<()> {
        let started = std::time::Instant::now();
        let result = self.inner.begin(writes);
        self.add("BEGIN", started.elapsed());
        result
    }

    fn commit(&mut self) -> Outcome<()> {
        let started = std::time::Instant::now();
        let result = self.inner.commit();
        self.add("COMMIT", started.elapsed());
        result
    }

    fn rollback(&mut self) {
        self.inner.rollback();
    }
}

impl<C: Conn + ?Sized> Conn for &mut C {
    fn exec(&mut self, sql: &str) -> Outcome<()> {
        (**self).exec(sql)
    }

    fn query(&mut self, sql: &str) -> Outcome<Rows> {
        (**self).query(sql)
    }

    fn begin(&mut self, writes: bool) -> Outcome<()> {
        (**self).begin(writes)
    }

    fn commit(&mut self) -> Outcome<()> {
        (**self).commit()
    }

    fn rollback(&mut self) {
        (**self).rollback();
    }
}
