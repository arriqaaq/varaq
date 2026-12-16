//! The instructions of a remove against an update, for callgrind. Loads `keys` random 24-byte
//! keys with 150-byte values (redb's shape) the way the vs-redb adapter does (durable commits
//! every `chunk` changes on worker 0, the checkpointer running), then runs one measured phase of
//! `ops` changes in `measured_phase`, which callgrind collects alone
//! (`--toggle-collect=*measured_phase*`):
//! - `remove`: the first `ops` loaded keys, regenerated from the same random sequence;
//! - `update`: the same keys, given new 150-byte values.
//!
//! Usage: delete_cg <dir> <remove|update> [keys] [ops] [chunk] [workers] [ring for this many workers]
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use varaq::WorkerId;
use varaq::io::devices::Devices;
use varaq::txn::db::{Db, Durability, Transaction, log_device_ring_for};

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

#[inline(never)]
fn measured_phase(db: &Db, mode: &str, ops: u64, chunk: u64) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let value = [0x5a_u8; 150];
    match mode {
        "remove" => chunked(db, ops, chunk, |t, _| {
            assert!(t.remove(&rng.key()).expect("remove"));
        }),
        "update" => chunked(db, ops, chunk, |t, _| t.insert(&rng.key(), &value).expect("update")),
        other => panic!("unknown mode {other}"),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = Path::new(a.get(1).expect("a directory for the store files"));
    let mode = a.get(2).expect("remove or update").clone();
    let keys: u64 = a.get(3).map_or(200_000, |v| v.parse().unwrap());
    let ops: u64 = a.get(4).map_or(100_000, |v| v.parse().unwrap());
    let chunk: u64 = a.get(5).map_or(50_000, |v| v.parse().unwrap());
    let workers: usize = a.get(6).map_or(33, |v| v.parse().unwrap());
    let ring_for: usize = a.get(7).map_or(workers, |v| v.parse().unwrap());
    let pool: usize = 262_144;
    std::fs::create_dir_all(dir).unwrap();
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(name))
            .unwrap()
    };
    let devices = Devices::new(open("catalog"), open("log"), open("data"), open("versions"));
    let ring = log_device_ring_for(ring_for).unwrap();
    let db = Arc::new(devices.create(workers, pool, ring).expect("create"));
    db.start_checkpointer().expect("checkpointer");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let value = [0xa5_u8; 150];
    chunked(&db, keys, chunk, |t, _| t.insert(&rng.key(), &value).expect("insert"));
    let (imaged, changed) = db.tree().page_records();
    let taken = db.checkpoints().map_or(0, |c| c.taken);
    let at = Instant::now();
    measured_phase(&db, &mode, ops, chunk);
    let secs = at.elapsed().as_secs_f64();
    let (imaged2, changed2) = db.tree().page_records();
    println!(
        "{mode}: {ops} ops in {secs:.2} s; images {}, changes {}, checkpoint increments {} (workers {workers}, ring {ring})",
        imaged2 - imaged,
        changed2 - changed,
        db.checkpoints().map_or(0, |c| c.taken) - taken
    );
    db.stop_checkpointer();
}
