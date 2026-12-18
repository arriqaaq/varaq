//! The storages compared, behind one interface that runs SQL.

pub mod conn;
pub mod tpcc;

use {
    gluesql_redb_storage::RedbStorage,
    gluesql_sqlite_storage::SqliteStorage,
    std::path::{Path, PathBuf},
    varaq_gluesql::{Checkpointer, Database, Durability, FileOptions, Isolation, Options},
};

/// Something that runs SQL text and returns the rows of its last statement, if any.
pub trait Sql {
    fn exec(&mut self, sql: &str);
    /// Runs a query and returns its first column of its first row, as text.
    fn query_one(&mut self, sql: &str) -> Option<String>;
}

impl<T> Sql for gluesql_core::prelude::Glue<T>
where
    T: gluesql_core::store::GStore + gluesql_core::store::GStoreMut + gluesql_core::store::Planner,
{
    fn exec(&mut self, sql: &str) {
        if let Err(e) = self.execute(sql) {
            panic!("{e}: {}", sql.chars().take(200).collect::<String>());
        }
    }

    fn query_one(&mut self, sql: &str) -> Option<String> {
        use gluesql_core::prelude::{Payload, Value};
        let payload = self.execute(sql).unwrap_or_else(|e| panic!("{e}: {sql}")).pop()?;
        let Payload::Select { rows, .. } = payload else { return None };
        rows.first().and_then(|row| row.first()).map(|value| match value {
            Value::Str(s) => s.clone(),
            other => String::from(other),
        })
    }
}

impl<T> Sql for gluesql_core_020::prelude::Glue<T>
where
    T: gluesql_core_020::store::GStore
        + gluesql_core_020::store::GStoreMut
        + gluesql_core_020::store::Planner,
{
    fn exec(&mut self, sql: &str) {
        if let Err(e) = self.execute(sql) {
            panic!("{e}: {}", sql.chars().take(200).collect::<String>());
        }
    }

    fn query_one(&mut self, sql: &str) -> Option<String> {
        use gluesql_core_020::prelude::{Payload, Value};
        let payload = self.execute(sql).unwrap_or_else(|e| panic!("{e}: {sql}")).pop()?;
        let Payload::Select { rows, .. } = payload else { return None };
        rows.first().and_then(|row| row.first()).map(|value| match value {
            Value::Str(s) => s.clone(),
            other => String::from(other),
        })
    }
}

/// Native SQLite through rusqlite, for comparison with SQL engines rather than storages.
pub struct Sqlite(pub rusqlite::Connection);

impl Sql for Sqlite {
    fn exec(&mut self, sql: &str) {
        if let Err(e) = self.0.execute_batch(sql) {
            panic!("{e}: {}", sql.chars().take(200).collect::<String>());
        }
    }

    fn query_one(&mut self, sql: &str) -> Option<String> {
        use rusqlite::types::ValueRef;
        let mut statement = self.0.prepare(sql).unwrap_or_else(|e| panic!("{e}: {sql}"));
        let mut rows = statement.query([]).ok()?;
        let row = rows.next().ok()??;
        Some(match row.get_ref(0).ok()? {
            ValueRef::Null => "NULL".to_owned(),
            ValueRef::Integer(i) => i.to_string(),
            ValueRef::Real(f) => f.to_string(),
            ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// GlueSQL's in-memory storage.
    Memory,
    /// GlueSQL over SQLite in memory.
    SqliteMemory,
    /// varaq-gluesql over a store in memory.
    VaraqMemory,
    /// GlueSQL over redb: every commit is forced to the disk.
    Redb,
    /// GlueSQL over a SQLite file with SQLite's defaults (rollback journal, synchronous=FULL).
    SqliteFile,
    /// varaq-gluesql over files: every commit is forced to the log.
    VaraqFile,
    /// varaq-gluesql over files, answering a commit once its log record is written, not forced.
    VaraqFileEventual,
    /// GlueSQL 0.20 over sled in HighThroughput mode, as GlueSQL's benchmark ran it: sled
    /// flushes in the background, so commits are not forced.
    Sled,
}

impl Backend {
    pub const ALL: [Self; 8] = [
        Self::Memory,
        Self::SqliteMemory,
        Self::VaraqMemory,
        Self::Redb,
        Self::SqliteFile,
        Self::VaraqFile,
        Self::VaraqFileEventual,
        Self::Sled,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::SqliteMemory => "sqlite-memory",
            Self::VaraqMemory => "varaq-memory",
            Self::Redb => "redb",
            Self::SqliteFile => "sqlite-file",
            Self::VaraqFile => "varaq-file",
            Self::VaraqFileEventual => "varaq-file-eventual",
            Self::Sled => "sled-0.20",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|backend| backend.name() == name)
    }

    pub fn supports_transactions(self) -> bool {
        self != Self::Memory
    }
}

pub fn varaq_options(workers: usize, pool_pages: usize) -> Options {
    // GlueSQL's benchmark runs one connection, so isolation does not matter; keep SQLite's.
    Options { workers, pool_pages, isolation: Isolation::default() }
}

pub fn varaq_files(durability: Durability) -> FileOptions {
    FileOptions { log_ring_bytes: 64 << 20, durability, checkpointer: Checkpointer::Background }
}

/// A fresh, empty directory for one run.
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::var_os("BENCH_DIR")
        .map_or_else(|| std::env::temp_dir().join("varaq-gluesql-bench"), PathBuf::from)
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

/// Opens `backend` in `dir` (unused by in-memory backends) and runs `f` on it.
pub fn with_backend(backend: Backend, dir: &Path, pool_pages: usize, f: impl FnOnce(&mut dyn Sql)) {
    use gluesql_core::prelude::Glue;
    match backend {
        Backend::Memory => f(&mut Glue::new(gluesql_memory_storage::MemoryStorage::default())),
        Backend::SqliteMemory => f(&mut Glue::new(SqliteStorage::in_memory().expect("sqlite"))),
        Backend::SqliteFile => {
            f(&mut Glue::new(SqliteStorage::new(dir.join("db.sqlite")).expect("sqlite")));
        }
        Backend::Redb => f(&mut Glue::new(RedbStorage::new(dir.join("db.redb")).expect("redb"))),
        Backend::VaraqMemory => {
            let db = Database::in_memory(varaq_options(1, pool_pages)).expect("varaq");
            f(&mut db.glue().expect("connection"));
        }
        Backend::VaraqFile | Backend::VaraqFileEventual => {
            let durability = if backend == Backend::VaraqFile {
                Durability::Durable
            } else {
                Durability::Eventual
            };
            let db = Database::open(
                dir.join("varaq"),
                varaq_options(1, pool_pages),
                varaq_files(durability),
            )
            .expect("varaq");
            f(&mut db.glue().expect("connection"));
        }
        Backend::Sled => {
            #[allow(deprecated)]
            let storage = {
                let config = sled::Config::default()
                    .path(dir.join("sled"))
                    .temporary(true)
                    .mode(sled::Mode::HighThroughput);
                gluesql_sled_storage::SledStorage::try_from(config).expect("sled")
            };
            f(&mut gluesql_core_020::prelude::Glue::new(storage));
        }
    }
}
