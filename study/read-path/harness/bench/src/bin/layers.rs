//! Layered read/scan/load benchmark for varaq, using bench_cbtree.c's keys, seeds and op counts.
//!
//!   --mode tree    L1: varaq::Tree alone (no WAL, no versions), 32 B values
//!   --mode dbtree  L2: the Db's own tree read directly (stored rows = 11 B head + 32 B value),
//!                      no transaction, no visibility check
//!   --mode dbtx    L3: Db reads inside ONE long transaction per thread (visibility checks, no
//!                      per-read begin/finish)
//!   --mode db      L4: Db::lookup / per-scan transaction: the path bench_cbtree's port measures
//!
//! Every phase is its own #[inline(never)] fn so callgrind can count it alone
//! (--collect-atstart=no --toggle-collect=*phase_*).

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::time::Instant;

use varaq::io::devices::Devices;
use varaq::tree::scan::Step;
use varaq::txn::db::{Db, Durability};
use varaq::{Tree, WorkerId};

fn xorshift64(s: &mut u64) -> u64 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Tree,
    DbTree,
    DbTx,
    Db,
}

enum Engine {
    Tree(Tree),
    Db(Box<Db>),
}

struct Cfg {
    mode: Mode,
    n: usize,
    ops: usize,
    threads: Vec<usize>,
    pool: usize,
    phases: String,
}

#[inline(never)]
fn phase_load_tree(t: &Tree, keys: &[[u8; 20]], val: &[u8]) {
    for k in keys {
        t.insert(k, val).expect("tree insert");
    }
}

#[inline(never)]
fn phase_load_db(db: &Db, keys: &[[u8; 20]], val: &[u8]) {
    for chunk in keys.chunks(50_000) {
        let mut tx = db.begin(WorkerId(0)).expect("begin");
        for k in chunk {
            tx.insert(k, val).expect("insert");
        }
        tx.commit().expect("commit");
    }
}

/// One random read in the chosen layer; returns the value length.
#[inline(always)]
fn read_one(e: &Engine, mode: Mode, w: usize, key: &[u8], buf: &mut [u8; 256], tx: Option<&varaq::txn::db::Transaction<'_>>) -> usize {
    match (e, mode) {
        (Engine::Tree(t), _) => t.lookup_into(key, buf).expect("lookup").expect("present"),
        (Engine::Db(db), Mode::DbTree) => db.tree().lookup_into(key, buf).expect("lookup").expect("present"),
        (Engine::Db(_), Mode::DbTx) => tx
            .expect("tx")
            .lookup(key, |v| {
                buf[..v.len()].copy_from_slice(v);
                v.len()
            })
            .expect("lookup")
            .expect("present"),
        (Engine::Db(db), _) => db
            .lookup(WorkerId(w), key, |v| {
                buf[..v.len()].copy_from_slice(v);
                v.len()
            })
            .expect("lookup")
            .expect("present"),
    }
}

#[inline(never)]
fn phase_get(e: &Engine, mode: Mode, w: usize, keys: &[[u8; 20]], ops: usize, seed: u64) -> u64 {
    let n = keys.len() as u64;
    let mut s = seed;
    let mut buf = [0u8; 256];
    let mut sink = 0u64;
    let tx = match (e, mode) {
        (Engine::Db(db), Mode::DbTx) => Some(db.begin(WorkerId(w)).expect("begin")),
        _ => None,
    };
    for _ in 0..ops {
        let idx = (xorshift64(&mut s) % n) as usize;
        let len = read_one(e, mode, w, &keys[idx], &mut buf, tx.as_ref());
        sink += u64::from(buf[0]) + len as u64;
    }
    if let Some(tx) = tx {
        tx.commit().expect("commit");
    }
    sink
}

fn visit_count(count: &mut usize, chk: &mut u64, k: &[u8], v: &[u8]) {
    *count += 1;
    *chk += u64::from(k[0]) + u64::from(v.first().copied().unwrap_or(0));
}

