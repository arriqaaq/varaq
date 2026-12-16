//! varaq behind redb's benchmark traits (`redb_bench::BenchDatabase` and the rest), so that
//! redb's own workload (`redb_bench::benchmark`) runs on it unchanged.
//!
//! How each operation maps onto varaq's `Db` and `Transaction`:
//! - a connection owns a varaq worker (a store has a fixed number; a worker runs one
//!   transaction at a time), and gives it back when dropped;
//! - write and read transactions are `Db::begin` on that worker; `set_sync(false)` commits
//!   with `Durability::Eventual` (the commit returns before the log is durable), and
//!   otherwise `Durability::Durable` (the commit waits for the log to be durable);
//! - `get` is `Transaction::lookup`, copying the value into a buffer the reader reuses;
//! - `range_from` is a pull iterator over `Transaction::scan_limit`, which pushes entries to
//!   a visitor: it copies the first 16 entries, then refills from the last key returned,
//!   doubling the chunk up to 1,024;
//! - `len` counts keys with `Transaction::scan_keys` (varaq keeps no count);
//! - `retain` and `extract_if` scan, then remove what the predicate picked, in the same
//!   transaction;
//! - `pop_first` reads the first entry and removes it;
//! - `pop_last`: varaq has no reverse scan, so the last key is found with forward seeks
//!   (`last_key`);
//! - `insert_sorted` is the trait's default (ordinary inserts): varaq has no append path;
//! - `compact` is not supported (the harness reports N/A).
//!
//! Chunked commits. While a varaq transaction is open, each change reserves room in its
//! worker's log ring for the record that would undo it: a page image for an insert (4,152
//! bytes), three for a remove or an update (12,400 bytes). So a transaction holds fewer than
//! ring / 4,152 inserts, or ring / 12,400 removes (the records written take ring space too),
//! and the engine's default ring for 33 workers is 1.2 GiB. redb's workload puts 5M inserts, and later 2.6M removes, in single
//! transactions, which varaq refuses with `Error::LogFull`. With `VARAQ_CHUNK=n` (default
//! 50,000; 0 turns it off), a write transaction commits and begins again after every n
//! changes, with the same durability, and reports how many chunks it took.

use redb_bench::{
    BenchDatabase, BenchDatabaseConnection, BenchExtractIfResult, BenchInserter, BenchIterator,
    BenchPopResult, BenchReadTransaction, BenchReader, BenchWriteTransaction, VecBenchIterator,
};
use std::fs::OpenOptions;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use varaq::WorkerId;
use varaq::io::devices::Devices;
use varaq::tree::scan::Step;
use varaq::txn::db::{Db, Durability, Transaction, log_device_ring_for};

/// Prints each file's length, which is what the harness's size rows add up, and the bytes the
/// file system allocated for it, which differ for a sparse file (varaq's log file is as long as
/// all workers' rings, side by side, whatever was written).
pub fn print_file_sizes(engine: &str, path: &Path) {
    use std::os::unix::fs::MetadataExt;
    let files: Vec<PathBuf> = if path.is_dir() {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()).collect();
        v.sort();
        v
    } else {
        vec![path.to_path_buf()]
    };
    let (mut len, mut allocated) = (0u64, 0u64);
    for file in files {
        let meta = std::fs::metadata(&file).unwrap();
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        println!(
            "{engine}: file {name}: length {} bytes, allocated {} bytes",
            meta.len(),
            meta.blocks() * 512
        );
        len += meta.len();
        allocated += meta.blocks() * 512;
    }
    println!("{engine}: all files: length {len} bytes, allocated {allocated} bytes");
}

const FIRST_CHUNK: usize = 16;
const MAX_CHUNK: usize = 1024;
const DEFAULT_COMMIT_CHUNK: usize = 50_000;

fn commit_chunk() -> usize {
    std::env::var("VARAQ_CHUNK").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_COMMIT_CHUNK)
}

fn failed(what: &'static str) -> impl FnOnce(varaq::Error) {
    move |e| eprintln!("varaq {what}: {e}")
}

pub struct VaraqBenchDatabase {
    db: Arc<Db>,
    free: Mutex<Vec<usize>>,
    chunk: usize,
    dir: PathBuf,
}

impl VaraqBenchDatabase {
    /// A store over four files in `dir`, with `workers` workers, a buffer pool of `pool_pages`
    /// 4 KiB pages, the engine's default log ring for that many workers
    /// (`log_device_ring_for`), and its background checkpointer.
    pub fn create(dir: &Path, workers: usize, pool_pages: usize) -> Self {
        let file = |name: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.join(name))
                .expect("open a store file")
        };
        let ring = log_device_ring_for(workers).expect("log ring size");
        let db = Devices::new(file("catalog"), file("log"), file("data"), file("versions"))
            .create(workers, pool_pages, ring)
            .expect("create the store");
        let db = Arc::new(db);
        db.start_checkpointer().expect("start the checkpointer");
        Self {
            db,
            free: Mutex::new((0..workers).collect()),
            chunk: commit_chunk(),
            dir: dir.to_path_buf(),
        }
    }
}

