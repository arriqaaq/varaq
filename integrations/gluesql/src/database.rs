use {
    crate::{StorageError, VaraqStorage},
    gluesql_core::prelude::Glue,
    std::{
        collections::VecDeque,
        fs::{File, OpenOptions, TryLockError},
        path::Path,
        sync::{
            Arc, Condvar, Mutex, MutexGuard, PoisonError,
            atomic::{AtomicU64, Ordering},
        },
        thread,
        time::{Duration, Instant},
    },
    varaq::{
        WorkerId,
        io::devices::{Devices, Refusal},
        txn::db::{Db, Durability},
    },
};

type Result<T> = std::result::Result<T, StorageError>;

/// How transactions that write are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Isolation {
    /// SQLite's model: any number of readers, each on its own snapshot, and one writer at a time.
    ///
    /// A transaction takes the writer lock at its first write. If another transaction has
    /// committed a write since this one's snapshot was taken, its reads may be stale, and the
    /// write is refused with [`StorageError::BusySnapshot`] (SQLite's `SQLITE_BUSY_SNAPSHOT`).
    /// Writers are serializable; readers are never blocked.
    #[default]
    Serializable,
    /// Varaq's own model: writers run at the same time and the second to write a key is refused
    /// with [`StorageError::Conflict`]. Write skew is possible, including two inserts of the same
    /// value into a `UNIQUE` column that is not the primary key.
    Snapshot,
}

#[derive(Clone, Debug)]
pub struct Options {
    /// The most connections open at once: each holds one of the store's workers.
    pub workers: usize,
    /// Buffer pool pages (4 KiB each).
    pub pool_pages: usize,
    /// Each worker's share of the write-ahead log, in bytes. Used only when a store is created.
    pub log_ring_bytes: usize,
    pub isolation: Isolation,
    pub durability: Durability,
    /// How long a write waits for another connection's write transaction to end.
    pub busy_timeout: Duration,
    /// Whether a store on files writes its pages back from a thread of its own. Without it, the
    /// commit that crosses each checkpoint step writes them back before it returns. Unused in
    /// memory.
    pub checkpointer: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            workers: 4,
            pool_pages: 16_384,
            log_ring_bytes: 16 << 20,
            isolation: Isolation::Serializable,
            durability: Durability::Durable,
            busy_timeout: Duration::from_secs(5),
            checkpointer: true,
        }
    }
}

/// A SQL database: one Varaq store, shared by the connections opened on it.
///
/// ```
/// use varaq_gluesql::{Database, Options};
///
/// let db = Database::in_memory(Options::default()).unwrap();
/// let mut glue = db.glue().unwrap();
/// glue.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
/// glue.execute("INSERT INTO t VALUES (1, 'one')").unwrap();
/// ```
pub struct Database {
    db: Arc<Db>,
    isolation: Isolation,
    busy_timeout: Duration,
    writer: WriterLock,
    /// Counts committed write transactions; a writer compares it with the count it saw before
    /// its snapshot to learn whether its snapshot is still the newest.
    generation: AtomicU64,
    connections: Mutex<Vec<bool>>,
    _lock: Option<File>,
}

impl Database {
    /// A store whose pages live in memory.
    pub fn in_memory(options: Options) -> Result<Self> {
        let db = Db::with_capacity(options.workers, options.pool_pages)?;
        Self::over(db, &options, None)
    }

