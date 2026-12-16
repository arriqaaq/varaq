//! Instruction counts of the adapter's pops, for callgrind: loads `keys` random 24-byte keys
//! with 150-byte values (as the benchmark does), then makes `pops` pops in one write
//! transaction, all inside `measured_pops`, so that
//!   valgrind --tool=callgrind --collect-atstart=no --toggle-collect='*measured_pops*' \
//!     target/release/examples/pop_cost <keys> <first|last|alternate> <pops>
//! counts the pops alone.

use redb_bench::{BenchDatabase, BenchDatabaseConnection, BenchInserter, BenchWriteTransaction};
use vs_redb_bench::VaraqBenchDatabase;

#[inline(never)]
fn measured_pops<I: BenchInserter>(ins: &mut I, mode: &str, pops: usize) -> usize {
    let mut found = 0;
    for i in 0..pops {
        let first = match mode {
            "first" => true,
            "last" => false,
            _ => i % 2 == 0,
        };
        let popped = if first { ins.pop_first() } else { ins.pop_last() };
        found += usize::from(popped.unwrap().is_some());
    }
    found
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let keys: usize = args[1].parse().unwrap();
    let mode = args[2].as_str();
    let pops: usize = args[3].parse().unwrap();
    let dir = tempfile::tempdir_in(std::env::var("PROBE_DIR").unwrap_or_else(|_| ".".into()))
        .unwrap();
    let db = VaraqBenchDatabase::create(dir.path(), 3, 65_536);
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
    for _ in 0..keys {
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
    let found = measured_pops(&mut ins, mode, pops);
    assert_eq!(found, pops);
    drop(ins);
    txn.commit().unwrap();
}