#[inline(never)]
fn phase_full_scan(e: &Engine, mode: Mode) -> (usize, u64) {
    let (mut count, mut chk) = (0usize, 0u64);
    let mut f = |k: &[u8], v: &[u8]| {
        visit_count(&mut count, &mut chk, k, v);
        Step::Continue
    };
    match (e, mode) {
        (Engine::Tree(t), _) => t.scan(b"", &mut f).expect("scan"),
        (Engine::Db(db), Mode::DbTree) => db.tree().scan(b"", &mut f).expect("scan"),
        (Engine::Db(db), _) => {
            let tx = db.begin(WorkerId(0)).expect("begin");
            tx.scan(b"", &mut f).expect("scan");
            tx.commit().expect("commit");
        }
    }
    (count, chk)
}

#[inline(never)]
fn phase_range64(e: &Engine, mode: Mode, keys: &[[u8; 20]], scans: usize) -> usize {
    let n = keys.len() as u64;
    let mut rs = 777u64;
    let mut total = 0usize;
    let (mut c, mut chk) = (0usize, 0u64);
    let long_tx = match (e, mode) {
        (Engine::Db(db), Mode::DbTx) => Some(db.begin(WorkerId(0)).expect("begin")),
        _ => None,
    };
    for _ in 0..scans {
        let from = &keys[(xorshift64(&mut rs) % n) as usize];
        c = 0;
        let mut seen = 0usize;
        let mut f = |k: &[u8], v: &[u8]| {
            visit_count(&mut c, &mut chk, k, v);
            seen += 1;
            if seen == 64 { Step::Stop } else { Step::Continue }
        };
        match (e, mode) {
            (Engine::Tree(t), _) => t.scan(from, &mut f).expect("scan"),
            (Engine::Db(db), Mode::DbTree) => db.tree().scan(from, &mut f).expect("scan"),
            (Engine::Db(_), Mode::DbTx) => long_tx.as_ref().expect("tx").scan_limit(from, 64, &mut f).expect("scan"),
            (Engine::Db(db), _) => {
                let tx = db.begin(WorkerId(0)).expect("begin");
                tx.scan_limit(from, 64, &mut f).expect("scan");
                tx.commit().expect("commit");
            }
        }
        total += c;
    }
    if let Some(tx) = long_tx {
        tx.commit().expect("commit");
    }
    std::hint::black_box(chk);
    total
}

