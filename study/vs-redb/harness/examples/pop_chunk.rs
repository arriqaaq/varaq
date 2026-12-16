//! Times alternating pops (first, last, first, ...) at the scale of one of the benchmark's
//! commit chunks: with `VARAQ_CHUNK=50000`, 50,000 pops are exactly one chunk, as each of the
//! ten chunks of the benchmark's 500,000 pops is when it times them all.
//!   VARAQ_CHUNK=50000 cargo run --release --example pop_chunk -- <pops> <slice>
//! Loads 1,000,000 random 24-byte keys with 150-byte values, as `pop_probe` does, then pops
//! `pops` times in one write transaction, printing the time per pop for each `slice` pops.

use redb_bench::{BenchDatabase, BenchDatabaseConnection, BenchInserter, BenchWriteTransaction};
use std::time::Instant;
use vs_redb_bench::VaraqBenchDatabase;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pops: u32 = args.get(1).map_or(50_000, |v| v.parse().unwrap());
    let per: u32 = args.get(2).map_or(5_000, |v| v.parse().unwrap());
    let dir =
        tempfile::tempdir_in(std::env::var("PROBE_DIR").unwrap_or_else(|_| ".".into())).unwrap();
    let db = VaraqBenchDatabase::create(dir.path(), 3, 262_144);
    let conn = db.connect();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    let value = [7u8; 150];
    for _ in 0..1_000_000 {
        let mut key = [0u8; 24];
        for c in key.chunks_mut(8) {
            c.copy_from_slice(&next().to_le_bytes());
        }
        ins.insert(&key, &value).unwrap();
    }
    drop(ins);
    txn.commit().unwrap();

    let mut txn = conn.write_transaction();
    let mut ins = txn.get_inserter();
    let start = Instant::now();
    let mut slice = Instant::now();
    for i in 0..pops {
        let popped = if i % 2 == 0 { ins.pop_first() } else { ins.pop_last() };
        assert!(popped.unwrap().is_some());
        if (i + 1) % per == 0 {
            let us = slice.elapsed().as_secs_f64() * 1e6 / f64::from(per);
            println!("pops {:>6}..{:>6}: {us:8.1} us per pop", i + 1 - per, i + 1);
            slice = Instant::now();
        }
    }
    println!("{pops} pops in {:.2} s", start.elapsed().as_secs_f64());
    drop(ins);
    txn.commit().unwrap();
}