impl Drop for VaraqBenchDatabase {
    fn drop(&mut self) {
        self.db.stop_checkpointer();
    }
}

impl BenchDatabase for VaraqBenchDatabase {
    type C<'db>
        = VaraqConnection<'db>
    where
        Self: 'db;

    fn db_type_name() -> &'static str {
        "varaq"
    }

    // varaq has no compaction. The harness calls this right after it measures the files'
    // size, so the size of each file is printed here.
    fn compact(&mut self) -> bool {
        print_file_sizes("varaq", &self.dir);
        false
    }

    fn connect(&self) -> Self::C<'_> {
        // The lowest free worker: worker rings sit side by side in the log file, so this
        // keeps the writes, and the file, at the front.
        let worker = {
            let mut free = self.free.lock().unwrap();
            let lowest = free.iter().enumerate().min_by_key(|&(_, w)| *w).map(|(i, _)| i);
            free.swap_remove(lowest.expect("a free varaq worker"))
        };
        VaraqConnection {
            db: &self.db,
            free: &self.free,
            worker: WorkerId(worker),
            sync: true,
            chunk: self.chunk,
        }
    }
}

pub struct VaraqConnection<'a> {
    db: &'a Db,
    free: &'a Mutex<Vec<usize>>,
    worker: WorkerId,
    sync: bool,
    chunk: usize,
}

impl Drop for VaraqConnection<'_> {
    fn drop(&mut self) {
        self.free.lock().unwrap().push(self.worker.0);
    }
}

impl BenchDatabaseConnection for VaraqConnection<'_> {
    type W<'db>
        = VaraqWriteTransaction<'db>
    where
        Self: 'db;
    type R<'db>
        = VaraqReadTransaction<'db>
    where
        Self: 'db;

    fn set_sync(&mut self, sync: bool) -> bool {
        self.sync = sync;
        true
    }

    fn write_transaction(&self) -> Self::W<'_> {
        let durability = if self.sync { Durability::Durable } else { Durability::Eventual };
        let mut txn = self.db.begin(self.worker).expect("begin a write transaction");
        txn.set_durability(durability);
        VaraqWriteTransaction {
            db: self.db,
            worker: self.worker,
            durability,
            chunk: self.chunk,
            txn: Some(txn),
            changes: 0,
            chunks: 1,
        }
    }

    fn read_transaction(&self) -> Self::R<'_> {
        let txn = self.db.begin(self.worker).expect("begin a read transaction");
        VaraqReadTransaction { txn }
    }
}

pub struct VaraqReadTransaction<'db> {
    txn: Transaction<'db>,
}

impl<'db> BenchReadTransaction for VaraqReadTransaction<'db> {
    type T<'txn>
        = VaraqReader<'txn, 'db>
    where
        Self: 'txn;

    fn get_reader(&self) -> Self::T<'_> {
        VaraqReader { txn: &self.txn, value: Vec::new(), range: RangeBuffers::default() }
    }
}

#[derive(Default)]
struct RangeBuffers {
    from: Vec<u8>,
    bytes: Vec<u8>,
    // (where the key starts in `bytes`, key length, value length)
    entries: Vec<(usize, usize, usize)>,
}

pub struct VaraqReader<'txn, 'db> {
    txn: &'txn Transaction<'db>,
    value: Vec<u8>,
    range: RangeBuffers,
}

impl<'db> BenchReader for VaraqReader<'_, 'db> {
    type Output<'out>
        = &'out [u8]
    where
        Self: 'out;
    type Iterator<'out>
        = VaraqRange<'out, 'db>
    where
        Self: 'out;

    fn get<'a>(&'a mut self, key: &[u8]) -> Option<Self::Output<'a>> {
        let value = &mut self.value;
        let found = self
            .txn
            .lookup(key, |v| {
                value.clear();
                value.extend_from_slice(v);
            })
            .expect("varaq lookup");
        found.map(|()| self.value.as_slice())
    }

    fn range_from<'a>(&'a mut self, start: &'a [u8]) -> Self::Iterator<'a> {
        let range = &mut self.range;
        range.from.clear();
        range.from.extend_from_slice(start);
        range.bytes.clear();
        range.entries.clear();
        VaraqRange {
            txn: self.txn,
            buffers: range,
            at: 0,
            chunk: FIRST_CHUNK,
            started: false,
            ended: false,
        }
    }

    fn len(&mut self) -> u64 {
        let mut n = 0u64;
        self.txn
            .scan_keys(b"", 0, usize::MAX, |_| {
                n += 1;
                Step::Continue
            })
            .expect("varaq key scan");
        n
    }
}

