//! Where the bytes of a delete go. Replays the redb benchmark's write phases at a smaller scale,
//! the way the vs-redb adapter drives varaq (33 workers, so each worker's log ring is the
//! benchmark's 1.29 GB; durable commits every `chunk` changes), with every store file wrapped
//! in a counter of bytes written, writes and syncs. Prints, per phase, the bytes written to
//! each file, the log's page records (full page images against logical changes), and the
//! checkpoints taken.
//!
//! Phases, in the benchmark's order of writes:
//! - load: `keys` random 24-byte keys with 150-byte values;
//! - updates: a tenth of the keys (from the second half) get new values, for comparison: an
//!   update also keeps the old version and reserves the same undo room as a remove;
//! - removals: the first half of the loaded keys, regenerated from the same random sequence, so
//!   in random key order (the benchmark's removals);
//! - retain: every other remaining key, in key order (the adapter's `retain`: a scan, then the
//!   removes);
//! - repopulate: as many new random keys as retain removed.
//!
//! Usage: delete_io <dir> [keys] [pool frames] [chunk] [workers] [ring for this many workers]
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use varaq::WorkerId;
use varaq::io::PositionalFile;
use varaq::io::devices::Devices;
use varaq::txn::db::{Db, Durability, Transaction, log_device_ring_for};

#[derive(Default)]
struct Count {
    bytes: AtomicU64,
    writes: AtomicU64,
    syncs: AtomicU64,
}
struct Counted {
    file: File,
    count: Arc<Count>,
}
impl PositionalFile for Counted {
    fn read_at(&self, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
        PositionalFile::read_at(&self.file, buf, at)
    }
    fn write_at(&self, buf: &[u8], at: u64) -> std::io::Result<usize> {
        let n = PositionalFile::write_at(&self.file, buf, at)?;
        self.count.bytes.fetch_add(n as u64, Ordering::Relaxed);
        self.count.writes.fetch_add(1, Ordering::Relaxed);
        Ok(n)
    }
    fn size(&self) -> std::io::Result<u64> {
        PositionalFile::size(&self.file)
    }
    fn set_len(&self, len: u64) -> std::io::Result<()> {
        PositionalFile::set_len(&self.file, len)
    }
    fn sync_data(&self) -> std::io::Result<()> {
        self.count.syncs.fetch_add(1, Ordering::Relaxed);
        PositionalFile::sync_data(&self.file)
    }
    fn reserve(&self, len: u64) -> std::io::Result<()> {
        PositionalFile::reserve(&self.file, len)
    }
}

const NAMES: [&str; 4] = ["catalog", "log", "data", "versions"];

struct Snapshot {
    files: [(u64, u64, u64); 4],
    imaged: u64,
    changed: u64,
    taken: u64,
    log_writes: u64,
    records: u64,
    at: Instant,
}
fn snapshot(db: &Db, counts: &[Arc<Count>; 4]) -> Snapshot {
    let files = core::array::from_fn(|i| {
        let c = &counts[i];
        (
            c.bytes.load(Ordering::Relaxed),
            c.writes.load(Ordering::Relaxed),
            c.syncs.load(Ordering::Relaxed),
        )
    });
    let (imaged, changed) = db.tree().page_records();
    Snapshot {
        files,
        imaged,
        changed,
        taken: db.checkpoints().map_or(0, |c| c.taken),
        log_writes: db.wal().device_writes(),
        records: db.wal().records(),
        at: Instant::now(),
    }
}
fn report(phase: &str, ops: u64, a: &Snapshot, b: &Snapshot) {
    let secs = b.at.duration_since(a.at).as_secs_f64();
    println!("== {phase}: {ops} ops in {secs:.2} s ({:.1}K ops/s)", ops as f64 / secs / 1e3);
    let mut total = 0;
    for (i, name) in NAMES.iter().enumerate() {
        let bytes = b.files[i].0 - a.files[i].0;
        total += bytes;
        println!(
            "   {name:<9} {:>9.1} MB  {:>8.0} B/op  writes {:>9}  syncs {:>6}",
            bytes as f64 / 1e6,
            bytes as f64 / ops as f64,
            b.files[i].1 - a.files[i].1,
            b.files[i].2 - a.files[i].2
        );
    }
    println!(
        "   all       {:>9.1} MB  {:>8.0} B/op",
        total as f64 / 1e6,
        total as f64 / ops as f64
    );
    let imaged = b.imaged - a.imaged;
    let changed = b.changed - a.changed;
    println!(
        "   page records: {imaged} images ({:.3}/op), {changed} changes ({:.3}/op); log records {}; log device writes {}; checkpoint increments {}",
        imaged as f64 / ops as f64,
        changed as f64 / ops as f64,
        b.records - a.records,
        b.log_writes - a.log_writes,
        b.taken - a.taken
    );
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn key(&mut self) -> [u8; 24] {
        let mut k = [0u8; 24];
        for c in k.chunks_mut(8) {
            c.copy_from_slice(&self.next().to_le_bytes());
        }
        k
    }
}

