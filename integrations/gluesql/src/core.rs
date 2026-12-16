//! The connection: its transaction, and reads and writes of tables and rows in Varaq's keyspace.

use {
    crate::{Database, Isolation, StorageError, keys},
    gluesql_core::data::{Key, Schema, Value},
    std::{cell::RefCell, collections::HashMap, collections::VecDeque, sync::Arc},
    uuid::Uuid,
    varaq::{WorkerId, tree::scan::Step, txn::db::Transaction},
};

pub(crate) type Result<T> = std::result::Result<T, StorageError>;
pub(crate) type Row = (Key, Vec<Value>);

/// A table as stored: the id its rows and index entries are filed under, and its schema.
#[derive(Debug)]
pub(crate) struct TableEntry {
    pub(crate) id: u32,
    pub(crate) schema: Schema,
}

impl TableEntry {
    fn encode(id: u32, schema: &Schema) -> Result<Vec<u8>> {
        let mut bytes = id.to_be_bytes().to_vec();
        bincode::serialize_into(&mut bytes, schema)?;
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let (id, schema) = bytes
            .split_first_chunk::<4>()
            .ok_or(StorageError::Corrupt("table entry shorter than its id"))?;
        Ok(Self { id: u32::from_be_bytes(*id), schema: bincode::deserialize(schema)? })
    }
}

pub(crate) fn encode_row(key: &Key, row: &[Value]) -> Result<Vec<u8>> {
    Ok(bincode::serialize(&(key, row))?)
}

pub(crate) fn decode_row(bytes: &[u8]) -> Result<Row> {
    Ok(bincode::deserialize(bytes)?)
}

/// A connection to a [`Database`]: a GlueSQL storage running on one of the store's workers.
///
/// GlueSQL runs every statement inside a transaction, its own unless one was begun explicitly.
pub struct VaraqStorage<'db> {
    pub(crate) database: &'db Database,
    pub(crate) worker: WorkerId,
    pub(crate) state: State<'db>,
}

pub(crate) enum State<'db> {
    Idle,
    Active(Box<Active<'db>>),
}

pub(crate) struct Active<'db> {
    tx: Transaction<'db>,
    /// The database's write generation, read before this transaction's snapshot was taken.
    generation: u64,
    /// Whether this transaction holds the writer lock.
    writer: bool,
    /// Tables read in this transaction. A snapshot does not change under it, so entries stay
    /// right until this transaction changes a schema itself, which clears them.
    tables: RefCell<HashMap<String, Option<Arc<TableEntry>>>>,
}

/// The transaction a read runs in: the connection's own, or a short one of its own.
pub(crate) enum Reader<'a, 'db> {
    Borrowed(&'a Transaction<'db>),
    Owned(Transaction<'db>),
}

impl<'db> Reader<'_, 'db> {
    pub(crate) fn tx(&self) -> &Transaction<'db> {
        match self {
            Self::Borrowed(tx) => tx,
            Self::Owned(tx) => tx,
        }
    }
}

impl<'db> VaraqStorage<'db> {
    pub(crate) fn new(database: &'db Database, worker: WorkerId) -> Self {
        Self { database, worker, state: State::Idle }
    }

    /// The worker this connection runs on.
    pub fn worker(&self) -> WorkerId {
        self.worker
    }

    pub(crate) fn reader(&self) -> Result<Reader<'_, 'db>> {
        Ok(match &self.state {
            State::Active(active) => Reader::Borrowed(&active.tx),
            State::Idle => Reader::Owned(self.database.store().begin(self.worker)?),
        })
    }