fn main() {
    let mut cfg = Cfg { mode: Mode::Db, n: 1_000_000, ops: 400_000, threads: vec![1, 4, 8, 16], pool: 65_536, phases: "load,get,mt,scan,range".into() };
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        let v = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--mode" => {
                cfg.mode = match v.as_str() {
                    "tree" => Mode::Tree,
                    "dbtree" => Mode::DbTree,
                    "dbtx" => Mode::DbTx,
                    "db" => Mode::Db,
                    m => panic!("mode {m}"),
                }
            }
            "--keys" => cfg.n = v.parse().expect("keys"),
            "--ops" => cfg.ops = v.parse().expect("ops"),
            "--pool" => cfg.pool = v.parse().expect("pool"),
            "--threads" => cfg.threads = v.split(',').map(|t| t.parse().expect("threads")).collect(),
            "--phases" => cfg.phases = v,
            a => panic!("unknown arg {a}"),
        }
        i += 2;
    }
    let mode_name = match cfg.mode { Mode::Tree => "L1 tree", Mode::DbTree => "L2 dbtree", Mode::DbTx => "L3 dbtx", Mode::Db => "L4 db" };
    let n = cfg.n;
    let mut keys = vec![[0u8; 20]; n];
    let mut seed = 42u64;
    for k in &mut keys {
        let h1 = xorshift64(&mut seed);
        let h2 = xorshift64(&mut seed);
        k[..19].copy_from_slice(format!("{:016x}{:03x}", h1, h2 & 0xFFF).as_bytes());
    }
    let val = vec![b'V'; 32];
    let workers = cfg.threads.iter().copied().max().unwrap_or(1);

    let _bound = varaq::wal::worker::bind(0);
    let dir = PathBuf::from("/tmp/opencode/varaq_layers");
    let engine = if cfg.mode == Mode::Tree {
        Engine::Tree(Tree::with_capacity(cfg.pool).expect("tree"))
    } else {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let f = |s: &str| OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join(s)).expect("file");
        // Eventual, as cbtree_layers.c opens cbtree with disable_sync: neither syncs a commit.
        let db = Devices::new(f("catalog"), f("log"), f("data"), f("versions"))
            .create(workers, cfg.pool, 512 << 20)
            .expect("create")
            .with_durability(Durability::Eventual);
        Engine::Db(Box::new(db))
    };

    let t0 = Instant::now();
    match &engine {
        Engine::Tree(t) => phase_load_tree(t, &keys, &val),
        Engine::Db(db) => phase_load_db(db, &keys, &val),
    }
    let load = t0.elapsed().as_secs_f64();
    // The checkpoint runs after the clock stops, as cbtree_layers.c times its load.
    if let Engine::Db(db) = &engine {
        db.checkpoint().expect("checkpoint");
    }
    let (pages, leaves) = match &engine {
        Engine::Tree(t) => (t.nodes_used(), t.leaf_count()),
        Engine::Db(db) => (db.tree().nodes_used(), db.tree().leaf_count()),
    };
    println!(
        "{mode_name}: load {:.0} ops/s ({:.0} ns/op) | tree pages={pages} leaves={leaves} ({:.1} MiB, {:.1} keys/leaf, {:.1} B/key)",
        n as f64 / load, load * 1e9 / n as f64, pages as f64 * 4096.0 / 1048576.0, n as f64 / leaves as f64, pages as f64 * 4096.0 / n as f64
    );

    // warm-up, as bench_cbtree does
    phase_get(&engine, cfg.mode, 0, &keys, n, 999);

    if cfg.phases.contains("get") {
        let t0 = Instant::now();
        let sink = phase_get(&engine, cfg.mode, 0, &keys, cfg.ops, 0x9e37_79b9_7f4a_7c15 ^ 0xBF58_476D_1CE4_E5B9);
        let t = t0.elapsed().as_secs_f64();
        println!("{mode_name}: get 1 thread   {:>6.2}M ops/s {:>7.1} ns/op (sink={sink})", cfg.ops as f64 / t / 1e6, t * 1e9 / cfg.ops as f64);
    }
    if cfg.phases.contains("mt") {
        for &tc in &cfg.threads {
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..tc {
                    let (e, keys, mode, ops) = (&engine, &keys[..], cfg.mode, cfg.ops);
                    s.spawn(move || {
                        let seed = 0x9e37_79b9_7f4a_7c15u64 ^ (tid as u64 + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                        std::hint::black_box(phase_get(e, mode, tid, keys, ops, seed));
                    });
                }
            });
            let t = t0.elapsed().as_secs_f64();
            let tot = (tc * cfg.ops) as f64;
            println!("{mode_name}: get {tc:>2} threads {:>6.2}M ops/s {:>7.1} ns/op", tot / t / 1e6, t * 1e9 / tot);
        }
    }
    if cfg.phases.contains("scan") {
        let t0 = Instant::now();
        let (count, _) = phase_full_scan(&engine, cfg.mode);
        let t = t0.elapsed().as_secs_f64();
        println!("{mode_name}: full scan {count} keys {:>6.2}M keys/s {:>6.2} ns/key", count as f64 / t / 1e6, t * 1e9 / count as f64);
    }
    if cfg.phases.contains("range") {
        let t0 = Instant::now();
        let total = phase_range64(&engine, cfg.mode, &keys, 50_000);
        let t = t0.elapsed().as_secs_f64();
        println!("{mode_name}: range64 {:>7.0}K scans/s {:>7.0} ns/scan (avg {:.1} keys)", 50_000.0 / t / 1e3, t * 1e9 / 50_000.0, total as f64 / 50_000.0);
    }
}