/// Runs `n` changes on worker 0, committing durably every `chunk` changes, as the adapter does.
fn chunked(db: &Db, n: u64, chunk: u64, mut change: impl FnMut(&mut Transaction<'_>, u64)) {
    let mut txn = db.begin(WorkerId(0)).expect("begin");
    txn.set_durability(Durability::Durable);
    for i in 0..n {
        change(&mut txn, i);
        if (i + 1) % chunk == 0 {
            txn.commit().expect("commit");
            txn = db.begin(WorkerId(0)).expect("begin");
            txn.set_durability(Durability::Durable);
        }
    }
    txn.commit().expect("commit");
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = Path::new(a.get(1).expect("a directory for the store files"));
    let keys: u64 = a.get(2).map_or(1_000_000, |v| v.parse().unwrap());
    let pool: usize = a.get(3).map_or(262_144, |v| v.parse().unwrap());
    let chunk: u64 = a.get(4).map_or(50_000, |v| v.parse().unwrap());
    let workers: usize = a.get(5).map_or(33, |v| v.parse().unwrap());
    // The ring each worker gets: the engine's default for `ring_for` workers (default: as many
    // as the store has).
    let ring_for: usize = a.get(6).map_or(workers, |v| v.parse().unwrap());
    let ring = log_device_ring_for(ring_for).unwrap();
    std::fs::create_dir_all(dir).unwrap();
    let counts: [Arc<Count>; 4] = Default::default();
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(name))
            .unwrap()
    };
    let mut next = 0;
    let devices =
        Devices::new(open("catalog"), open("log"), open("data"), open("versions")).map(|file| {
            let count = Arc::clone(&counts[next]);
            next += 1;
            Counted { file, count }
        });
    let db = Arc::new(devices.create(workers, pool, ring).expect("create"));
    db.start_checkpointer().expect("checkpointer");
    println!(
        "keys {keys}, pool {pool} frames, chunk {chunk}, workers {workers}, ring {ring} bytes per worker (the default for {ring_for} workers)"
    );

    let value = [7u8; 150];
    let s0 = snapshot(&db, &counts);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    chunked(&db, keys, chunk, |t, _| t.insert(&rng.key(), &value).unwrap());
    let s1 = snapshot(&db, &counts);
    report("load", keys, &s0, &s1);

    // Updates: a tenth of the keys, from the second half (which removals leave alone).
    let value2 = [9u8; 150];
    let mut second = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..keys / 2 {
        second.key();
    }
    chunked(&db, keys / 10, chunk, |t, _| t.insert(&second.key(), &value2).unwrap());
    let s2 = snapshot(&db, &counts);
    report("updates", keys / 10, &s1, &s2);

    // Removals: the first half of the loaded keys, regenerated from the same sequence.
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    chunked(&db, keys / 2, chunk, |t, _| {
        assert!(t.remove(&rng.key()).unwrap());
    });
    let s3 = snapshot(&db, &counts);
    report("removals", keys / 2, &s2, &s3);

    // Retain: every other remaining key, in key order, as the adapter does it (scan, then remove).
    let doomed = {
        let t = db.begin(WorkerId(0)).expect("begin");
        let mut doomed = Vec::new();
        let mut i = 0u64;
        t.scan(b"", |k, _| {
            if i % 2 == 1 {
                doomed.push(k.to_vec());
            }
            i += 1;
            varaq::tree::scan::Step::Continue
        })
        .expect("scan");
        t.commit().expect("commit");
        doomed
    };
    let n = doomed.len() as u64;
    let s3 = snapshot(&db, &counts);
    chunked(&db, n, chunk, |t, i| {
        assert!(t.remove(&doomed[i as usize]).unwrap());
    });
    let s4 = snapshot(&db, &counts);
    report("retain (scan not counted)", n, &s3, &s4);

    // Repopulate with new random keys.
    let mut fresh = Rng(0x2545_f491_4f6c_dd1d);
    chunked(&db, n, chunk, |t, _| t.insert(&fresh.key(), &value).unwrap());
    let s5 = snapshot(&db, &counts);
    report("repopulate", n, &s4, &s5);
    db.stop_checkpointer();
}