pub struct VaraqRange<'a, 'db> {
    txn: &'a Transaction<'db>,
    buffers: &'a mut RangeBuffers,
    at: usize,
    chunk: usize,
    started: bool,
    ended: bool,
}

impl VaraqRange<'_, '_> {
    /// Copies the next chunk: from the start key on the first call, and after the last key
    /// returned on later ones (it is in this snapshot, so it comes first and is skipped).
    fn refill(&mut self) {
        let RangeBuffers { from, bytes, entries } = &mut *self.buffers;
        let resume = self.started;
        if let Some(&(at, len, _)) = entries.last() {
            from.clear();
            from.extend_from_slice(&bytes[at..at + len]);
        }
        bytes.clear();
        entries.clear();
        self.at = 0;
        let want = self.chunk;
        let from = from.as_slice();
        let mut pass_resume_key = resume;
        self.txn
            .scan_limit(from, want + usize::from(resume), |k, v| {
                if pass_resume_key {
                    pass_resume_key = false;
                    if k == from {
                        return Step::Continue;
                    }
                }
                entries.push((bytes.len(), k.len(), v.len()));
                bytes.extend_from_slice(k);
                bytes.extend_from_slice(v);
                Step::Continue
            })
            .expect("varaq scan");
        self.started = true;
        self.ended = entries.len() < want;
        self.chunk = (self.chunk * 2).min(MAX_CHUNK);
    }
}

impl BenchIterator for VaraqRange<'_, '_> {
    type Output<'out>
        = &'out [u8]
    where
        Self: 'out;

    fn next(&mut self) -> Option<(Self::Output<'_>, Self::Output<'_>)> {
        if self.at == self.buffers.entries.len() {
            if self.ended {
                return None;
            }
            self.refill();
            if self.buffers.entries.is_empty() {
                return None;
            }
        }
        let (at, k, v) = self.buffers.entries[self.at];
        self.at += 1;
        let bytes = &self.buffers.bytes;
        Some((&bytes[at..at + k], &bytes[at + k..at + k + v]))
    }
}

pub struct VaraqWriteTransaction<'db> {
    db: &'db Db,
    worker: WorkerId,
    durability: Durability,
    chunk: usize,
    txn: Option<Transaction<'db>>,
    changes: usize,
    chunks: usize,
}

impl<'db> VaraqWriteTransaction<'db> {
    fn txn(&self) -> &Transaction<'db> {
        self.txn.as_ref().expect("an open transaction")
    }

    fn txn_mut(&mut self) -> &mut Transaction<'db> {
        self.txn.as_mut().expect("an open transaction")
    }

    /// Counts one change, and commits and begins again once the chunk is full.
    fn changed(&mut self) -> Result<(), ()> {
        self.changes += 1;
        if self.chunk == 0 || self.changes < self.chunk {
            return Ok(());
        }
        let full = self.txn.take().expect("an open transaction");
        full.commit().map_err(failed("chunk commit"))?;
        let mut txn = self.db.begin(self.worker).map_err(failed("begin"))?;
        txn.set_durability(self.durability);
        self.txn = Some(txn);
        self.changes = 0;
        self.chunks += 1;
        Ok(())
    }
}

impl<'db> BenchWriteTransaction for VaraqWriteTransaction<'db> {
    type W<'txn>
        = VaraqInserter<'txn, 'db>
    where
        Self: 'txn;

    fn get_inserter(&mut self) -> Self::W<'_> {
        VaraqInserter { w: self }
    }

    fn commit(mut self) -> Result<(), ()> {
        if self.chunks > 1 {
            println!(
                "varaq: one transaction committed as {} chunks of up to {} changes",
                self.chunks, self.chunk
            );
        }
        let txn = self.txn.take().expect("an open transaction");
        txn.commit().map_err(failed("commit"))
    }
}

pub struct VaraqInserter<'txn, 'db> {
    w: &'txn mut VaraqWriteTransaction<'db>,
}

/// The first visible key at or after `from`.
fn first_at_or_after(txn: &Transaction<'_>, from: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let mut got = None;
    txn.scan_keys(from, 0, 1, |k| {
        got = Some(k.to_vec());
        Step::Stop
    })
    .map_err(failed("seek"))?;
    Ok(got)
}