    /// The transaction to write in, taking the writer lock at its first write.
    pub(crate) fn writer(&mut self) -> Result<&mut Transaction<'db>> {
        let database = self.database;
        let State::Active(active) = &mut self.state else {
            return Err(StorageError::TransactionNotFound);
        };
        if !active.writer && database.isolation() == Isolation::Serializable {
            database.start_writing(active.generation)?;
            active.writer = true;
        }
        Ok(&mut active.tx)
    }

    pub(crate) fn forget_tables(&self) {
        if let State::Active(active) = &self.state {
            active.tables.borrow_mut().clear();
        }
    }

    pub(crate) fn table(&self, table_name: &str) -> Result<Option<Arc<TableEntry>>> {
        if let State::Active(active) = &self.state
            && let Some(entry) = active.tables.borrow().get(table_name)
        {
            return Ok(entry.clone());
        }
        let reader = self.reader()?;
        let entry = reader
            .tx()
            .get(&keys::schema(table_name))?
            .map(|bytes| TableEntry::decode(&bytes).map(Arc::new))
            .transpose()?;
        if let State::Active(active) = &self.state {
            active.tables.borrow_mut().insert(table_name.to_owned(), entry.clone());
        }
        Ok(entry)
    }

    pub(crate) fn tables(&self) -> Result<Vec<TableEntry>> {
        let prefix = keys::schemas();
        Range::prefix(self.reader()?, &prefix)
            .map(|entry| entry.and_then(|(_, bytes)| TableEntry::decode(&bytes)))
            .collect()
    }

    pub(crate) fn put_table(&mut self, id: u32, schema: &Schema) -> Result<()> {
        let bytes = TableEntry::encode(id, schema)?;
        self.writer()?.insert(&keys::schema(&schema.table_name), &bytes)?;
        self.forget_tables();
        Ok(())
    }

    pub(crate) fn next_table_id(&mut self) -> Result<u32> {
        let key = keys::meta(keys::NEXT_TABLE_ID);
        let tx = self.writer()?;
        let id = match tx.get(&key)? {
            Some(bytes) => u32::from_be_bytes(
                bytes.try_into().map_err(|_| StorageError::Corrupt("next table id"))?,
            ),
            None => 1,
        };
        tx.insert(&key, &(id + 1).to_be_bytes())?;
        Ok(id)
    }

    /// Every key that starts with `prefix`.
    pub(crate) fn keys_under(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>> {
        Range::prefix(self.reader()?, prefix).map(|entry| entry.map(|(key, _)| key)).collect()
    }

    pub(crate) fn remove_under(&mut self, prefix: &[u8]) -> Result<()> {
        let doomed = self.keys_under(prefix)?;
        let tx = self.writer()?;
        for key in doomed {
            tx.remove(&key)?;
        }
        Ok(())
    }

    pub(crate) fn rows_of(&self, table: u32) -> Result<Vec<(Vec<u8>, Row)>> {
        let prefix = keys::rows(table);
        Range::prefix(self.reader()?, &prefix)
            .map(|entry| entry.and_then(|(key, bytes)| Ok((key, decode_row(&bytes)?))))
            .collect()
    }

    pub(crate) fn fetch_row(&self, table: u32, key: &Key) -> Result<Option<Row>> {
        let key = keys::row(table, &key.to_cmp_be_bytes()?);
        self.reader()?.tx().get(&key)?.map(|bytes| decode_row(&bytes)).transpose()
    }

    pub(crate) fn require_table(&self, table_name: &str) -> Result<Arc<TableEntry>> {
        self.table(table_name)?.ok_or_else(|| {
            gluesql_core::error::Error::StorageMsg(format!("table not found: {table_name}")).into()
        })
    }

    pub(crate) fn generated_key() -> Key {
        Key::Uuid(Uuid::now_v7().as_u128())
    }
}

