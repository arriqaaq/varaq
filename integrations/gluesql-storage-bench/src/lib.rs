//! Opens each storage at its defaults and hands a `Glue` over it to a benchmark.

use {
    gluesql_core::{
        prelude::Glue,
        store::{GStore, GStoreMut, Planner},
    },
    gluesql_memory_storage::MemoryStorage,
    gluesql_redb_storage::RedbStorage,
    gluesql_sqlite_storage::SqliteStorage,
    gluesql_varaq_storage::{Database, Durability, FileOptions, Options},
    std::path::Path,
};

pub trait Sql {
    fn exec(&mut self, sql: &str);
}

impl<T: GStore + GStoreMut + Planner> Sql for Glue<T> {
    fn exec(&mut self, sql: &str) {
        self.execute(sql).unwrap();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Memory,
    VaraqMemory,
    SqliteMemory,
    Redb,
    SqliteFile,
    VaraqFile,
    VaraqFileEventual,
}

impl Backend {
    pub const ALL: [Self; 7] = [
        Self::Memory,
        Self::VaraqMemory,
        Self::SqliteMemory,
        Self::Redb,
        Self::SqliteFile,
        Self::VaraqFile,
        Self::VaraqFileEventual,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::VaraqMemory => "varaq-memory",
            Self::SqliteMemory => "sqlite-memory",
            Self::Redb => "redb",
            Self::SqliteFile => "sqlite-file",
            Self::VaraqFile => "varaq-file",
            Self::VaraqFileEventual => "varaq-file-eventual",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|backend| backend.name() == name)
    }
}

/// Opens `backend` in `dir` (unused in memory) at its defaults, and runs `f` on it.
pub fn with_backend(backend: Backend, dir: &Path, f: impl FnOnce(&mut dyn Sql)) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    match backend {
        Backend::Memory => f(&mut Glue::new(MemoryStorage::default())),
        Backend::SqliteMemory => f(&mut Glue::new(SqliteStorage::in_memory().unwrap())),
        Backend::SqliteFile => f(&mut Glue::new(SqliteStorage::new(dir.join("db.sqlite")).unwrap())),
        Backend::Redb => f(&mut Glue::new(RedbStorage::new(dir.join("db.redb")).unwrap())),
        Backend::VaraqMemory => {
            let database = Database::in_memory(Options::default()).unwrap();
            f(&mut database.glue().unwrap());
        }
        Backend::VaraqFile | Backend::VaraqFileEventual => {
            let durability = if backend == Backend::VaraqFile {
                Durability::Durable
            } else {
                Durability::Eventual
            };
            let files = FileOptions { durability, ..FileOptions::default() };
            let database = Database::open(dir.join("varaq"), Options::default(), files).unwrap();
            f(&mut database.glue().unwrap());
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}