    /// Opens the store in `dir`, or creates one there. The directory holds Varaq's four files and
    /// a lock file that keeps a second process out.
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StorageError::Locked(dir.to_path_buf())),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let db = match devices(dir)?.open(options.pool_pages) {
            Ok(db) => db,
            Err(Refusal::NoSuchStore) => {
                devices(dir)?.create(options.workers, options.pool_pages, options.log_ring_bytes)?
            }
            Err(refused) => return Err(refused.into()),
        };
        Self::over(db, &options, Some(lock))
    }

    fn over(db: Db, options: &Options, lock: Option<File>) -> Result<Self> {
        let workers = db.workers();
        let db = Arc::new(db.with_durability(options.durability));
        // Only a store on files has a lock file, and only it has pages to write back.
        if lock.is_some() && options.checkpointer {
            db.start_checkpointer()?;
        }
        Ok(Self {
            db,
            isolation: options.isolation,
            busy_timeout: options.busy_timeout,
            writer: WriterLock::default(),
            generation: AtomicU64::new(0),
            connections: Mutex::new(vec![false; workers]),
            _lock: lock,
        })
    }

    /// Opens a connection on a free worker. It gives the worker back when dropped.
    pub fn connect(&self) -> Result<VaraqStorage<'_>> {
        let mut connections = lock(&self.connections);
        let free = connections
            .iter()
            .position(|used| !used)
            .ok_or(StorageError::NoFreeConnection(connections.len()))?;
        connections[free] = true;
        Ok(VaraqStorage::new(self, WorkerId(free)))
    }

    /// A GlueSQL handle over a new connection.
    pub fn glue(&self) -> Result<Glue<VaraqStorage<'_>>> {
        self.connect().map(Glue::new)
    }

    /// The Varaq store underneath.
    pub fn store(&self) -> &Db {
        &self.db
    }

    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    pub(crate) fn disconnect(&self, worker: WorkerId) {
        if let Some(used) = lock(&self.connections).get_mut(worker.0) {
            *used = false;
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Takes the writer lock, waiting up to the busy timeout for it.
    pub(crate) fn lock_writer(&self) -> Result<()> {
        self.writer.acquire(self.busy_timeout)
    }

    /// Takes the writer lock for a transaction whose snapshot was taken after it saw
    /// `generation`. Refuses if another writer has committed since.
    pub(crate) fn start_writing(&self, generation: u64) -> Result<()> {
        self.writer.acquire(self.busy_timeout)?;
        if self.generation() != generation {
            self.writer.release();
            return Err(StorageError::BusySnapshot);
        }
        Ok(())
    }

    /// Ends a write transaction that held the writer lock. `wrote` says whether anything it
    /// wrote may have become visible.
    pub(crate) fn stop_writing(&self, wrote: bool) {
        if wrote {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        self.writer.release();
    }
}

impl Drop for Database {
    /// Stops the checkpointer and waits for it to let go of the store, which it holds while it
    /// writes an increment, so the store closes here and before the lock file is released.
    fn drop(&mut self) {
        self.db.stop_checkpointer();
        while Arc::strong_count(&self.db) > 1 {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn devices(dir: &Path) -> std::io::Result<Devices<File>> {
    let file = |name: &str| -> std::io::Result<File> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name))
    };
    Ok(Devices::new(file("catalog")?, file("log")?, file("data")?, file("versions")?))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A lock that is taken and given back by explicit calls, so a connection can hold it across
/// statements and move between threads while holding it.
///
/// Waiters are served in the order they arrived: a connection that gives the lock back and asks
/// again at once queues behind the others instead of taking it straight back.
#[derive(Default)]
struct WriterLock {
    state: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    held: bool,
    next_ticket: u64,
    waiting: VecDeque<u64>,
}

impl WriterLock {
    fn acquire(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut queue = lock(&self.state);
        if !queue.held && queue.waiting.is_empty() {
            queue.held = true;
            return Ok(());
        }
        let ticket = queue.next_ticket;
        queue.next_ticket += 1;
        queue.waiting.push_back(ticket);
        loop {
            if !queue.held && queue.waiting.front() == Some(&ticket) {
                queue.waiting.pop_front();
                queue.held = true;
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                queue.waiting.retain(|&waiting| waiting != ticket);
                // If this waiter was next, the one behind it may now take a free lock.
                self.changed.notify_all();
                return Err(StorageError::Busy);
            }
            queue = self
                .changed
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn release(&self) {
        lock(&self.state).held = false;
        self.changed.notify_all();
    }
}