// Transaction
impl VaraqStorage<'_> {
    pub(crate) fn begin_txn(&mut self, autocommit: bool) -> Result<bool> {
        match (&self.state, autocommit) {
            (State::Active(_), true) => Ok(false),
            (State::Active(_), false) => Err(StorageError::NestedTransactionNotSupported),
            (State::Idle, _) => {
                // Read before the snapshot is taken: a commit between the two then shows as a
                // newer generation, which can only refuse a write that would have been safe.
                let generation = self.database.generation();
                let tx = self.database.store().begin(self.worker)?;
                self.state = State::Active(Box::new(Active {
                    tx,
                    generation,
                    writer: false,
                    tables: RefCell::default(),
                }));
                Ok(autocommit)
            }
        }
    }

    /// Begins a transaction that takes the writer lock before its snapshot, as SQLite's
    /// `BEGIN IMMEDIATE` does: it waits for other writers up front, and its writes are never
    /// refused as stale. End it with GlueSQL's `COMMIT` or `ROLLBACK`.
    ///
    /// Under [`Isolation::Snapshot`] there is no writer lock, and this is a plain `BEGIN`.
    pub fn begin_immediate(&mut self) -> Result<()> {
        if matches!(self.state, State::Active(_)) {
            return Err(StorageError::NestedTransactionNotSupported);
        }
        let locks = self.database.isolation() == Isolation::Serializable;
        if locks {
            self.database.lock_writer()?;
        }
        // No other writer can commit while the lock is held, so this generation stays current.
        let generation = self.database.generation();
        let tx = match self.database.store().begin(self.worker) {
            Ok(tx) => tx,
            Err(e) => {
                if locks {
                    self.database.stop_writing(false);
                }
                return Err(e.into());
            }
        };
        self.state = State::Active(Box::new(Active {
            tx,
            generation,
            writer: locks,
            tables: RefCell::default(),
        }));
        Ok(())
    }

    pub(crate) fn commit_txn(&mut self) -> Result<()> {
        let State::Active(active) = std::mem::replace(&mut self.state, State::Idle) else {
            return Ok(());
        };
        let Active { tx, writer, .. } = *active;
        let committed = tx.commit();
        if writer {
            // Even a failed commit may have made writes visible: count it as one.
            self.database.stop_writing(true);
        }
        Ok(committed?)
    }

    pub(crate) fn rollback_txn(&mut self) -> Result<()> {
        let State::Active(active) = std::mem::replace(&mut self.state, State::Idle) else {
            return Ok(());
        };
        let Active { mut tx, writer, .. } = *active;
        let aborted = tx.abort();
        drop(tx);
        if writer {
            self.database.stop_writing(aborted.is_err());
        }
        Ok(aborted?)
    }
}

impl Drop for VaraqStorage<'_> {
    fn drop(&mut self) {
        if let State::Active(active) = std::mem::replace(&mut self.state, State::Idle) {
            let Active { tx, writer, .. } = *active;
            // Dropping an unfinished transaction rolls it back.
            drop(tx);
            if writer {
                self.database.stop_writing(false);
            }
        }
        self.database.disconnect(self.worker);
    }
}

/// The entries from `from` up to `end` (exclusive), read in batches as the iterator is pulled.
pub(crate) struct Range<'a, 'db> {
    pub(crate) reader: Reader<'a, 'db>,
    next: Option<Vec<u8>>,
    end: Option<Vec<u8>>,
    buffer: VecDeque<(Vec<u8>, Vec<u8>)>,
    batch: usize,
}

const FIRST_BATCH: usize = 32;
const LARGEST_BATCH: usize = 1_024;

impl<'a, 'db> Range<'a, 'db> {
    pub(crate) fn new(reader: Reader<'a, 'db>, from: Vec<u8>, end: Option<Vec<u8>>) -> Self {
        Self { reader, next: Some(from), end, buffer: VecDeque::new(), batch: FIRST_BATCH }
    }

    pub(crate) fn prefix(reader: Reader<'a, 'db>, prefix: &[u8]) -> Self {
        Self::new(reader, prefix.to_vec(), keys::after_prefix(prefix))
    }

    fn fill(&mut self, from: &[u8]) -> Result<()> {
        let (end, batch, buffer) = (self.end.as_deref(), self.batch, &mut self.buffer);
        let mut ended = false;
        // The visitor stops the scan itself, so a batch never depends on how a limit counts.
        self.reader.tx().scan(from, |key, value| {
            if end.is_some_and(|end| key >= end) {
                ended = true;
                return Step::Stop;
            }
            buffer.push_back((key.to_vec(), value.to_vec()));
            if buffer.len() >= batch { Step::Stop } else { Step::Continue }
        })?;
        if !ended && let Some((last, _)) = buffer.back().filter(|_| buffer.len() >= batch) {
            // The next batch starts just after the last key read.
            let mut next = last.clone();
            next.push(0);
            self.next = Some(next);
            self.batch = (batch * 2).min(LARGEST_BATCH);
        }
        Ok(())
    }
}

impl Iterator for Range<'_, '_> {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(entry) = self.buffer.pop_front() {
                return Some(Ok(entry));
            }
            let from = self.next.take()?;
            if let Err(e) = self.fill(&from) {
                return Some(Err(e));
            }
        }
    }
}
