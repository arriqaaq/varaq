//! Times the benchmark's alternating pops in slices of 1,000, to show how the cost of a pop
//! changes within one commit chunk. Run it with different `VARAQ_CHUNK` values:
//!   VARAQ_CHUNK=5000 cargo run --release --example pop_probe
//! Loads 1,000,000 random 24-byte keys with 150-byte values, as the benchmark does, then pops
//! 5,000 times (first, last, first, ...) in one write transaction.

use redb_bench::{BenchDatabase, BenchDatabaseConnection, BenchInserter, BenchWriteTransaction};
use std::time::Instant;
use vs_redb_bench::VaraqBenchDatabase;

fn main() {
    let dir = tempfile::tempdir_in(std::env::var("PROBE_DIR").unwrap_or_else(|_| ".".into()))
        .unwrap();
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
    let mut slice = Instant::now();
    for i in 0..5_000u32 {
        let popped = if i % 2 == 0 { ins.pop_first() } else { ins.pop_last() };
        assert!(popped.unwrap().is_some());
        if (i + 1) % 1000 == 0 {
            let us = slice.elapsed().as_secs_f64() * 1e6 / 1000.0;
            println!("pops {:>4}..{:>4}: {us:8.1} us per pop", i + 1 - 1000, i + 1);
            slice = Instant::now();
        }
    }
    drop(ins);
    txn.commit().unwrap();
}