/// The last visible key, found with forward seeks only. The last key L starts with `prefix`,
/// and `best` is a key with L >= best that starts with `prefix`. Each round first asks whether
/// anything follows `best` (one seek; nothing does once `prefix` names L alone), and if
/// something does, fixes L's next byte by a binary search over seeks to prefix + [b], jumping
/// ahead whenever a seek lands on a key with a larger byte there.
fn last_key(txn: &Transaction<'_>) -> Result<Option<Vec<u8>>, ()> {
    let Some(mut best) = first_at_or_after(txn, b"")? else {
        return Ok(None);
    };
    let mut prefix: Vec<u8> = Vec::new();
    let mut probe: Vec<u8> = Vec::new();
    loop {
        probe.clear();
        probe.extend_from_slice(&best);
        probe.push(0);
        match first_at_or_after(txn, &probe)? {
            None => return Ok(Some(best)),
            Some(next) if !next.starts_with(&prefix) => {
                // Cannot happen while L starts with prefix and next <= L.
                eprintln!("varaq last_key: lost the prefix");
                return Err(());
            }
            Some(next) => best = next,
        }
        let d = prefix.len();
        let (mut lo, mut hi) = (u32::from(best[d]), 255u32);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            probe.clear();
            probe.extend_from_slice(&prefix);
            probe.push(u8::try_from(mid).unwrap_or(u8::MAX));
            match first_at_or_after(txn, &probe)? {
                Some(k) if k.starts_with(&prefix) && k.len() > d => {
                    lo = u32::from(k[d]).max(mid);
                    best = k;
                }
                _ => hi = mid - 1,
            }
        }
        prefix.push(u8::try_from(lo).unwrap_or(u8::MAX));
        if !best.starts_with(&prefix) {
            probe.clear();
            probe.extend_from_slice(&prefix);
            best = first_at_or_after(txn, &probe)?.ok_or(())?;
        }
    }
}

impl BenchInserter for VaraqInserter<'_, '_> {
    type Output<'out>
        = Vec<u8>
    where
        Self: 'out;
    type ExtractIfIterator<'out, F>
        = VecBenchIterator<Vec<u8>>
    where
        Self: 'out,
        F: for<'f> FnMut(&'f [u8], &'f [u8]) -> bool + 'out;

    fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), ()> {
        self.w.txn_mut().insert(key, value).map_err(failed("insert"))?;
        self.w.changed()
    }

    fn remove(&mut self, key: &[u8]) -> Result<(), ()> {
        self.w.txn_mut().remove(key).map_err(failed("remove"))?;
        self.w.changed()
    }

    fn pop_first(&mut self) -> BenchPopResult<'_, Self> {
        let mut first = None;
        self.w
            .txn()
            .scan_limit(b"", 1, |k, v| {
                first = Some((k.to_vec(), v.to_vec()));
                Step::Stop
            })
            .map_err(failed("scan"))?;
        if let Some((key, _)) = &first {
            self.remove(key)?;
        }
        Ok(first)
    }

    fn pop_last(&mut self) -> BenchPopResult<'_, Self> {
        let Some(key) = last_key(self.w.txn())? else {
            return Ok(None);
        };
        let value = self.w.txn().get(&key).map_err(failed("get"))?.ok_or(())?;
        self.remove(&key)?;
        Ok(Some((key, value)))
    }

    fn retain<F: FnMut(&[u8], &[u8]) -> bool>(&mut self, mut predicate: F) -> Result<u64, ()> {
        let mut doomed: Vec<Vec<u8>> = Vec::new();
        self.w
            .txn()
            .scan(b"", |k, v| {
                if !predicate(k, v) {
                    doomed.push(k.to_vec());
                }
                Step::Continue
            })
            .map_err(failed("scan"))?;
        for key in &doomed {
            self.remove(key)?;
        }
        Ok(doomed.len() as u64)
    }

    fn extract_if<'a, F>(
        &'a mut self,
        range: (Bound<&[u8]>, Bound<&[u8]>),
        mut predicate: F,
    ) -> BenchExtractIfResult<'a, Self, F>
    where
        F: for<'f> FnMut(&'f [u8], &'f [u8]) -> bool + 'a,
    {
        let (start, end) = range;
        let (from, after): (&[u8], bool) = match start {
            Bound::Included(s) => (s, false),
            Bound::Excluded(s) => (s, true),
            Bound::Unbounded => (b"", false),
        };
        let mut taken: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        self.w
            .txn()
            .scan(from, |k, v| {
                if after && k == from {
                    return Step::Continue;
                }
                let past = match end {
                    Bound::Included(e) => k > e,
                    Bound::Excluded(e) => k >= e,
                    Bound::Unbounded => false,
                };
                if past {
                    return Step::Stop;
                }
                if predicate(k, v) {
                    taken.push((k.to_vec(), v.to_vec()));
                }
                Step::Continue
            })
            .map_err(failed("scan"))?;
        for (key, _) in &taken {
            self.remove(key)?;
        }
        Ok(VecBenchIterator::new(taken))
    }
}
