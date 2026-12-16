use {
    gluesql_core::{
        error::Error,
        store::{AlterTableError, IndexError},
    },
    std::path::PathBuf,
    thiserror::Error as ThisError,
};

#[derive(ThisError, Debug)]
pub enum StorageError {
    #[error("nested transaction is not supported")]
    NestedTransactionNotSupported,

    #[error("transaction not found")]
    TransactionNotFound,

    /// Another connection held the writer lock for the whole busy timeout.
    #[error("database is locked: another connection is writing")]
    Busy,

    /// This transaction read a snapshot that another connection has since written past, so its
    /// writes could rest on stale reads. Roll back and run it again.
    #[error("database changed since this transaction began: roll back and retry")]
    BusySnapshot,

    /// Under snapshot isolation, two transactions wrote the same key and this one was second.
    #[error("write conflict: another transaction wrote this key first: roll back and retry")]
    Conflict,

    #[error("all {0} connections are in use")]
    NoFreeConnection(usize),

    #[error("the store in {0} is open in another process")]
    Locked(PathBuf),

    #[error("table already exists: {0}")]
    TableExists(String),

    #[error("an index entry names a row that does not exist")]
    DanglingIndexEntry,

    #[error("a stored entry could not be decoded: {0}")]
    Corrupt(&'static str),

    #[error(transparent)]
    AlterTable(#[from] AlterTableError),

    #[error(transparent)]
    Index(#[from] IndexError),

    #[error(transparent)]
    Glue(#[from] Error),

    #[error(transparent)]
    Varaq(varaq::Error),

    #[error(transparent)]
    Refusal(#[from] varaq::io::devices::Refusal),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Bincode(#[from] bincode::Error),
}

impl From<varaq::Error> for StorageError {
    fn from(e: varaq::Error) -> Self {
        match e {
            varaq::Error::Conflict => Self::Conflict,
            e => Self::Varaq(e),
        }
    }
}

impl From<StorageError> for Error {
    fn from(e: StorageError) -> Error {
        match e {
            StorageError::AlterTable(e) => e.into(),
            StorageError::Index(e) => e.into(),
            StorageError::Glue(e) => e,
            e => Error::StorageMsg(e.to_string()),
        }
    }
}
